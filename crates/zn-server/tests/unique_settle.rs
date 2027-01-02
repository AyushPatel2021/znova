//! Unique rules on stored computes (docs/decisions.md 3 "Unique conflicts per row", #1089): a rule
//! the write's settle breaks answers `409 ZN-H416` with the rule's own message, as one broken by
//! the write's own statement does, whichever model the rule stands on and whatever made the write:
//! a create, an update, a delete, an action. The answer names only fields the request gave, and a
//! clash of the settle never starts the conflict probe.
mod common;

use axum::http::StatusCode;
use common::shop::{ALICE, CURRENCY, MIA, RICH, TIGHT, order, shop_patched};
use common::{ACME, Result, Server, err};
use serde_json::{Value as Json, json};

const ORDER: &str = "sales:order";
const LINE: &str = "sales:order_line";
const ONE_TOTAL: &str = "The customer already has an order of this total";
const ONE_AMOUNT: &str = "The order already has a line of this amount";

/// The shop with a unique rule on each stored compute: one order of a total per customer (computed
/// from the lines, another model), one line of an amount per order (computed from the line itself).
fn ruled(sales: &mut Json) -> Result {
    for (model, name, fields, message) in [
        (ORDER, "one_total", ["customer", "total"], ONE_TOTAL),
        (LINE, "one_amount", ["order", "amount"], ONE_AMOUNT),
    ] {
        sales["models"]
            .as_array_mut()
            .and_then(|m| m.iter_mut().find(|m| m["id"] == model))
            .and_then(|m| m["constraints"].as_array_mut())
            .ok_or("no constraints")?
            .push(json!({ "kind": "unique", "name": name, "fields": fields, "message": message }));
    }
    Ok(())
}

async fn shop() -> Result<Server> {
    shop_patched(10_000, &ruled).await
}

/// Fails unless `answer` is the rule `message` pointing at `at`, without the probe's list.
fn broke(answer: &(StatusCode, Json), message: &str, at: Option<&str>) {
    assert_eq!(
        err(answer),
        (StatusCode::CONFLICT, "ZN-H416", at),
        "{answer:?}"
    );
    assert_eq!(answer.1["message"], json!(message), "{answer:?}");
    assert!(answer.1.get("conflicts").is_none(), "{answer:?}");
    assert!(answer.1.get("fix").is_none(), "{answer:?}");
}

/// The ids of the lines of order `id`, lowest first.
async fn lines(s: &Server, id: i64) -> Result<Vec<i64>> {
    let body = json!({ "filter": ["order", "=", id] });
    let (status, found) = s.post(ACME, MIA, LINE, "search", &body).await?;
    if !status.is_success() {
        return Err(format!("lines of {id}: {status} {found}").into());
    }
    let mut ids: Vec<i64> = (found["records"].as_array().into_iter().flatten())
        .filter_map(|r| r["id"].as_i64())
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// A patch of `id` at the version it has.
async fn patch(s: &Server, model: &str, id: i64, values: Json) -> Result<(StatusCode, Json)> {
    let (status, body) = s.get(ACME, MIA, model, id).await?;
    if !status.is_success() {
        return Err(format!("read {model} {id}: {status} {body}").into());
    }
    let version = body["record"]["version"].clone();
    s.patch(
        ACME,
        MIA,
        model,
        id,
        &json!({ "version": version, "values": values }),
    )
    .await
}

/// A create whose lines give it the total of another order of its customer: the settle writes the
/// total, so the rule breaks there. The customer is the rule's field the request gave. No probe
/// runs (its rows lack the total): it would add an empty list and "try again".
#[test]
fn a_create_whose_settle_breaks_a_rule_answers_the_rule() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let pen = [("Pen", "2", "1.50")];
        s.create(ACME, MIA, ORDER, &order("S1", RICH, &pen)).await?;
        let body = json!({ "values": order("S2", RICH, &pen) });
        let clash = s.post(ACME, MIA, ORDER, "records", &body).await?;
        broke(&clash, ONE_TOTAL, Some("/values/customer"));
        // The refused order left nothing: another customer takes its number and its total.
        s.create(ACME, MIA, ORDER, &order("S2", TIGHT, &pen))
            .await?;
        Ok(())
    })?
}

/// An update whose own model's compute breaks a rule, one that breaks a rule of the model above,
/// and a delete that does: each answers that rule, and points only at a field it was given.
#[test]
fn a_write_whose_settle_breaks_a_rule_answers_it_whatever_model_it_is_on() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let two = [("Pen", "2", "1.00"), ("Ink", "1", "5.00")];
        let first = s.create(ACME, MIA, ORDER, &order("U1", RICH, &two)).await?;
        let second = [("Pen", "3", "1.00"), ("Cap", "1", "7.00")];
        let second = s
            .create(ACME, MIA, ORDER, &order("U2", RICH, &second))
            .await?;
        let (pens, caps) = (lines(&s, first).await?, lines(&s, second).await?);
        // The line's own amount: 5 x 1.00 is the other line's.
        let same = patch(&s, LINE, pens[0], json!({ "quantity": "5" })).await?;
        broke(&same, ONE_AMOUNT, None);
        // With the order given too, that field of the rule is the request's.
        let moved = json!({ "order": first, "quantity": "5" });
        let moved = patch(&s, LINE, caps[0], moved).await?;
        broke(&moved, ONE_AMOUNT, Some("/values/order"));
        // The total of the order above: 3.00 + 4.00 is the first order's 7.00.
        let total = patch(&s, LINE, caps[1], json!({ "price": "4.00" })).await?;
        broke(&total, ONE_TOTAL, None);
        // A delete gives no field: without its 3.00 the second order comes to 7.00.
        let deleted = s.delete(ACME, MIA, LINE, caps[0]).await?;
        broke(&deleted, ONE_TOTAL, None);
        for (id, want) in [(first, "7.00"), (second, "10.00")] {
            let (_, read) = s.get(ACME, MIA, ORDER, id).await?;
            assert_eq!(read["record"]["total"], json!(want), "nothing was saved");
        }
        Ok(())
    })?
}

/// An action names its own parameter of the rule, never a field its logic wrote: for a rule the
/// settle breaks, and for one its own statement breaks, where the probe lists the row.
#[test]
fn an_action_that_breaks_a_rule_names_its_own_parameter() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let quick = |number: &str| {
            let args = json!({ "number": number, "customer": RICH, "currency": CURRENCY });
            json!({ "args": args })
        };
        let act = |name: &'static str, body: Json, user: &'static str| {
            let s = &s;
            async move {
                let verb = format!("actions/{name}");
                s.post(ACME, user, ORDER, &verb, &body).await
            }
        };
        let done = act("quick_order", quick("A1"), ALICE).await?;
        assert_eq!(done.0, StatusCode::OK, "{done:?}");
        // Both orders come to 17.00.
        let settled = act("quick_order", quick("A2"), ALICE).await?;
        broke(&settled, ONE_TOTAL, Some("/args/customer"));
        let taken = act("quick_order", quick("A1"), ALICE).await?;
        assert_eq!(
            err(&taken),
            (StatusCode::CONFLICT, "ZN-H416", Some("/args/number")),
            "{taken:?}"
        );
        assert_eq!(
            taken.1["conflicts"],
            json!([{ "pointer": "/args/number", "rule": "number_unique", "fields": ["number"],
                     "with": "existing" }])
        );
        // The write set as one text: no parameter stands for the number, so none is named.
        let create = json!({ "op": "create", "model": ORDER, "values": {
            "number": "A1", "customer": TIGHT.to_string(), "currency": CURRENCY.to_string(),
            "salesperson": "1" } });
        let ops = json!({ "ids": [1], "args": { "ops": json!([create]).to_string() } });
        let unnamed = act("run_ops", ops, MIA).await?;
        assert_eq!(err(&unnamed), (StatusCode::CONFLICT, "ZN-H416", None));
        assert_eq!(
            unnamed.1["conflicts"],
            json!([{ "rule": "number_unique", "fields": [], "with": "existing" }]),
            "{unnamed:?}"
        );
        Ok(())
    })?
}

/// A rule broken by the create's own insert through a value computed before it: the probe lists the
/// line, which the request gave, and names no computed field.
#[test]
fn a_rule_on_a_value_computed_before_the_insert_points_at_the_row() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let twice = [("Pen", "2", "1.50"), ("Ink", "1", "3.00")];
        let body = json!({ "values": order("R1", RICH, &twice) });
        let answer = s.post(ACME, MIA, ORDER, "records", &body).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H416", Some("/values/lines/1"))
        );
        assert_eq!(answer.1["message"], json!(ONE_AMOUNT));
        assert_eq!(
            answer.1["conflicts"],
            json!([{ "pointer": "/values/lines/1", "rule": "one_amount", "fields": [],
                     "with": "/values/lines/0" }])
        );
        Ok(())
    })?
}
