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
