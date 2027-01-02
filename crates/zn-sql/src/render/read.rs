//! A screen's read as one statement ([`Read`]): the page of root rows, the records their `ref`
//! columns name (each joined under the target's read scope), their related rows nested as one array
//! per row, and a capped count, all in one snapshot. When [`cuts_first`] holds, the page is cut first
//! (filter, order, limit over the root table alone) and the joins and nested arrays run for its rows
//! only; a page with arms ([`Read::arms`]) cuts it as one ordered, limited branch per arm, kept once
//! each ([`union_page`]).
//!
//! Scoped (on a shared reader), with a count:
//!
//! ```text
//! SELECT "zn$c"."n", "zn$q".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t"
//! CROSS JOIN LATERAL (SELECT count(*) AS "n" FROM (SELECT 1 FROM <root> WHERE "zn$t"."t" IS NOT NULL
//!   AND <tenant> AND <filter> LIMIT cap + 1) AS "zn$k") AS "zn$c"
//! LEFT JOIN LATERAL (SELECT TRUE AS "zn$p", <root columns>, "r1"."id", "r1"."name", "zn$n0"."a"
//!   FROM (SELECT "t0".* FROM <root> AS "t0" WHERE "zn$t"."t" IS NOT NULL AND <tenant> AND <filter>
//!   ORDER BY ... LIMIT ...) AS "t0"
//!   LEFT JOIN <target> AS "r1" ON <tenant> AND "r1"."id" = "t0"."customer" AND <scope>
//!   LEFT JOIN LATERAL (SELECT array_agg(ROW(...) ORDER BY ...) AS "a" FROM (SELECT ... LIMIT cap + 1)
//!   AS "zn$x") AS "zn$n0" ON true
//!   ORDER BY ... OFFSET 0) AS "zn$q" ON true
//! ```
//!
//! The count is a lateral off `zn$t` and the page joins it with `LEFT JOIN ... ON true`, so an empty
//! page still answers the count (the `zn$p` marker is then NULL). Without a count the page is a
//! `CROSS JOIN LATERAL`, as in [`super::scoped_select`]. The plain form (inside a transaction that set
//! the tenant) is the same without `zn$t`. Every joined and nested table carries `tenant_id = $1` and
//! the composite equality with its parent's tenant, like an `Exists`.
//!
//! Conditions are written while their own table is the innermost alias, so an `Exists` in a join's
//! scope correlates with the joined table, not the root: each part is rendered in that order and the
//! text assembled afterwards (placeholders carry their numbers, so the order of text does not matter).

use super::cond::and_filter;
use super::masks::Masked;
use super::writer::{TENANT, Writer};
use super::{TENANT_SETTING, check_limit, from_where, limit_offset, order};
use crate::error::RenderError;
use std::collections::BTreeSet;

use crate::Ident;
use crate::ddl::TENANT_COLUMN;
use crate::query::{
    Col, Cond, Dir, FILE_WIDTH, FileJoin, Keyset, Nested, OrderBy, Read, RefJoin, Statement, Value,
};

/// The plain form, for use inside a transaction that set the tenant.
///
/// # Errors
/// `ZN-S301` a limit, cap or count cap above [`super::MAX_LIMIT`], `ZN-S302` no root or nested
/// columns, `ZN-S304` an alias shadowing one in scope, `ZN-S309` a column on an alias out of scope,
/// `ZN-S306`, `ZN-S308`.
pub fn read(q: &Read) -> Result<Statement, RenderError> {
    read_in(q, false, None)
}

/// The form that sets the tenant itself: one statement, one implicit transaction, one snapshot.
///
/// # Errors
/// As [`read`].
pub fn scoped_read(q: &Read) -> Result<Statement, RenderError> {
    read_in(q, true, None)
}

fn read_in(q: &Read, scoped: bool, guard: Option<&str>) -> Result<Statement, RenderError> {
    check_limit(q.root.limit)?;
    check_limit(q.count)?;
    if q.root.columns.is_empty() {
        return Err(RenderError::Empty("read columns"));
    }
    let mut w = Writer::for_read(q.root.tenant.0);
    w.push("SELECT ");
    if q.count.is_some() {
        w.push("\"zn$c\".\"n\", ");
    }
    w.push("\"zn$q\".* FROM ");
    if scoped {
        w.push("(SELECT set_config('");
        w.push(TENANT_SETTING);
        w.push("', (");
        w.push(TENANT);
        w.push(")::text, true) AS \"t\"");
        // A page trusting the relaxed-column view: the guard raises once the view's trust passed,
        // so the page is sent again closed (docs/decisions.md section 3 "A field made optional
        // during a rolling deploy").
        if let Some(until) = guard {
            w.push(" WHERE \"");
            w.push(crate::control::GUARD_FUNCTION);
            w.push("\"(");
            w.bound(Value::Text(until.to_owned()), "text", "");
            w.push(") = 0");
        }
        w.push(") AS \"zn$t\" ");
    }
    let chain = chain(q);
    match q.count {
        Some(cap) => {
            if scoped {
                w.push("CROSS JOIN LATERAL ");
            }
            count(&mut w, q, cap, scoped, chain.is_some())?;
            w.push(" AS \"zn$c\" LEFT JOIN LATERAL (");
        }
        None if scoped => w.push("CROSS JOIN LATERAL ("),
        None => w.push("("),
    }
    page(&mut w, q, scoped, chain)?;
    w.push(") AS \"zn$q\"");
    if q.count.is_some() {
        w.push(" ON true");
    }
    w.finish()
}

/// `(SELECT count(*) AS "n" FROM (SELECT 1 FROM <root> WHERE ... LIMIT cap + 1) AS "zn$k")`: the
/// rows from a keyset cursor on are its nested condition, whatever the page reads (`reuse`: its
/// cursor values bound once with the branches').
fn count(w: &mut Writer, q: &Read, cap: u32, scoped: bool, reuse: bool) -> Result<(), RenderError> {
    let root = &q.root;
    w.enter(&root.from.alias)?;
    w.push("(SELECT count(*) AS \"n\" FROM (SELECT 1");
    from_where(w, &root.from.table, &root.from.alias, scoped);
    match &q.keyset {
        Some(k) if reuse => {
            and_filter(w, &root.filter)?;
            w.reuse_values(true);
            let nested = and_filter(w, &k.nested);
            w.reuse_values(false);
            nested?;
        }
        Some(k) => and_filter(w, &beside(&root.filter, &k.nested))?,
        None => and_filter(w, &root.filter)?,
    }
    w.push(" LIMIT ");
    w.value(&Value::Int(i64::from(cap) + 1));
    w.push(") AS \"zn$k\")");
    w.leave();
    Ok(())
}

/// Writes `"c<n>"` and advances the output position.
pub(super) fn out(w: &mut Writer, n: &mut usize) {
    w.push(" AS \"c");
    w.push(&n.to_string());
    w.push("\"");
    *n += 1;
}

/// `, <id> AS "c<n>"[, <display> AS "c<n+1>"]` for each join.
pub(super) fn ref_columns(w: &mut Writer, refs: &[RefJoin], n: &mut usize) {
    for r in refs {
        w.push(", ");
        w.ident(&r.from.alias);
        w.push(".\"id\"");
        out(w, n);
        if let Some(d) = &r.display {
            w.push(", ");
            w.ident(&r.from.alias);
            w.push(".");
            w.ident(d);
            out(w, n);
        }
    }
}

/// The page: root rows with their joins and nested arrays. A keyset read as a `chain` of branches
/// keeps it out of the filter, which every branch then holds ([`chain_page`]).
fn page(w: &mut Writer, q: &Read, scoped: bool, chain: Option<&[Cond]>) -> Result<(), RenderError> {
    let root = &q.root;
    w.enter(&root.from.alias)?;
    let mark = w.sql.len();
    let mut filter = String::new();
    let mut arms = Vec::new();
    match armed(q) {
        None => {
            page_filter(w, q, &root.filter, scoped, chain)?;
            filter = w.sql.split_off(mark);
        }
        // Each arm's whole filter, its values shared with the other arms' and the chain's.
        Some(narrowed) => {
            arms = shared(w, mark, &narrowed, |w, f| {
                page_filter(w, q, f, scoped, chain)
            })?;
        }
    }
    let parts = shared(w, mark, chain.unwrap_or_default(), and_filter)?;
    let shown = Masked::new(w, &q.masks, &root.from.alias)?;
    w.push(shown.lateral());
    for r in &q.refs {
        ref_join(w, r, &shown)?;
    }
    for f in &q.files {
        file_join(w, f, &shown)?;
    }
    for (i, n) in q.nested.iter().enumerate() {
        nested(w, n, i)?;
    }
    let joins = w.sql.split_off(mark);
    w.push("SELECT ");
    if q.count.is_some() {
        w.push("TRUE AS \"zn$p\", ");
    }
    let mut n = 0;
    for (i, c) in root.columns.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        shown.col(w, c)?;
        out(w, &mut n);
    }
    ref_columns(w, &q.refs, &mut n);
    file_columns(w, &q.files, &mut n);
    for i in 0..q.nested.len() {
        w.push(", \"zn$n");
        w.push(&i.to_string());
        w.push("\".\"a\"");
        out(w, &mut n);
    }
    shown.flags(w, &mut n);
    w.push(" FROM ");
    if cuts_first(q) {
        // The page of root rows first, under the root's own alias, so the joins, the nested arrays
        // and the select list (written against that alias) run for the page's rows only, never for
        // every row the filter matches before the sort and limit cut them (decisions 3 "The page
        // first"). The order is applied again over at most one page, since a join may reorder.
        // `"t0".*`, not a column list: a join's scope or a nested join may name any root column,
        // and Postgres drops the outputs nothing uses. It needs the app role's table-level SELECT
        // (column grants are only the cross-tenant role's, decisions 7.1).
        w.push("(");
        if !arms.is_empty() {
            union_page(w, q, &arms, &parts)?;
        } else if parts.is_empty() {
            w.push("SELECT ");
            w.ident(&root.from.alias);
            w.push(".* FROM ");
            w.ident(&root.from.table);
            w.push(" AS ");
            w.ident(&root.from.alias);
            w.push(" WHERE ");
            w.push(&filter);
            order(w, &root.order)?;
            limit_offset(w, root.limit, root.offset, false);
        } else {
            chain_page(w, q, &filter, &parts)?;
        }
        w.push(") AS ");
        w.ident(&root.from.alias);
        w.push(&joins);
        order(w, &root.order)?;
        if scoped {
            // The fence that keeps the scoped page from being pulled up, as below.
            w.push(" OFFSET 0");
        }
    } else {
        w.ident(&root.from.table);
        w.push(" AS ");
        w.ident(&root.from.alias);
        w.push(&joins);
        w.push(" WHERE ");
        w.push(&filter);
        order(w, &root.order)?;
        limit_offset(w, root.limit, root.offset, scoped);
    }
    for _ in 0..=q.refs.len() + 2 * q.files.len() {
        w.leave();
    }
    Ok(())
}

/// `[LEFT] JOIN <table> AS <alias> ON <tenant> AND <alias>.id = <column> AND <alias>.tenant_id =
/// <parent>.tenant_id AND <filter>`, `<column>` as the parent's masks show it. The alias stays in scope
/// for the select list.
pub(super) fn ref_join(
    w: &mut Writer,
    r: &RefJoin,
    parent: &Masked<'_>,
) -> Result<(), RenderError> {
    w.enter(&r.from.alias)?;
    w.push(if r.inner { " JOIN " } else { " LEFT JOIN " });
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(" ON ");
    w.tenant_filter(&r.from.alias);
    w.push(" AND ");
    w.ident(&r.from.alias);
    w.push(".\"id\" = ");
    parent.col(w, &r.column)?;
    w.push(" AND ");
    w.ident(&r.from.alias);
    w.push(".\"tenant_id\" = ");
    w.ident(&r.column.alias);
    w.push(".\"tenant_id\"");
    and_filter(w, &r.filter)
}

pub(super) fn direction(w: &mut Writer, o: &OrderBy) {
    w.push(match o.dir {
        Dir::Asc => " ASC",
        Dir::Desc => " DESC",
    });
    w.push(if o.nulls_first {
        " NULLS FIRST"
    } else {
        " NULLS LAST"
    });
}

/// `LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", ...) ORDER BY "zn$x"."o0" ...) AS "a" FROM
/// (SELECT ... LIMIT cap + 1) AS "zn$x") AS "zn$n<i>" ON true`.
fn nested(w: &mut Writer, n: &Nested, i: usize) -> Result<(), RenderError> {
    check_limit(Some(n.cap))?;
    if n.columns.is_empty() {
        return Err(RenderError::Empty("nested columns"));
    }
    let width = n.columns.len()
        + n.refs
            .iter()
            .map(|r| 1 + usize::from(r.display.is_some()))
            .sum::<usize>()
        + FILE_WIDTH * n.files.len()
        + n.masks.len();
    w.push(" LEFT JOIN LATERAL (SELECT array_agg(ROW(");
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
    for (k, o) in n.order.iter().enumerate() {
        w.push(if k == 0 { " ORDER BY " } else { ", " });
        w.push("\"zn$x\".\"o");
        w.push(&k.to_string());
        w.push("\"");
        direction(w, o);
    }
    w.push(") AS \"a\" FROM (");
    w.enter(&n.from.alias)?;
    let mark = w.sql.len();
    w.tenant_filter(&n.from.alias);
    w.push(" AND ");
    w.col(&n.join.0)?;
    w.push(" = ");
    w.col(&n.join.1)?;
    w.push(" AND ");
    w.ident(&n.from.alias);
    w.push(".\"tenant_id\" = ");
    w.ident(&n.join.1.alias);
    w.push(".\"tenant_id\"");
    and_filter(w, &n.filter)?;
    let filter = w.sql.split_off(mark);
    let shown = Masked::new(w, &n.masks, &n.from.alias)?;
    w.push(shown.lateral());
    for r in &n.refs {
        ref_join(w, r, &shown)?;
    }
    for f in &n.files {
        file_join(w, f, &shown)?;
    }
    let joins = w.sql.split_off(mark);
    w.push("SELECT ");
    let mut k = 0;
    for (j, c) in n.columns.iter().enumerate() {
        if j > 0 {
            w.push(", ");
        }
        shown.col(w, c)?;
        out(w, &mut k);
    }
    ref_columns(w, &n.refs, &mut k);
    file_columns(w, &n.files, &mut k);
    shown.flags(w, &mut k);
    for (j, o) in n.order.iter().enumerate() {
        w.push(", ");
        w.col(&o.col)?;
        w.push(" AS \"o");
        w.push(&j.to_string());
        w.push("\"");
    }
    w.push(" FROM ");
    w.ident(&n.from.table);
    w.push(" AS ");
    w.ident(&n.from.alias);
    w.push(&joins);
    w.push(" WHERE ");
    w.push(&filter);
    order(w, &n.order)?;
    w.push(" LIMIT ");
    w.value(&Value::Int(i64::from(n.cap) + 1));
    w.push(") AS \"zn$x\") AS \"zn$n");
    w.push(&i.to_string());
    w.push("\" ON true");
    for _ in 0..=n.refs.len() + 2 * n.files.len() {
        w.leave();
    }
    Ok(())
}

/// Whether the page of root rows can be cut before the joins: the read has a limit, sorts on root
/// columns only (the engine sorts on nothing else, `compile::order`), and no root join is inner (an
/// inner join drops rows, so it must run before the limit; only a `ref_many` link row's target is
/// inner, and that join sits in a nested array). Otherwise the joins run before the cut, as one
/// level.
fn cuts_first(q: &Read) -> bool {
    q.root.limit.is_some()
        && q.root
            .order
            .iter()
            .all(|o| o.col.alias == q.root.from.alias)
        && q.refs.iter().all(|r| !r.inner)
}

// ── Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// `filter AND keyset`, folded as one condition, so a page or count with one keyset condition reads
/// as it did when the keyset sat in the filter.
fn beside(filter: &Cond, keyset: &Cond) -> Cond {
    Cond::And(vec![filter.clone(), keyset.clone()])
}

/// The keyset condition a page not read as a chain holds: its one branch when the page is cut first
/// without an offset, else the nested condition.
fn page_keyset<'k>(q: &Read, k: &'k Keyset) -> &'k Cond {
    match k.branches.as_slice() {
        [one] if cuts_first(q) && q.root.offset.is_none() => one,
        _ => &k.nested,
    }
}

/// The branches a page reads as a chain: two or more, on a page cut first without an offset.
fn chain(q: &Read) -> Option<&[Cond]> {
    q.keyset
        .as_ref()
        .filter(|k| k.branches.len() > 1 && cuts_first(q) && q.root.offset.is_none())
        .map(|k| k.branches.as_slice())
}

/// The page cut first as a chain of materialized parts, one per branch in index order, each limited
/// to what the parts before it left of the page:
///
/// ```text
/// WITH "zn$b0" AS MATERIALIZED (SELECT <columns> FROM <root> AS "t0" WHERE <filter> AND <branch 0>
///   ORDER BY <order> LIMIT n),
/// "zn$r1" AS MATERIALIZED (SELECT n - (SELECT count(*) FROM "zn$b0") AS "r"),
/// "zn$b1" AS MATERIALIZED (SELECT ... AND <branch 1> ... LIMIT (SELECT "r" FROM "zn$r1")),
/// "zn$r2" AS MATERIALIZED (SELECT (SELECT "r" FROM "zn$r1") - (SELECT count(*) FROM "zn$b1") AS "r"),
/// ... SELECT * FROM "zn$b0" UNION ALL SELECT * FROM "zn$b1" ... LIMIT n
/// ```
///
/// So the union is exactly the first `n` rows after the cursor whatever order the plan reads the
/// parts in, a part whose limit is 0 never reads, and each part is read once. The union's own
/// `LIMIT n` cuts nothing; it tells the planner the page is `n` rows, which it cannot tell from
/// parts limited by subqueries (it takes each for a share of the table, and hashes a whole ref
/// target to join them). `filter` (the tenant, scope and filter) and the order are rendered once
/// and pasted into every part; `parts` are the branches as ` AND <branch>` text, their cursor
/// values bound once; `n` is bound once. A part is
/// materialized, so it keeps every column it selects for each of its rows: it selects only the root
/// columns the rest of the statement reads ([`read_columns`]), never `"t0".*`, so a wide table holds
/// no more in the parts than the page reads, and a page whose columns an index holds stays an
/// index-only scan.
fn chain_page(w: &mut Writer, q: &Read, filter: &str, parts: &[String]) -> Result<(), RenderError> {
    let text = page_text(w, q)?;
    chain_parts(w, q, &text, filter, parts, "");
    Ok(())
}

/// The text a page cut first pastes into each of its parts: the order, the page's size (bound
/// once) and the root columns a part selects ([`read_columns`]).
struct PageText {
    ordered: String,
    limit: String,
    columns: String,
}

fn page_text(w: &mut Writer, q: &Read) -> Result<PageText, RenderError> {
    let root = &q.root;
    let mark = w.sql.len();
    order(w, &root.order)?;
    let ordered = w.sql.split_off(mark);
    w.value(&Value::Int(root.limit.unwrap_or(0).into()));
    let limit = w.sql.split_off(mark);
    for (k, c) in read_columns(q).iter().enumerate() {
        if k > 0 {
            w.push(", ");
        }
        w.ident(&root.from.alias);
        w.push(".");
        w.ident(c);
    }
    let columns = w.sql.split_off(mark);
    Ok(PageText {
        ordered,
        limit,
        columns,
    })
}

/// [`chain_page`]'s `WITH ... UNION ALL ... LIMIT n`, its parts named `"zn$<tag>b<i>"` and its
/// remainders `"zn$<tag>r<i>"` (`tag` empty for the page's own chain, `a<k>` inside arm `k`).
fn chain_parts(
    w: &mut Writer,
    q: &Read,
    text: &PageText,
    filter: &str,
    parts: &[String],
    tag: &str,
) {
    let root = &q.root;
    let name = |w: &mut Writer, kind: &str, i: usize| {
        w.push("\"zn$");
        w.push(tag);
        w.push(kind);
        w.push(&i.to_string());
        w.push("\"");
    };
    w.push("WITH ");
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            // What the parts before this one left: n, then the last remainder, less the last part.
            w.push(", ");
            name(w, "r", i);
            w.push(" AS MATERIALIZED (SELECT ");
            remaining(w, i - 1, &text.limit, tag);
            w.push(" - (SELECT count(*) FROM ");
            name(w, "b", i - 1);
            w.push(") AS \"r\"), ");
        }
        name(w, "b", i);
        w.push(" AS MATERIALIZED (SELECT ");
        w.push(&text.columns);
        w.push(" FROM ");
        w.ident(&root.from.table);
        w.push(" AS ");
        w.ident(&root.from.alias);
        w.push(" WHERE ");
        w.push(filter);
        w.push(part);
        w.push(&text.ordered);
        w.push(" LIMIT ");
        remaining(w, i, &text.limit, tag);
        w.push(")");
    }
    for i in 0..parts.len() {
        w.push(if i == 0 {
            " SELECT * FROM "
        } else {
            " UNION ALL SELECT * FROM "
        });
        name(w, "b", i);
    }
    w.push(" LIMIT ");
    w.push(&text.limit);
}

/// What part `i` may still read: the page's `n` for the first, else the remainder `"zn$r<i>"`.
fn remaining(w: &mut Writer, i: usize, limit: &str, tag: &str) {
    if i == 0 {
        w.push(limit);
    } else {
        w.push("(SELECT \"r\" FROM \"zn$");
        w.push(tag);
        w.push("r");
        w.push(&i.to_string());
        w.push("\")");
    }
}

/// The root columns a chain's parts select: `tenant_id` and `id`, then every column of the root's
/// alias the statement names outside the page, in name order: the select list (sort keys read for
/// a cursor included), the order applied again over the page, each join's column and scope, each
/// file join's column, each nested read's join, scope, columns, order and joins (a nested read's
/// file joins name only its own alias), and the condition of every mask. `tenant_id` is named by every
/// join's tenant match. A column missed here would fail the statement (no such column), never change its rows.
pub(super) fn read_columns(q: &Read) -> Vec<Ident> {
    let alias = &q.root.from.alias;
    let mut named: BTreeSet<&Ident> = BTreeSet::new();
    for c in &q.root.columns {
        name(c, alias, &mut named);
    }
    for o in &q.root.order {
        name(&o.col, alias, &mut named);
    }
    for r in &q.refs {
        ref_names(r, alias, &mut named);
    }
    for f in &q.files {
        name(&f.column, alias, &mut named);
    }
    for n in &q.nested {
        name(&n.join.0, alias, &mut named);
        name(&n.join.1, alias, &mut named);
        cond_names(&n.filter, alias, &mut named);
        for c in &n.columns {
            name(c, alias, &mut named);
        }
        for o in &n.order {
            name(&o.col, alias, &mut named);
        }
        for r in &n.refs {
            ref_names(r, alias, &mut named);
        }
        for m in &n.masks {
            cond_names(&m.shown, alias, &mut named);
        }
    }
    for m in &q.masks {
        cond_names(&m.shown, alias, &mut named);
    }
    let mut out: Vec<Ident> = [TENANT_COLUMN, "id"]
        .iter()
        .filter_map(|c| Ident::new(c).ok())
        .collect();
    for c in named {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}

/// `c`'s column when it is on `alias`.
fn name<'q>(c: &'q Col, alias: &Ident, out: &mut BTreeSet<&'q Ident>) {
    if c.alias == *alias {
        out.insert(&c.column);
    }
}

/// The columns on `alias` a join names: its column and its scope.
fn ref_names<'q>(r: &'q RefJoin, alias: &Ident, out: &mut BTreeSet<&'q Ident>) {
    name(&r.column, alias, out);
    cond_names(&r.filter, alias, out);
}

/// The columns on `alias` a condition names, inside `EXISTS` subqueries too.
fn cond_names<'q>(c: &'q Cond, alias: &Ident, out: &mut BTreeSet<&'q Ident>) {
    match c {
        Cond::True | Cond::False => {}
        Cond::Cmp { col, .. }
        | Cond::Local { col, .. }
        | Cond::In { col, .. }
        | Cond::IsNull { col, .. }
        | Cond::Like { col, .. } => name(col, alias, out),
        Cond::And(cs) | Cond::Or(cs) => {
            for c in cs {
                cond_names(c, alias, out);
            }
        }
        Cond::Not(c) => cond_names(c, alias, out),
        Cond::Exists(e) => {
            for (a, b) in &e.join {
                name(a, alias, out);
                name(b, alias, out);
            }
            cond_names(&e.filter, alias, out);
        }
        Cond::Row { terms, .. } => {
            for (c, _) in terms {
                name(c, alias, out);
            }
        }
        Cond::RowIn { cols, .. } => {
            for c in cols {
                name(c, alias, out);
            }
        }
        Cond::Cascade(t) => {
            for c in t.cols() {
                name(c, alias, out);
            }
        }
    }
}

/// [`scoped_read`] that first calls the relaxed-column guard with `until` (the instant
/// `zn_sql::control::RelaxedPage::until` gave): the statement raises
/// [`crate::control::GUARD_STATE`] when it starts at or after `until`, so a page trusting the view
/// never takes a snapshot past it.
///
/// # Errors
/// As [`scoped_read`].
pub fn guarded_read(q: &Read, until: &str) -> Result<Statement, RenderError> {
    read_in(q, true, Some(until))
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

/// `LEFT JOIN "zn_file" AS <file> ON <tenant> AND <file>.id = <column> AND <file>.tenant_id =
/// <parent>.tenant_id LEFT JOIN "zn_blob" AS <blob> ON <tenant> AND <blob>.id = <file>.blob_id AND
/// <blob>.tenant_id = <file>.tenant_id`, `<column>` as the parent's masks show it. Both aliases stay in
/// scope for the select list.
pub(super) fn file_join(
    w: &mut Writer,
    f: &FileJoin,
    parent: &Masked<'_>,
) -> Result<(), RenderError> {
    w.enter(&f.file)?;
    w.push(" LEFT JOIN \"");
    w.push(crate::files::FILE_TABLE);
    w.push("\" AS ");
    w.ident(&f.file);
    w.push(" ON ");
    w.tenant_filter(&f.file);
    w.push(" AND ");
    w.ident(&f.file);
    w.push(".\"id\" = ");
    parent.col(w, &f.column)?;
    w.push(" AND ");
    w.ident(&f.file);
    w.push(".\"tenant_id\" = ");
    w.ident(&f.column.alias);
    w.push(".\"tenant_id\"");
    w.enter(&f.blob)?;
    w.push(" LEFT JOIN \"");
    w.push(crate::files::BLOB_TABLE);
    w.push("\" AS ");
    w.ident(&f.blob);
    w.push(" ON ");
    w.tenant_filter(&f.blob);
    w.push(" AND ");
    w.ident(&f.blob);
    w.push(".\"id\" = ");
    w.ident(&f.file);
    w.push(".\"blob_id\" AND ");
    w.ident(&f.blob);
    w.push(".\"tenant_id\" = ");
    w.ident(&f.file);
    w.push(".\"tenant_id\"");
    Ok(())
}

/// `, <file>.id, <file>.name, <file>.type, <blob>.size, <blob>.state` (each `AS "c<n>"`) for each
/// file join: [`FILE_WIDTH`] values.
pub(super) fn file_columns(w: &mut Writer, files: &[FileJoin], n: &mut usize) {
    for f in files {
        for (alias, column) in [
            (&f.file, "id"),
            (&f.file, "name"),
            (&f.file, "type"),
            (&f.blob, "size"),
            (&f.blob, "state"),
        ] {
            w.push(", ");
            w.ident(alias);
            w.push(".\"");
            w.push(column);
            w.push("\"");
            out(w, n);
        }
    }
}

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

/// Each of `items` written by `write` as its own text (split off at `mark`), every value equal to
/// one bound before under it sharing that one's placeholder ([`Writer::reuse_values`]).
fn shared<T>(
    w: &mut Writer,
    mark: usize,
    items: &[T],
    write: impl Fn(&mut Writer, &T) -> Result<(), RenderError>,
) -> Result<Vec<String>, RenderError> {
    w.reuse_values(true);
    let mut texts = Vec::with_capacity(items.len());
    for item in items {
        if let Err(e) = write(w, item) {
            w.reuse_values(false);
            return Err(e);
        }
        texts.push(w.sql.split_off(mark));
    }
    w.reuse_values(false);
    Ok(texts)
}

/// The page's `WHERE` text over `filter`: the tenant setting's marker when scoped, the tenant, the
/// filter, and the keyset's branch or nested condition unless the page reads it as a `chain`.
fn page_filter(
    w: &mut Writer,
    q: &Read,
    filter: &Cond,
    scoped: bool,
    chain: Option<&[Cond]>,
) -> Result<(), RenderError> {
    if scoped {
        w.push("\"zn$t\".\"t\" IS NOT NULL AND ");
    }
    w.tenant_filter(&q.root.from.alias);
    match (&q.keyset, chain) {
        (Some(k), None) => and_filter(w, &beside(filter, page_keyset(q, k))),
        _ => and_filter(w, filter),
    }
}

/// Whether the page reads its arms ([`Read::arms`]): two or more, on a page cut first without an
/// offset whose order ends in the root's `id`, so two rows with the same sort keys are one row,
/// and few enough for the filter's size ([`arms_fit`]).
fn unions(q: &Read) -> bool {
    q.arms.len() > 1
        && arms_fit(&q.root.filter, q.arms.len())
        && cuts_first(q)
        && q.root.offset.is_none()
        && q.root
            .order
            .last()
            .is_some_and(|o| o.col.column.as_str() == "id")
}

/// Per arm, `root.filter` with the `OR` whose conditions the arms are replaced by that arm
/// ([`narrowed`]), or `None` when the page reads no arms: fewer than two, a page [`unions`] refuses,
/// or no such `OR` among the filter's conjuncts. So a branch never reads a row the filter would not.
fn armed(q: &Read) -> Option<Vec<Cond>> {
    if !unions(q) {
        return None;
    }
    q.arms
        .iter()
        .map(|arm| narrowed(&q.root.filter, &q.arms, arm))
        .collect()
}

/// `filter` with its first conjunct (through nested `AND`s) that is an `OR` whose conditions
/// (through nested `OR`s) are exactly `arms`, in order, replaced by `arm`; `None` when none is.
/// The branch then holds the arm alone where the `OR` stood, never the `OR` beside it, which
/// Postgres may read as a bitmap `OR` of every arm's rows.
fn narrowed(filter: &Cond, arms: &[Cond], arm: &Cond) -> Option<Cond> {
    match filter {
        Cond::Or(_) => {
            let mut leaves = Vec::new();
            or_leaves(filter, &mut leaves);
            (leaves.len() == arms.len() && leaves.iter().zip(arms).all(|(l, a)| *l == a))
                .then(|| arm.clone())
        }
        Cond::And(parts) => parts.iter().enumerate().find_map(|(i, p)| {
            narrowed(p, arms, arm).map(|n| {
                let mut parts = parts.clone();
                parts[i] = n;
                Cond::And(parts)
            })
        }),
        _ => None,
    }
}

/// The conditions of `c` through nested `OR`s.
fn or_leaves<'c>(c: &'c Cond, out: &mut Vec<&'c Cond>) {
    match c {
        Cond::Or(parts) => parts.iter().for_each(|p| or_leaves(p, out)),
        _ => out.push(c),
    }
}

/// The page cut first as one ordered, limited branch per arm, the first `n` rows of their union
/// kept once each:
///
/// ```text
/// SELECT DISTINCT ON (<order columns>) * FROM (
///   (SELECT <columns> FROM <root> AS "t0" WHERE <filter, its OR replaced by arm 0>
///     ORDER BY <order> LIMIT n)
///   UNION ALL (SELECT ... <filter, its OR replaced by arm 1> ... LIMIT n) ...
/// ) AS "t0" ORDER BY <order> LIMIT n
/// ```
///
/// Each branch reads the first `n` rows of its arm on that arm's index, so the first `n` rows of
/// the union are among them: a row among the union's first `n` is among its own arm's first `n`.
/// The order ends in `id` ([`unions`]), so `DISTINCT ON` the order's columns keeps a row two arms
/// both hold once, in the same sort as the page, and compares no other column. `arms` are each
/// arm's whole `WHERE` text ([`armed`], [`page_filter`]). With a keyset read as a chain, each branch
/// is that chain inside its arm (parts `"zn$a<k>b<i>"`).
fn union_page(
    w: &mut Writer,
    q: &Read,
    arms: &[String],
    parts: &[String],
) -> Result<(), RenderError> {
    let root = &q.root;
    let text = page_text(w, q)?;
    w.push("SELECT DISTINCT ON (");
    for (k, o) in root.order.iter().enumerate() {
        if k > 0 {
            w.push(", ");
        }
        w.col(&o.col)?;
    }
    w.push(") * FROM (");
    for (k, arm) in arms.iter().enumerate() {
        if k > 0 {
            w.push(" UNION ALL ");
        }
        w.push("(");
        if parts.is_empty() {
            w.push("SELECT ");
            w.push(&text.columns);
            w.push(" FROM ");
            w.ident(&root.from.table);
            w.push(" AS ");
            w.ident(&root.from.alias);
            w.push(" WHERE ");
            w.push(arm);
            w.push(&text.ordered);
            w.push(" LIMIT ");
            w.push(&text.limit);
        } else {
            chain_parts(w, q, &text, arm, parts, &format!("a{k}"));
        }
        w.push(")");
    }
    w.push(") AS ");
    w.ident(&root.from.alias);
    w.push(&text.ordered);
    w.push(" LIMIT ");
    w.push(&text.limit);
    Ok(())
}

/// The most arms times filter nodes a page reads as its arms (#666). Each branch writes and plans
/// the whole filter, so the statement's text and Postgres's planning grow with the product, about
/// 1 µs of rendering and 10 µs of planning per arm and node (measured, decisions 5 *One branch per
/// rule*). At this bound that is about 90 ms, a tenth of the plain page the arms replace on the
/// shape they are for (974 to 1,416 ms in #652); past it the page reads the filter whole, which
/// gives the same rows: nothing is refused or cut. The default filter size read as the default
/// arms fits (9 arms of a filter of about 200 nodes).
pub const MAX_ARM_NODES: usize = 8_192;

/// Whether `arms` arms of `filter` stay within [`MAX_ARM_NODES`]: `arms` times its nodes (each
/// condition, group, negation and `EXISTS` once, through nested ones), counted only as far as the
/// bound.
#[must_use]
pub fn arms_fit(filter: &Cond, arms: usize) -> bool {
    let mut left = MAX_ARM_NODES / arms.max(1);
    within(filter, &mut left)
}

/// Takes one of `left` for `c` and each node under it; false when they run out.
fn within(c: &Cond, left: &mut usize) -> bool {
    let Some(rest) = left.checked_sub(1) else {
        return false;
    };
    *left = rest;
    match c {
        Cond::And(cs) | Cond::Or(cs) => cs.iter().all(|c| within(c, left)),
        Cond::Not(c) => within(c, left),
        Cond::Exists(e) => within(&e.filter, left),
        // A probe a column, each one node more.
        Cond::Cascade(t) => probes_within(t, left),
        Cond::True
        | Cond::False
        | Cond::Cmp { .. }
        | Cond::Local { .. }
        | Cond::In { .. }
        | Cond::IsNull { .. }
        | Cond::Like { .. }
        | Cond::Row { .. }
        | Cond::RowIn { .. } => true,
    }
}

/// Takes one of `left` for each probe of the delete job term `t` (one per column it reads); false
/// when they run out. Apart from [`within`], so the recursive walk's frame stays as small as it
/// was: a filter nested [`MAX_ARM_NODES`] deep is walked on a test thread's stack.
#[inline(never)]
fn probes_within(t: &crate::query::CascadeTerm, left: &mut usize) -> bool {
    if let Some(rest) = left.checked_sub(t.cols().len()) {
        *left = rest;
        true
    } else {
        *left = 0;
        false
    }
}
