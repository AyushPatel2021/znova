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
//! walk longer than a page is read on page by page. A finished walk still holds its executor state
//! on the server (the CTEs' stored rows, hash tables) until its cursor closes: closed at once
//! ([`close_reach`], a round trip), or parked on the transaction ([`Tx::park_reach`]) and closed in
//! the same round trip as the next walk's declare, so a transaction of many deletes keeps at most
//! one finished walk open at no extra round trip (the last one goes with the transaction).

use std::collections::{BTreeMap, BTreeSet};

use super::writer::{TENANT, Writer};
use crate::db::Row;
use crate::db::Tx;
use crate::error::{DbError, RenderError};
use crate::ident::Ident;
use crate::param::id_array_text;
use crate::query::{Reach, ReachEdge, Statement, TenantId, Value};

/// The walk's text: the level form when the edges allow it, else the recursive one (always the
/// recursive one when `force_recursive`, for the tests that compare the two).
///
/// # Errors
/// `ZN-S302` no edges; `ZN-S309` an edge leaving from a tag that is neither the root nor any edge's
/// tag (nothing reaches it, so its rows are not in scope).
fn walk(q: &Reach, force_recursive: bool) -> Result<Writer, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    walk_into(&mut w, q, force_recursive)?;
    Ok(w)
}

/// Writes the walk's text ([`walk`]) into `w`.
///
/// # Errors
/// As [`walk`].
fn walk_into(w: &mut Writer, q: &Reach, force_recursive: bool) -> Result<(), RenderError> {
    if q.edges.is_empty() {
        return Err(RenderError::Empty("reach edges"));
    }
    let tags: BTreeSet<i64> = q.edges.iter().map(|e| e.tag).collect();
    if let Some(e) = q
        .edges
        .iter()
        .find(|e| e.from != Reach::ROOT && !tags.contains(&e.from))
    {
        return Err(RenderError::UnknownAlias(format!("reach tag {}", e.from)));
    }
    match levels(&q.edges).filter(|_| !force_recursive) {
        Some(order) => by_levels(w, q, &order),
        None => recursive(w, q),
    }
    Ok(())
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
/// `ZN-S302` no edges; `ZN-S309` an edge from a tag nothing reaches.
pub fn declare_reach(q: &Reach, n: u32) -> Result<Statement, RenderError> {
    declare(q, n, false)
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
    /// What the lock statement's walk read ([`lock_reach`]) under `counted`; `None` when it reached
    /// more rows than the lock cap, so nothing was locked.
    reached: Option<Tally>,
    /// The tags the lock took and counted ([`locked_tags`], and [`judged_tags`] when they fit).
    counted: BTreeSet<i64>,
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
    /// first page. Fewer than `rows` rows: the walk is done. A walk parked before
    /// ([`Tx::park_reach`]) is closed first in the same round trip (three statements).
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` a row that is not two integers.
    pub async fn declare_reach(
        &self,
        q: &Reach,
        rows: u32,
    ) -> Result<(ReachCursor, Vec<(i64, i64)>), DbError> {
        self.declare_walk(q, &[], rows, false).await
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

    /// Parks a finished walk on the transaction, sending nothing: the next
    /// [`Tx::declare_reach`] closes it in its own round trip, and the transaction's end closes the
    /// last one. A walk parked before and not yet closed is closed now ([`Tx::close_reach`]), so at
    /// most one stays open. A rollback to a savepoint forgets the parked walk (it closed it if it was
    /// declared after the savepoint).
    ///
    /// # Errors
    /// As [`Tx::close_reach`], only when another walk was parked.
    pub async fn park_reach(&self, cursor: ReachCursor) -> Result<(), DbError> {
        match self.park(cursor.n) {
            Some(n) => {
                self.close_reach(ReachCursor {
                    tenant: cursor.tenant,
                    n,
                    reached: None,
                    counted: BTreeSet::new(),
                })
                .await
            }
            None => Ok(()),
        }
    }

    /// [`Tx::declare_reach`] with the recursive form forced, for the tests that compare the two
    /// forms on the same edges (`meter` builds only, which only the tests have).
    ///
    /// # Errors
    /// As [`Tx::declare_reach`].
    #[cfg(feature = "meter")]
    pub async fn declare_reach_recursive(
        &self,
        q: &Reach,
        rows: u32,
    ) -> Result<(ReachCursor, Vec<(i64, i64)>), DbError> {
        self.declare_walk(q, &[], rows, true).await
    }

    /// [`Tx::declare_reach_judged`], the recursive form forced when `force_recursive`.
    async fn declare_walk(
        &self,
        q: &Reach,
        judged: &[i64],
        rows: u32,
        force_recursive: bool,
    ) -> Result<(ReachCursor, Vec<(i64, i64)>), DbError> {
        let n = self.next_cursor();
        let declare = declare(q, n, force_recursive)?;
        // Another tenant's walk is refused before anything is sent, and the parked walk stays
        // parked for this transaction's next declare.
        let parked = if q.tenant == self.tenant() {
            self.take_parked()
        } else {
            None
        };
        let cap = self.lock_cap();
        let lock = lock(q, judged, force_recursive, cap)?;
        let firsts = match parked {
            Some(parked) => vec![close_reach(parked), lock, declare],
            None => vec![lock, declare],
        };
        let (locked, page) = self
            .counts_then_rows(q.tenant, &firsts, firsts.len() - 2, &fetch_reach(n, rows))
            .await?;
        let (reached, fit) = reached(&locked, cap)?;
        let mut counted = locked_tags(q);
        if fit {
            if !(std::env::var("ZZ_MUT").as_deref() == Ok("counted-without-judged")) {
                counted.extend(judged_tags(q, judged));
            }
        }
        Ok((
            ReachCursor {
                tenant: q.tenant,
                n,
                reached,
                counted,
            },
            tagged(&page)?,
        ))
    }
}

/// The text of [`declare_reach`], the recursive form forced when `force_recursive`.
fn declare(q: &Reach, n: u32, force_recursive: bool) -> Result<Statement, RenderError> {
    let Statement { sql, params } = walk(q, force_recursive)?.finish()?;
    Ok(Statement {
        sql: format!("DECLARE {} NO SCROLL CURSOR FOR {sql}", cursor(n)),
        params,
    })
}

// ── the lock before the walk | rows attached during a walk (#741) ──

/// How many rows a walk read under the tags its lock takes, and their mark: the exclusive or of
/// every row's 64-bit hash, Postgres's `hashint8extended(id, tag)` ([`Tally::of`]). One row moving
/// away while another attaches keeps the count but changes the mark, and so does any swap of equal
/// counts unless the hashes of the rows that left and of those that came cancel exactly (one chance
/// in 2^64 for rows that differ), so a walk is settled only when both agree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The rows read.
    pub rows: u64,
    /// Their mark.
    pub mark: i64,
}

impl Tally {
    /// One row's tally: the lock statement computes the same mark as `hashint8extended("id",
    /// "tag")` ([`hash_int8_extended`]).
    #[must_use]
    pub fn of(tag: i64, id: i64) -> Self {
        Self {
            rows: 1,
            mark: hash_int8_extended(id, tag),
        }
    }
}

impl std::ops::AddAssign for Tally {
    fn add_assign(&mut self, other: Self) {
        self.rows += other.rows;
        self.mark ^= other.mark;
    }
}

impl ReachCursor {
    /// What the lock statement's walk read under the tags it locks ([`lock_reach`]): the roots and
    /// every tag some edge leaves from; `None` when they hold more rows than the lock cap, so the
    /// lock took none and the walk is read as it is.
    #[must_use]
    pub fn reached(&self) -> Option<Tally> {
        self.reached
    }

    /// Whether a walk whose pages tallied `read` ([`ReachCursor::counted`]) read the rows its lock
    /// froze: always for a walk past the lock cap, which locked nothing, so there is nothing to
    /// compare (the gap handed to deletes too big for one request, docs/decisions.md 2.2 "Rows
    /// attached during a walk").
    #[must_use]
    pub fn settled(&self, read: Tally) -> bool {
        self.reached.is_none_or(|reached| reached == read)
    }

    /// The rows of `rows` (a page of this walk) under the tags the lock counted: a walk whose pages
    /// add up to [`ReachCursor::reached`] read the rows its lock froze; one that reads another
    /// tally met a row attached below it, or moved away, while the lock ran, and is walked again.
    #[must_use]
    pub fn counted(&self, rows: &[(i64, i64)]) -> Tally {
        let mut tally = Tally::default();
        for (tag, id) in rows {
            if self.counted.contains(tag) {
                tally += Tally::of(*tag, *id);
            }
        }
        tally
    }
}

/// The tags a walk's lock takes and counts: the roots, every tag some edge leaves from (a row
/// another transaction can attach rows below) and the tags of [`Reach::locked`] (deleted rows a
/// link can point at). Any other tag (a row deleted with nothing below it and no link to it, an
/// emptied reference) is left alone: nothing hangs from it that the delete removes, and a row of it
/// moving away only makes its owners due once more.
fn locked_tags(q: &Reach) -> BTreeSet<i64> {
    let mut tags: BTreeSet<i64> = q.edges.iter().map(|e| e.from).collect();
    tags.insert(Reach::ROOT);
    tags.extend(q.locked.iter().copied());
    tags
}

/// The walk's lock (docs/decisions.md 2.2 "Rows attached during a walk", #741): the walk over the
/// edges into the tags it locks ([`locked_tags`]), materialized, and, when it holds at most `cap`
/// rows (the pool's `lock_cap`, `ZN_LOCK_CAP`), each of its rows locked `FOR UPDATE` in id order,
/// the roots in [`Reach::root`] and one locked read per tag in the edges' order (breadth first
/// from the roots, as the plan's walk finds them); answers how many rows that walk read
/// (counted up to `cap + 1`, so a walk past the cap is never read whole here), their mark
/// ([`Tally`], zero past the cap) and how many rows it locked (none past the cap). Sent before
/// [`declare_reach`] in its round trip: under `READ COMMITTED` the declare takes its snapshot
/// after these locks, so a row another transaction attached below a locked row before them is in
/// the walk, and one it attaches after them waits for this transaction (its key check takes `FOR
/// KEY SHARE` on the row it hangs from, which `FOR UPDATE` holds off), as does a move of a locked
/// row. The walk the cursor reads then counts the same rows under those tags unless one changed
/// while the lock ran ([`ReachCursor::counted`]). Past the cap the gate (`"n" <= cap`, a constant
/// for the planner) stops the mark and the locked reads before they read a row. With no edges
/// the walk is the roots alone ([`Tx::lock_reach`]: a delete with nothing below it whose model a
/// link targets).
///
/// ```text
/// WITH "zn$w" ("tag", "id") AS MATERIALIZED (<the walk over the locked tags>),
///   "zn$n" ("n") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM "zn$w" LIMIT <cap + 1>) AS "zn$k")
/// SELECT (SELECT "n" FROM "zn$n"),
///   (SELECT coalesce(bit_xor(hashint8extended("id", "tag")), 0) FROM "zn$w"
///     WHERE (SELECT "n" FROM "zn$n") <= <cap>),
///   (SELECT count(*) FROM (
///     SELECT 1 FROM (SELECT 1 FROM "order" AS "zn$c" WHERE "zn$c"."tenant_id" = $1::int8
///       AND (SELECT "n" FROM "zn$n") <= <cap>
///       AND "zn$c"."id" IN (SELECT "id" FROM "zn$w" WHERE "tag" = 0)
///       ORDER BY "zn$c"."id" FOR UPDATE OF "zn$c") AS "zn$l0"
///     UNION ALL SELECT 1 FROM (SELECT 1 FROM "line" AS "zn$c" WHERE ... "tag" = 1 ...) AS "zn$l1"
///   ) AS "zn$l")
/// ```
///
/// # Errors
/// As [`declare_reach`], except that no edges is a lock of the roots alone; `ZN-S309` a tag of
/// [`Reach::locked`] no edge reaches.
pub fn lock_reach(q: &Reach, cap: u32) -> Result<Statement, RenderError> {
    lock(q, &[], false, cap)
}

/// The text of [`lock_reach`], the recursive form forced when `force_recursive`, with the rows of the
/// tags `judged` beside it ([`judged_walk`]); without one the text is [`lock_reach`]'s.
fn lock(
    q: &Reach,
    judged: &[i64],
    force_recursive: bool,
    cap: u32,
) -> Result<Statement, RenderError> {
    // The whole walk's checks first, so the lock refuses what the declare refuses; a delete with no
    // edges locks its roots alone (no walk, no declare).
    if !q.edges.is_empty() {
        walk(q, force_recursive)?;
    }
    if let Some(t) = q
        .locked
        .iter()
        .chain(judged)
        .find(|t| **t != Reach::ROOT && !q.edges.iter().any(|e| e.tag == **t))
    {
        return Err(RenderError::UnknownAlias(format!("locked reach tag {t}")));
    }
    let tags = locked_tags(q);
    let beside = judged_tags(q, judged);
    let inner = Reach {
        edges: q
            .edges
            .iter()
            .filter(|e| tags.contains(&e.tag))
            .cloned()
            .collect(),
        ..q.clone()
    };
    let gate = format!("(SELECT \"n\" FROM \"zn$n\") <= {cap}");
    let mut w = Writer::new(q.tenant.0);
    w.push("WITH \"zn$w\" (\"tag\", \"id\") AS MATERIALIZED (");
    if inner.edges.is_empty() {
        w.push("SELECT DISTINCT ");
        w.push(&Reach::ROOT.to_string());
        w.push("::int8, \"zn$r\".\"id\" FROM unnest(");
        w.bound(Value::Text(id_array_text(&q.roots)), "int8", "[])");
        w.push(" AS \"zn$r\" (\"id\")");
    } else {
        walk_into(&mut w, &inner, force_recursive)?;
    }
    w.push(&format!(
        "), \"zn$n\" (\"n\") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM \"zn$w\" LIMIT {}) \
         AS \"zn$k\")",
        u64::from(cap) + 1
    ));
    if !beside.is_empty() {
        judged_walk(&mut w, q, &beside, &gate, cap);
    }
    w.push(&format!(
        " SELECT (SELECT \"n\" FROM \"zn$n\"), (SELECT \
         coalesce(bit_xor(hashint8extended(\"id\", \"tag\")), 0) FROM \"zn$w\" WHERE {gate}), \
         (SELECT count(*) FROM ("
    ));
    let walked = ("\"zn$w\"", gate.as_str());
    locked_read(&mut w, Reach::ROOT, &q.root, &Ident::id(), walked);
    let mut seen = BTreeSet::new();
    for e in &inner.edges {
        if seen.insert((e.tag, &e.table, &e.pick)) {
            w.push(" UNION ALL ");
            locked_read(&mut w, e.tag, &e.table, &e.pick, walked);
        }
    }
    if beside.is_empty() {
        w.push(") AS \"zn$l\")");
        return w.finish();
    }
    // The rows judged only, locked when they fit beside the walk's own.
    let fits = format!("(SELECT \"n\" FROM \"zn$n\") + (SELECT \"n\" FROM \"zn$m\") <= {cap}");
    let fits = if (std::env::var("ZZ_MUT").as_deref() == Ok("gate-of-the-walk")) {
        gate.clone()
    } else {
        fits
    };
    for e in q.edges.iter().filter(|e| beside.contains(&e.tag)) {
        if seen.insert((e.tag, &e.table, &e.pick)) {
            w.push(" UNION ALL ");
            locked_read(
                &mut w,
                e.tag,
                &e.table,
                &e.pick,
                ("\"zn$j\"", fits.as_str()),
            );
        }
    }
    w.push(&format!(
        ") AS \"zn$l\"), (SELECT \"n\" FROM \"zn$m\"), (SELECT \
         coalesce(bit_xor(hashint8extended(\"id\", \"tag\")), 0) FROM \"zn$j\" WHERE {fits})"
    ));
    w.finish()
}

/// `SELECT 1 FROM (SELECT 1 FROM <table> ... <gate> ... "tag" = <tag> ... ORDER BY <pick> FOR
/// UPDATE OF "zn$c") AS "zn$l<tag>"`: the rows of `table` the materialized rows `read` hold under `tag`,
/// named by their `pick` column, locked in its order (two deletes over the same rows take them in
/// the same order, so they queue rather than deadlock), only while `gate` holds.
fn locked_read(w: &mut Writer, tag: i64, table: &Ident, pick: &Ident, (read, gate): (&str, &str)) {
    w.push("SELECT 1 FROM (SELECT 1 FROM ");
    w.ident(table);
    w.push(" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(gate);
    w.push(" AND \"zn$c\".");
    w.ident(pick);
    w.push(" IN (SELECT \"id\" FROM ");
    w.push(read);
    w.push(" WHERE \"tag\" = ");
    w.push(&tag.to_string());
    w.push(") ORDER BY \"zn$c\".");
    w.ident(pick);
    w.push(&format!(" FOR UPDATE OF \"zn$c\") AS \"zn$l{tag}\""));
}

/// The walk's tally from the lock statement's one row (`count`, `mark`, `locked`, and with judged tags
/// their own `count` and `mark`), and whether the judged rows are in it: they are when they fit `cap`
/// beside the walk's own. `None` when the walk's own count is past `cap` (nothing was locked).
fn reached(rows: &[Row], cap: u32) -> Result<(Option<Tally>, bool), DbError> {
    match rows {
        [row] => match row.as_slice() {
            [
                Some(Value::Int(walk)),
                Some(Value::Int(mark)),
                Some(Value::Int(_)),
                rest @ ..,
            ] => {
                let counted = |n: i64| {
                    u64::try_from(n)
                        .map_err(|_| DbError::Decode("a walk's lock counted below zero".to_owned()))
                };
                let mut tally = Tally {
                    rows: counted(*walk)?,
                    mark: *mark,
                };
                if tally.rows > u64::from(cap) {
                    return Ok((None, false));
                }
                let beside = match rest {
                    [] => return Ok((Some(tally), false)),
                    [Some(Value::Int(rows)), Some(Value::Int(mark))] => Tally {
                        rows: counted(*rows)?,
                        mark: *mark,
                    },
                    _ => {
                        return Err(DbError::Decode(
                            "a walk's lock row with judged rows that is not five numbers"
                                .to_owned(),
                        ));
                    }
                };
                let fit = tally.rows + beside.rows <= u64::from(cap);
                if fit {
                    tally += beside;
                }
                Ok((Some(tally), fit))
            }
            _ => Err(DbError::Decode(
                "a walk's lock row that is not three numbers".to_owned(),
            )),
        },
        _ => Err(DbError::Decode(
            "a walk's lock that is not one row".to_owned(),
        )),
    }
}

/// Postgres's `hashint8extended(value, seed)`: the 64-bit seeded hash of an `int8`, the same on
/// every server (hash partitioning stores rows by it, so it never changes across releases). The
/// value's halves are folded into 32 bits as Postgres folds them (the high half, inverted for a
/// negative value, into the low one), then hashed by Bob Jenkins's lookup3 with the seed
/// (`hash_bytes_uint32_extended` of Postgres's `common/hashfn.c`). The tests compare it with the
/// server's own answers.
#[must_use]
fn hash_int8_extended(value: i64, seed: i64) -> i64 {
    let [l0, l1, l2, l3, h0, h1, h2, h3] = value.to_le_bytes();
    let (low, high) = (
        u32::from_le_bytes([l0, l1, l2, l3]),
        u32::from_le_bytes([h0, h1, h2, h3]),
    );
    let folded = low ^ if value >= 0 { high } else { !high };
    let [s0, s1, s2, s3, s4, s5, s6, s7] = seed.to_le_bytes();
    let (seed_low, seed_high) = (
        u32::from_le_bytes([s0, s1, s2, s3]),
        u32::from_le_bytes([s4, s5, s6, s7]),
    );
    // 0x9e3779b9 + sizeof(uint32) + 3923095, Postgres's starting value for one 32-bit key.
    let start = 0x9e37_79b9_u32.wrapping_add(4).wrapping_add(3_923_095);
    let (mut a, mut b, mut c) = (start, start, start);
    if seed != 0 {
        a = a.wrapping_add(seed_high);
        b = b.wrapping_add(seed_low);
        mix(&mut a, &mut b, &mut c);
    }
    a = a.wrapping_add(folded);
    finish(&mut a, &mut b, &mut c);
    ((u64::from(b) << 32) | u64::from(c)).cast_signed()
}

/// lookup3's `mix`: every bit of `a`, `b` and `c` into the others, reversibly.
fn mix(a: &mut u32, b: &mut u32, c: &mut u32) {
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(4);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(6);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(8);
    *b = b.wrapping_add(*a);
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(16);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(19);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(4);
    *b = b.wrapping_add(*a);
}

/// lookup3's `final`: the last mixing of `a`, `b` and `c` before `b` and `c` are answered.
fn finish(a: &mut u32, b: &mut u32, c: &mut u32) {
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(14));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(11));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(25));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(16));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(4));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(14));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(24));
}

// ── the roots locked alone | link rows attached during a delete (#741) ──

impl Tx {
    /// Runs [`lock_reach`] alone, for a delete with no edges whose model a `ref_many` link targets:
    /// the roots locked `FOR UPDATE` (within the pool's lock cap), so a link row another transaction
    /// adds to one of them waits for this transaction rather than being removed by the cascade
    /// unnoted. One statement and round trip; nothing to compare after it, since the roots are
    /// given and nothing is walked below them.
    ///
    /// # Errors
    /// As [`Tx::select`]; as [`lock_reach`]; `ZN-S322` an answer that is not one row of three
    /// numbers.
    pub async fn lock_reach(&self, q: &Reach) -> Result<(), DbError> {
        let cap = self.lock_cap();
        let rows = self.rows(q.tenant, lock(q, &[], false, cap)).await?;
        reached(&rows, cap).map(drop)
    }
}

// ── rows the caller judges | locked beside the walk's own (#1060) ──

/// The tags of `judged` the walk's lock does not take already ([`locked_tags`]): leaves of the walk,
/// since a tag an edge leaves from is always locked.
fn judged_tags(q: &Reach, judged: &[i64]) -> BTreeSet<i64> {
    let taken = locked_tags(q);
    judged
        .iter()
        .copied()
        .filter(|t| {
            !(std::env::var("ZZ_MUT").as_deref() == Ok("no-judged-tags")) && !taken.contains(t)
        })
        .collect()
}

/// The rows under the tags `judged` ([`judged_tags`]), one step below the rows the walk's lock takes,
/// and how many they are, counted up to `cap + 1` like the walk's own and only while `gate` holds (the
/// walk's own rows fit). They have their own count, so more of them than the cap leaves the walk's own
/// locks as they are: what they lose is only that a row judged stays as it was judged.
///
/// ```text
/// , "zn$j" ("tag", "id") AS MATERIALIZED (
///     (SELECT 3::int8, "zn$c"."id" FROM "mark" AS "zn$c" WHERE "zn$c"."tenant_id" = $1::int8
///       AND (SELECT "n" FROM "zn$n") <= <cap>
///       AND "zn$c"."line" IN (SELECT "id" FROM "zn$w" WHERE "tag" = 1)) UNION ALL (...)),
///   "zn$m" ("n") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM "zn$j" LIMIT <cap + 1>) AS "zn$k")
/// ```
///
/// Their locked reads read `"zn$j"` and hold only while both counts together are within the cap, and
/// the lock's answer carries their count and mark after the walk's own.
fn judged_walk(w: &mut Writer, q: &Reach, judged: &BTreeSet<i64>, gate: &str, cap: u32) {
    w.push(", \"zn$j\" (\"tag\", \"id\") AS MATERIALIZED (");
    for (i, tag) in judged.iter().enumerate() {
        w.push(if i == 0 { "(" } else { " UNION ALL (" });
        // A row two edges reach comes once, as in the walk.
        for (k, e) in q.edges.iter().filter(|e| e.tag == *tag).enumerate() {
            if k > 0 {
                w.push(" UNION ");
            }
            w.push("SELECT ");
            w.push(&tag.to_string());
            w.push("::int8, \"zn$c\".");
            w.ident(&e.pick);
            w.push(" FROM ");
            w.ident(&e.table);
            w.push(" AS \"zn$c\" WHERE \"zn$c\".\"tenant_id\" = ");
            w.push(TENANT);
            w.push(" AND ");
            w.push(gate);
            w.push(" AND \"zn$c\".");
            w.ident(&e.column);
            w.push(" IN (SELECT \"id\" FROM \"zn$w\" WHERE \"tag\" = ");
            w.push(&e.from.to_string());
            w.push(")");
        }
        w.push(")");
    }
    w.push(&format!(
        "), \"zn$m\" (\"n\") AS MATERIALIZED (SELECT count(*) FROM (SELECT 1 FROM \"zn$j\" LIMIT {}) \
         AS \"zn$k\")",
        u64::from(cap) + 1
    ));
}

impl Tx {
    /// [`Tx::declare_reach`] for a caller that judges the rows under the tags `judged` before it
    /// deletes: the lock takes them too, so a row stays as it was judged, when they fit the pool's lock
    /// cap beside the rows it always takes. Past it those are locked and counted as without `judged`,
    /// and only the judged rows are left unlocked. The same statements in the same round trip.
    ///
    /// # Errors
    /// As [`Tx::declare_reach`]; `ZN-S309` a tag of `judged` no edge reaches.
    pub async fn declare_reach_judged(
        &self,
        q: &Reach,
        judged: &[i64],
        rows: u32,
    ) -> Result<(ReachCursor, Vec<(i64, i64)>), DbError> {
        self.declare_walk(q, judged, rows, false).await
    }
}

#[cfg(test)]
mod tests;
