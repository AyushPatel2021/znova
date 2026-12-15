//! Module logic on the record write path, with the spec examples (docs/decisions.md 2.2): function
//! defaults, stored computes in dependency order and through relations, nested `children` creates,
//! logic constraints that roll the write back, as `zn_app`.
mod common;

use std::time::SystemTime;

use axum::http::StatusCode;
use common::shop::{ALICE, BOB, RICH, TIGHT, order, shop};
use common::{ACME, Result, err};
use serde_json::{Value as Json, json};

fn today() -> String {
    let days = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400);
    zn_logic::calendar::format_date(i32::try_from(days).unwrap_or(0)).unwrap_or_default()
}

/// The amounts of an order's lines, by line id.
async fn amounts(s: &common::Server, lines: &Json) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for id in lines.as_array().ok_or("no lines")? {
        let id = id.as_i64().ok_or("line id")?;
        let (_, body) = s.get(ACME, ALICE, "sales:order_line", id).await?;
        out.push(body["record"]["amount"].clone());
    }
    Ok(out)
}

/// An order's total and version.
async fn total(s: &common::Server, id: i64) -> Result<(Json, Json)> {
    let (_, o) = s.get(ACME, ALICE, "sales:order", id).await?;
    Ok((o["record"]["total"].clone(), o["record"]["version"].clone()))
}

#[test]
fn a_create_runs_defaults_then_computes_with_its_children() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let body =
            json!({ "values": order("S1", RICH, &[("Pens", "2", "3.5"), ("Ink", "1", "10")]) });
        let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let record = &created["record"];
        assert_eq!(record["total"], json!("17.00"), "{record}");
        assert_eq!(record["quoted_on"], json!(today()), "function default");
        assert_eq!(record["state"], json!("draft"), "literal default");
        assert_eq!(record["lines"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            amounts(&s, &record["lines"]).await?,
            [json!("7.00"), json!("10.00")]
        );
        // An explicit null keeps the function default away; no lines total zero.
        let mut values = order("S2", RICH, &[]);
        values["quoted_on"] = Json::Null;
        let (status, created) = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["record"]["quoted_on"], Json::Null);
        assert_eq!(created["record"]["total"], json!("0.00"));
        Ok(())
    })?
}

#[test]
fn a_broken_logic_constraint_rolls_the_whole_create_back() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let body =
            json!({ "values": order("T1", TIGHT, &[("Desk", "1", "15"), ("Lamp", "1", "10")]) });
        let answer = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H422",
                Some("/values/total")
            ),
            "{}",
            answer.1
        );
        let violations = answer.1["violations"].as_array().ok_or("no violations")?;
        assert_eq!(violations.len(), 1);
        let v = &violations[0];
        assert_eq!(
            (&v["model"], &v["constraint"], &v["field"]),
            (
                &json!("sales:order"),
                &json!("within_credit_limit"),
                &json!("total")
            )
        );
        assert!(
            v["message"].as_str().is_some_and(|m| m.contains("25.00")),
            "{v}"
        );
        assert_eq!(
            answer.1["message"],
            json!("The total stays within the customer's credit limit")
        );
        // Nothing was kept: neither the order nor its lines.
        let (_, count) = s
            .post(ACME, ALICE, "sales:order_line", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(0), "{count}");
        // Within the limit it passes.
        let ok = json!({ "values": order("T2", TIGHT, &[("Pen", "4", "5")]) });
        let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &ok).await?;
        assert_eq!(
            (status, &created["record"]["total"]),
            (StatusCode::CREATED, &json!("20.00"))
        );
        Ok(())
    })?
}

#[test]
fn updates_and_deletes_recompute_through_relations_and_recheck() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let body = json!({ "values": order("U1", TIGHT, &[("Pen", "2", "5")]) });
        let (_, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        let order_id = created["record"]["id"].as_i64().ok_or("id")?;
        let line = created["record"]["lines"][0].as_i64().ok_or("line")?;
        // A line's quantity changes its amount, which changes the order's total; the order's
        // version stays, since no one edited the order.
        let (status, l) = s
            .patch(
                ACME,
                ALICE,
                "sales:order_line",
                line,
                &json!({"version": 1, "values": {"quantity": "3"}}),
            )
            .await?;
        assert_eq!(
            (status, &l["record"]["amount"]),
            (StatusCode::OK, &json!("15.00")),
            "{l}"
        );
        assert_eq!(total(&s, order_id).await?, (json!("15.00"), json!(1)));
        // Above the customer's limit through the line: rolled back.
        let answer = s
            .patch(
                ACME,
                ALICE,
                "sales:order_line",
                line,
                &json!({"version": 2, "values": {"quantity": "5"}}),
            )
            .await?;
        assert_eq!(err(&answer).1, "ZN-H422", "{}", answer.1);
        assert_eq!(total(&s, order_id).await?.0, json!("15.00"));
        // Lowering the customer's limit checks the customer's orders again.
        let answer = s
            .patch(
                ACME,
                ALICE,
                "contacts:contact",
                TIGHT,
                &json!({"version": 1, "values": {"credit_limit": "10"}}),
            )
            .await?;
        assert_eq!(err(&answer).1, "ZN-H422", "{}", answer.1);
        assert_eq!(answer.1["violations"][0]["record"], json!(order_id));
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err(&answer).2, None, "the violation is on another record");
        // A new line through its own model, then deleting it, both reach the total.
        let (status, added) = s
            .post(ACME, ALICE, "sales:order_line", "records",
                &json!({"values": {"order": order_id, "description": "Clip", "quantity": "1", "price": "2"}}))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{added}");
        assert_eq!(total(&s, order_id).await?.0, json!("17.00"));
        let added = added["record"]["id"].as_i64().ok_or("id")?;
        let (status, _) = s.delete(ACME, ALICE, "sales:order_line", added).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(total(&s, order_id).await?.0, json!("15.00"));
        Ok(())
    })?
}

#[test]
fn a_violation_on_a_record_the_caller_cannot_read_shows_only_the_rule() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let body = json!({ "values": order("V1", TIGHT, &[("Pen", "2", "5")]) });
        let (status, _) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(status, StatusCode::CREATED);
        // Bob may update the customer (owner rules aside, as the manager-free example allows
        // contacts:user to update their own contacts), but cannot read Alice's order.
        s.owner(&format!(
            "UPDATE contacts_contact SET owner = 2 WHERE id = {TIGHT}"
        ))
        .await?;
        let answer = s
            .patch(
                ACME,
                BOB,
                "contacts:contact",
                TIGHT,
                &json!({"version": 1, "values": {"credit_limit": "1"}}),
            )
            .await?;
        assert_eq!(err(&answer).1, "ZN-H422", "{}", answer.1);
        let v = &answer.1["violations"][0];
        assert_eq!(v["record"], Json::Null, "{v}");
        assert_eq!(v["field"], Json::Null);
        assert_eq!(
            v["message"],
            json!("The total stays within the customer's credit limit")
        );
        Ok(())
    })?
}

#[test]
fn nested_children_are_checked_like_their_own_creates() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let mut values = order("N1", RICH, &[("Pen", "1", "1")]);
        values["lines"][0]["order"] = json!(1);
        let answer = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::BAD_REQUEST,
                "ZN-H408",
                Some("/values/lines/0/order")
            )
        );
        let mut values = order("N2", RICH, &[("Pen", "1", "1")]);
        values["lines"][0]
            .as_object_mut()
            .ok_or("line")?
            .remove("description");
        let answer = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H410",
                Some("/values/lines/0/description")
            )
        );
        Ok(())
    })?
}

#[test]
fn moving_a_line_recomputes_both_orders() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let first = json!({ "values": order("M1", RICH, &[("Pen", "2", "5")]) });
        let (_, a) = s
            .post(ACME, ALICE, "sales:order", "records", &first)
            .await?;
        let second = json!({ "values": order("M2", RICH, &[]) });
        let (_, b) = s
            .post(ACME, ALICE, "sales:order", "records", &second)
            .await?;
        let (a, b) = (
            a["record"]["id"].as_i64().ok_or("id")?,
            b["record"]["id"].as_i64().ok_or("id")?,
        );
        let (_, lines) = s
            .post(ACME, ALICE, "sales:order_line", "search", &json!({}))
            .await?;
        let line = lines["records"][0]["id"].as_i64().ok_or("line")?;
        let moved = json!({ "version": 1, "values": { "order": b } });
        let (status, body) = s
            .patch(ACME, ALICE, "sales:order_line", line, &moved)
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        // The order it left is noted before the write, the one it joined after.
        assert_eq!(total(&s, a).await?.0, json!("0.00"));
        assert_eq!(total(&s, b).await?.0, json!("10.00"));
        Ok(())
    })?
}

// ── Children written together (SV-1): one statement per model and field, the same answers ──

/// `{"values": {...}}` creating contact `name` with `people`, as Alice.
async fn create_contact(
    s: &common::Server,
    name: &str,
    tags: &Json,
    people: Json,
) -> Result<(StatusCode, Json)> {
    let values = json!({ "name": name, "kind": "organisation", "tags": tags, "people": people });
    s.post(
        ACME,
        ALICE,
        "contacts:contact",
        "records",
        &json!({ "values": values }),
    )
    .await
}

/// The sorted tag ids of each of `ids`' records, as Alice reads them.
async fn tags_of(s: &common::Server, ids: &[i64]) -> Result<Vec<Vec<i64>>> {
    let (_, read) = s
        .post(
            ACME,
            ALICE,
            "contacts:contact",
            "read",
            &json!({ "ids": ids, "fields": ["tags"] }),
        )
        .await?;
    let records = read["records"].as_array().ok_or("no records")?;
    let mut out = Vec::new();
    for id in ids {
        let r = records
            .iter()
            .find(|r| r["id"].as_i64() == Some(*id))
            .ok_or("a record is missing")?;
        let mut tags: Vec<i64> = r["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_i64().or_else(|| t["id"].as_i64()))
            .collect();
        tags.sort_unstable();
        out.push(tags);
    }
    Ok(out)
}

/// The links of every new child go in one statement per field, each child keeping its own; the
/// records the parent and its children name are checked together, and the first unreadable one in
/// request order answers (a parent's before a child's, then a child's before an error reading a
/// later child), so nothing is created.
#[test]
fn children_are_linked_and_checked_together_with_the_same_answers() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO contacts_tag (tenant_id, name) VALUES ({t}, 'a'), ({t}, 'b')"
        ))
        .await?;
        let people = json!([
            { "name": "P1", "owner": 1, "tags": [1, 2] },
            { "name": "P2", "tags": [2] },
            { "name": "P3" },
        ]);
        let (status, made) = create_contact(&s, "Org", &json!([1]), people).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let org = made["record"]["id"].as_i64().ok_or("no id")?;
        let kids: Vec<i64> = made["record"]["people"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_i64)
            .collect();
        assert_eq!(kids.len(), 3, "{made}");
        let mut all = vec![org];
        all.extend(&kids);
        assert_eq!(
            tags_of(&s, &all).await?,
            vec![vec![1], vec![1, 2], vec![2], vec![]]
        );

        let refused =
            |pointer: &'static str| (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H411", Some(pointer));
        // A later child's missing tag, at its entry.
        let people = json!([{ "name": "Q1", "tags": [1] }, { "name": "Q2", "tags": [2, 99] }]);
        let answer = create_contact(&s, "Bad1", &json!([1]), people).await?;
        assert_eq!(err(&answer), refused("/values/people/1/tags/1"));
        // The parent's first, then the first child's.
        let people = json!([{ "name": "Q1", "tags": [98] }]);
        let answer = create_contact(&s, "Bad2", &json!([97]), people.clone()).await?;
        assert_eq!(err(&answer), refused("/values/tags/0"));
        let answer = create_contact(&s, "Bad3", &json!([1]), people).await?;
        assert_eq!(err(&answer), refused("/values/people/0/tags/0"));
        // A child naming a missing record before a later child that is malformed: the reference.
        let people = json!([{ "name": "Q1", "owner": 99 }, { "tags": [1] }]);
        let answer = create_contact(&s, "Bad4", &json!([1]), people).await?;
        assert_eq!(err(&answer), refused("/values/people/0/owner"));
        // The malformed child alone answers for itself.
        let people = json!([{ "name": "Q1", "owner": 1 }, { "tags": [1] }]);
        let answer = create_contact(&s, "Bad5", &json!([1]), people).await?;
        assert_eq!(err(&answer).2, Some("/values/people/1/name"), "{answer:?}");
        let (_, count) = s
            .post(
                ACME,
                ALICE,
                "contacts:contact",
                "count",
                &json!({ "filter": ["name", "in", ["Q1", "Q2", "Bad1", "Bad2", "Bad3", "Bad4", "Bad5"]], "exact": true }),
            )
            .await?;
        assert_eq!(count["count"], 0, "{count}");
        Ok(())
    })?
}

/// Children outside the caller's create scope roll the whole create back with `ZN-H403`, however
/// many there are and whichever is out (their scope is checked in one statement): Alice may create
/// an order for Bob, but no line on it (a line follows its order's update rules).
#[test]
fn children_outside_the_scope_roll_the_create_back() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let lines = [("Pen", "1", "1"), ("Ink", "2", "3"), ("Pad", "1", "4")];
        let mut values = order("BOB1", RICH, &lines);
        values["salesperson"] = json!(2);
        let answer = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{answer:?}"
        );
        let (_, count) = s
            .post(
                ACME,
                BOB,
                "sales:order",
                "count",
                &json!({ "filter": ["number", "=", "BOB1"], "exact": true }),
            )
            .await?;
        assert_eq!(count["count"], 0, "{count}");
        // The same order for Bob without lines is hers to create: the refusal was the lines'.
        let mut values = order("BOB1", RICH, &[]);
        values["salesperson"] = json!(2);
        let made = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "records",
                &json!({ "values": values }),
            )
            .await?;
        assert_eq!(made.0, StatusCode::CREATED, "{made:?}");
        // Her own order with the same lines is created whole.
        let id = s
            .create(ACME, ALICE, "sales:order", &order("OWN2", RICH, &lines))
            .await?;
        let (_, count) = s
            .post(
                ACME,
                ALICE,
                "sales:order_line",
                "count",
                &json!({ "filter": ["order", "=", id], "exact": true }),
            )
            .await?;
        assert_eq!(count["count"], 3, "{count}");
        Ok(())
    })?
}
