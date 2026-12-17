//! A screen's read as one statement ([`Read`]): the page of root rows, the records their `ref`
//! columns name (each joined under the target's read scope), their related rows nested as one array
//! per row, and a capped count, all in one snapshot. When [`cuts_first`] holds, the page is cut first
//! (filter, order, limit over the root table alone) and the joins and nested arrays run for its rows
//! only.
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
use super::writer::{TENANT, Writer};
use super::{TENANT_SETTING, check_limit, from_where, limit_offset, order};
use crate::error::RenderError;
use crate::query::{Dir, Nested, OrderBy, Read, RefJoin, Select, Statement, Value};

/// The plain form, for use inside a transaction that set the tenant.
///
/// # Errors
/// `ZN-S301` a limit, cap or count cap above [`super::MAX_LIMIT`], `ZN-S302` no root or nested
/// columns, `ZN-S304` an alias shadowing one in scope, `ZN-S309` a column on an alias out of scope,
/// `ZN-S306`, `ZN-S308`.
pub fn read(q: &Read) -> Result<Statement, RenderError> {
    read_in(q, false)
}

/// The form that sets the tenant itself: one statement, one implicit transaction, one snapshot.
///
/// # Errors
/// As [`read`].
pub fn scoped_read(q: &Read) -> Result<Statement, RenderError> {
    read_in(q, true)
}

fn read_in(q: &Read, scoped: bool) -> Result<Statement, RenderError> {
    check_limit(q.root.limit)?;
    check_limit(q.count)?;
    if q.root.columns.is_empty() {
        return Err(RenderError::Empty("read columns"));
    }
    let mut w = Writer::new(q.root.tenant.0);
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
        w.push(")::text, true) AS \"t\") AS \"zn$t\" ");
    }
    match q.count {
        Some(cap) => {
            if scoped {
                w.push("CROSS JOIN LATERAL ");
            }
            count(&mut w, &q.root, cap, scoped)?;
            w.push(" AS \"zn$c\" LEFT JOIN LATERAL (");
        }
        None if scoped => w.push("CROSS JOIN LATERAL ("),
        None => w.push("("),
    }
    page(&mut w, q, scoped)?;
    w.push(") AS \"zn$q\"");
    if q.count.is_some() {
        w.push(" ON true");
    }
    w.finish()
}

/// `(SELECT count(*) AS "n" FROM (SELECT 1 FROM <root> WHERE ... LIMIT cap + 1) AS "zn$k")`.
fn count(w: &mut Writer, root: &Select, cap: u32, scoped: bool) -> Result<(), RenderError> {
    w.enter(&root.from.alias)?;
    w.push("(SELECT count(*) AS \"n\" FROM (SELECT 1");
    from_where(w, &root.from.table, &root.from.alias, scoped);
    and_filter(w, &root.filter)?;
    w.push(" LIMIT ");
    w.value(&Value::Int(i64::from(cap) + 1));
    w.push(") AS \"zn$k\")");
    w.leave();
    Ok(())
}

/// Writes `"c<n>"` and advances the output position.
fn out(w: &mut Writer, n: &mut usize) {
    w.push(" AS \"c");
    w.push(&n.to_string());
    w.push("\"");
    *n += 1;
}

/// `, <id> AS "c<n>"[, <display> AS "c<n+1>"]` for each join.
fn ref_columns(w: &mut Writer, refs: &[RefJoin], n: &mut usize) {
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

/// The page: root rows with their joins and nested arrays.
fn page(w: &mut Writer, q: &Read, scoped: bool) -> Result<(), RenderError> {
    let root = &q.root;
    w.enter(&root.from.alias)?;
    let mark = w.sql.len();
    if scoped {
        w.push("\"zn$t\".\"t\" IS NOT NULL AND ");
    }
    w.tenant_filter(&root.from.alias);
    and_filter(w, &root.filter)?;
    let filter = w.sql.split_off(mark);
    for r in &q.refs {
        ref_join(w, r)?;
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
        w.col(c)?;
        out(w, &mut n);
    }
    ref_columns(w, &q.refs, &mut n);
    for i in 0..q.nested.len() {
        w.push(", \"zn$n");
        w.push(&i.to_string());
        w.push("\".\"a\"");
        out(w, &mut n);
    }
    w.push(" FROM ");
    if cuts_first(q) {
        // The page of root rows first, under the root's own alias, so the joins, the nested arrays
        // and the select list (written against that alias) run for the page's rows only, never for
        // every row the filter matches before the sort and limit cut them (decisions 3 "The page
        // first"). The order is applied again over at most one page, since a join may reorder.
        // `"t0".*`, not a column list: a join's scope or a nested join may name any root column,
        // and Postgres drops the outputs nothing uses. It needs the app role's table-level SELECT
        // (column grants are only the cross-tenant role's, decisions 7.1).
        w.push("(SELECT ");
        w.ident(&root.from.alias);
        w.push(".* FROM ");
        w.ident(&root.from.table);
        w.push(" AS ");
        w.ident(&root.from.alias);
        w.push(" WHERE ");
        w.push(&filter);
        order(w, &root.order)?;
        limit_offset(w, root.limit, root.offset, false);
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
    for _ in 0..=q.refs.len() {
        w.leave();
    }
    Ok(())
}

/// `[LEFT] JOIN <table> AS <alias> ON <tenant> AND <alias>.id = <column> AND <alias>.tenant_id =
/// <parent>.tenant_id AND <filter>`. The alias stays in scope for the select list.
fn ref_join(w: &mut Writer, r: &RefJoin) -> Result<(), RenderError> {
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
    w.col(&r.column)?;
    w.push(" AND ");
    w.ident(&r.from.alias);
    w.push(".\"tenant_id\" = ");
    w.ident(&r.column.alias);
    w.push(".\"tenant_id\"");
    and_filter(w, &r.filter)
}

fn direction(w: &mut Writer, o: &OrderBy) {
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
            .sum::<usize>();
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
    for r in &n.refs {
        ref_join(w, r)?;
    }
    let joins = w.sql.split_off(mark);
    w.push("SELECT ");
    let mut k = 0;
    for (j, c) in n.columns.iter().enumerate() {
        if j > 0 {
            w.push(", ");
        }
        w.col(c)?;
        out(w, &mut k);
    }
    ref_columns(w, &n.refs, &mut k);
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
    for _ in 0..=n.refs.len() {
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
