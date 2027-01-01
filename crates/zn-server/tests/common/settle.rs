//! The shop for the settle page tests (docs/decisions.md 2.2 "Settle pages"): order lines with a
//! stored copy of their order's terms (`echo`, which reads the line's `description` too, so a test
//! sizes a line's input), optionally a stored count of the lines of the same order that echo its
//! terms (`seen`, a second group reading the first one's output on other rows), a product each line
//! may belong to (`sales:product`, `cascade`), a stored sum of a contact's order totals (`balance`)
//! and the schedule `job_terms`, which sets order 1's terms (`jobTerms`); optionally a logic
//! constraint on the lines that reads their `echo` and `description` and never breaks (`lineFits`),
//! so a test sizes the constraint pass's input too. Settle pages are 10 ids unless a test says
//! otherwise, so the fixtures stay small.
#![allow(dead_code, reason = "each test file uses a different subset")]

use serde_json::{Value as Json, json};
use zn_testkit::Counts;

use super::shop::shop_logic;
use super::{ACME, Result, Server};

/// The settle page of these tests.
pub const PAGE: u32 = 10;

/// What the lines compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// `echo` only.
    Echo,
    /// `echo`, then `seen` over the lines of the same order.
    Seen,
    /// `echo` through `slowEcho`, which spins on a call of more than five rows.
    Slow,
    /// `echo`, and the constraint `line_fits` on the lines (`lineFits`).
    Checked,
}

/// The sales manifest with the fields, model, access and schedule of `shape`.
///
/// # Errors
/// A manifest without the expected parts.
pub fn settled(sales: &mut Json, shape: Shape) -> Result {
    let function = if shape == Shape::Slow {
        "slowEcho"
    } else {
        "echo"
    };
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    for m in models.iter_mut() {
        if m["id"] == "sales:order_line" {
            let fields = m["fields"].as_array_mut().ok_or("no fields")?;
            fields.extend([
                json!({"name": "product", "stable_id": 7, "label": "Product", "help": "What is sold",
                       "type": {"kind": "ref", "target": "sales:product", "on_delete": "cascade"}}),
                json!({"name": "echo", "stable_id": 8, "label": "Echo", "help": "The order's terms",
                       "type": {"kind": "text"}, "readonly": true, "pii": false,
                       "compute": {"function": function, "depends": ["order.terms", "description"],
                                   "store": true}}),
            ]);
            if shape == Shape::Seen {
                fields.push(json!({"name": "seen", "stable_id": 9, "label": "Seen",
                    "help": "Lines of the order echoing its terms", "type": {"kind": "int"},
                    "readonly": true,
                    "compute": {"function": "seen", "depends": ["order.terms", "order.lines.echo"],
                                "store": true}}));
            }
            if shape == Shape::Checked {
                let check = json!({"kind": "logic", "name": "line_fits", "function": "lineFits",
                    "depends": ["echo", "description"], "message": "The line fits"});
                match m["constraints"].as_array_mut() {
                    Some(list) => list.push(check),
                    None => m["constraints"] = json!([check]),
                }
            }
        }
    }
    models.push(
        json!({"id": "sales:product", "stable_id": 52, "label": "Product",
        "help": "Something sold", "fields": [
            {"name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
             "type": {"kind": "string", "max": 40}, "required": true, "pii": false}]}),
    );
    let contact = sales["extensions"]
        .as_array_mut()
        .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
        .ok_or("no contact extension")?;
    contact["fields"]
        .as_array_mut()
        .ok_or("no extension fields")?
        .push(json!({"name": "balance", "stable_id": 3, "label": "Balance",
            "help": "The sum of the orders", "type": {"kind": "decimal", "precision": 16, "scale": 2},
            "readonly": true,
            "compute": {"function": "balance", "depends": ["orders.total", "orders.currency"], "store": true,
                        "formula": {"op": "round", "scale": 2, "args": [
                            {"op": "sum", "path": "orders", "of": {"field": "total"}}]}}}));
    sales["access"].as_array_mut().ok_or("no access")?.push(
        json!({"model": "sales:product", "role": "sales:manager", "read": true,
                     "create": true, "update": true, "delete": true}),
    );
    let schedules = sales["schedules"].as_array_mut().ok_or("no schedules")?;
    schedules.push(
        json!({"name": "job_terms", "label": "Job terms", "help": "Sets order 1's terms",
        "cron": "0 3 * * *", "function": "jobTerms", "run_as": "sales:manager"}),
    );
    schedules.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend([
        json!("balance"),
        json!("echo"),
        json!("jobTerms"),
        json!("lineFits"),
        json!("seen"),
        json!("slowEcho"),
    ]);
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The shop of `shape` with the logic runtime's `config`, settling in pages of `page` ids.
///
/// # Errors
/// As the shop's set-up.
pub async fn shop_settled(
    shape: Shape,
    config: zn_runtime::PoolConfig,
    page: u32,
) -> Result<Server> {
    let s = shop_logic(config, &move |sales: &mut Json| settled(sales, shape)).await?;
    s.state.set_recompute_page(page);
    Ok(s)
}

/// The logic pool of these tests: two threads, the default limits.
#[must_use]
pub fn two_threads() -> zn_runtime::PoolConfig {
    zn_runtime::PoolConfig {
        threads: 2,
        ..zn_runtime::PoolConfig::default()
    }
}

/// Order `id` (`number`, Alice's, customer `customer`, `terms`) with `lines` lines, each echoing
/// `terms` and described by `description`.
///
/// # Errors
/// Database errors.
pub async fn order_with_lines(
    s: &Server,
    id: i64,
    customer: i64,
    terms: &str,
    lines: u32,
    description: &str,
) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state,
           total, terms) OVERRIDING SYSTEM VALUE VALUES ({a}, {id}, 'S{id}', {customer}, 1, 1, 'draft', 0, '{terms}');
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount,
           echo) SELECT {a}, {id}, '{description}', 1, 0, 0, '{terms}'
           FROM generate_series(1, {lines});"
    ))
    .await
}

/// Sets order `id`'s terms as Alice; the answer and what it sent.
///
/// # Errors
/// Request errors.
pub async fn set_terms(
    s: &Server,
    id: i64,
    terms: &str,
) -> Result<((axum::http::StatusCode, Json), Counts)> {
    let (_, read) = s.get(ACME, super::shop::ALICE, "sales:order", id).await?;
    let version = read["record"]["version"].clone();
    let body = json!({"values": {"terms": terms}, "version": version});
    let (answer, sent) =
        zn_testkit::measure(s.patch(ACME, super::shop::ALICE, "sales:order", id, &body)).await;
    Ok((answer?, sent))
}

/// Whether the SQL condition `cond` holds, read as the owner.
pub async fn holds(s: &Server, cond: &str) -> bool {
    s.owner(&format!(
        "DO $zn$ BEGIN IF NOT ({cond}) THEN RAISE EXCEPTION 'it does not hold'; END IF; END $zn$"
    ))
    .await
    .is_ok()
}

/// Whether exactly `n` lines of order `id` echo `terms`, and no other line of it.
pub async fn echoing(s: &Server, id: i64, terms: &str, n: u32) -> bool {
    holds(
        s,
        &format!(
            "(SELECT count(*) FILTER (WHERE echo = '{terms}') = {n} AND count(*) = {n} \
             FROM sales_order_line WHERE \"order\" = {id})"
        ),
    )
    .await
}
