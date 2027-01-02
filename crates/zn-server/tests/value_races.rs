//! Stored values read through a reference stay right when the record they read changes at the same
//! moment (docs/decisions.md 2.2 "Values read through references", #998). Two real requests run beside
//! each other, in both orders: the first is stopped where it has read and locked, by a session that
//! holds a row it needs later; the second starts once the first waits; then the session lets go. No
//! clock decides anything: a wait is seen in `pg_locks`, and the end is judged from the stored rows.
//!
//! The fixture ([`priced`]): products with a `price`, a `most` and a category with a `rate`. A line
//! stores `cost` (one reference), `duty` (two references), `also_cost` (a link), `named` and
//! `named_cost` (a computed reference) and is checked against its product's `most`; an order sums them
//! in `spent`, a contact sums its orders in `owed` and their lines in `volume`, and an order counts its
//! customer's people in `crew`.

mod common;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::shop::{numbered_number, shop_patched};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_sql::admin::Admin;
use zn_testkit::{Counts, measure};

/// Mia, who also manages contacts.
const MIA: &str = "3;sales:manager,contacts:manager";

/// What a shop has beyond [`priced`]: what makes the settle of a create write a record the new one
/// names, in a field others read through a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Plain,
    /// `line.share`, its amount over its order's total: the new line's own order.
    Share,
    /// `order.credit`, its customer's `balance`, the sum of the customer's order totals.
    Credit,
    /// `invoice.open`, its order's total: a third model reads what a new line changes.
    Invoice,
    /// `line.rate` from its order's terms (`lineRate`), which no create writes.
    Rate,
    /// `line.order_day`, its order's `quoted_on`, where a confirm numbers the order and fills that date.
    Dated,
    /// `line.grouped`, whether its product has a `second` category: the reference itself, nothing behind it.
    Grouped,
}

fn model<'m>(sales: &'m mut Json, id: &str) -> Result<&'m mut Vec<Json>> {
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == id))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or_else(|| format!("no {id}").into())
}

fn decimal(name: &str, stable: u32, scale: u32) -> Json {
    json!({"name": name, "stable_id": stable, "label": name, "help": "A figure",
           "type": {"kind": "decimal", "precision": 16, "scale": scale}})
}

fn computed(mut field: Json, function: &str, depends: &[&str]) -> Json {
    field["readonly"] = json!(true);
    field["compute"] = json!({"function": function, "depends": depends, "store": true});
    field
}

fn reference(name: &str, stable: u32, target: &str) -> Json {
    json!({"name": name, "stable_id": stable, "label": name, "help": "Another record",
           "type": {"kind": "ref", "target": target, "on_delete": "set_null"}})
}

fn named(id: &str, stable: u32, fields: &[Json]) -> Json {
    let mut all = vec![
        json!({"name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
                        "type": {"kind": "string", "max": 40}, "required": true, "pii": false}),
    ];
    all.extend(fields.iter().cloned());
    json!({"id": id, "stable_id": stable, "label": "Record", "help": "A record", "fields": all})
}

/// The sales manifest with the fields of the file's comment and those of `shape`.
fn with_values(sales: &mut Json, shape: Shape) -> Result {
    line_values(sales, shape)?;
    order_values(sales, shape)?;
    checks_and_actions(sales)?;
    named_models(sales, shape)?;
    contact_values(sales, shape)?;
    value_functions(sales)?;
    if shape == Shape::Dated {
        numbered_number(sales)?;
    }
    Ok(())
}

/// What a line stores from the records it names.
fn line_values(sales: &mut Json, shape: Shape) -> Result {
    let line = model(sales, "sales:order_line")?;
    line.extend([
        reference("product", 20, "sales:product"),
        computed(
            decimal("cost", 21, 2),
            "costOf",
            &["quantity", "product.price"],
        ),
        computed(
            decimal("duty", 22, 2),
            "dutyOf",
            &["quantity", "product.category.rate"],
        ),
        json!({"name": "also", "stable_id": 23, "label": "Also", "help": "More products",
               "type": {"kind": "ref_many", "target": "sales:product"}}),
        computed(decimal("also_cost", 24, 2), "alsoCost", &["also.price"]),
        computed(
            reference("named", 25, "sales:product"),
            "namedProduct",
            &["order.terms"],
        ),
        computed(decimal("named_cost", 26, 2), "namedCost", &["named.price"]),
    ]);
    match shape {
        Shape::Share => line.push(computed(
            decimal("share", 27, 4),
            "amountShare",
            &["amount", "order.total"],
        )),
        Shape::Rate => {
            let depends = ["order.currency", "order.terms"];
            let mut currency = reference("currency", 28, "base:currency");
            currency["type"]
                .as_object_mut()
                .ok_or("no type")?
                .remove("on_delete");
            line.extend([
                computed(currency, "lineRate", &depends),
                computed(decimal("rate", 29, 2), "lineRate", &depends),
            ]);
        }
        Shape::Dated => line.push(computed(
            json!({"name": "order_day", "stable_id": 30, "label": "Order day",
                   "help": "When its order was quoted", "type": {"kind": "date"}, "pii": false}),
            "orderDay",
            &["order.quoted_on"],
        )),
        Shape::Grouped => line.push(computed(
            json!({"name": "grouped", "stable_id": 31, "label": "Grouped",
                   "help": "1 when its product has a second category", "type": {"kind": "int"}}),
            "groupedOf",
            &["product.second"],
        )),
        Shape::Plain | Shape::Credit | Shape::Invoice => {}
    }
    Ok(())
}

/// What an order sums of its lines, counts of its customer's people and reads of its customer.
fn order_values(sales: &mut Json, shape: Shape) -> Result {
    let order = model(sales, "sales:order")?;
    order.extend([
        computed(
            decimal("spent", 20, 2),
            "spentOn",
            &[
                "lines.cost",
                "lines.duty",
                "lines.also_cost",
                "lines.named_cost",
            ],
        ),
        computed(
            json!({"name": "crew", "stable_id": 21, "label": "Crew", "help": "The customer's people",
                   "type": {"kind": "int"}}),
            "crewOf",
            &["customer.people.name"],
        ),
    ]);
    if shape == Shape::Credit {
        order.push(computed(
            decimal("credit", 22, 2),
            "creditOf",
            &["customer.balance"],
        ));
    }
    Ok(())
}

/// The check of a line against its product, and actions that hold quotations, by what they say they write.
fn checks_and_actions(sales: &mut Json) -> Result {
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    for m in models.iter_mut() {
        if m["id"] == "sales:order_line" {
            m["constraints"].as_array_mut().ok_or("no constraints")?.push(
                json!({"kind": "logic", "name": "line_allowed", "function": "lineAllowed",
                       "depends": ["quantity", "product.most"], "message": "More than the product allows"}),
            );
        }
        if m["id"] == "sales:order" {
            let draft = json!(["state", "=", "draft"]);
            let held = |name: &str, writes: Option<&[&str]>| {
                let mut action = json!({
                    "name": name, "label": name, "help": "Applies the write set it is given to quotations",
                    "function": "runOps", "ai": "never", "records": "many", "roles": ["sales:manager"],
                    "when": draft, "reads": ["state"],
                    "params": [{"name": "ops", "label": "Ops", "help": "The write set as JSON text",
                                "type": {"kind": "text"}, "required": true, "pii": false}],
                });
                if let Some(writes) = writes {
                    action["writes"] = json!(writes);
                }
                action
            };
            m["actions"].as_array_mut().ok_or("no actions")?.extend([
                held("held_any", None),
                held("held_terms", Some(&["terms"])),
                held("held_reason", Some(&["cancel_reason"])),
                held("held_state", Some(&["state"])),
            ]);
        }
    }
    Ok(())
}

/// The products and their categories, and the invoices of [`Shape::Invoice`], all a manager's.
fn named_models(sales: &mut Json, shape: Shape) -> Result {
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    models.extend([
        named("sales:category", 60, &[decimal("rate", 2, 2)]),
        named(
            "sales:product",
            61,
            &[
                decimal("price", 2, 2),
                decimal("most", 3, 2),
                reference("category", 4, "sales:category"),
            ],
        ),
    ]);
    if shape == Shape::Grouped {
        let second = reference("second", 5, "sales:category");
        model(sales, "sales:product")?.push(second);
    }
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    let mut accessible = vec!["sales:category", "sales:product"];
    if shape == Shape::Invoice {
        models.push(named(
            "sales:invoice",
            62,
            &[
                reference("order", 2, "sales:order"),
                computed(decimal("open", 3, 2), "openOf", &["order.total"]),
            ],
        ));
        accessible.push("sales:invoice");
    }
    let access = sales["access"].as_array_mut().ok_or("no access")?;
    for m in accessible {
        access.push(
            json!({"role": "sales:manager", "model": m, "read": true, "create": true,
                           "update": true, "delete": true}),
        );
    }
    Ok(())
}

/// What a contact sums of its orders and their lines.
fn contact_values(sales: &mut Json, shape: Shape) -> Result {
    let contact = sales["extensions"]
        .as_array_mut()
        .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
        .and_then(|e| e["fields"].as_array_mut())
        .ok_or("no contact extension")?;
    contact.extend([
        computed(decimal("owed", 20, 2), "owedBy", &["orders.spent"]),
        computed(
            decimal("volume", 21, 2),
            "volumeOf",
            &["orders.lines.amount"],
        ),
    ]);
    if shape == Shape::Credit {
        contact.push(computed(
            decimal("balance", 22, 2),
            "balance",
            &["orders.total", "orders.currency"],
        ));
    }
    Ok(())
}

/// The functions of all of them, in the sorted list of exports.
fn value_functions(sales: &mut Json) -> Result {
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend(
        [
            "alsoCost",
            "amountShare",
            "balance",
            "costOf",
            "creditOf",
            "crewOf",
            "dutyOf",
            "groupedOf",
            "lineAllowed",
            "lineRate",
            "namedCost",
            "namedProduct",
            "openOf",
            "orderDay",
            "owedBy",
            "spentOn",
            "volumeOf",
        ]
        .map(|f| json!(f)),
    );
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The shop of `shape`, with a delete rule on the lines when `rule` names its filter. Category 1 has the
/// rate 2, category 2 the rate 3; product 1 costs 5 in category 1, product 2 costs 7 in category 2, both
/// allow 10. Order 1 holds line 1 (1 of product 1), order 2 lines 2 and 3 (1 and 2 of product 2), order 3
/// nothing; all are Mia's quotations of customer 1, who has one person.
async fn priced(shape: Shape, rule: Option<&Json>) -> Result<Server> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
        with_values(sales, shape)?;
        if let Some(filter) = rule {
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "lines_deleted", "model": "sales:order_line", "filter": filter,
                    "ops": { "delete": true },
                }));
        }
        Ok(())
    })
    .await?;
    let a = s.acme.0;
    let shaped = match shape {
        Shape::Plain => String::new(),
        Shape::Share => "UPDATE sales_order_line SET share = 1 WHERE id = 1; \
                         UPDATE sales_order_line SET share = 0.3333 WHERE id = 2; \
                         UPDATE sales_order_line SET share = 0.6667 WHERE id = 3;"
            .to_owned(),
        Shape::Credit => "UPDATE contacts_contact SET balance = 4 WHERE id = 1; \
                          UPDATE sales_order SET credit = 4;"
            .to_owned(),
        Shape::Invoice => format!(
            "INSERT INTO sales_invoice (tenant_id, name, \"order\", open) VALUES ({a}, 'I1', 1, 1);"
        ),
        Shape::Rate => "UPDATE sales_order_line SET currency = 1, rate = 1;".to_owned(),
        // Quotations have neither a number nor a date yet.
        Shape::Dated => "UPDATE sales_order SET number = NULL;".to_owned(),
        // Product 1 in category 1, and in category 2 as its second.
        Shape::Grouped => "UPDATE sales_product SET second = 2 WHERE id = 1; \
                           UPDATE sales_order_line SET grouped = (id = 1)::int;"
            .to_owned(),
    };
    s.owner(&format!(
        "INSERT INTO contacts_contact (tenant_id, name, owner, parent) VALUES ({a}, 'Person', 1, 1);
         INSERT INTO sales_category (tenant_id, name, rate) VALUES ({a}, 'First', 2), ({a}, 'Second', 3);
         INSERT INTO sales_product (tenant_id, name, price, most, category)
           VALUES ({a}, 'First', 5, 10, 1), ({a}, 'Second', 7, 10, 2);
         INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, total, spent, crew)
           VALUES ({a}, 'V1', 1, 1, 3, 'draft', 1, 7, 1), ({a}, 'V2', 1, 1, 3, 'draft', 3, 30, 1),
           ({a}, 'V3', 1, 1, 3, 'draft', 0, 0, 1);
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount, product,
             cost, duty, also_cost, named_cost)
           VALUES ({a}, 1, 'A', 1, 1, 1, 1, 5, 2, 0, 0), ({a}, 2, 'B', 1, 1, 1, 2, 7, 3, 0, 0),
           ({a}, 2, 'C', 2, 1, 2, 2, 14, 6, 0, 0);
         UPDATE contacts_contact SET owed = 37, volume = 4 WHERE id = 1;
         {shaped}"
    ))
    .await?;
    right(&s, shape, "as arranged").await;
    Ok(s)
}

/// Checks every stored value of the shop against what its records hold now.
async fn right(s: &Server, shape: Shape, what: &str) {
    let mut checks = vec![
        (
            "a line's cost, duty, also_cost, named or named_cost",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_order o ON o.id = l.\"order\" \
             LEFT JOIN sales_product p ON p.id = l.product LEFT JOIN sales_category c ON c.id = p.category \
             LEFT JOIN sales_product n ON n.id = l.named \
             WHERE l.cost IS DISTINCT FROM coalesce(l.quantity * p.price, 0) \
             OR l.duty IS DISTINCT FROM coalesce(l.quantity * c.rate, 0) \
             OR l.also_cost IS DISTINCT FROM (SELECT coalesce(sum(q.price), 0) FROM sales_order_line__also k \
                 JOIN sales_product q ON q.id = k.target WHERE k.source = l.id) \
             OR l.named::text IS DISTINCT FROM o.terms AND (l.named IS NOT NULL OR o.terms ~ '^[0-9]+$') \
             OR l.named_cost IS DISTINCT FROM coalesce(n.price, 0))",
        ),
        (
            "an order's total, spent or crew",
            "NOT EXISTS (SELECT FROM sales_order o WHERE o.total IS DISTINCT FROM \
                 (SELECT coalesce(sum(amount), 0) FROM sales_order_line l WHERE l.\"order\" = o.id) \
             OR o.spent IS DISTINCT FROM (SELECT coalesce(sum(cost + duty + also_cost + named_cost), 0) \
                 FROM sales_order_line l WHERE l.\"order\" = o.id) \
             OR o.crew IS DISTINCT FROM (SELECT count(*) FROM contacts_contact p WHERE p.parent = o.customer))",
        ),
        (
            "a contact's owed or volume",
            "NOT EXISTS (SELECT FROM contacts_contact c WHERE coalesce(c.owed, 0) IS DISTINCT FROM \
                 (SELECT coalesce(sum(spent), 0) FROM sales_order o WHERE o.customer = c.id) \
             OR coalesce(c.volume, 0) IS DISTINCT FROM (SELECT coalesce(sum(l.amount), 0) FROM sales_order o \
                 JOIN sales_order_line l ON l.\"order\" = o.id WHERE o.customer = c.id))",
        ),
        (
            "a line of more than its product allows",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_product p ON p.id = l.product \
             WHERE l.quantity > p.most)",
        ),
    ];
    match shape {
        Shape::Plain => {}
        Shape::Share => checks.push((
            "a line's share",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_order o ON o.id = l.\"order\" \
             WHERE l.share IS DISTINCT FROM round(l.amount / nullif(o.total, 0), 4))",
        )),
        Shape::Credit => checks.push((
            "an order's credit",
            "NOT EXISTS (SELECT FROM sales_order o JOIN contacts_contact c ON c.id = o.customer \
             WHERE o.credit IS DISTINCT FROM c.balance OR c.balance IS DISTINCT FROM \
                 (SELECT sum(total) FROM sales_order x WHERE x.customer = c.id))",
        )),
        Shape::Invoice => checks.push((
            "an invoice's open",
            "NOT EXISTS (SELECT FROM sales_invoice i JOIN sales_order o ON o.id = i.\"order\" \
             WHERE i.open IS DISTINCT FROM o.total)",
        )),
        Shape::Rate => checks.push((
            "a line's currency or rate",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_order o ON o.id = l.\"order\" \
             WHERE l.currency IS DISTINCT FROM o.currency OR l.rate IS DISTINCT FROM 1)",
        )),
        Shape::Dated => checks.push((
            "a line's order_day",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_order o ON o.id = l.\"order\" \
             WHERE l.order_day IS DISTINCT FROM o.quoted_on)",
        )),
        Shape::Grouped => checks.push((
            "a line's grouped",
            "NOT EXISTS (SELECT FROM sales_order_line l JOIN sales_product p ON p.id = l.product \
             WHERE l.grouped IS DISTINCT FROM (p.second IS NOT NULL)::int)",
        )),
    }
    for (value, cond) in checks {
        assert!(
            common::settle::holds(s, cond).await,
            "{what}: {value} is wrong"
        );
    }
}

/// One request of a race.
#[derive(Debug, Clone)]
enum Write {
    /// `POST` of a record of the model.
    Create(&'static str, Json),
    /// `PATCH` of record `1` of the model, at the version it has when the request starts.
    Patch(&'static str, i64, Json),
    /// The action of `sales:order`, on the order, with a write set.
    Act(&'static str, i64, Json),
}

impl Write {
    /// A line of order 1 selling `quantity` of product 1.
    fn line(quantity: &str) -> Self {
        Self::Create(
            "sales:order_line",
            json!({"order": 1, "description": "New", "quantity": quantity, "price": "1", "product": 1}),
        )
    }

    /// The write set `ops`, run on order 3, which none of the races touches.
    fn set(ops: &Json) -> Self {
        Self::Act("run_ops", 3, ops.clone())
    }

    /// Product 1 costs 20 from now on.
    fn price() -> Self {
        Self::Patch("sales:product", 1, json!({"price": "20"}))
    }

    /// Category 1 has the rate 9 from now on.
    fn rate() -> Self {
        Self::Patch("sales:category", 1, json!({"rate": "9"}))
    }

    /// Its answer, as Mia.
    async fn send(&self, s: &Server) -> Result<(StatusCode, HeaderMap, Json)> {
        let (method, path, body) = match self {
            Self::Create(model, values) => (
                Method::POST,
                format!("/api/v1/models/{model}/records"),
                json!({ "values": values }),
            ),
            Self::Patch(model, id, values) => {
                let (status, now) = s.get(ACME, MIA, model, *id).await?;
                if status != StatusCode::OK {
                    return Err(format!("{model} {id}: {status} {now}").into());
                }
                let version = now["record"]["version"].clone();
                (
                    Method::PATCH,
                    format!("/api/v1/models/{model}/records/{id}"),
                    json!({ "version": version, "values": values }),
                )
            }
            Self::Act(name, id, ops) => (
                Method::POST,
                format!("/api/v1/models/sales:order/actions/{name}"),
                json!({ "ids": [id], "args": { "ops": ops.to_string() } }),
            ),
        };
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, ACME)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-test-user", MIA)
            .body(Body::from(body.to_string()))?;
        s.send(request).await
    }
}

/// Holds customer 1, whom every order's settle writes after it wrote the order: what runs first has
/// read, written and locked everything before it stops here. An order naming the customer passes.
const AT_THE_CUSTOMER: &str = "SELECT id FROM contacts_contact WHERE id = 1 FOR NO KEY UPDATE";

/// Holds line 1, the one line of product 1: a change of the product or its category stops here after it
/// looked for the lines it changes and before it recomputes them.
const AT_LINE_1: &str = "SELECT id FROM sales_order_line WHERE id = 1 FOR UPDATE";

/// Holds order 1 so that lines may still name it, but nothing writes it.
const AT_ORDER_1: &str = "SELECT id FROM sales_order WHERE id = 1 FOR NO KEY UPDATE";

/// How many sessions of this test's database wait for a row another transaction holds: the first waits
/// for the transaction, those behind it for the row (`tuple`).
async fn waiting(s: &Server, sessions: u32) -> bool {
    s.owner(&format!(
        "DO $zn$ BEGIN IF (SELECT count(DISTINCT l.pid) FROM pg_locks l JOIN pg_stat_activity a \
         ON a.pid = l.pid WHERE NOT l.granted AND l.locktype IN ('transactionid', 'tuple') \
         AND a.datname = current_database()) < {sessions} \
         THEN RAISE EXCEPTION 'fewer wait'; END IF; END $zn$"
    ))
    .await
    .is_ok()
}

/// Looks until `sessions` wait or `done`: `false` when neither comes. A count of looks, not a clock.
async fn until_waiting(s: &Server, sessions: u32, done: &AtomicBool) -> bool {
    for _ in 0..2_000 {
        if done.load(Ordering::Relaxed) || waiting(s, sessions).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// What the two requests of a race answered, and the deadlocks Postgres ended meanwhile.
struct Raced {
    first: (StatusCode, Json),
    second: (StatusCode, Json),
    deadlocks: u64,
}

/// Runs `first` until it waits for what `gate` holds, then `second` until it waits too or is done, then
/// lets go and waits for both.
async fn race(s: &Server, gate: &str, first: &Write, second: &Write) -> Result<Raced> {
    let before = s.state.db().lanes().write.deadlocks;
    let holder = Admin::connect(s.db.owner_url()).await?;
    holder.script(&format!("BEGIN; {gate}")).await?;
    let (first_done, second_done) = (AtomicBool::new(false), AtomicBool::new(false));
    let marked = async |write: &Write, done: &AtomicBool| {
        let answer = write.send(s).await;
        done.store(true, Ordering::Relaxed);
        answer.map(|(status, _, body)| (status, body))
    };
    let after = async {
        let stopped = until_waiting(s, 1, &first_done).await;
        if !stopped || first_done.load(Ordering::Relaxed) {
            return Err(format!("{first:?} never waited at {gate}").into());
        }
        marked(second, &second_done).await
    };
    let release = async {
        let stopped = until_waiting(s, 1, &first_done).await
            && !first_done.load(Ordering::Relaxed)
            && until_waiting(s, 2, &second_done).await;
        holder.script("COMMIT").await?;
        Ok::<bool, Box<dyn std::error::Error>>(stopped)
    };
    let (one, two, stopped) = tokio::join!(marked(first, &first_done), after, release);
    let (one, two) = (one?, two?);
    if !stopped? {
        return Err(format!("{second:?} neither waited nor ended").into());
    }
    Ok(Raced {
        first: one,
        second: two,
        deadlocks: s.state.db().lanes().write.deadlocks - before,
    })
}

/// Races `write` against `change` in both orders, each in a shop of its own: both are answered as they
/// would be alone, no deadlock is ended, and every stored value is right after.
async fn both_orders(
    write: &Write,
    change: &Write,
    gates: (&str, &str),
    rule: Option<&Json>,
) -> Result {
    both_orders_in(Shape::Plain, write, change, gates, rule).await
}

/// [`both_orders`] in shops of `shape`.
async fn both_orders_in(
    shape: Shape,
    write: &Write,
    change: &Write,
    gates: (&str, &str),
    rule: Option<&Json>,
) -> Result {
    let ok = |w: &Write| match w {
        Write::Create(..) => StatusCode::CREATED,
        _ => StatusCode::OK,
    };
    for (gate, first, second) in [(gates.0, write, change), (gates.1, change, write)] {
        let what = format!("{first:?}, then {second:?}");
        let s = priced(shape, rule).await?;
        let raced = race(&s, gate, first, second).await?;
        assert_eq!(raced.first.0, ok(first), "{what}: {}", raced.first.1);
        assert_eq!(raced.second.0, ok(second), "{what}: {}", raced.second.1);
        assert_eq!(raced.deadlocks, 0, "{what}");
        right(&s, shape, &what).await;
    }
    Ok(())
}

// ── One reference ──

#[test]
fn a_line_created_beside_a_price_change_costs_the_new_price() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        both_orders(&Write::line("2"), &Write::price(), gates, None).await
    })?
}

/// A line that moves to the product by its own `PATCH`, by a run of a write set and before another op of
/// one whose rule settles in the middle. None locks the product itself: the key check of its `UPDATE`
/// does, and what reads the product is a later statement.
#[test]
fn a_line_moved_beside_a_price_change_costs_the_new_price() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let to_1 = |id: i64| {
            json!({"op": "update", "model": "sales:order_line", "id": id.to_string(),
                   "values": {"product": "1"}})
        };
        let single = Write::Patch("sales:order_line", 2, json!({"product": 1}));
        both_orders(&single, &Write::price(), gates, None).await?;
        let run = Write::set(&json!([to_1(2), to_1(3)]));
        both_orders(&run, &Write::price(), gates, None).await?;
        let middle = Write::set(&json!([
            to_1(2),
            {"op": "delete", "model": "sales:order_line", "id": "3"},
        ]));
        let spent = json!(["order.spent", ">", "0"]);
        both_orders(&middle, &Write::price(), gates, Some(&spent)).await
    })?
}

#[test]
fn a_product_linked_beside_its_price_change_counts_at_the_new_price() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let link = Write::Patch("sales:order_line", 2, json!({"also": [1]}));
        both_orders(&link, &Write::price(), gates, None).await
    })?
}

/// The settle points the lines of order 2 at the product, and the group reading through that reference
/// runs after it.
#[test]
fn a_computed_reference_set_beside_a_price_change_reads_the_new_price() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let terms = Write::Patch("sales:order", 2, json!({"terms": "1"}));
        both_orders(&terms, &Write::price(), gates, None).await
    })?
}

/// A logic check that reads through the reference: the one that comes second is refused, never both
/// written.
#[test]
fn a_line_and_a_lower_limit_of_its_product_are_not_both_written() -> Result {
    zn_sql::block_on(async {
        let line = Write::line("2");
        let limit = Write::Patch("sales:product", 1, json!({"most": "1"}));
        for (gate, first, second) in [(AT_THE_CUSTOMER, &line, &limit), (AT_LINE_1, &limit, &line)]
        {
            let what = format!("{first:?}, then {second:?}");
            let s = priced(Shape::Plain, None).await?;
            let raced = race(&s, gate, first, second).await?;
            assert!(raced.first.0.is_success(), "{what}: {}", raced.first.1);
            assert_eq!(
                (raced.second.0, raced.second.1["code"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("ZN-H422")),
                "{what}: {}",
                raced.second.1
            );
            right(&s, Shape::Plain, &what).await;
        }
        Ok(())
    })?
}

// ── Two references, and a reference to what hangs from a record ──

/// The rate is two references away. A change of it locks the products it steps back from before it looks
/// for their lines, so it waits for the open line.
#[test]
fn a_line_created_beside_a_rate_change_two_references_away_is_right() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        both_orders(&Write::line("2"), &Write::rate(), gates, None).await
    })?
}

#[test]
fn a_line_created_while_its_product_changes_category_is_right() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let moved = Write::Patch("sales:product", 1, json!({"category": 2}));
        both_orders(&Write::line("2"), &moved, gates, None).await
    })?
}

/// Product 2 joins category 1 while the rate of that category changes: the key check of the one and the
/// lock of the other meet on the category.
#[test]
fn a_product_joining_a_category_whose_rate_changes_is_right() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let joins = Write::Patch("sales:product", 2, json!({"category": 1}));
        both_orders(&joins, &Write::rate(), gates, None).await
    })?
}

/// An order counts its customer's people and reads no column of the customer: it locks the customer
/// before it reads the people, and a new person locks the customer before it looks for the orders.
#[test]
fn an_order_created_beside_a_new_person_of_its_customer_counts_them() -> Result {
    zn_sql::block_on(async {
        let order = Write::Create(
            "sales:order",
            json!({"number": "V4", "customer": 1, "currency": 1, "salesperson": 3}),
        );
        let person = Write::Create("contacts:contact", json!({"name": "New", "parent": 1}));
        both_orders(&order, &person, (AT_THE_CUSTOMER, AT_ORDER_1), None).await
    })?
}

// ── Creates whose settle writes the record they name ──

/// Two creates under one record that both write it after they named it. They queue at it from the start,
/// so neither holds a share the other waits for.
#[test]
fn two_creates_under_one_record_both_end() -> Result {
    zn_sql::block_on(async {
        let line = Write::line("2");
        let order = |number: &str| {
            Write::Create(
                "sales:order",
                json!({"number": number, "customer": 1, "currency": 1, "salesperson": 3}),
            )
        };
        let (one, two) = (order("V4"), order("V5"));
        for (shape, gate, first, second) in [
            (Shape::Share, AT_ORDER_1, &line, &line),
            (Shape::Credit, AT_THE_CUSTOMER, &one, &two),
            (Shape::Invoice, AT_ORDER_1, &line, &line),
            // The order is read, never written through what a line reads: the weak lock is enough.
            (Shape::Rate, AT_ORDER_1, &line, &line),
            (Shape::Plain, AT_ORDER_1, &line, &line),
        ] {
            let s = priced(shape, None).await?;
            let raced = race(&s, gate, first, second).await?;
            for (status, body) in [&raced.first, &raced.second] {
                assert_eq!(*status, StatusCode::CREATED, "{shape:?}: {body}");
            }
            assert_eq!(raced.deadlocks, 0, "{shape:?}");
            right(&s, shape, &format!("{shape:?}")).await;
        }
        Ok(())
    })?
}

/// Rule 17: a create whose settle writes the record it names in a field read through a reference locks
/// the records it names first, in one round trip of their own: a statement per model named. Every other
/// create sends what it sent, and the lock of a record named only for what hangs from it is one read.
#[test]
fn only_a_create_that_writes_what_it_names_pays_for_its_first_lock() -> Result {
    zn_sql::block_on(async {
        let sent = async |shape: Shape, write: &Write| -> Result<Counts> {
            let s = priced(shape, None).await?;
            // The caches warm.
            write.send(&s).await?;
            let (answer, sent) = measure(write.send(&s)).await;
            let (status, _, body) = answer?;
            assert_eq!(status, StatusCode::CREATED, "{shape:?}: {body}");
            Ok(sent)
        };
        // Order 2 has no invoice, so nothing is computed again for one.
        let line = Write::Create(
            "sales:order_line",
            json!({"order": 2, "description": "New", "quantity": "2", "price": "1", "product": 1}),
        );
        let plain = sent(Shape::Plain, &line).await?;
        let invoiced = sent(Shape::Invoice, &line).await?;
        // The order's lock and the product's share together, and later the look for the invoices, which
        // is sent with or without the lock.
        assert_eq!(
            (invoiced.statements, invoiced.round_trips),
            (plain.statements + 3, plain.round_trips + 2),
            "{invoiced} against {plain}"
        );
        Ok(())
    })?
}

// ── An action that holds its records ──

/// An action with a `when` holds order 1 from its load on. It takes the order as its writes will want it,
/// so a line created meanwhile waits before it shares the order, not after. Declared writes that no one
/// reads through a reference keep the weaker lock, and the two queue at the settle.
#[test]
fn an_action_holding_an_order_beside_a_new_line_of_it_does_not_deadlock() -> Result {
    zn_sql::block_on(async {
        for (action, field) in [
            ("held_any", "terms"),
            ("held_terms", "terms"),
            ("held_reason", "cancel_reason"),
        ] {
            let s = priced(Shape::Plain, None).await?;
            let mut change =
                json!({"op": "update", "model": "sales:order", "id": "1", "values": {}});
            change["values"][field] = json!("Soon");
            // It stops at line 3 with order 1 held and not yet written.
            let ops = json!([
                {"op": "update", "model": "sales:order_line", "id": "3", "values": {"description": "C3"}},
                change,
            ]);
            let gate = "SELECT id FROM sales_order_line WHERE id = 3 FOR UPDATE";
            let act = Write::Act(action, 1, ops);
            let raced = race(&s, gate, &act, &Write::line("2")).await?;
            assert_eq!(raced.first.0, StatusCode::OK, "{action}: {}", raced.first.1);
            assert_eq!(
                raced.second.0,
                StatusCode::CREATED,
                "{action}: {}",
                raced.second.1
            );
            assert_eq!(raced.deadlocks, 0, "{action}");
            right(&s, Shape::Plain, action).await;
        }
        Ok(())
    })?
}

// ── The middle row of a path that moves ──

/// A contact's `volume` sums the lines of its orders. Another session moves order 1 from customer 1 to
/// customer 2 while a line of it is edited or deleted: the write holds the order before it reads whose it
/// is, so it finds customer 2, who has counted the line as it was.
#[test]
fn a_line_written_while_its_order_moves_to_another_customer_leaves_both_right() -> Result {
    zn_sql::block_on(async {
        let moves = "BEGIN; UPDATE sales_order SET customer = 2, crew = 0 WHERE id = 1; \
            UPDATE contacts_contact SET volume = 3, owed = 30 WHERE id = 1; \
            UPDATE contacts_contact SET volume = 1, owed = 7 WHERE id = 2";
        for delete in [false, true] {
            let s = priced(Shape::Plain, None).await?;
            let edit = Write::Patch("sales:order_line", 1, json!({"price": "6"}));
            let answer = behind(&s, moves, async {
                if delete {
                    s.delete(ACME, MIA, "sales:order_line", 1).await
                } else {
                    edit.send(&s).await.map(|(status, _, body)| (status, body))
                }
            })
            .await?;
            assert!(answer.0.is_success(), "delete {delete}: {}", answer.1);
            right(&s, Shape::Plain, &format!("delete {delete}")).await;
        }
        Ok(())
    })?
}

/// Runs `write` while another session holds what `held` (after its `BEGIN`) changed, and commits that
/// session once the write waits for a row.
async fn behind<T>(s: &Server, held: &str, write: impl Future<Output = Result<T>>) -> Result<T> {
    let other = Admin::connect(s.db.owner_url()).await?;
    other.script(held).await?;
    let ended = AtomicBool::new(false);
    let (answer, waited) = tokio::join!(
        async {
            let answer = write.await;
            ended.store(true, Ordering::Relaxed);
            answer
        },
        async {
            let waited = until_waiting(s, 1, &ended).await && !ended.load(Ordering::Relaxed);
            other.script("COMMIT").await?;
            Ok::<bool, Box<dyn std::error::Error>>(waited)
        }
    );
    let answer = answer?;
    if waited? {
        Ok(answer)
    } else {
        Err("the write never waited".into())
    }
}

// ── A record a job takes while a create waits for it ──

/// Product 1 is the default of a new line here. While the create waits for it, a delete job takes it: the
/// probe of the waiting read is from before the wait, so the insert's own guard, a later statement,
/// refuses the line as one naming no record.
#[test]
fn a_create_that_waited_for_a_record_a_job_took_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            with_values(sales, Shape::Plain)?;
            let order = model(sales, "sales:order")?;
            let customer = order
                .iter_mut()
                .find(|f| f["name"] == "customer")
                .ok_or("no customer")?;
            customer["default_function"] = json!("hiddenCustomer");
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!("hiddenCustomer"));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            Ok(())
        })
        .await?;
        let a = s.acme.0;
        let edges = "0".repeat(64);
        let takes = format!(
            "BEGIN; SELECT set_config('zn.tenant_id', '{a}', true); \
             SELECT id FROM contacts_contact WHERE id = 4 FOR UPDATE; \
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges) \
                 VALUES ({a}, 'contacts_contact', 'deleting', '\\x{edges}'::bytea) RETURNING id) \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
                 VALUES ({a}, 'contacts_contact', 4, (SELECT id FROM job))"
        );
        let order = Write::Create(
            "sales:order",
            json!({"number": "V1", "currency": 1, "salesperson": 3}),
        );
        let (status, _, body) = behind(&s, &takes, order.send(&s)).await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let none = "(SELECT count(*) = 0 FROM sales_order)";
        assert!(common::settle::holds(&s, none).await, "nothing written");
        Ok(())
    })?
}

/// A line that moves steps back over its old order to the customer. It holds the line before that order,
/// as a delete and a run of the line do: each of them waits for it at the line, holding nothing.
#[test]
fn a_single_edit_takes_its_row_before_the_middle_row() -> Result {
    zn_sql::block_on(async {
        let moved = Write::Patch("sales:order_line", 1, json!({"order": 2}));
        let gone = json!([{"op": "delete", "model": "sales:order_line", "id": "1"}]);
        let priced_at_6 = |id: &str| json!({"op": "update", "model": "sales:order_line", "id": id, "values": {"price": "6"}});
        let run = json!([priced_at_6("1"), priced_at_6("2")]);
        for ops in [gone, run] {
            let s = priced(Shape::Plain, None).await?;
            let raced = race(&s, AT_ORDER_1, &moved, &Write::set(&ops)).await?;
            assert_eq!(raced.first.0, StatusCode::OK, "{ops}: {}", raced.first.1);
            assert_eq!(raced.second.0, StatusCode::OK, "{ops}: {}", raced.second.1);
            assert_eq!(raced.deadlocks, 0, "{ops}");
            right(&s, Shape::Plain, &ops.to_string()).await;
        }
        Ok(())
    })?
}

// ── Known deadlocks: one of the two is refused and may try again ──

/// Runs `write` against a session that holds what `holds` took and, once the write waits for it, wants
/// what the write holds (`wants`). The session never gives way, so the write is refused.
async fn refused(s: &Server, holds: &str, wants: &str, write: &Write) -> Result {
    let other = Admin::connect(s.db.owner_url()).await?;
    other
        .script(&format!("SET deadlock_timeout = '60s'; BEGIN; {holds}"))
        .await?;
    let ended = AtomicBool::new(false);
    let (answer, waited) = tokio::join!(
        async {
            let answer = write.send(s).await;
            ended.store(true, Ordering::Relaxed);
            answer
        },
        async {
            let waited = until_waiting(s, 1, &ended).await && !ended.load(Ordering::Relaxed);
            other.script(&format!("{wants}; COMMIT")).await?;
            Ok::<bool, Box<dyn std::error::Error>>(waited)
        }
    );
    assert!(waited?, "{write:?} waits");
    let (status, headers, body) = answer?;
    assert_eq!(status, StatusCode::CONFLICT, "{write:?}: {body}");
    assert_eq!(body["code"], "ZN-H454", "{write:?}: {body}");
    let after = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok());
    assert_eq!(after, Some("1"), "{write:?}");
    Ok(())
}

/// Accepted (decisions 2.2): a set that deletes a line of a product and then creates one holds the line
/// and wants the product, and the product's price change the other way round.
#[test]
fn a_create_after_a_delete_in_one_set_can_lose_to_a_price_change() -> Result {
    zn_sql::block_on(async {
        let s = priced(Shape::Plain, None).await?;
        let set = Write::set(&json!([
            {"op": "delete", "model": "sales:order_line", "id": "1"},
            {"op": "create", "model": "sales:order_line", "values":
                {"order": "2", "description": "New", "quantity": "2", "price": "1", "product": "1"}},
        ]));
        refused(
            &s,
            "SELECT id FROM sales_product WHERE id = 1 FOR UPDATE",
            "SELECT id FROM sales_order_line WHERE id = 1 FOR NO KEY UPDATE",
            &set,
        )
        .await?;
        right(&s, Shape::Plain, "nothing written").await;
        let kept = "(SELECT count(*) = 3 FROM sales_order_line)";
        assert!(common::settle::holds(&s, kept).await, "nothing written");
        Ok(())
    })?
}

/// Accepted (decisions 2.2): two lines moved into one order whose total its lines read. Each shares the
/// order by its key check and then wants it alone.
#[test]
fn two_moves_into_one_order_its_lines_read_can_deadlock() -> Result {
    zn_sql::block_on(async {
        let s = priced(Shape::Share, None).await?;
        let moved = Write::Patch("sales:order_line", 2, json!({"order": 1}));
        refused(
            &s,
            "UPDATE sales_order_line SET \"order\" = 1 WHERE id = 3",
            "SELECT id FROM sales_order WHERE id = 1 FOR UPDATE; ROLLBACK; BEGIN",
            &moved,
        )
        .await?;
        right(&s, Shape::Share, "nothing written").await;
        Ok(())
    })?
}

/// Accepted until a write set walks back once, at its settle (decisions 2.2, #1025): ops that form no run go
/// one at a time, and each holds the order its line leaves. A set over lines 2 and 3 holds order 2 when it
/// wants line 3; an edit of line 3 that wants order 2 holds the line.
#[test]
fn a_set_of_two_lines_can_lose_to_an_edit_of_the_second() -> Result {
    zn_sql::block_on(async {
        let s = priced(Shape::Plain, None).await?;
        let set = Write::set(&json!([
            {"op": "update", "model": "sales:order_line", "id": "2", "values": {"order": "1"}},
            {"op": "update", "model": "sales:order_line", "id": "3", "values": {"description": "C3"}},
        ]));
        refused(
            &s,
            "SELECT id FROM sales_order_line WHERE id = 3 FOR NO KEY UPDATE",
            "SELECT id FROM sales_order WHERE id = 2 FOR NO KEY UPDATE",
            &set,
        )
        .await?;
        right(&s, Shape::Plain, "nothing written").await;
        let kept = "(SELECT \"order\" = 2 FROM sales_order_line WHERE id = 2)";
        assert!(common::settle::holds(&s, kept).await, "nothing written");
        Ok(())
    })?
}

/// Accepted until then too: two sets over lines of orders 1 and 2, in the other order each. Each holds the
/// order its first line leaves and wants the other's.
#[test]
fn two_sets_whose_orders_cross_can_deadlock() -> Result {
    zn_sql::block_on(async {
        let s = priced(Shape::Plain, None).await?;
        let set = Write::set(&json!([
            {"op": "update", "model": "sales:order_line", "id": "1", "values": {"order": "3"}},
            {"op": "update", "model": "sales:order_line", "id": "2",
             "values": {"order": "3", "description": "B2"}},
        ]));
        refused(
            &s,
            "SELECT id FROM sales_order WHERE id = 2 FOR NO KEY UPDATE",
            "SELECT id FROM sales_order WHERE id = 1 FOR NO KEY UPDATE",
            &set,
        )
        .await?;
        right(&s, Shape::Plain, "nothing written").await;
        let kept = "(SELECT \"order\" = 1 FROM sales_order_line WHERE id = 1)";
        assert!(common::settle::holds(&s, kept).await, "nothing written");
        Ok(())
    })?
}

// ── Changes that go as a run, and a reference a delete empties ──

/// Two prices in one write set go as one run, whose read takes its rows without waiting: a product an open
/// line names is left out of it, and the ops then go one at a time and wait.
#[test]
fn a_line_created_beside_a_run_of_price_changes_costs_the_new_price() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let prices = Write::set(&json!([
            {"op": "update", "model": "sales:product", "id": "1", "values": {"price": "20"}},
            {"op": "update", "model": "sales:product", "id": "2", "values": {"price": "30"}},
        ]));
        both_orders(&Write::line("2"), &prices, gates, None).await
    })?
}

/// Category 1 goes and its products stay without one: the delete takes them alone as it steps back over
/// them from the category's rate to their lines.
#[test]
fn a_line_created_while_the_category_of_its_product_is_deleted_is_right() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let gone = json!([{"op": "delete", "model": "sales:category", "id": "1"}]);
        both_orders(&Write::line("2"), &Write::set(&gone), gates, None).await
    })?
}

/// Category 2 goes, which product 1 has as its second. Its lines read no more than that reference, so
/// nothing steps back over the product: the delete takes it alone because it empties what they read.
#[test]
fn a_line_created_while_the_second_category_of_its_product_is_deleted_is_right() -> Result {
    zn_sql::block_on(async {
        let gates = (AT_THE_CUSTOMER, AT_LINE_1);
        let gone = Write::set(&json!([{"op": "delete", "model": "sales:category", "id": "2"}]));
        both_orders_in(Shape::Grouped, &Write::line("2"), &gone, gates, None).await
    })?
}

// ── A series date the update fills itself ──

/// A confirm writes the order's state and nothing else, and the numbering fills its empty date (decisions
/// 7.17 part 2), which its lines read. Each way to confirm takes the order for that date too: alone, as a
/// run, and as an action that holds it from its load on.
#[test]
fn a_line_created_beside_a_confirm_that_fills_its_orders_date_has_that_date() -> Result {
    zn_sql::block_on(async {
        let confirm = |id: i64| {
            json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                   "values": {"state": "confirmed"}})
        };
        let single = Write::Patch("sales:order", 1, json!({"state": "confirmed"}));
        let run = Write::set(&json!([confirm(1), confirm(2)]));
        // It stops at line 3 with order 1 held and not yet written.
        let held = Write::Act(
            "held_state",
            1,
            json!([
                {"op": "update", "model": "sales:order_line", "id": "3", "values": {"description": "C3"}},
                confirm(1),
            ]),
        );
        let at_line_3 = "SELECT id FROM sales_order_line WHERE id = 3 FOR UPDATE";
        let line = Write::line("2");
        for (gate, first, second) in [
            (AT_LINE_1, &single, &line),
            (AT_THE_CUSTOMER, &line, &single),
            (AT_LINE_1, &run, &line),
            (AT_THE_CUSTOMER, &line, &run),
            (at_line_3, &held, &line),
            (AT_THE_CUSTOMER, &line, &held),
        ] {
            let what = format!("{first:?}, then {second:?}");
            let s = priced(Shape::Dated, None).await?;
            let raced = race(&s, gate, first, second).await?;
            assert!(raced.first.0.is_success(), "{what}: {}", raced.first.1);
            assert!(raced.second.0.is_success(), "{what}: {}", raced.second.1);
            assert_eq!(raced.deadlocks, 0, "{what}");
            right(&s, Shape::Dated, &what).await;
            let filled = "EXISTS (SELECT FROM sales_order WHERE id = 1 AND quoted_on IS NOT NULL \
                          AND number IS NOT NULL)";
            assert!(common::settle::holds(&s, filled).await, "{what}: no date");
        }
        Ok(())
    })?
}
