//! Shared test helpers: the fixture installation and a compact, readable rendering of `Cond` trees for
//! golden tests (not SQL; the renderer lives in `zn-sql`).
#![allow(dead_code, reason = "each test file uses a different subset")]

use serde_json::Value as Json;
use zn_engine::compile::{Access, CompileError, Compiler, Ctx, Date};
use zn_engine::filter::Filter;
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::{ModelRef, Operation, Registry};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Value};

pub const CONTACTS: &str = include_str!("../fixtures/contacts.json");
pub const SALES: &str = include_str!("../fixtures/sales.json");
pub const INVOICING: &str = include_str!("../fixtures/invoicing.json");
pub const SALES_INVOICING: &str = include_str!("../fixtures/sales_invoicing.json");

pub fn json(src: &str) -> Json {
    serde_json::from_str(src).unwrap_or_else(|e| panic!("fixture is not JSON: {e}"))
}

pub fn manifest(value: Json) -> Manifest {
    serde_json::from_value(value).unwrap_or_else(|e| panic!("fixture is not a manifest: {e}"))
}

/// The four fixture modules, as JSON for tests that mutate them.
pub fn all_json() -> Vec<Json> {
    [CONTACTS, SALES, INVOICING, SALES_INVOICING]
        .into_iter()
        .map(json)
        .collect()
}

pub fn all() -> Vec<Manifest> {
    all_json().into_iter().map(manifest).collect()
}

pub fn registry() -> Registry {
    match Registry::load(&all(), &Catalog::default()) {
        Ok(r) => r,
        Err(findings) => panic!("fixtures must load: {findings:#?}"),
    }
}

/// The fixture day: 2024-01-31.
pub fn today() -> Date {
    Date::new(2024, 1, 31).unwrap_or(Date::UNIX_EPOCH)
}

/// User 7 of tenant 1, working in company 3 of 3 and 4, an hour east of UTC.
pub fn ctx() -> Ctx {
    user_ctx(7)
}

pub fn user_ctx(user: i64) -> Ctx {
    Ctx::for_user(1, user, 3, vec![3, 4], today(), 60)
        .unwrap_or_else(|| panic!("company 3 is among 3 and 4"))
}

/// A run as a role in tenant 1, in every company of it.
pub fn role_ctx() -> Ctx {
    Ctx::role_run(1, today())
}

pub fn handle(reg: &Registry, model: &str) -> ModelRef {
    reg.model(model)
        .unwrap_or_else(|| panic!("no model {model}"))
        .handle()
}

fn parse(filter: &Json) -> Filter {
    Filter::from_json(filter).unwrap_or_else(|e| panic!("{filter}: {e}"))
}

/// Compile a filter declared by module `by` on `model`; errors as `(code, pointer)` pairs.
pub fn declared_result(
    reg: &Registry,
    model: &str,
    filter: &Json,
    by: &str,
) -> Result<String, Vec<(&'static str, String)>> {
    let ctx = ctx();
    Compiler::new(reg, &ctx)
        .filter(handle(reg, model), &parse(filter), by)
        .map(|c| show(&c))
        .map_err(pairs)
}

/// A declared filter that must compile, shown.
pub fn compile(reg: &Registry, model: &str, filter: &Json, by: &str) -> String {
    declared_result(reg, model, filter, by).unwrap_or_else(|e| panic!("{filter}: {e:?}"))
}

/// A declared filter that must fail.
pub fn errors(reg: &Registry, model: &str, filter: &Json, by: &str) -> Vec<(&'static str, String)> {
    match declared_result(reg, model, filter, by) {
        Ok(cond) => panic!("{filter} compiled to {cond}"),
        Err(e) => e,
    }
}

pub fn pairs(errors: Vec<CompileError>) -> Vec<(&'static str, String)> {
    errors.into_iter().map(|e| (e.code, e.pointer)).collect()
}

/// What a caller holding `roles` may `op` on `model` with an optional JSON filter: `DENY` or the rows.
pub fn scoped(
    reg: &Registry,
    roles: &[&str],
    model: &str,
    op: Operation,
    filter: Option<&Json>,
) -> Result<String, Vec<(&'static str, String)>> {
    let ctx = ctx();
    let set = reg.role_set(roles.iter().copied());
    match Compiler::new(reg, &ctx).scope_json(handle(reg, model), &set, op, filter) {
        Ok(Access::Deny) => Ok("DENY".to_owned()),
        Ok(Access::Allow(scope)) => Ok(show(&scope.rows)),
        Err(e) => Err(pairs(e)),
    }
}

fn col(c: &Col) -> String {
    format!("{}.{}", c.alias.as_str(), c.column.as_str())
}

fn value(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => format!("'{s}'"),
        Value::Decimal(d) => format!("dec {d}"),
        Value::Date(d) => format!("date {d}"),
        Value::Timestamp(t) => format!("ts {t}"),
        Value::Json(j) => format!("json {j}"),
    }
}

fn join(parts: &[Cond], sep: &str) -> String {
    let inner: Vec<String> = parts.iter().map(show).collect();
    format!("({})", inner.join(sep))
}

/// `t0.name = 'x'`, `(a AND b)`, `EXISTS(table t1 ON t1.id = t0.customer WHERE ...)`.
pub fn show(cond: &Cond) -> String {
    match cond {
        Cond::True => "TRUE".to_owned(),
        Cond::False => "FALSE".to_owned(),
        Cond::Cmp {
            col: c,
            op,
            value: v,
        } => {
            let op = match op {
                CmpOp::Eq => "=",
                CmpOp::Ne => "!=",
                CmpOp::Lt => "<",
                CmpOp::Le => "<=",
                CmpOp::Gt => ">",
                CmpOp::Ge => ">=",
            };
            format!("{} {op} {}", col(c), value(v))
        }
        Cond::In {
            col: c,
            values,
            negated,
        } => {
            let vs: Vec<String> = values.iter().map(value).collect();
            let not = if *negated { "NOT " } else { "" };
            format!("{} {not}IN [{}]", col(c), vs.join(", "))
        }
        Cond::IsNull { col: c, negated } => {
            format!("{} IS {}NULL", col(c), if *negated { "NOT " } else { "" })
        }
        Cond::Like {
            col: c,
            pattern,
            case_insensitive,
            negated,
        } => {
            let not = if *negated { "NOT " } else { "" };
            let op = if *case_insensitive { "ILIKE" } else { "LIKE" };
            format!("{} {not}{op} '{pattern}'", col(c))
        }
        Cond::And(parts) => join(parts, " AND "),
        Cond::Or(parts) => join(parts, " OR "),
        Cond::Not(inner) => format!("NOT {}", show(inner)),
        Cond::Exists(e) => {
            let on: Vec<String> = e
                .join
                .iter()
                .map(|(a, b)| format!("{} = {}", col(a), col(b)))
                .collect();
            format!(
                "EXISTS({} {} ON {} WHERE {})",
                e.from.table.as_str(),
                e.from.alias.as_str(),
                on.join(" AND "),
                show(&e.filter)
            )
        }
        Cond::Row { terms, op } => {
            let op = match op {
                CmpOp::Eq => "=",
                CmpOp::Ne => "!=",
                CmpOp::Lt => "<",
                CmpOp::Le => "<=",
                CmpOp::Gt => ">",
                CmpOp::Ge => ">=",
            };
            let cols: Vec<String> = terms.iter().map(|(c, _)| col(c)).collect();
            let values: Vec<String> = terms.iter().map(|(_, v)| value(v)).collect();
            format!("({}) {op} ({})", cols.join(", "), values.join(", "))
        }
        Cond::RowIn { cols, rows } => {
            let cols: Vec<String> = cols.iter().map(col).collect();
            let rows: Vec<String> = rows
                .iter()
                .map(|r| {
                    let values: Vec<String> = r.iter().map(value).collect();
                    format!("({})", values.join(", "))
                })
                .collect();
            format!("({}) IN [{}]", cols.join(", "), rows.join(", "))
        }
    }
}

pub fn show_order(order: &[OrderBy]) -> String {
    let parts: Vec<String> = order
        .iter()
        .map(|o| {
            let dir = match o.dir {
                Dir::Asc => "ASC",
                Dir::Desc => "DESC",
            };
            let nulls = if o.nulls_first { "FIRST" } else { "LAST" };
            format!("{} {dir} NULLS {nulls}", col(&o.col))
        })
        .collect();
    parts.join(", ")
}
