//! [`Reach`] to SQL: every row a delete reaches, each once, in one recursive statement over every
//! edge (CLAUDE.md rules 17 and 18: one statement per page, not one per edge and level, and a page
//! of the walk's rows held at a time):
//!
//! ```text
//! WITH RECURSIVE "zn$reach" ("tag", "id") AS (
//!   SELECT 0::int8, "zn$r"."id" FROM unnest($2::int8[]) AS "zn$r" ("id")
//!   UNION
//!   SELECT "zn$e"."tag", "zn$e"."id" FROM "zn$reach" AS "zn$p" CROSS JOIN LATERAL (
//!     SELECT 1::int8 AS "tag", "zn$c"."id" AS "id" FROM "line" AS "zn$c"
//!       WHERE "zn$p"."tag" = 0 AND "zn$c"."tenant_id" = $1::int8 AND "zn$c"."order" = "zn$p"."id"
//!     UNION ALL ...
//!   ) AS "zn$e"
//! ) SELECT "tag", "id" FROM "zn$reach"
//! ```
//!
//! The recursive term names the walk once (Postgres's rule) and reaches every edge through one
//! lateral union, each branch gated on the tag it leaves from, so Postgres probes only the edges out
//! of each row's model, through the index of each foreign key (rule 18 indexes every one). `UNION`
//! keeps one copy of each `(tag, id)`: a row reached by two paths comes once and a cycle in the data
//! ends. The answer is read either capped ([`reach`], `LIMIT`) or page by page from a cursor of the
//! transaction ([`declare_reach`], [`fetch_reach`], then [`close_reach`]), which Postgres runs lazily
//! as pages are fetched, so the walk is done once however many pages it takes and only a page of its
//! rows is ever held here. Closing it frees what the walk holds on the server (the `UNION`'s rows
//! seen) before the transaction goes on.

use super::writer::{TENANT, Writer};
use crate::db::Row;
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::param::id_array_text;
use crate::query::{Reach, Statement, TenantId, Value};

/// The walk's text, without the cursor or the cap.
fn walk(q: &Reach) -> Result<Writer, RenderError> {
    if q.edges.is_empty() {
        return Err(RenderError::Empty("reach edges"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.push("WITH RECURSIVE \"zn$reach\" (\"tag\", \"id\") AS (SELECT ");
    w.push(&Reach::ROOT.to_string());
    w.push("::int8, \"zn$r\".\"id\" FROM unnest(");
    w.bound(Value::Text(id_array_text(&q.roots)), "int8", "[])");
    w.push(
        " AS \"zn$r\" (\"id\") UNION SELECT \"zn$e\".\"tag\", \"zn$e\".\"id\" FROM \"zn$reach\" \
         AS \"zn$p\" CROSS JOIN LATERAL (",
    );
    for (i, e) in q.edges.iter().enumerate() {
        if i > 0 {
            w.push(" UNION ALL ");
        }
        w.push("SELECT ");
        w.push(&e.tag.to_string());
        w.push("::int8 AS \"tag\", \"zn$c\".");
        w.ident(&e.pick);
        w.push(" AS \"id\" FROM ");
        w.ident(&e.table);
        w.push(" AS \"zn$c\" WHERE \"zn$p\".\"tag\" = ");
        w.push(&e.from.to_string());
        w.push(" AND \"zn$c\".\"tenant_id\" = ");
        w.push(TENANT);
        w.push(" AND \"zn$c\".");
        w.ident(&e.column);
        w.push(" = \"zn$p\".\"id\"");
    }
    w.push(") AS \"zn$e\") SELECT \"tag\", \"id\" FROM \"zn$reach\"");
    Ok(w)
}

/// The walk of `q`, at most `limit` rows (Postgres stops the walk once it has them).
///
/// # Errors
/// `ZN-S302` no edges.
pub fn reach(q: &Reach, limit: u32) -> Result<Statement, RenderError> {
    let mut w = walk(q)?;
    w.push(" LIMIT ");
    w.push(&limit.to_string());
    w.finish()
}

/// The cursor name of walk `n` of a transaction: `"zn$reach<n>"` (`$` never occurs in an
/// [`crate::Ident`], so it never meets a table's name).
fn cursor(n: u32) -> String {
    format!("\"zn$reach{n}\"")
}

/// `DECLARE "zn$reach<n>" NO SCROLL CURSOR FOR <the walk of q>`: the walk, run lazily as
/// [`fetch_reach`] reads it, until the transaction ends.
///
/// # Errors
/// `ZN-S302` no edges.
pub fn declare_reach(q: &Reach, n: u32) -> Result<Statement, RenderError> {
    let Statement { sql, params } = walk(q)?.finish()?;
    Ok(Statement {
        sql: format!("DECLARE {} NO SCROLL CURSOR FOR {sql}", cursor(n)),
        params,
    })
}

/// `FETCH FORWARD <rows> FROM "zn$reach<n>"`: the next page of walk `n` (no parameters).
#[must_use]
pub fn fetch_reach(n: u32, rows: u32) -> Statement {
    Statement {
        sql: format!("FETCH FORWARD {rows} FROM {}", cursor(n)),
        params: Vec::new(),
    }
}

/// `CLOSE "zn$reach<n>"`: walk `n` done (no parameters).
#[must_use]
pub fn close_reach(n: u32) -> Statement {
    Statement {
        sql: format!("CLOSE {}", cursor(n)),
        params: Vec::new(),
    }
}

/// A walk behind a cursor of its transaction ([`Tx::declare_reach`]): read with
/// [`Tx::fetch_reach`], then given back to [`Tx::close_reach`]. Its number comes from the
/// transaction, so two walks of one transaction never share a cursor.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a declared walk is read, then closed"]
pub struct ReachCursor {
    tenant: TenantId,
    n: u32,
}

/// `(tag, id)` of each row of a walk.
fn tagged(rows: &[Row]) -> Result<Vec<(i64, i64)>, DbError> {
    rows.iter()
        .map(|r| match r.as_slice() {
            [Some(Value::Int(tag)), Some(Value::Int(id))] => Ok((*tag, *id)),
            _ => Err(DbError::Decode(
                "a reach row that is not a tag and an id".to_owned(),
            )),
        })
        .collect()
}

impl Tx {
    /// Runs [`reach`]: at most `limit` `(tag, id)` rows of the walk.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` a row that is not two integers.
    pub async fn reach(&self, q: &Reach, limit: u32) -> Result<Vec<(i64, i64)>, DbError> {
        tagged(&self.rows(q.tenant, reach(q, limit)).await?)
    }

    /// Runs [`declare_reach`] under the transaction's next cursor number: the walk, read with
    /// [`Tx::fetch_reach`] and closed with [`Tx::close_reach`].
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn declare_reach(&self, q: &Reach) -> Result<ReachCursor, DbError> {
        let n = self.next_cursor();
        self.count(q.tenant, declare_reach(q, n)).await?;
        Ok(ReachCursor {
            tenant: q.tenant,
            n,
        })
    }

    /// Runs [`fetch_reach`]: the next at most `rows` `(tag, id)` rows of the walk; fewer once it is
    /// done.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` a row that is not two integers.
    pub async fn fetch_reach(
        &self,
        cursor: &ReachCursor,
        rows: u32,
    ) -> Result<Vec<(i64, i64)>, DbError> {
        tagged(
            &self
                .rows(cursor.tenant, Ok(fetch_reach(cursor.n, rows)))
                .await?,
        )
    }

    /// Runs [`close_reach`]: the walk done, what it holds on the server freed.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn close_reach(&self, cursor: ReachCursor) -> Result<(), DbError> {
        self.count(cursor.tenant, Ok(close_reach(cursor.n)))
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests;
