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

// ── Settle pages | docs/decisions.md 2.2 "Settle pages" ──

/// The warm-up every measured test below starts with: order `id` (one line) gets new terms once,
/// so each count is of warm connections and prepared statements.
async fn warm(s: &common::Server, id: i64) -> Result {
    common::settle::order_with_lines(s, id, RICH, "old", 1, "warm").await?;
    let (answer, _) = common::settle::set_terms(s, id, "warm").await?;
    assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
    Ok(())
}

#[test]
fn settle_at_one_page_sends_todays_count() -> Result {
    use common::settle::{PAGE, Shape, echoing, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, common::settle::two_threads(), PAGE).await?;
        warm(&s, 1).await?;
        order_with_lines(&s, 2, RICH, "old", 10, "line").await?;
        order_with_lines(&s, 3, RICH, "old", 11, "line").await?;
        let (ten_answer, ten) = set_terms(&s, 2, "new").await?;
        let (eleven_answer, eleven) = set_terms(&s, 3, "new").await?;
        assert_eq!(
            (ten_answer.0, eleven_answer.0),
            (StatusCode::OK, StatusCode::OK),
            "{} {}",
            ten_answer.1,
            eleven_answer.1
        );
        // Ten owners due fit one page: what the update sent before pages.
        zn_testkit::Budget {
            statements: 13,
            round_trips: 12,
        }
        .check("ten owners due, one page", ten)?;
        // One more owner is one page more: the lines that exist with their own columns, their
        // orders, the current values, the write.
        zn_testkit::Budget {
            statements: ten.statements + 4,
            round_trips: ten.round_trips + 4,
        }
        .check("eleven owners due, two pages", eleven)?;
        assert!(echoing(&s, 2, "new", 10).await);
        assert!(echoing(&s, 3, "new", 11).await);
        Ok(())
    })?
}

#[test]
fn settle_pages_keep_group_order() -> Result {
    use common::settle::{PAGE, Shape, echoing, holds, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Seen, common::settle::two_threads(), PAGE).await?;
        warm(&s, 1).await?;
        order_with_lines(&s, 2, RICH, "old", 10, "line").await?;
        order_with_lines(&s, 3, RICH, "old", 25, "line").await?;
        let (_, one_page) = set_terms(&s, 2, "new").await?;
        let (answer, sent) = set_terms(&s, 3, "new").await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        // `seen` reads the `echo` of every line of the order, so the settle runs it once, after every
        // page of `echo` and of what the echoes made due (decisions 2.3, "One settle order"). A `seen`
        // page between `echo` pages would count a page of echoes and be written again, and a second
        // round of `seen` would read every line again to write nothing: the count would show both.
        // Two pages more than one page each: `echo` 4 statements a page (the lines that exist with
        // their own columns, their orders, the current values, the write) and 2 to walk its changes
        // back to the lines of the order, `seen` 6 (the lines, their orders, the orders' lines in two,
        // the current values, the write). Its second round came on top before the settle order (#992).
        zn_testkit::Budget {
            statements: one_page.statements + 2 * (4 + 2 + 6),
            round_trips: one_page.round_trips + 2 * (4 + 2 + 6),
        }
        .check("25 lines, two groups in pages of 10", sent)?;
        // The values equal a fresh recompute: every line echoes the terms, and sees all 25.
        assert!(echoing(&s, 3, "new", 25).await);
        assert!(
            holds(
                &s,
                "(SELECT count(*) FILTER (WHERE seen = 25) = 25 FROM sales_order_line \
                 WHERE \"order\" = 3)"
            )
            .await
        );
        Ok(())
    })?
}

/// Contacts 5 to 23, orders 1 to 67 and products 1 to 9 for the delete trace: product 9 on one line
/// of each of orders 1 to 60 (five orders for each of contacts 5 to 16), product 8 on one line of
/// each of orders 61 to 66 (one for each of contacts 17 to 22), product 7 on order 67 (contact 23).
/// Every order also has a line of product 1: each total is 3 and drops to 2 when its other line goes.
fn trace_data(a: i64) -> String {
    format!(
        "INSERT INTO sales_product (tenant_id, id, name) OVERRIDING SYSTEM VALUE SELECT {a}, g, 'P' || g
           FROM generate_series(1, 9) g;
         INSERT INTO contacts_contact (tenant_id, id, name, owner, credit_limit, balance) OVERRIDING SYSTEM VALUE
           SELECT {a}, g, 'C' || g, 1, 1000, CASE WHEN g <= 16 THEN 15 ELSE 3 END
           FROM generate_series(5, 23) g;
         INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson, state,
           total) OVERRIDING SYSTEM VALUE SELECT {a}, g, 'T' || g, CASE WHEN g <= 60 THEN 5 + (g - 1) / 5 ELSE g - 44 END,
           1, 1, 'draft', 3 FROM generate_series(1, 67) g;
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount,
           product) SELECT {a}, g, 'gone', 1, 1, 1,
           CASE WHEN g <= 60 THEN 9 WHEN g <= 66 THEN 8 ELSE 7 END FROM generate_series(1, 67) g
         UNION ALL SELECT {a}, g, 'kept', 1, 2, 2, 1 FROM generate_series(1, 67) g;"
    )
}

#[test]
fn settle_trace_product_delete() -> Result {
    use common::settle::{PAGE, Shape, holds, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, common::settle::two_threads(), PAGE).await?;
        s.state.set_cascade_inline(100);
        s.owner(&trace_data(s.acme.0)).await?;
        let mia = common::shop::MIA;
        let warm = s.delete(ACME, mia, "sales:product", 7).await?;
        assert_eq!(warm.0, StatusCode::NO_CONTENT, "{}", warm.1);
        // Product 8: six orders and six contacts, one page per group: what the delete sent before
        // pages, 18 statements after the walk's: the walk, its notes, the delete; `total` 6 (what
        // exists with its currency, three loads: the decimals of the currencies, for the cut (#1086),
        // and the lines in two; the current values, the write), the contacts reached 1, `balance` 5, the
        // constraint 3 (what exists, two loads). The walk's lock rides in its declare's round trip:
        // one statement, no round trip (decisions 2.2).
        let (small, one_page) = zn_testkit::measure(s.delete(ACME, mia, "sales:product", 8)).await;
        assert_eq!(small?.0, StatusCode::NO_CONTENT);
        zn_testkit::Budget {
            statements: 24,
            round_trips: 21,
        }
        .check("a delete settling one page per group", one_page)?;
        // Product 9: 60 lines over 60 orders, `total` then `balance` over 12 contacts and the
        // constraint on the 60 orders, in pages of 10: 73 statements after the walk's (1 + 1 + 1 +
        // 6 x 6 + 6 + 2 x 5 + 6 x 3), 55 more than one page per group.
        let (large, paged) = zn_testkit::measure(s.delete(ACME, mia, "sales:product", 9)).await;
        assert_eq!(large?.0, StatusCode::NO_CONTENT);
        zn_testkit::Budget {
            statements: one_page.statements + 55,
            round_trips: one_page.round_trips + 55,
        }
        .check("the delete trace in pages of 10", paged)?;
        // The values equal a fresh recompute.
        assert!(
            holds(
                &s,
                "(SELECT count(*) FILTER (WHERE total = 2) = 67 FROM sales_order)
                 AND (SELECT count(*) FILTER (WHERE balance = 10) = 12
                      AND count(*) FILTER (WHERE balance = 2) = 7
                      FROM contacts_contact WHERE id >= 5)"
            )
            .await
        );
        Ok(())
    })?
}

#[test]
fn constraint_pass_pages() -> Result {
    use common::settle::{PAGE, Shape, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, common::settle::two_threads(), PAGE).await?;
        let a = s.acme.0;
        // Contact 5 has one order, contact 6 ten, contact 7 25: a new credit limit makes the
        // constraint due on each of them.
        s.owner(&format!(
            "INSERT INTO contacts_contact (tenant_id, id, name, owner, credit_limit) OVERRIDING SYSTEM VALUE
               SELECT {a}, g, 'C' || g, 1, 1000 FROM generate_series(5, 7) g;
             INSERT INTO sales_order (tenant_id, id, number, customer, currency, salesperson,
               state, total) OVERRIDING SYSTEM VALUE SELECT {a}, g, 'K' || g,
               CASE WHEN g = 1 THEN 5 WHEN g <= 11 THEN 6 ELSE 7 END, 1, 1, 'draft', 3
               FROM generate_series(1, 36) g;"
        ))
        .await?;
        let limit = |id: i64, value: &'static str| {
            let s = &s;
            async move {
                let caller = "3;sales:manager,contacts:manager";
                let (_, read) = s.get(ACME, caller, "contacts:contact", id).await?;
                let body = json!({"values": {"credit_limit": value},
                                  "version": read["record"]["version"].clone()});
                let (answer, sent) =
                    zn_testkit::measure(s.patch(ACME, caller, "contacts:contact", id, &body)).await;
                let answer = answer?;
                assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
                Ok::<_, Box<dyn std::error::Error>>(sent)
            }
        };
        limit(5, "900").await?;
        let ten = limit(6, "900").await?;
        let many = limit(7, "900").await?;
        // 25 constraint rows in pages of 10: three pages, each past the first three statements
        // (what exists, the check's load: the orders, then their contacts).
        zn_testkit::Budget {
            statements: ten.statements + 2 * 3,
            round_trips: ten.round_trips + 2 * 3,
        }
        .check("the constraint on 25 orders in pages of 10", many)?;
        Ok(())
    })?
}

#[test]
fn update_making_250_owners_due_succeeds() -> Result {
    use common::settle::{PAGE, Shape, echoing, order_with_lines, set_terms, shop_settled};
    zn_sql::block_on(async {
        let s = shop_settled(Shape::Echo, common::settle::two_threads(), PAGE).await?;
        warm(&s, 1).await?;
        order_with_lines(&s, 2, RICH, "old", 10, "line").await?;
        order_with_lines(&s, 3, RICH, "old", 250, "line").await?;
        let (_, one_page) = set_terms(&s, 2, "new").await?;
        let (answer, paged) = set_terms(&s, 3, "new").await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        // 25 pages: 24 more than one, four statements each; no data cap.
        zn_testkit::Budget {
            statements: one_page.statements + 24 * 4,
            round_trips: one_page.round_trips + 24 * 4,
        }
        .check("250 owners due in pages of 10", paged)?;
        assert!(echoing(&s, 3, "new", 250).await);
        Ok(())
    })?
}
