//! [`Reach`] to SQL: every row a delete reaches, each once, in one statement over every edge
//! (CLAUDE.md rules 17 and 18: one evaluation, not one statement per edge and level, and a page of
//! the walk's rows held here at a time). Two forms, picked from the edges:
//!
//! - **Levels**, when no tag can reach itself (a tree, or a diamond where two paths meet): one plain
//!   `WITH`, a CTE per tag in an order where every tag comes after the tags it is reached from,
//!   each a semi-join of its table on the rows of those tags; the answer is every CTE's rows under
//!   its tag. One join per edge, which Postgres plans as a whole (an index probe for a few rows, a
//!   hash join for many). A tag reached over one edge needs no dedup (its parent rows are distinct
//!   and each row holds one value in the column); one reached over several edges is the `UNION` of
//!   them, so a row two paths reach comes once.
//!
//! ```text
//! WITH "zn$t0" ("id") AS (SELECT DISTINCT "zn$r"."id" FROM unnest($2::int8[]) AS "zn$r" ("id")),
//!   "zn$t1" ("id") AS (SELECT "zn$c"."id" FROM "line" AS "zn$c" WHERE "zn$c"."tenant_id" = $1::int8
//!     AND "zn$c"."order" IN (SELECT "id" FROM "zn$t0")), ...
//! SELECT 0::int8 AS "tag", "id" FROM "zn$t0" UNION ALL SELECT 1::int8, "id" FROM "zn$t1" ...
//! ```
//!
//! - **Recursive**, when an edge leads back to a tag already reached (a model referencing itself, or
//!   models referencing each other in a loop): `WITH RECURSIVE` from the roots, each step following
//!   every edge out of the rows found so far through one lateral union (the recursive term names the
//!   walk once, Postgres's rule), each branch gated on the tag it leaves from; `UNION` keeps one copy
//!   of each `(tag, id)`, so a cycle in the data ends.
//!
//! ```text
//! WITH RECURSIVE "zn$reach" ("tag", "id") AS (
//!   SELECT 0::int8, "zn$r"."id" FROM unnest($2::int8[]) AS "zn$r" ("id")
//!   UNION
//!   SELECT "zn$e"."tag", "zn$e"."id" FROM "zn$reach" AS "zn$p" CROSS JOIN LATERAL (
//!     SELECT 1::int8 AS "tag", "zn$c"."id" AS "id" FROM "part" AS "zn$c"
//!       WHERE "zn$p"."tag" = 0 AND "zn$c"."tenant_id" = $1::int8 AND "zn$c"."parent" = "zn$p"."id"
//!     UNION ALL ...
//!   ) AS "zn$e"
//! ) SELECT "tag", "id" FROM "zn$reach"
//! ```
//!
//! Either is read from a cursor of the transaction: [`declare_reach`] and the first
//! [`fetch_reach`] are sent together (one round trip, one evaluation however small the walk), and a
//! walk longer than a page is read on page by page and then closed ([`close_reach`]), which frees
//! what it holds on the server. A walk that ends within its first page holds less than a page and
//! is left to the end of the transaction.

use std::collections::{BTreeMap, BTreeSet};

use super::writer::{TENANT, Writer};
use crate::db::Row;
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::param::id_array_text;
use crate::query::{Reach, ReachEdge, Statement, TenantId, Value};

/// The walk's text: the level form when the edges allow it, else the recursive one.
fn walk(q: &Reach) -> Result<Writer, RenderError> {
    if q.edges.is_empty() {
        return Err(RenderError::Empty("reach edges"));
    }
    let mut w = Writer::new(q.tenant.0);
    match levels(&q.edges) {
        Some(order) => by_levels(&mut w, q, &order),
        None => recursive(&mut w, q),
    }
    Ok(w)
}

/// The tags in an order where each comes after every tag an edge reaches it from, the root first;
/// `None` when some tag reaches itself (a cycle).
fn levels(edges: &[ReachEdge]) -> Option<Vec<i64>> {
    let mut waits: BTreeMap<i64, usize> = BTreeMap::from([(Reach::ROOT, 0)]);
    let mut out: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for e in edges {
        waits.entry(e.from).or_insert(0);
        *waits.entry(e.tag).or_insert(0) += 1;
        out.entry(e.from).or_default().push(e.tag);
    }
    let mut ready: Vec<i64> = waits
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(t, _)| *t)
        .collect();
    let mut order = Vec::with_capacity(waits.len());
    while let Some(tag) = ready.pop() {
        order.push(tag);
        for next in out.get(&tag).map_or(&[][..], Vec::as_slice) {
            let n = waits.get_mut(next)?;
            *n -= 1;
            if *n == 0 {
                ready.push(*next);
            }
        }
    }
    (order.len() == waits.len()).then_some(order)
}

/// The CTE name of tag `t` in the level form: `"zn$t<t>"`.
fn level(t: i64) -> String {
    format!("\"zn$t{t}\"")
}

/// The level form (see the module text), its tags in `order`.
fn by_levels(w: &mut Writer, q: &Reach, order: &[i64]) {
    w.push("WITH ");
    let mut first = true;
    for tag in order {
        if !first {
            w.push(", ");
        }
        first = false;
        w.push(&level(*tag));
        w.push(" (\"id\") AS (");
        if *tag == Reach::ROOT {
            w.push("SELECT DISTINCT \"zn$r\".\"id\" FROM unnest(");
            w.bound(Value::Text(id_array_text(&q.roots)), "int8", "[])");
            w.push(" AS \"zn$r\" (\"id\")");
        } else {
            let mut branch = false;
            for e in q.edges.iter().filter(|e| e.tag == *tag) {
                if branch {
                    w.push(" UNION ");
                }
                branch = true;
                w.push("SELECT \"zn$c\".");
                w.ident(&e.pick);
                w.push(" FROM ");
                w.ident(&e.table);
                w.push(" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = ");
                w.push(TENANT);
                w.push(" AND \"zn$c\".");
                w.ident(&e.column);
                w.push(" IN (SELECT \"id\" FROM ");
                w.push(&level(e.from));
                w.push(")");
            }
        }
        w.push(")");
    }
    w.push(" ");
    let tags: BTreeSet<i64> = order.iter().copied().collect();
    let mut first = true;
    for tag in tags {
        if !first {
            w.push(" UNION ALL ");
        }
        first = false;
        w.push("SELECT ");
        w.push(&tag.to_string());
        w.push("::int8 AS \"tag\", \"id\" FROM ");
        w.push(&level(tag));
    }
}

/// The recursive form (see the module text).
fn recursive(w: &mut Writer, q: &Reach) {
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
}

/// The cursor name of walk `n` of a transaction: `"zn$reach<n>"` (`$` never occurs in an
/// [`crate::Ident`], so it never meets a table's name).
fn cursor(n: u32) -> String {
    format!("\"zn$reach{n}\"")
}

/// `DECLARE "zn$reach<n>" NO SCROLL CURSOR FOR <the walk of q>`: the walk, run lazily as
/// [`fetch_reach`] reads it, until it is closed or the transaction ends.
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

/// A walk behind a cursor of its transaction ([`Tx::declare_reach`]): read on with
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
    /// Runs [`declare_reach`] under the transaction's next cursor number and the first
    /// [`fetch_reach`] of `rows`, sent together (one round trip, two statements): the cursor and its
    /// first page. Fewer than `rows` rows: the walk is done.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` a row that is not two integers.
    pub async fn declare_reach(
        &self,
        q: &Reach,
        rows: u32,
    ) -> Result<(ReachCursor, Vec<(i64, i64)>), DbError> {
        let n = self.next_cursor();
        let declare = declare_reach(q, n)?;
        let page = self
            .count_then_rows(q.tenant, &declare, &fetch_reach(n, rows))
            .await?;
        Ok((
            ReachCursor {
                tenant: q.tenant,
                n,
            },
            tagged(&page)?,
        ))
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
