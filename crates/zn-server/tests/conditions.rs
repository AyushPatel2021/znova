//! What a condition means (docs/decisions.md section 4 "Filters", "Compiled semantics"; #989, #990),
//! against Postgres as `zn_app`:
//!
//! 1. the meaning vectors of `spec/vectors/conditions.json`: each filter and its `not`, judged on each
//!    row by the statement the caller checks run (`records::judge`);
//! 2. a caller's filter through a reference it may not read answers as through an empty one, and one
//!    on a related record's id means what the SDK says;
//! 3. what the meaning of an empty reference changes in a declared filter: a record rule lets the row
//!    in, an action's `when` offers it and a schedule's page visits it (`immutable_when` locks it:
//!    zn-engine `tests/golden.rs`, nothing in the server reads that capability yet);
//! 4. a whole number as its decimal text in a caller's filter and in an action's `open`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use axum::http::StatusCode;
use serde_json::{Map, Value as Json, json};
use zn_engine::compile::{Ctx, Date};
use zn_engine::filter::Filter;
use zn_jobs::{NewJob, Outcome, RunAs};

use common::jobs::{EXPIRE, add, order_state, quick, worker_of};
use common::shop::{ALICE, MIA, RICH, order, shop_patched};
use common::{ACME, Result, Server, err};

const VECTOR: &str = "sales:vector";
const ORDER: &str = "sales:order";
const CONTACT: &str = "contacts:contact";

// ── 1. the meaning vectors ──

fn vectors() -> Result<Json> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/conditions.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// The vectors' one model, as `sales:vector` of the fixture's sales manifest.
fn vector_model(sales: &mut Json) -> Result {
    let text = vectors()?["module"]["models"][0].to_string();
    let mut model: Json = serde_json::from_str(&text.replace("vectors:item", VECTOR))?;
    model["stable_id"] = json!(900);
    sales["models"]
        .as_array_mut()
        .ok_or("no models")?
        .push(model);
    Ok(())
}

/// The SQL that writes the vectors' rows with the ids `ids` gives their names.
fn rows_sql(tenant: i64, rows: &[Json], ids: &BTreeMap<String, i64>) -> Result<String> {
    let id = |name: &Json| -> Result<i64> {
        name.as_str()
            .and_then(|n| ids.get(n).copied())
            .ok_or_else(|| format!("no row named {name}").into())
    };
    let mut sql = String::new();
    for row in rows {
        let me = id(&row["name"])?;
        let mut columns = vec!["tenant_id".to_owned(), "id".to_owned()];
        let mut values = vec![tenant.to_string(), me.to_string()];
        let mut links = String::new();
        for (key, value) in row.as_object().ok_or("a row is an object")? {
            match key.as_str() {
                "tags" => {
                    for tag in value.as_array().ok_or("tags is a list")? {
                        writeln!(
                            links,
                            "INSERT INTO sales_vector__tags (tenant_id, source, target) \
                             VALUES ({tenant}, {me}, {});",
                            id(tag)?
                        )?;
                    }
                }
                "parent" | "other" => {
                    columns.push(format!("\"{key}\""));
                    values.push(id(value)?.to_string());
                }
                _ => {
                    let text = value.as_str().ok_or("a value is text")?;
                    columns.push(format!("\"{key}\""));
                    values.push(format!("'{text}'"));
                }
            }
        }
        writeln!(
            sql,
            "INSERT INTO sales_vector ({}) OVERRIDING SYSTEM VALUE VALUES ({}); {links}",
            columns.join(", "),
            values.join(", ")
        )?;
    }
    Ok(sql)
}

/// `filter` with every `{"$row": name}` replaced by that row's id.
fn with_ids(filter: &Json, ids: &BTreeMap<String, i64>) -> Result<Json> {
    Ok(match filter {
        Json::Array(items) => Json::Array(
            items
                .iter()
                .map(|i| with_ids(i, ids))
                .collect::<Result<_>>()?,
        ),
        Json::Object(map) => match map.get("$row") {
            Some(name) => {
                let name = name.as_str().ok_or("$row names a row")?;
                json!(ids.get(name).ok_or_else(|| format!("no row {name}"))?)
            }
            None => Json::Object(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), with_ids(v, ids)?)))
                    .collect::<Result<Map<_, _>>>()?,
            ),
        },
        other => other.clone(),
    })
}

/// The names of the rows `filter` matches.
async fn matched(
    s: &Server,
    ctx: &Ctx,
    filter: &Json,
    ids: &BTreeMap<String, i64>,
) -> Result<BTreeSet<String>> {
    let parsed: Filter = serde_json::from_value(filter.clone())?;
    let mut out = BTreeSet::new();
    for (name, id) in ids {
        let passes = zn_server::records::judge(&s.state, ctx, VECTOR, &parsed, *id)
            .await
            .map_err(|e| format!("{filter}: {e:?}"))?;
        if passes {
            out.insert(name.clone());
        }
    }
    Ok(out)
}

/// Every case matches exactly the rows it names, and its `not` exactly the others.
#[test]
fn every_condition_vector_matches_its_rows_and_its_not_the_others() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &vector_model).await?;
        let file = vectors()?;
        let rows = file["rows"].as_array().ok_or("no rows")?;
        let mut ids = BTreeMap::new();
        for (row, id) in rows.iter().zip(1_i64..) {
            ids.insert(row["name"].as_str().ok_or("a row's name")?.to_owned(), id);
        }
        assert_eq!(ids.len(), rows.len(), "two rows share a name");
        s.owner(&rows_sql(s.acme.0, rows, &ids)?).await?;
        let today = Date::new(2026, 12, 27).ok_or("a date")?;
        let ctx = Ctx::for_user(s.acme.0, 1, 1, vec![1], today, "Asia/Tokyo".to_owned())
            .ok_or("a user context")?;
        let cases = file["cases"].as_array().ok_or("no cases")?;
        assert!(!cases.is_empty(), "no cases");
        let mut wrong = Vec::new();
        for case in cases {
            let want: BTreeSet<String> = serde_json::from_value(case["matches"].clone())?;
            let others: BTreeSet<String> =
                ids.keys().filter(|n| !want.contains(*n)).cloned().collect();
            assert_eq!(want.len() + others.len(), ids.len(), "{}", case["name"]);
            let filter = with_ids(&case["filter"], &ids)?;
            let got = matched(&s, &ctx, &filter, &ids).await?;
            let not = matched(&s, &ctx, &json!({ "not": filter }), &ids).await?;
            if got != want || not != others {
                wrong.push(format!(
                    "{}: {filter} matched {got:?}, not {want:?}; its not matched {not:?}",
                    case["name"]
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        Ok(())
    })?
}

// ── 2. a caller's filter ──

/// `sales:order.origin`, an optional reference of an order to the order it came from.
fn origin(sales: &mut Json) -> Result {
    order_model(sales)?["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "origin", "stable_id": 90, "label": "Origin",
            "help": "The order this one came from",
            "type": { "kind": "ref", "target": ORDER, "on_delete": "set_null" },
        }));
    Ok(())
}

fn order_model(sales: &mut Json) -> Result<&mut Json> {
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == ORDER))
        .ok_or_else(|| "no sales:order".into())
}

/// The `field` of every record of `model` Alice's `filter` lists, in order.
async fn listed(s: &Server, model: &str, field: &str, filter: &Json) -> Result<Vec<String>> {
    let body = json!({ "filter": filter, "fields": [field], "order": [{ "field": field }] });
    let (status, answer) = s.post(ACME, ALICE, model, "search", &body).await?;
    if status != StatusCode::OK {
        return Err(format!("{filter}: {status} {answer}").into());
    }
    Ok(answer["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r[field].as_str().map(str::to_owned))
        .collect())
}

/// Three orders of Alice's, from an order she reads (`O1`), from one of Bob's she cannot read
/// (`O2`) and from none (`O3`): the last two answer alike, whatever the condition.
#[test]
fn a_reference_the_caller_cannot_read_answers_like_an_empty_one() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &origin).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state, terms)
             OVERRIDING SYSTEM VALUE VALUES
               ({t}, 101, 'A-seen', {RICH}, 1, 1, 'confirmed', 'Net 30'),
               ({t}, 102, 'A-bob', {RICH}, 1, 2, 'confirmed', 'Net 60');
             INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state, origin)
             OVERRIDING SYSTEM VALUE VALUES
               ({t}, 111, 'O1', {RICH}, 1, 1, 'draft', 101),
               ({t}, 112, 'O2', {RICH}, 1, 1, 'draft', 102),
               ({t}, 113, 'O3', {RICH}, 1, 1, 'draft', NULL)"
        ))
        .await?;
        let (status, _) = s.get(ACME, ALICE, ORDER, 102).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "Alice cannot read Bob's");
        let cases = [
            (json!(["origin.terms", "!=", "Net 30"]), vec!["O2", "O3"]),
            (
                json!(["origin.terms", "not_in", ["Net 30"]]),
                vec!["O2", "O3"],
            ),
            (json!(["origin.terms", "=", null]), vec!["O2", "O3"]),
            // Bob's terms, guessed right or wrong, are never told apart.
            (json!(["origin.terms", "=", "Net 60"]), vec![]),
            (
                json!(["origin.terms", "!=", "Net 60"]),
                vec!["O1", "O2", "O3"],
            ),
            (json!(["origin.terms", "!=", null]), vec!["O1"]),
            (json!(["origin.customer", "!=", RICH]), vec!["O2", "O3"]),
            (
                json!(["origin.customer.name", "!=", "Rich"]),
                vec!["O2", "O3"],
            ),
        ];
        for (filter, want) in cases {
            let own = json!({ "and": [["number", "starts_with", "O"], filter] });
            assert_eq!(listed(&s, ORDER, "number", &own).await?, want, "{filter}");
        }
        Ok(())
    })?
}

/// `tags.id` asks for some tag the filter holds on, `tags` for the whole set, among the tags Alice
/// reads (one is named `Secret`, and she reads the others).
#[test]
fn a_condition_on_a_related_records_id_means_what_the_sdk_says() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "open_tags", "model": "contacts:tag",
                    "filter": ["name", "!=", "Secret"], "ops": { "read": true },
                }));
            Ok(())
        })
        .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO contacts_tag (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES
               ({t}, 21, 'Open'), ({t}, 22, 'Other'), ({t}, 23, 'Secret');
             INSERT INTO contacts_contact (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES
               ({t}, 31, 'T-none'), ({t}, 32, 'T-secret'), ({t}, 33, 'T-open'),
               ({t}, 34, 'T-open-secret'), ({t}, 35, 'T-open-other');
             INSERT INTO contacts_contact__tags (tenant_id, source, target) VALUES
               ({t}, 32, 23), ({t}, 33, 21), ({t}, 34, 21), ({t}, 34, 23), ({t}, 35, 21), ({t}, 35, 22)"
        ))
        .await?;
        let cases = [
            (json!(["tags.id", "!=", 21]), vec!["T-open-other"]),
            (json!(["tags.id", "not_in", [21]]), vec!["T-open-other"]),
            (json!(["tags.id", "=", 23]), vec![]),
            (
                json!(["tags.id", "!=", null]),
                vec!["T-open", "T-open-other", "T-open-secret"],
            ),
            (json!(["tags.id", "=", null]), vec![]),
            (json!(["tags", "=", null]), vec!["T-none", "T-secret"]),
            (json!(["tags", "!=", 21]), vec!["T-none", "T-secret"]),
        ];
        for (filter, want) in cases {
            let own = json!({ "and": [["name", "starts_with", "T-"], filter] });
            assert_eq!(listed(&s, CONTACT, "name", &own).await?, want, "{filter}");
        }
        Ok(())
    })?
}

// ── 3. declared filters through an empty reference ──

/// An order that came from none is not "from a cancelled order": a restriction on that lets its
/// update through, an action offered on it runs, and a schedule visits it. An order from a cancelled
/// one stays out of all three.
#[test]
fn a_rule_a_when_and_a_schedule_take_a_record_with_an_empty_reference() -> Result {
    zn_sql::block_on(async {
        let live = json!(["origin.state", "!=", "cancelled"]);
        let s = shop_patched(zn_sql::db::LOCK_CAP, &move |sales| {
            origin(sales)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "live_origin", "model": ORDER, "filter": live, "ops": { "update": true },
                }));
            let action = order_model(sales)?["actions"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|a| a["name"] == "run_ops"))
                .ok_or("no run_ops")?;
            action["when"] = live.clone();
            let expire = sales["schedules"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|a| a["name"] == "expire_quotations"))
                .ok_or("no expire_quotations")?;
            expire["filter"] = json!({ "and": [["number", "starts_with", "O"], live] });
            Ok(())
        })
        .await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state, origin)
             OVERRIDING SYSTEM VALUE VALUES
               ({t}, 101, 'A1', {RICH}, 1, 1, 'cancelled', NULL),
               ({t}, 111, 'O1', {RICH}, 1, 1, 'draft', 101),
               ({t}, 112, 'O2', {RICH}, 1, 1, 'draft', NULL)"
        ))
        .await?;
        // The record rule.
        let values = json!({ "version": 1, "values": { "terms": "Net 30" } });
        let free = s.patch(ACME, MIA, ORDER, 112, &values).await?;
        assert_eq!(free.0, StatusCode::OK, "{}", free.1);
        let kept = s.patch(ACME, MIA, ORDER, 111, &values).await?;
        assert_eq!(err(&kept).1, "ZN-H406", "{}", kept.1);
        // The action's `when`.
        let run = |id: i64| json!({ "ids": [id], "args": { "ops": "[]" } });
        let offered = s
            .post(ACME, MIA, ORDER, "actions/run_ops", &run(112))
            .await?;
        assert_eq!(offered.0, StatusCode::OK, "{}", offered.1);
        let refused = s
            .post(ACME, MIA, ORDER, "actions/run_ops", &run(111))
            .await?;
        assert_eq!(err(&refused).1, "ZN-H427", "{}", refused.1);
        // The schedule.
        let worker = worker_of(&s, quick()).await?;
        let job = NewJob::new(EXPIRE, json!({}), RunAs::Role("sales:manager".into()));
        let id = add(&s, &job).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(id, Outcome::Done)]);
        assert_eq!(order_state(&s, s.acme, 112).await?, "cancelled");
        assert_eq!(order_state(&s, s.acme, 111).await?, "draft");
        Ok(())
    })?
}

// ── 4. a whole number as its decimal text ──

/// The text form of an id finds the record the number finds, in a caller's filter and in the filter
/// an action's answer opens; any other text is refused at its place.
#[test]
fn an_id_may_be_written_as_its_decimal_text() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            order_model(sales)?["actions"]
                .as_array_mut()
                .ok_or("no actions")?
                .push(json!({
                    "name": "open_set", "label": "Open set", "help": "Returns the set it is given",
                    "function": "openSet", "ai": "never", "records": "none", "roles": ["sales:user"],
                    "params": [
                        { "name": "set", "label": "Set", "help": "A write set as JSON",
                          "type": { "kind": "text" }, "required": true, "pii": false },
                    ],
                }));
            Ok(())
        })
        .await?;
        let id = s
            .create(ACME, ALICE, ORDER, &order("T1", RICH, &[("Pen", "1", "1")]))
            .await?;
        let rich = RICH.to_string();
        for filter in [
            json!(["id", "=", id.to_string()]),
            json!(["customer", "in", [rich]]),
            json!(["customer.id", "=", rich]),
            json!(["version", "<=", "9007199254740993"]),
        ] {
            assert_eq!(
                listed(&s, ORDER, "number", &filter).await?,
                ["T1"],
                "{filter}"
            );
        }
        for bad in ["01", "+1", " 1", "1.0", "-0", "9223372036854775808"] {
            let body = json!({ "filter": ["customer", "in", [rich, bad]] });
            let answer = s.post(ACME, ALICE, ORDER, "search", &body).await?;
            let (status, code, pointer) = err(&answer);
            assert_eq!(
                (status, code),
                (StatusCode::BAD_REQUEST, "ZN-F204"),
                "{bad}"
            );
            assert!(pointer.is_some_and(|p| p.ends_with("/2/1")), "{pointer:?}");
        }
        let open = |customer: &str| {
            let set = json!({
                "ops": [],
                "open": { "model": ORDER, "filter": ["customer", "=", customer] },
            });
            json!({ "args": { "set": set.to_string() } })
        };
        let opened = s
            .post(ACME, ALICE, ORDER, "actions/open_set", &open(&rich))
            .await?;
        assert_eq!(opened.0, StatusCode::OK, "{}", opened.1);
        let refused = s
            .post(ACME, ALICE, ORDER, "actions/open_set", &open("01"))
            .await?;
        assert_eq!(err(&refused).1, "ZN-H423", "{}", refused.1);
        assert!(refused.1.to_string().contains("ZN-F204"), "{}", refused.1);
        Ok(())
    })?
}
