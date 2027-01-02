//! The grouped records read as one statement ([`GroupedRead`], docs/decisions.md 4.2 part 3): the
//! page of groups (an aggregate in key order, its first measure the count), each `ref` key joined
//! under its target's read scope, and per group a lateral read of its first records, all in one
//! snapshot.
//!
//! Scoped (on a scanner), grouped by a nullable `state`:
//!
//! ```text
//! SELECT "zn$g".*, "k1"."id", "k1"."d", "zn$r"."a"
//! FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t"
//! CROSS JOIN LATERAL (SELECT "t0"."state" AS "c0", count(*) AS "c1", sum("t0"."amount") AS "c2"
//!   FROM <table> AS "t0" WHERE "zn$t"."t" IS NOT NULL AND <tenant> AND <scope, filter, keyset>
//!   GROUP BY "t0"."state" ORDER BY "t0"."state" ASC NULLS LAST LIMIT $g) AS "zn$g"
//! [LEFT JOIN LATERAL (SELECT "k1"."id" AS "id", "k1"."name" AS "d" FROM <target> AS "k1" WHERE
//!    "zn$t"."t" IS NOT NULL AND <tenant> AND "k1"."id" = "zn$g"."c0" AND <target scope>
//!    LIMIT 1 OFFSET 0) AS "k1" ON true]
//! LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", ...) ORDER BY "zn$x"."o0" ...) AS "a" FROM (
//!   (SELECT <columns>, <refs>, <files>, <order keys> FROM (SELECT "g1".* FROM <table> AS "g1"
//!      WHERE "zn$t"."t" IS NOT NULL AND <tenant> AND <scope, filter>
//!      AND "zn$g"."c0" IS NOT NULL AND "g1"."state" = "zn$g"."c0"
//!      ORDER BY "g1"."state" ASC NULLS LAST, <order> LIMIT $r) AS "g1" LEFT JOIN ...)
//!   UNION ALL (... AND "zn$g"."c0" IS NULL AND "g1"."state" IS NULL ...)) AS "zn$x") AS "zn$r" ON true
//! ORDER BY "zn$g"."c0" ASC NULLS LAST
//! ```
//!
//! The page's keyset sits in the aggregate's filter only: the records of a group are every row of
//! the filter holding its key. A key column that never holds null is matched by one `=` branch; a
//! nullable one by two branches, each gated by a one-time condition on the group's key, so a group
//! reads exactly one branch and each branch is one index range; past [`GATED_NULL_TERMS`] nullable
//! keys the branches would multiply, so one null-safe branch reads them (`IS NOT DISTINCT FROM`, no
//! index range: the lane's limits bound it). Every branch orders by its key columns first, then by
//! the records' order: Postgres does not take `k IS NULL` as fixing `k` for the sort, so only the
//! key-first order makes the null branch one index range (measured, docs/decisions.md 4.2 part 3).
//! An order all descending and sorted nulls first (the reverse of its ascending twin) writes the keys
//! `DESC NULLS FIRST` too, so the whole branch order is the reverse of the index's and a backward
//! scan reads it.
//!
//! The plain form (inside a transaction that set the tenant) is the same without `zn$t`.
//!
//! That is [`KeyPath::Index`]: each group's records one index range. With no index leading with the
//! keys ([`KeyPath::Scan`], #841) a lateral per group reads the filter's range in the records'
//! order until it holds `cap + 1` of the group's rows: the whole range for a small group, and for
//! a large one cheap only when its rows are spread along the order (when the key follows the order,
//! a period or batch field on records ordered by a sequence or date, it reads up to the whole
//! range too, which is why a walk exists: [`Walk::Order`], below). So the page's subquery splits
//! the page by each group's count: `(WITH "zn$p" AS
//! MATERIALIZED (<the group page>) SELECT "zn$p".*, COALESCE("zn$r"."a", "zn$l"."a") AS "a" FROM
//! "zn$p" LEFT JOIN (<one partitioned scan of the small groups>) AS "zn$r" ON <keys match> LEFT
//! JOIN LATERAL (<the laterals, gated on a large count>) AS "zn$l" ON true) AS "zn$g"`, the select
//! list naming `"zn$g"`'s columns and the `ref` keys' laterals as above (`records_split`). With no
//! index for the records' order ([`Walk::Laterals`]) a lateral is one read of the filter, so only a
//! group over `rows` that also holds more than an eighth of the page's records ([`LATERAL_SHARE`],
//! #891) takes one: a page runs fewer than eight laterals and one sort of at most its own rows.
//!
//! With [`Walk::Order`] (#881: an index holds the records' whole order) a large group is read by a
//! bounded walk instead of a lateral: the page also takes each group's seek (`"s"`, the extreme of
//! the order's first term over its rows), and `"zn$l"` becomes a materialized step that reads, per
//! large group, the order index from that seek for at most the group's count of the tenant's rows,
//! then keeps the group's rows under the scope and filter up to `cap + 1`. Every row of the group
//! sits at or after its seek, so a walk that comes back with fewer than `least(count, cap + 1)`
//! rows only means other rows were read first; such a group joins the scan side's keys (a `UNION
//! ALL` into its semi join) and the scan answers it. Each group's read is bounded by its count, the
//! whole page's by the filter (`records_walk`).

use std::borrow::Cow;

use super::cond::and_filter;
use super::masks::Masked;
use super::read::{direction, file_columns, file_join, out, ref_columns, ref_join};
use super::writer::{TENANT, Writer};
use super::{TENANT_SETTING, agg_name, check_limit, order};
use crate::error::RenderError;
use crate::query::{
    Agg, Col, Dir, FILE_WIDTH, GroupRecords, GroupedRead, KeyPath, OrderBy, RefJoin, Seek,
    Statement, Value, Walk,
};

/// Nullable key columns a group's records are read for by gated branches, one index range each
/// (two branches per such key, so at most four); with more, one null-safe branch reads them. A
/// plan shape, not a setting: it bounds the statement's size, never the data.
pub const GATED_NULL_TERMS: usize = 2;

/// Under [`Walk::Laterals`] a group of more than `rows` records is read by its own lateral only when
/// it also holds more than `1/LATERAL_SHARE` of the page's records (`count * LATERAL_SHARE > the
/// sum of the page's counts`); every other group of the page goes to the one partitioned scan, so a
/// page runs fewer than `LATERAL_SHARE` laterals, each one read of the filter, never groups x rows
/// (#891). A plan shape, not a setting: it bounds no input and caps no data, and the bound holds for
/// any value of at least 2. Why 8 (measured at 200k and 1M rows, docs/decisions.md section 5, *An
/// unindexed grouping*): all laterals and all sorted tie at 10 equal groups covering the filter, and
/// the marginal group, beside a scan side that runs anyway, crosses between a tenth and a seventh of
/// the page; 6 sent groups of 15% to the scan side (slower), 10 kept groups of 10% on their laterals
/// (slower by 1.0 to 1.2 s), 8 keeps both wins and costs 0.3 s at its worst, groups just over an
/// eighth.
pub const LATERAL_SHARE: u32 = 8;

/// The plain form, for use inside a transaction that set the tenant.
///
/// # Errors
/// `ZN-S301` a group limit or records cap above [`super::MAX_LIMIT`], `ZN-S302` no measures or no
/// record columns, `ZN-S303` record keys that do not match the grouping one for one, `ZN-S304` an
/// alias shadowing one in scope, `ZN-S307`, `ZN-S309` a column on an alias out of scope or a `ref`
/// key that is no group term, `ZN-S306`, `ZN-S308`.
pub fn grouped_read(q: &GroupedRead) -> Result<Statement, RenderError> {
    grouped_in(q, false, None)
}

/// The form that sets the tenant itself: one statement, one implicit transaction, one snapshot.
///
/// # Errors
/// As [`grouped_read`].
pub fn scoped_grouped_read(q: &GroupedRead) -> Result<Statement, RenderError> {
    grouped_in(q, true, None)
}

/// [`scoped_grouped_read`] that first calls the relaxed-column guard with `until`, like
/// [`super::guarded_read`]: a read trusting the view never takes a snapshot past it.
///
/// # Errors
/// As [`grouped_read`].
pub fn guarded_grouped_read(q: &GroupedRead, until: &str) -> Result<Statement, RenderError> {
    grouped_in(q, true, Some(until))
}

fn grouped_in(
    q: &GroupedRead,
    scoped: bool,
    guard: Option<&str>,
) -> Result<Statement, RenderError> {
    let g = &q.groups;
    check_limit(g.limit)?;
    if g.measures.is_empty() {
        return Err(RenderError::Empty("grouped read measures"));
    }
    if q.records.keys.len() != g.group_by.len() {
        return Err(RenderError::RowWidth {
            row: 0,
            expected: g.group_by.len(),
            got: q.records.keys.len(),
        });
    }
    let mut w = Writer::for_read(g.tenant.0);
    let mark = w.sql.len();
    let scan = matches!(q.records.path, KeyPath::Scan { .. });
    if scan && !matches!(g.measures.first(), Some((Agg::Count, None))) {
        return Err(RenderError::Empty(
            "a split grouped read's first measure, count(*),",
        ));
    }
    let seek = match q.records.path {
        KeyPath::Scan {
            walk: Walk::Order { seek },
            ..
        } => seek_of(&q.records, seek)?,
        _ => None,
    };
    group_page(&mut w, q, scoped, !scan, seek)?;
    let page = w.sql.split_off(mark);
    let mut refs = Vec::with_capacity(q.key_refs.len());
    for r in &q.key_refs {
        refs.push(key_join(&mut w, q, r, scoped)?);
    }
    let joins = w.sql.split_off(mark);
    let (walks, records) = group_records(&mut w, q, &nullable(&q.records), scoped, seek, mark)?;
    if scan {
        for i in 0..g.group_by.len() + g.measures.len() {
            w.push(if i == 0 { "SELECT " } else { ", " });
            w.push(&group_col(i));
        }
    } else {
        w.push("SELECT \"zn$g\".*");
    }
    let mut n = 0;
    for (r, alias) in q.key_refs.iter().zip(&refs) {
        w.push(", ");
        w.ident(alias);
        w.push(".\"id\"");
        key_out(&mut w, &mut n);
        if r.display.is_some() {
            w.push(", ");
            w.ident(alias);
            w.push(".\"d\"");
            key_out(&mut w, &mut n);
        }
    }
    w.push(if scan {
        ", \"zn$g\".\"a\" FROM "
    } else {
        ", \"zn$r\".\"a\" FROM "
    });
    if scoped {
        tenant_gate(&mut w, guard);
    }
    if scan {
        w.push("(WITH \"zn$p\" AS MATERIALIZED (");
        w.push(&page);
        if let Some(walks) = &walks {
            w.push("), \"zn$l\" AS MATERIALIZED (");
            w.push(walks);
        }
        w.push(
            ") SELECT \"zn$p\".*, COALESCE(\"zn$r\".\"a\", \"zn$l\".\"a\") AS \"a\" FROM \"zn$p\"",
        );
        w.push(&records);
        w.push(") AS \"zn$g\"");
        w.push(&joins);
    } else {
        w.push(&page);
        w.push(&joins);
        w.push(&records);
    }
    for (i, _) in g.group_by.iter().enumerate() {
        w.push(if i == 0 { " ORDER BY " } else { ", " });
        w.push(&group_col(i));
        w.push(" ASC NULLS LAST");
    }
    for _ in &q.key_refs {
        w.leave();
    }
    w.finish()
}

/// `(SELECT set_config('zn.tenant_id', $1::text, true) AS "t" [WHERE <guard>($u) = 0]) AS "zn$t"
/// CROSS JOIN LATERAL `: the scoped form's gate, every table read after it.
fn tenant_gate(w: &mut Writer, guard: Option<&str>) {
    w.push("(SELECT set_config('");
    w.push(TENANT_SETTING);
    w.push("', (");
    w.push(TENANT);
    w.push(")::text, true) AS \"t\"");
    if let Some(until) = guard {
        w.push(" WHERE \"");
        w.push(crate::control::GUARD_FUNCTION);
        w.push("\"(");
        w.bound(Value::Text(until.to_owned()), "text", "");
        w.push(") = 0");
    }
    w.push(") AS \"zn$t\" CROSS JOIN LATERAL ");
}

/// `"zn$g"."c<i>"`: group key `i` as the group page answers it.
fn group_col(i: usize) -> String {
    format!("\"zn$g\".\"c{i}\"")
}

/// A key join's output name, `"j<n>"`, so the select list names no column twice.
fn key_out(w: &mut Writer, n: &mut usize) {
    w.push(" AS \"j");
    w.push(&n.to_string());
    w.push("\"");
    *n += 1;
}

/// `(SELECT <keys> AS "c<i>", <measures> AS "c<k+j>" FROM <table> AS <alias> WHERE <tenant> AND
/// <filter> GROUP BY <keys> ORDER BY <keys> ASC NULLS LAST LIMIT $g) AS "zn$g"`; without the
/// parentheses and the alias unless `wrap`, for the `"zn$p"` of a partitioned scan.
fn group_page(
    w: &mut Writer,
    q: &GroupedRead,
    scoped: bool,
    wrap: bool,
    seek: Option<(&str, &OrderBy)>,
) -> Result<(), RenderError> {
    let page = &q.groups;
    w.enter(&page.from.alias)?;
    let shown = Masked::new(w, &page.masks, &page.from.alias)?;
    w.push(if wrap { "(SELECT " } else { "SELECT " });
    let mut at = 0;
    for column in &page.group_by {
        if at > 0 {
            w.push(", ");
        }
        shown.col(w, column)?;
        out(w, &mut at);
    }
    for (agg, column) in &page.measures {
        if at > 0 {
            w.push(", ");
        }
        w.push(agg_name(*agg));
        match (agg, column) {
            (_, Some(c)) => shown.col(w, c)?,
            (Agg::Count, None) => w.push("*"),
            (other, None) => return Err(RenderError::MeasureWithoutColumn(*other)),
        }
        w.push(")");
        out(w, &mut at);
    }
    // A walked page's seek (#881): the records' first order term's extreme per group, as `"s"`.
    if let Some((agg, first)) = seek {
        w.push(", ");
        w.push(agg);
        w.col(&Col {
            alias: page.from.alias.clone(),
            column: first.col.column.clone(),
        })?;
        w.push(") AS \"s\"");
    }
    let (table, alias) = (&page.from.table, &page.from.alias);
    super::from_beside(w, table, alias, shown.lateral(), scoped);
    and_filter(w, &page.filter)?;
    for (n, column) in page.group_by.iter().enumerate() {
        w.push(if n == 0 { " GROUP BY " } else { ", " });
        shown.col(w, column)?;
    }
    for (n, column) in page.group_by.iter().enumerate() {
        w.push(if n == 0 { " ORDER BY " } else { ", " });
        shown.col(w, column)?;
        w.push(" ASC NULLS LAST");
    }
    if let Some(limit) = page.limit {
        w.push(" LIMIT ");
        w.value(&Value::Int(limit.into()));
    }
    if wrap {
        w.push(") AS \"zn$g\"");
    }
    w.leave();
    Ok(())
}

/// ` LEFT JOIN LATERAL (SELECT <alias>."id" AS "id"[, <alias>.<display> AS "d"] FROM <target> AS
/// <alias> WHERE ["zn$t"."t" IS NOT NULL AND] <tenant> AND <alias>.id = "zn$g"."c<i>" AND <filter>
/// LIMIT 1 OFFSET 0) AS <alias> ON true`, `i` the group term `r.column` is; the alias stays in scope
/// for the select list, which reads its outputs as `"id"` and `"d"`, so a display column itself
/// named `id` is never ambiguous. Returns it. A lateral the planner cannot flatten (the fence: either
/// `LIMIT 1` or `OFFSET 0` alone blocks the subquery pull-up, `OFFSET 0` is the repository's idiom
/// and the id is the key, so neither cuts anything), and gated on the tenant setting when scoped, so the target's rows (and its row level
/// policy, which reads the setting) are read per group, after `set_config`, whatever join methods
/// the planner may use (#848): a plain join beside `zn$t`, or a lateral it pulls up into one, may be
/// planned as a hash or merge join that reads the target first and loses every key's id and display.
fn key_join(
    w: &mut Writer,
    q: &GroupedRead,
    r: &RefJoin,
    scoped: bool,
) -> Result<crate::Ident, RenderError> {
    let Some(i) = q.groups.group_by.iter().position(|c| *c == r.column) else {
        return Err(RenderError::UnknownAlias(format!(
            "{}.{} is no group term",
            r.column.alias.as_str(),
            r.column.column.as_str()
        )));
    };
    w.enter(&r.from.alias)?;
    w.push(if r.inner {
        " JOIN LATERAL (SELECT "
    } else {
        " LEFT JOIN LATERAL (SELECT "
    });
    w.ident(&r.from.alias);
    w.push(".\"id\" AS \"id\"");
    if let Some(d) = &r.display {
        w.push(", ");
        w.ident(&r.from.alias);
        w.push(".");
        w.ident(d);
        w.push(" AS \"d\"");
    }
    w.push(" FROM ");
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(" WHERE ");
    if scoped {
        w.push("\"zn$t\".\"t\" IS NOT NULL AND ");
    }
    w.tenant_filter(&r.from.alias);
    w.push(" AND ");
    w.ident(&r.from.alias);
    w.push(".\"id\" = ");
    w.push(&group_col(i));
    and_filter(w, &r.filter)?;
    w.push(" LIMIT 1 OFFSET 0) AS ");
    w.ident(&r.from.alias);
    w.push(" ON true");
    Ok(r.from.alias.clone())
}

/// How one branch matches a key column against the group's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    /// `<column> = <key>`: a column that never holds null.
    Equal,
    /// `<key> IS NOT NULL AND <column> = <key>`: a nullable column, the group's key set.
    Set,
    /// `<key> IS NULL AND <column> IS NULL`: a nullable column, the null group.
    Unset,
    /// `<column> IS NOT DISTINCT FROM <key>`: past [`GATED_NULL_TERMS`] nullable columns.
    Same,
}

/// The branches that read the records of `keys` (each its nullability): every combination of
/// [`Match::Set`] and [`Match::Unset`] over the nullable keys when there are at most
/// [`GATED_NULL_TERMS`], else one branch of [`Match::Same`]; [`Match::Equal`] for the others.
fn branches(keys: &[(Col, bool)]) -> Vec<Vec<Match>> {
    let nullable = keys.iter().filter(|(_, n)| *n).count();
    if nullable > GATED_NULL_TERMS {
        return vec![
            keys.iter()
                .map(|(_, n)| if *n { Match::Same } else { Match::Equal })
                .collect(),
        ];
    }
    let mut out = vec![Vec::with_capacity(keys.len())];
    for (_, n) in keys {
        if *n {
            out = out
                .into_iter()
                .flat_map(|b| {
                    [Match::Set, Match::Unset].map(|m| {
                        let mut b = b.clone();
                        b.push(m);
                        b
                    })
                })
                .collect();
        } else {
            for b in &mut out {
                b.push(Match::Equal);
            }
        }
    }
    out
}

/// Whether `order` is the reverse of its ascending twin: every term descending and sorted nulls
/// first (`zn_engine::compile::order`), which a backward scan of the ascending index reads.
fn twin(order: &[OrderBy]) -> bool {
    !order.is_empty() && order.iter().all(|o| o.dir == Dir::Desc && o.nulls_first)
}

/// `LEFT JOIN LATERAL (SELECT array_agg(ROW(...) ORDER BY ...) AS "a" FROM (<branch> UNION ALL
/// ...) AS "zn$x") AS <name> ON true`: the first `r.cap` records (plus one) of the group whose keys
/// are the texts `outer` (one per key of `r`, each a column of the enclosing statement), read by
/// one branch per [`branches`] (docs/decisions.md 4.2 part 3). The scope, filter, key columns,
/// joins and select list are rendered once and pasted into each branch (placeholders carry their
/// numbers), so each value is bound once.
///
/// # Errors
/// `ZN-S301` a cap above [`super::MAX_LIMIT`], `ZN-S302` no columns, `ZN-S303` `outer` of another
/// length than the keys, `ZN-S304`, `ZN-S309`, `ZN-S306`, `ZN-S308`.
pub(super) fn records_lateral(
    w: &mut Writer,
    r: &GroupRecords,
    outer: &[String],
    name: &str,
    scoped: bool,
) -> Result<(), RenderError> {
    check_limit(Some(r.cap))?;
    if r.columns.is_empty() {
        return Err(RenderError::Empty("grouped records columns"));
    }
    if outer.len() != r.keys.len() {
        return Err(RenderError::RowWidth {
            row: 0,
            expected: r.keys.len(),
            got: outer.len(),
        });
    }
    let by = key_order(r);
    w.enter(&r.from.alias)?;
    let text = branch_text(w, r, &by, scoped)?;
    lateral(w, r, &text, outer, None, name);
    for _ in 0..=r.refs.len() + 2 * r.files.len() {
        w.leave();
    }
    Ok(())
}

/// The lateral of [`records_lateral`] from its shared text, each branch first testing `gate` (a
/// condition on the enclosing row only, which the planner checks once per group before it reads
/// anything) when there is one.
fn lateral(
    w: &mut Writer,
    r: &GroupRecords,
    text: &BranchText,
    outer: &[String],
    gate: Option<&str>,
    name: &str,
) {
    array_head(w, r);
    for (b, matches) in branches(&r.keys).iter().enumerate() {
        if b > 0 {
            w.push(" UNION ALL ");
        }
        branch(w, r, text, matches, outer, gate);
    }
    w.push(") AS \"zn$x\") AS \"");
    w.push(name);
    w.push("\" ON true");
}

/// ` LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", ...) ORDER BY "zn$x"."o0" ...) AS "a"
/// FROM (`: one record per element, in the records' order. An `=` branch gives its rows in that
/// order (its keys fixed), so the aggregate reads it as it comes; the null branch's rows, read in
/// key order, are sorted again by the aggregate, at most `cap + 1` of them and only for the null
/// group (ordering the aggregate by the keys too would move that sort to every `=` branch).
fn array_head(w: &mut Writer, r: &GroupRecords) {
    w.push(" LEFT JOIN LATERAL (SELECT ");
    array_agg(w, r);
    w.push(" FROM (");
}

/// The text every branch of [`records_lateral`] shares, rendered once.
struct BranchText {
    /// The tenant, scope and filter.
    filter: String,
    /// Its first part, the tenant (and the gate when scoped); the rest of `filter` is ` AND <scope
    /// and filter>`, or nothing.
    head: usize,
    /// Each key as the row shows it: `"<alias>"."<column>"`, inside its masks' `CASE`.
    inner: Vec<String>,
    /// Each key's own column, and ` AND <shown>` per mask that names it: the key equals a value
    /// exactly when the column does and the row shows it, which an index on the column serves.
    set: Vec<(String, String)>,
    /// ` ORDER BY <keys>, <order>`.
    ordered: String,
    /// The bound `cap + 1`.
    limit: String,
    /// What stands beside the table where the keys are matched: the masks' lateral (empty when none
    /// reads other rows) when one hides a key, else nothing.
    beside: String,
    /// The masks' lateral, then the `ref` and file joins.
    joins: String,
    /// The select list: columns, joins' columns, then the records' order keys as `"o<k>"`.
    select: String,
}

/// The order every branch reads its rows in: the key columns first, then the records' order (see
/// the module notes); the keys descending nulls first when the records' order is a twin. A masked key
/// is left out: in the null group its order would be that of the hidden values, and choose which
/// records the cut keeps.
fn key_order(r: &GroupRecords) -> Vec<OrderBy> {
    let (dir, nulls_first) = if twin(&r.order) {
        (Dir::Desc, true)
    } else {
        (Dir::Asc, false)
    };
    let mut by: Vec<OrderBy> = r
        .keys
        .iter()
        .filter(|(c, _)| !r.masks.iter().any(|m| m.names(&r.from.alias, c)))
        .map(|(c, _)| OrderBy {
            col: c.clone(),
            dir,
            nulls_first,
        })
        .collect();
    by.extend(r.order.iter().cloned());
    by
}

/// [`BranchText`] of `r` read in `by`, its alias entered (and its joins' aliases, left by the
/// caller).
fn branch_text(
    w: &mut Writer,
    r: &GroupRecords,
    by: &[OrderBy],
    scoped: bool,
) -> Result<BranchText, RenderError> {
    let mark = w.sql.len();
    if scoped {
        w.push("\"zn$t\".\"t\" IS NOT NULL AND ");
    }
    w.tenant_filter(&r.from.alias);
    let head = w.sql.len() - mark;
    and_filter(w, &r.filter)?;
    let filter = w.sql.split_off(mark);
    let shown = Masked::new(w, &r.masks, &r.from.alias)?;
    let mut inner = Vec::with_capacity(r.keys.len());
    let mut set = Vec::with_capacity(r.keys.len());
    for (c, _) in &r.keys {
        shown.col(w, c)?;
        inner.push(w.sql.split_off(mark));
        w.col(c)?;
        let mut only = String::new();
        for flag in shown.shows(c) {
            only.push_str(" AND ");
            only.push_str(flag);
        }
        set.push((w.sql.split_off(mark), only));
    }
    let beside = if set.iter().any(|(_, only)| !only.is_empty()) {
        shown.lateral().to_owned()
    } else {
        String::new()
    };
    order(w, by)?;
    let ordered = w.sql.split_off(mark);
    w.value(&Value::Int(i64::from(r.cap) + 1));
    let limit = w.sql.split_off(mark);
    w.push(shown.lateral());
    for j in &r.refs {
        ref_join(w, j, &shown)?;
    }
    for f in &r.files {
        file_join(w, f, &shown)?;
    }
    let joins = w.sql.split_off(mark);
    let mut k = 0;
    for (j, c) in r.columns.iter().enumerate() {
        if j > 0 {
            w.push(", ");
        }
        shown.col(w, c)?;
        out(w, &mut k);
    }
    ref_columns(w, &r.refs, &mut k);
    file_columns(w, &r.files, &mut k);
    shown.flags(w, &mut k);
    for (j, o) in r.order.iter().enumerate() {
        w.push(", ");
        w.col(&o.col)?;
        w.push(" AS \"o");
        w.push(&j.to_string());
        w.push("\"");
    }
    let select = w.sql.split_off(mark);
    Ok(BranchText {
        filter,
        head,
        inner,
        set,
        ordered,
        limit,
        beside,
        joins,
        select,
    })
}

/// One branch: `(SELECT <select> FROM (SELECT <alias>.* FROM <table> AS <alias> WHERE <filter> [AND
/// <gate>] AND <key matches> ORDER BY <keys>, <order> LIMIT $r) AS <alias> <joins>)`.
fn branch(
    w: &mut Writer,
    r: &GroupRecords,
    text: &BranchText,
    matches: &[Match],
    outer: &[String],
    gate: Option<&str>,
) {
    w.push("(SELECT ");
    w.push(&text.select);
    w.push(" FROM (SELECT ");
    w.ident(&r.from.alias);
    w.push(".* FROM ");
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(&text.beside);
    w.push(" WHERE ");
    w.push(&text.filter);
    if let Some(gate) = gate {
        w.push(" AND ");
        w.push(gate);
    }
    let keys = text.inner.iter().zip(&text.set);
    for ((m, (column, (own, shows))), key) in matches.iter().zip(keys).zip(outer) {
        w.push(" AND ");
        match m {
            Match::Equal => {
                w.push(column);
                w.push(" = ");
                w.push(key);
            }
            Match::Set => {
                w.push(key);
                w.push(" IS NOT NULL AND ");
                w.push(own);
                w.push(" = ");
                w.push(key);
                w.push(shows);
            }
            Match::Unset => {
                w.push(key);
                w.push(" IS NULL AND ");
                w.push(column);
                w.push(" IS NULL");
            }
            Match::Same => {
                w.push(column);
                w.push(" IS NOT DISTINCT FROM ");
                w.push(key);
            }
        }
    }
    w.push(&text.ordered);
    w.push(" LIMIT ");
    w.push(&text.limit);
    w.push(") AS ");
    w.ident(&r.from.alias);
    w.push(&text.joins);
    w.push(")");
}

/// `array_agg(ROW("zn$x"."c0", ...) ORDER BY "zn$x"."o0" ...) AS "a"`: the records of a group, one
/// element each (its columns, two values per `ref` with a display, one without, [`FILE_WIDTH`] per
/// file, one flag per mask), in the records' order.
fn array_agg(w: &mut Writer, r: &GroupRecords) {
    let width = r.columns.len()
        + r.refs
            .iter()
            .map(|j| 1 + usize::from(j.display.is_some()))
            .sum::<usize>()
        + FILE_WIDTH * r.files.len()
        + r.masks.len();
    w.push("array_agg(ROW(");
    for k in 0..width {
        w.push(if k == 0 {
            "\"zn$x\".\"c"
        } else {
            ", \"zn$x\".\"c"
        });
        w.push(&k.to_string());
        w.push("\"");
    }
    w.push(")");
    for (k, o) in r.order.iter().enumerate() {
        w.push(if k == 0 { " ORDER BY " } else { ", " });
        w.push("\"zn$x\".\"o");
        w.push(&k.to_string());
        w.push("\"");
        direction(w, o);
    }
    w.push(") AS \"a\"");
}

// ── One partitioned scan for an unindexed grouping (docs/decisions.md section 5, *A view's grouping*, #841) ──

/// ` LEFT JOIN (<scan>) AS "zn$r" ON <keys match> LEFT JOIN LATERAL (<branches>) AS "zn$l" ON
/// true`, after `FROM "zn$p"` (the group page, its keys `"c<i>"` and its count `"c<k>"`, `k` the
/// number of keys): the first `r.cap` records (plus one) of every group of the page, for keys no
/// index leads with ([`KeyPath::Scan`]) and an order no index holds ([`Walk::Laterals`]), each
/// group by one of two sides chosen by its count against `rows` (bound once as `$s`) and against the
/// page's total count:
///
/// - `"zn$r"`, the groups of at most `rows` records (and, below, the large ones holding at most an
///   eighth of the page): `SELECT "zn$x"."k0", ..., array_agg(...) AS
///   "a" FROM (SELECT <columns>, <refs>, <files>, <order keys>, <keys> AS "k<i>" FROM (SELECT
///   <alias>.*, row_number() OVER (PARTITION BY <keys> ORDER BY <order>) AS "zn$n" FROM <table> AS
///   <alias> WHERE <tenant, scope, filter> AND (<keys>) IN (SELECT <page keys> FROM "zn$p" WHERE
///   ("zn$p"."c<k>" <= $s OR "zn$p"."c<k>" * 8 <= (SELECT sum("zn$q"."c<k>") FROM "zn$p" AS
///   "zn$q")))) AS <alias> <joins> WHERE <alias>."zn$n" <= $r) AS "zn$x" GROUP BY
///   "zn$x"."k0", ...`. One scan keeps the rows of those groups only (a hashed semi join), numbers
///   them per group in the records' order (which ends in a unique column, so the cut is stable),
///   and drops the rows past `cap + 1` before the `ref` and file joins, so those run for the kept
///   rows only. It sorts at most the page's rows. With no such group the semi join's inner side
///   is empty and the hash join ends after the one row of the table it fetches first.
/// - `"zn$l"`, the larger groups: the laterals of [`records_lateral`] on `"zn$p"`'s keys, every
///   branch gated on `"zn$p"."c<k>" > $s AND "zn$p"."c<k>" * 8 > (SELECT sum("zn$q"."c<k>") FROM
///   "zn$p" AS "zn$q")` ([`LATERAL_SHARE`], #891), so a group's lateral reads nothing unless the
///   group holds more than `rows` records and more than an eighth of the page's. Such a group's
///   lateral is one read of the filter (no index holds the records' order) and a top-N of `cap +
///   1`, cheaper than sorting its rows on the scan side; fewer than [`LATERAL_SHARE`] groups of a
///   page can pass the gate. Every other group, small or not, goes to `"zn$r"`, whose condition is
///   the gate's complement (`"zn$p"."c<k>" <= $s OR "zn$p"."c<k>" * 8 <= (SELECT sum(...) ...)`),
///   so a group takes exactly one side. The page's total is an uncorrelated scalar subquery over
///   `"zn$p"`, which Postgres runs once (an init plan per condition) and, in the laterals, checks
///   in each branch's one-time filter before it reads anything.
///
/// A nullable key is compared on the scan side as `ARRAY[<key>]`: array equality takes two nulls
/// as equal and still hashes, so the null group is one more key of the same semi join and the same
/// join back, whatever the number of nullable keys (no branches). The laterals keep their gated
/// branches. The tenant, scope, filter, joins and select list are rendered once for both sides.
///
/// # Errors
/// `ZN-S301` a cap above [`super::MAX_LIMIT`], `ZN-S302` no columns, `ZN-S304`, `ZN-S309`,
/// `ZN-S306`, `ZN-S308`.
fn records_split(
    w: &mut Writer,
    r: &GroupRecords,
    scoped: bool,
    rows: u32,
) -> Result<(), RenderError> {
    check_limit(Some(r.cap))?;
    if r.columns.is_empty() {
        return Err(RenderError::Empty("grouped records columns"));
    }
    let by = key_order(r);
    w.enter(&r.from.alias)?;
    let text = branch_text(w, r, &by, scoped)?;
    let mark = w.sql.len();
    order(w, &r.order)?;
    let ordered = w.sql.split_off(mark);
    w.value(&Value::Int(rows.into()));
    let small = w.sql.split_off(mark);
    let count = format!("\"zn$p\".\"c{}\"", r.keys.len());
    let total = format!(
        "(SELECT sum(\"zn$q\".\"c{}\") FROM \"zn$p\" AS \"zn$q\")",
        r.keys.len()
    );
    w.push(" LEFT JOIN (");
    let on = records_scan(
        w,
        r,
        &text,
        &ordered,
        &format!("({count} <= {small} OR {count} * {LATERAL_SHARE} <= {total})"),
        None,
    );
    w.push(") AS \"zn$r\" ON ");
    w.push(&on);
    let outer: Vec<String> = (0..r.keys.len())
        .map(|i| format!("\"zn$p\".\"c{i}\""))
        .collect();
    lateral(
        w,
        r,
        &text,
        &outer,
        Some(&format!(
            "{count} > {small} AND {count} * {LATERAL_SHARE} > {total}"
        )),
        "zn$l",
    );
    for _ in 0..=r.refs.len() + 2 * r.files.len() {
        w.leave();
    }
    Ok(())
}

/// The scan side of [`records_split`] (`"zn$r"`) from the shared text, `ordered` the records'
/// own order (` ORDER BY <order>`) and `small` the condition on `"zn$p"` its groups meet; with
/// `also`, a condition on `"zn$l"` (the walks of [`records_walk`]) whose groups it reads too.
/// Returns the condition that joins a group of `"zn$p"` to its row of `"zn$r"`.
fn records_scan(
    w: &mut Writer,
    r: &GroupRecords,
    text: &BranchText,
    ordered: &str,
    small: &str,
    also: Option<&str>,
) -> String {
    // A nullable key compares as a one-element array: equal for two nulls, and hashable.
    let keyed = |column: String, nullable: bool| {
        if nullable {
            format!("ARRAY[{column}]")
        } else {
            column
        }
    };
    w.push("SELECT ");
    for i in 0..r.keys.len() {
        w.push("\"zn$x\".\"k");
        w.push(&i.to_string());
        w.push("\", ");
    }
    array_agg(w, r);
    w.push(" FROM (SELECT ");
    w.push(&text.select);
    for (i, column) in text.inner.iter().enumerate() {
        w.push(", ");
        w.push(column);
        w.push(" AS \"k");
        w.push(&i.to_string());
        w.push("\"");
    }
    w.push(" FROM (SELECT ");
    w.ident(&r.from.alias);
    w.push(".*, row_number() OVER (");
    let mut window = String::new();
    for (i, column) in text.inner.iter().enumerate() {
        window.push_str(if i == 0 { "PARTITION BY " } else { ", " });
        window.push_str(column);
    }
    window.push_str(ordered);
    w.push(window.trim_start());
    w.push(") AS \"zn$n\" FROM ");
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(&text.beside);
    w.push(" WHERE ");
    w.push(&text.filter);
    let mut on = Vec::with_capacity(r.keys.len());
    let mut row = Vec::with_capacity(r.keys.len());
    let mut page = Vec::with_capacity(r.keys.len());
    let mut walked = Vec::with_capacity(r.keys.len());
    for (i, ((_, nullable), column)) in r.keys.iter().zip(&text.inner).enumerate() {
        let key = keyed(format!("\"zn$p\".\"c{i}\""), *nullable);
        walked.push(keyed(format!("\"zn$l\".\"c{i}\""), *nullable));
        row.push(keyed(column.clone(), *nullable));
        on.push(format!(
            "{} = {key}",
            keyed(format!("\"zn$r\".\"k{i}\""), *nullable)
        ));
        page.push(key);
    }
    // No grouping: the page's one group, kept when it is small.
    w.push(" AND ");
    if page.is_empty() {
        w.push("EXISTS (SELECT FROM \"zn$p\" WHERE ");
    } else {
        w.push("(");
        w.push(&row.join(", "));
        w.push(") IN (SELECT ");
        w.push(&page.join(", "));
        w.push(" FROM \"zn$p\" WHERE ");
    }
    w.push(small);
    if let Some(also) = also {
        w.push(" UNION ALL SELECT");
        if !walked.is_empty() {
            w.push(" ");
            w.push(&walked.join(", "));
        }
        w.push(" FROM \"zn$l\" WHERE ");
        w.push(also);
    }
    w.push(")");
    w.push(") AS ");
    w.ident(&r.from.alias);
    w.push(&text.joins);
    w.push(" WHERE ");
    w.ident(&r.from.alias);
    w.push(".\"zn$n\" <= ");
    w.push(&text.limit);
    w.push(") AS \"zn$x\"");
    for i in 0..r.keys.len() {
        w.push(if i == 0 { " GROUP BY " } else { ", " });
        w.push("\"zn$x\".\"k");
        w.push(&i.to_string());
        w.push("\"");
    }
    if on.is_empty() {
        "true".to_owned()
    } else {
        on.join(" AND ")
    }
}

// ── The bounded walk (docs/decisions.md section 5, *An unindexed grouping*, #881) ──

/// The records of each group, written from `mark` on and split off: with an index on the keys a
/// lateral each; without one the small groups by one partitioned scan and the large ones by their
/// laterals (#841) or their walks (#881), inside the page's subquery. `r` is the read's records, their
/// masked keys nullable ([`nullable`]). Answers the walks' `"zn$l"`
/// step, when there is one, and the records' text.
fn group_records(
    w: &mut Writer,
    q: &GroupedRead,
    r: &GroupRecords,
    scoped: bool,
    seek: Option<(&str, &OrderBy)>,
    mark: usize,
) -> Result<(Option<String>, String), RenderError> {
    let walks = match r.path {
        KeyPath::Index => {
            let outer: Vec<String> = (0..q.groups.group_by.len()).map(group_col).collect();
            records_lateral(w, r, &outer, "zn$r", scoped)?;
            None
        }
        KeyPath::Scan {
            rows,
            walk: Walk::Laterals,
        } => {
            records_split(w, r, scoped, rows)?;
            None
        }
        KeyPath::Scan {
            rows,
            walk: Walk::Order { .. },
        } => Some(records_walk(w, r, scoped, rows, seek)?),
    };
    Ok((walks, w.sql.split_off(mark)))
}

/// The seek of a walked page ([`Walk::Order`]): the aggregate (with its opening parenthesis) the
/// group page gives as `"s"` and the records' first order term, or `None` for [`Seek::None`]. `min`
/// for an ascending term and `max` for a descending one, `bool_and` and `bool_or` for a `bool`.
///
/// # Errors
/// `ZN-S302` a records order without terms (a walk needs one to read in); `ZN-S309` a first term
/// on another alias than the records'.
fn seek_of(r: &GroupRecords, seek: Seek) -> Result<Option<(&'static str, &OrderBy)>, RenderError> {
    let Some(first) = r.order.first() else {
        return Err(RenderError::Empty("a walked group's records order"));
    };
    if first.col.alias != r.from.alias {
        return Err(RenderError::UnknownAlias(format!(
            "{}.{} is no column of the walked records",
            first.col.alias.as_str(),
            first.col.column.as_str()
        )));
    }
    let desc = first.dir == Dir::Desc;
    Ok(match seek {
        Seek::Extreme => Some((if desc { "max(" } else { "min(" }, first)),
        Seek::Bool => Some((if desc { "bool_or(" } else { "bool_and(" }, first)),
        Seek::None => None,
    })
}

/// The walks of a page whose records' whole order an index holds ([`Walk::Order`]), as the text of
/// the CTE `"zn$l"`, and, written to `w`, the joins that follow `FROM "zn$p"`: ` LEFT JOIN "zn$l"
/// ON <keys match> LEFT JOIN (<scan>) AS "zn$r" ON <keys match>`.
///
/// - `"zn$l"`: per group of more than `rows` records (bound once as `$s`), its keys, its count,
///   its records `"a"` and how many it kept, `"n"`: `SELECT "zn$p"."c0", ..., "zn$w"."a",
///   "zn$w"."n" FROM "zn$p" CROSS JOIN LATERAL (SELECT array_agg(...) AS "a", count(*) AS "n" FROM
///   (SELECT <columns>, <refs>, <files>, <order keys> FROM (SELECT <alias>.* FROM (SELECT
///   <alias>.* FROM <table> AS <alias> WHERE <tenant> [AND <first term> >= "zn$p"."s"] ORDER BY
///   <order> LIMIT "zn$p"."c<k>") AS <alias> WHERE [<scope, filter> AND] <keys match> ORDER BY
///   <order> LIMIT $r) AS <alias> <joins>) AS "zn$x") AS "zn$w" WHERE "zn$p"."c<k>" > $s`. The
///   innermost read walks the order index from the group's seek (`<=` for a descending first
///   term; none for [`Seek::None`]) and reads at most the group's own count of rows, so the walks
///   of a page read at most the filter once whatever the layout; the scope and filter apply after
///   that cut on purpose, so the cut counts index rows read, whatever the filter drops (a row they
///   drop is read and dropped before anything ranks, counts or leaves the statement). The key
///   match is `=` for a column that never holds null and `IS NOT DISTINCT FROM` for a nullable
///   one (at most `c` rows, no index needed, so no branches). The `ref` and file joins run after
///   the cut at `cap + 1`.
/// - A walk is complete when it kept `least(count, cap + 1)` rows: every row of the group whose
///   first term is not null lies at or after the seek in the records' order, so the rows it kept
///   are the group's first ones. Otherwise its group joins the small ones on the scan side of
///   [`records_split`], whose semi join reads `<small keys> UNION ALL SELECT <keys> FROM "zn$l"
///   WHERE "zn$l"."n" < least("zn$l"."c<k>", $r)`, and the answer's `COALESCE("zn$r"."a",
///   "zn$l"."a")` takes the scan's row. A null first term sorts last (or never holds null, for a
///   twin order), so the seek only ever makes a walk come back short, never take a wrong row.
///
/// # Errors
/// `ZN-S301` a cap above [`super::MAX_LIMIT`], `ZN-S302` no columns or no order, `ZN-S304`,
/// `ZN-S309`, `ZN-S306`, `ZN-S308`.
fn records_walk(
    w: &mut Writer,
    r: &GroupRecords,
    scoped: bool,
    rows: u32,
    seek: Option<(&str, &OrderBy)>,
) -> Result<String, RenderError> {
    check_limit(Some(r.cap))?;
    if r.columns.is_empty() {
        return Err(RenderError::Empty("grouped records columns"));
    }
    if r.order.is_empty() {
        return Err(RenderError::Empty("a walked group's records order"));
    }
    let by = key_order(r);
    w.enter(&r.from.alias)?;
    let text = branch_text(w, r, &by, scoped)?;
    let mark = w.sql.len();
    order(w, &r.order)?;
    let ordered = w.sql.split_off(mark);
    w.value(&Value::Int(rows.into()));
    let small = w.sql.split_off(mark);
    let from = if let Some((_, first)) = seek {
        w.col(&first.col)?;
        let column = w.sql.split_off(mark);
        let op = if first.dir == Dir::Desc { "<=" } else { ">=" };
        format!(" AND {column} {op} \"zn$p\".\"s\"")
    } else {
        String::new()
    };
    let k = r.keys.len();
    let count = format!("\"zn$p\".\"c{k}\"");
    let (matched, on) = walk_matches(r, &text);
    // The walks, as the CTE's text.
    w.push("SELECT ");
    for i in 0..=k {
        w.push("\"zn$p\".\"c");
        w.push(&i.to_string());
        w.push("\", ");
    }
    w.push("\"zn$w\".\"a\", \"zn$w\".\"n\" FROM \"zn$p\" CROSS JOIN LATERAL (SELECT ");
    array_agg(w, r);
    w.push(", count(*) AS \"n\" FROM (SELECT ");
    w.push(&text.select);
    w.push(" FROM (SELECT ");
    w.ident(&r.from.alias);
    w.push(".* FROM (SELECT ");
    w.ident(&r.from.alias);
    w.push(".* FROM ");
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(" WHERE ");
    w.push(&text.filter[..text.head]);
    w.push(&from);
    w.push(&ordered);
    w.push(" LIMIT ");
    w.push(&count);
    w.push(") AS ");
    w.ident(&r.from.alias);
    w.push(&text.beside);
    if !matched.is_empty() {
        w.push(" WHERE ");
        w.push(&matched.join(" AND "));
    }
    w.push(&ordered);
    w.push(" LIMIT ");
    w.push(&text.limit);
    w.push(") AS ");
    w.ident(&r.from.alias);
    w.push(&text.joins);
    w.push(") AS \"zn$x\") AS \"zn$w\" WHERE ");
    w.push(&count);
    w.push(" > ");
    w.push(&small);
    let walks = w.sql.split_off(mark);
    // The joins after `FROM "zn$p"`: the walks, then the scan of the small and short groups.
    w.push(" LEFT JOIN \"zn$l\" ON ");
    w.push(&if on.is_empty() {
        "true".to_owned()
    } else {
        on.join(" AND ")
    });
    w.push(" LEFT JOIN (");
    let short = format!("\"zn$l\".\"n\" < least(\"zn$l\".\"c{k}\", {})", text.limit);
    let joined = records_scan(
        w,
        r,
        &text,
        &ordered,
        &format!("{count} <= {small}"),
        Some(&short),
    );
    w.push(") AS \"zn$r\" ON ");
    w.push(&joined);
    for _ in 0..=r.refs.len() + 2 * r.files.len() {
        w.leave();
    }
    Ok(walks)
}

/// What a walk keeps after its cut and how `"zn$l"` joins back: the scope and filter (the part of
/// the branch filter after the tenant's) and each key matching the page's, `=` for a column that
/// never holds null and `IS NOT DISTINCT FROM` for a nullable one; and the join's terms, `=` or
/// `ARRAY[..] = ARRAY[..]` (array equality takes two nulls as equal and still hashes).
fn walk_matches(r: &GroupRecords, text: &BranchText) -> (Vec<String>, Vec<String>) {
    let k = r.keys.len();
    let mut matched: Vec<String> = Vec::with_capacity(k + 1);
    if let Some(scope) = text.filter[text.head..].strip_prefix(" AND ") {
        matched.push(scope.to_owned());
    }
    let mut on = Vec::with_capacity(k);
    for (i, ((_, nullable), column)) in r.keys.iter().zip(&text.inner).enumerate() {
        let (key, walked) = (format!("\"zn$p\".\"c{i}\""), format!("\"zn$l\".\"c{i}\""));
        if *nullable {
            matched.push(format!("{column} IS NOT DISTINCT FROM {key}"));
            on.push(format!("ARRAY[{walked}] = ARRAY[{key}]"));
        } else {
            matched.push(format!("{column} = {key}"));
            on.push(format!("{walked} = {key}"));
        }
    }
    (matched, on)
}

/// `r` with every key a mask hides nullable: on a row that hides it the key is null, whatever its
/// column declares.
fn nullable(r: &GroupRecords) -> Cow<'_, GroupRecords> {
    let hidden = |c: &Col| r.masks.iter().any(|m| m.names(&r.from.alias, c));
    if !r.keys.iter().any(|(c, null)| !null && hidden(c)) {
        return Cow::Borrowed(r);
    }
    let mut opened = r.clone();
    for (c, null) in &mut opened.keys {
        *null |= hidden(c);
    }
    Cow::Owned(opened)
}

#[cfg(test)]
mod tests;
