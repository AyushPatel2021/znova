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

/// The fixture user's time zone.
pub const ZONE: &str = "Europe/Brussels";

/// The fixture day: 2024-01-31.
pub fn today() -> Date {
    Date::new(2024, 1, 31).unwrap_or(Date::UNIX_EPOCH)
}

/// User 7 of tenant 1, working in company 3 of 3 and 4, in Brussels (an hour east of UTC in
/// winter, two in summer).
pub fn ctx() -> Ctx {
    user_ctx(7)
}

pub fn user_ctx(user: i64) -> Ctx {
    Ctx::for_user(1, user, 3, vec![3, 4], today(), ZONE.to_owned())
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
        Cond::Local { col: c, op, at } => {
            format!("{} {} local {} {}", col(c), op_text(*op), at.local, at.zone)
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
        // Every column the term reads, so a golden hides none of it.
        Cond::Cascade(t) => {
            let cols: Vec<String> = t.cols().into_iter().map(col).collect();
            format!("CASCADE({})", cols.join(", "))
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

// ── The views vectors' compact fill form (spec/vectors/views.json header, decisions 4.4 part 2) ──

/// The source mark the fill replaces.
const FILL_SOURCE_MARK: &str = "@@fill@@";

/// Expands a views vector file's `fill` (`{"times": N, "source": S, "node": NODE}`) in place, as
/// both runners do before a case runs: the one `@@fill@@` of its source becomes `S` repeated `N`
/// times, taken literally, and the one `{"fill": true}` node of its entry, which stands only in a
/// list of nodes (the value of a `template`, `children` or `content` key), becomes `N` copies of
/// `NODE` in place, not walked again. A file without `fill` must hold neither mark. Any other count
/// of marks, a mark outside a node list, or an `N` that is not a whole number fails.
pub fn expand_fill(file: &mut Json) -> Result<(), String> {
    let source_marks = file["source"]
        .as_str()
        .map_or(0, |s| s.matches(FILL_SOURCE_MARK).count());
    let entry_marks = fill_marks(&file["entry"]);
    let Some(form) = file.get("fill").cloned() else {
        return if source_marks == 0 && entry_marks == 0 {
            Ok(())
        } else {
            Err("a fill mark in a file without fill".to_owned())
        };
    };
    let times = form["times"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("fill times is not a whole number from 0")?;
    let text = form["source"].as_str().ok_or("fill source is not text")?;
    let node = form["node"].clone();
    if !node.is_object() {
        return Err("fill node is not an object".to_owned());
    }
    if source_marks != 1 {
        return Err(format!("{source_marks} source marks, not one"));
    }
    if entry_marks != 1 {
        return Err(format!("{entry_marks} entry marks, not one"));
    }
    let source = file["source"]
        .as_str()
        .map(|s| s.replacen(FILL_SOURCE_MARK, &text.repeat(times), 1))
        .ok_or("the file has no source")?;
    file["source"] = Json::String(source);
    if splice_fill(&mut file["entry"], &node, times) == 1 {
        Ok(())
    } else {
        Err("the entry mark is not in a list of nodes".to_owned())
    }
}

fn is_fill_mark(value: &Json) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("fill") == Some(&Json::Bool(true)))
}

/// Every `{"fill": true}` in `value`, at any depth and in any place.
fn fill_marks(value: &Json) -> usize {
    if is_fill_mark(value) {
        return 1;
    }
    match value {
        Json::Array(items) => items.iter().map(fill_marks).sum(),
        Json::Object(map) => map.values().map(fill_marks).sum(),
        _ => 0,
    }
}

/// Replaces each mark that is an item of a node list below `value` with `times` copies of `node`,
/// and answers how many it replaced.
fn splice_fill(value: &mut Json, node: &Json, times: usize) -> usize {
    let mut done = 0;
    match value {
        Json::Array(items) => {
            for item in items {
                done += splice_fill(item, node, times);
            }
        }
        Json::Object(map) => {
            for (key, child) in map.iter_mut() {
                let in_list = matches!(key.as_str(), "template" | "children" | "content");
                if let (true, Json::Array(items)) = (in_list, &mut *child) {
                    let mut out = Vec::with_capacity(items.len());
                    for mut item in items.drain(..) {
                        if is_fill_mark(&item) {
                            out.extend(std::iter::repeat_n(node.clone(), times));
                            done += 1;
                        } else {
                            done += splice_fill(&mut item, node, times);
                            out.push(item);
                        }
                    }
                    *items = out;
                } else {
                    done += splice_fill(child, node, times);
                }
            }
        }
        _ => {}
    }
    done
}

/// A comparison's operator as [`show`] writes it.
fn op_text(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "=",
        CmpOp::Ne => "!=",
        CmpOp::Lt => "<",
        CmpOp::Le => "<=",
        CmpOp::Gt => ">",
        CmpOp::Ge => ">=",
    }
}
