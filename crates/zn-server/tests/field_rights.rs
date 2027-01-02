//! Which fields a caller reads (`zn_engine::rights`, docs/decisions.md section 7 "One answer for a
//! field"), on every route that takes or gives one, against Postgres as `zn_app`:
//!
//! 1. a field the caller may not read answers byte for byte like a name that does not exist, with
//!    the same statements, wherever a request can name it;
//! 2. it is left out where nobody named it: a read, a write's answer, a create repeated with its key.
//!
//! The fields are three of `sales:order` that a salesperson may not read: `gate_code` is secret, and
//! `topics` (`ref_many`) and `margin_notes` (`children`) list records of models only a manager reads.

mod common;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::shop::{ALICE, MIA, RICH, order, shop_patched};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_testkit::{Counts, measure};

const ORDER: &str = "sales:order";
const TOPIC: &str = "sales:topic";
const NOTE: &str = "sales:margin_note";
const HIDDEN: [&str; 3] = ["gate_code", "topics", "margin_notes"];
/// A name no model has, as long as none of [`HIDDEN`] is part of it.
const MISSING: &str = "no_such_name";
const CODE: &str = "canary-gate-4711";

fn hidden_fields(sales: &mut Json) -> Result {
    let text = |name: &str, id: u32| {
        json!({ "name": name, "stable_id": id, "label": name, "help": "A test field",
                "type": { "kind": "text" }, "pii": false })
    };
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    models
        .iter_mut()
        .find(|m| m["id"] == ORDER)
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order")?
        .extend([
            json!({ "name": "gate_code", "stable_id": 90, "label": "Gate code",
                    "help": "Opens the gate", "type": { "kind": "string" }, "secret": true,
                    "pii": false }),
            json!({ "name": "topics", "stable_id": 91, "label": "Topics", "help": "What it is about",
                    "type": { "kind": "ref_many", "target": TOPIC } }),
            json!({ "name": "margin_notes", "stable_id": 92, "label": "Margin notes",
                    "help": "Notes of the managers",
                    "type": { "kind": "children", "target": NOTE, "inverse": "order" } }),
        ]);
    models.extend([
        json!({ "id": TOPIC, "stable_id": 901, "label": "Topic", "help": "A test model",
                "fields": [text("text", 1)] }),
        json!({ "id": NOTE, "stable_id": 902, "label": "Margin note", "help": "A test model",
                "fields": [
                    { "name": "order", "stable_id": 1, "label": "Order", "help": "Its order",
                      "type": { "kind": "ref", "target": ORDER, "on_delete": "cascade" },
                      "required": true },
                    text("text", 2),
                    { "name": "seal", "stable_id": 3, "label": "Seal", "help": "Never read",
                      "type": { "kind": "string" }, "secret": true, "pii": false },
                ] }),
    ]);
    sales["access"].as_array_mut().ok_or("no access")?.extend([
        json!({ "model": TOPIC, "role": "sales:manager", "read": true, "create": true }),
        json!({ "model": NOTE, "role": "sales:manager", "read": true, "create": true }),
    ]);
    Ok(())
}

/// The shop with one order of Alice's that has a gate code, a topic and a margin note.
async fn filled() -> Result<(Server, i64)> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &hidden_fields).await?;
    let id = s
        .create(
            ACME,
            ALICE,
            ORDER,
            &order("F1", RICH, &[("Box", "2", "3.5")]),
        )
        .await?;
    let topic = s
        .create(ACME, MIA, TOPIC, &json!({ "text": "canary-topic" }))
        .await?;
    let (status, read) = s.get(ACME, MIA, ORDER, id).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    let (status, saved) = s
        .patch(
            ACME,
            MIA,
            ORDER,
            id,
            &json!({ "version": read["record"]["version"],
                     "values": { "topics": [topic], "gate_code": CODE } }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    s.create(
        ACME,
        MIA,
        NOTE,
        &json!({ "order": id, "text": "canary-note" }),
    )
    .await?;
    Ok((s, id))
}

/// The answer without its request id.
fn plain(mut body: Json) -> Json {
    if let Some(map) = body.as_object_mut() {
        map.remove("request");
    }
    body
}

/// Every request that can name a field: what, the path under `/api/v1/models/sales:order` and the
/// body, with the field as `name`.
fn places(name: &str, id: i64) -> Vec<(&'static str, String, Json)> {
    let under = format!("{name}.text");
    let by_id = format!("{name}.id");
    let post = |what, verb: &str, body| (what, verb.to_owned(), body);
    let related = format!("records/{id}/related/{name}");
    vec![
        post(
            "search field",
            "search",
            json!({ "fields": ["number", name] }),
        ),
        post("search sub-field", "search", json!({ "fields": [under] })),
        post(
            "search filter",
            "search",
            json!({ "filter": [name, "=", 1] }),
        ),
        post(
            "search filter on null",
            "search",
            json!({ "filter": [name, "=", null] }),
        ),
        post(
            "search filter by id",
            "search",
            json!({ "filter": [by_id, "=", 1] }),
        ),
        post(
            "search filter path",
            "search",
            json!({ "filter": [under, "=", "x"] }),
        ),
        post(
            "search filter inside not",
            "search",
            json!({ "filter": { "not": [under, "!=", "x"] } }),
        ),
        post(
            "search filter from a line",
            "search",
            json!({ "filter": [format!("lines.order.{name}"), "=", 1] }),
        ),
        post(
            "search order",
            "search",
            json!({ "order": [{ "field": name }] }),
        ),
        post(
            "read field",
            "read",
            json!({ "ids": [id], "fields": [name] }),
        ),
        post(
            "read sub-field",
            "read",
            json!({ "ids": [id], "fields": ["number", under] }),
        ),
        post(
            "count filter",
            "count",
            json!({ "filter": [under, "=", "x"] }),
        ),
        post("group by", "group", json!({ "group_by": [name] })),
        post(
            "group filter",
            "group",
            json!({ "group_by": ["state"], "filter": [name, "=", 1] }),
        ),
        post(
            "count of",
            "group",
            json!({ "group_by": ["state"], "measures": [{ "agg": "count", "field": name }] }),
        ),
        post(
            "group records field",
            "group",
            json!({ "group_by": ["state"], "records": { "fields": [name], "limit": 2 } }),
        ),
        post(
            "group records order",
            "group",
            json!({ "group_by": ["state"],
                    "records": { "fields": ["number"], "order": [{ "field": name }], "limit": 2 } }),
        ),
        ("related", related.clone(), json!({})),
        ("related rows", related, json!({ "fields": ["text"] })),
    ]
}

async fn sent(
    s: &Server,
    user: &str,
    path: &str,
    body: &Json,
) -> Result<(StatusCode, Json, Counts)> {
    let (answer, counts) = measure(s.post(ACME, user, ORDER, path, body)).await;
    let (status, body) = answer?;
    Ok((status, plain(body), counts))
}

/// Wherever a request can name a field, one the caller may not read answers like a name that does
/// not exist: status, code, text, pointer and fix, and the statements sent.
#[test]
fn an_unreadable_field_answers_like_a_missing_one_on_every_route() -> Result {
    zn_sql::block_on(async {
        let (s, id) = filled().await?;
        // The host and zone caches are filled.
        s.get(ACME, ALICE, ORDER, id).await?;
        let mut wrong = Vec::new();
        for (what, path, body) in places(MISSING, id) {
            let (status, missing, none) = sent(&s, ALICE, &path, &body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {missing}");
            let missing = missing.to_string();
            assert!(missing.contains(MISSING), "{what} names it: {missing}");
            for name in HIDDEN {
                // The fix list of a missing name does not tell of it either.
                assert!(!missing.contains(name), "{what}: {missing}");
                let (_, path, body) = places(name, id)
                    .into_iter()
                    .find(|p| p.0 == what)
                    .ok_or("the same place")?;
                let (got, hidden, counts) = sent(&s, ALICE, &path, &body).await?;
                let hidden = hidden.to_string().replace(name, MISSING);
                if got != status || hidden != missing || counts != none {
                    wrong.push(format!(
                        "{what} {name}: {got} {hidden} {counts:?}\n  missing: {missing} {none:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        Ok(())
    })?
}

/// The places above do reach the field for a caller who reads it, so a refusal there is the right's
/// and not a request that never worked.
#[test]
fn a_caller_who_reads_the_lists_names_them() -> Result {
    zn_sql::block_on(async {
        let (s, id) = filled().await?;
        for name in ["topics", "margin_notes"] {
            for (what, path, body) in places(name, id) {
                // No list has an order, a group or a measure, and only children have sub-fields.
                let never = [
                    "search order",
                    "group by",
                    "count of",
                    "group records field",
                ]
                .contains(&what)
                    || what == "group records order"
                    || (name == "topics" && what.contains("sub-field"))
                    || (name == "topics" && what == "related rows");
                let (status, answer, _) = sent(&s, MIA, &path, &body).await?;
                let want = if never {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::OK
                };
                assert_eq!(status, want, "{what} {name}: {answer}");
            }
        }
        let (status, read) = s.get(ACME, MIA, ORDER, id).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(
            read["record"]["topics"].as_array().map(Vec::len),
            Some(1),
            "{read}"
        );
        let asked = json!({ "ids": [id], "fields": ["margin_notes.text"] });
        let (_, read) = s.post(ACME, MIA, ORDER, "read", &asked).await?;
        assert_eq!(
            read["records"][0]["margin_notes"][0]["text"], "canary-note",
            "{read}"
        );
        Ok(())
    })?
}

/// A secret field of a child's model answers like a missing one under the list, for a caller who
/// reads the list: in the rows asked for, in "show more" and in a filter.
#[test]
fn a_secret_field_of_a_child_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let (s, id) = filled().await?;
        let asked = |name: &str| {
            let path = format!("margin_notes.{name}");
            [
                ("read".to_owned(), json!({ "ids": [id], "fields": [path] })),
                ("search".to_owned(), json!({ "filter": [path, "=", "x"] })),
                (
                    format!("records/{id}/related/margin_notes"),
                    json!({ "fields": [name] }),
                ),
            ]
        };
        s.get(ACME, MIA, ORDER, id).await?;
        for ((path, missing), (_, sealed)) in asked(MISSING).into_iter().zip(asked("seal")) {
            let (status, missing, none) = sent(&s, MIA, &path, &missing).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {missing}");
            let (got, sealed, counts) = sent(&s, MIA, &path, &sealed).await?;
            let sealed = sealed.to_string().replace("seal", MISSING);
            assert_eq!((got, sealed), (status, missing.to_string()), "{path}");
            assert_eq!(counts, none, "{path}");
        }
        Ok(())
    })?
}

/// Nothing of a field the caller may not read is in an answer that was not asked for it.
fn without_hidden(what: &str, body: &Json) {
    let text = body.to_string();
    for name in HIDDEN {
        assert!(!text.contains(name), "{what} tells of {name}: {text}");
    }
    for canary in [CODE, "canary-topic", "canary-note", TOPIC, NOTE] {
        assert!(!text.contains(canary), "{what} holds {canary}: {text}");
    }
}

/// Reads without a field list and the answers of writes leave the fields out, with the statements
/// of a caller who reads them all.
#[test]
fn an_unreadable_field_is_left_out_of_reads_and_write_answers() -> Result {
    zn_sql::block_on(async {
        let (s, id) = filled().await?;
        for user in [ALICE, MIA] {
            s.get(ACME, user, ORDER, id).await?;
        }
        let (read, one) = measure(s.get(ACME, ALICE, ORDER, id)).await;
        let (status, read) = read?;
        assert_eq!(status, StatusCode::OK, "{read}");
        without_hidden("one record", &read);
        let (whole, all) = measure(s.get(ACME, MIA, ORDER, id)).await;
        assert!(whole?.1["record"].get("topics").is_some());
        assert_eq!(one, all, "one record costs the same with and without them");
        for (verb, body) in [
            ("search", json!({ "filter": ["id", "=", id] })),
            ("read", json!({ "ids": [id] })),
        ] {
            let (status, answer) = s.post(ACME, ALICE, ORDER, verb, &body).await?;
            assert_eq!(status, StatusCode::OK, "{verb}: {answer}");
            assert_eq!(
                answer["records"].as_array().map(Vec::len),
                Some(1),
                "{answer}"
            );
            without_hidden(verb, &answer);
        }
        let values = order("F2", RICH, &[("Box", "1", "1")]);
        let (status, created) = s
            .post(ACME, ALICE, ORDER, "records", &json!({ "values": values }))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        without_hidden("a create's answer", &created);
        let patch =
            json!({ "version": read["record"]["version"], "values": { "terms": "Net 30" } });
        let (status, saved) = s.patch(ACME, ALICE, ORDER, id, &patch).await?;
        assert_eq!(status, StatusCode::OK, "{saved}");
        without_hidden("an update's answer", &saved);
        Ok(())
    })?
}

/// `POST` of an order with `key`, as `user`.
async fn keyed(
    s: &Server,
    user: &str,
    key: &str,
    values: &Json,
) -> Result<(StatusCode, HeaderMap, Json)> {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/models/{ORDER}/records"))
        .header(header::HOST, ACME)
        .header("x-test-user", user)
        .header("idempotency-key", key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "values": values }).to_string()))?;
    s.send(req).await
}

/// A create repeated with its key by a user who has lost the right since: the record as they read
/// it now, without the list the create gave.
#[test]
fn a_repeated_create_reads_with_the_rights_of_now() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &hidden_fields).await?;
        let mut values = order("K1", RICH, &[("Box", "1", "1")]);
        values["salesperson"] = json!(3);
        values["margin_notes"] = json!([{ "text": "canary-note" }]);
        let key = "key-rights-0001";
        let (status, _, made) = keyed(&s, MIA, key, &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(
            made["record"]["margin_notes"].as_array().map(Vec::len),
            Some(1),
            "{made}"
        );
        let (status, headers, again) = keyed(&s, MIA, key, &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{again}");
        assert!(headers.contains_key("idempotent-replayed"), "{again}");
        assert_eq!(
            again["record"]["margin_notes"],
            made["record"]["margin_notes"]
        );
        // The same user, a salesperson now.
        let (status, headers, later) = keyed(&s, "3;sales:user", key, &values).await?;
        assert_eq!(status, StatusCode::CREATED, "{later}");
        assert!(headers.contains_key("idempotent-replayed"), "{later}");
        assert_eq!(later["record"]["id"], made["record"]["id"]);
        assert_eq!(
            later["record"]["lines"].as_array().map(Vec::len),
            Some(1),
            "{later}"
        );
        without_hidden("a repeated create", &later);
        Ok(())
    })?
}
