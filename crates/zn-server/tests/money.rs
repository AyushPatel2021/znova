//! Money on the write paths (docs/decisions.md 7.20 parts 2 and 4): every money value a write sends
//! is fitted to its currency's decimals in the writing statement (padded, zeros past them dropped,
//! `422 ZN-H870` for a digit past them), a currency change re-fits the amounts naming it, a
//! currency's decimals stay within 0 to 18 (`422 ZN-H872`) and never change through a record write
//! (`409 ZN-H873`), and an action's money argument is fitted to the decimals the arguments' one
//! readable statement reads. Through the record API (the demo fixture's `demo:price` in a
//! `demo:unit`), an action's write set, an action's arguments and a stored compute's result (the
//! examples' orders), as `zn_app`.
mod common;

use axum::http::StatusCode;
use common::shop::{ALICE, CURRENCY, MIA, Patch, RICH, order, shop_patched};
use common::{ACME, Result, Server, USER, err, someone_waits_for_a_row};
use serde_json::{Value as Json, json};
use zn_testkit::measure;

/// A unit (the demo fixture's currency model) of `decimals` (`None`: its default, 2).
async fn unit(s: &Server, code: &str, decimals: Option<i64>) -> Result<i64> {
    let mut values = json!({"code": code});
    if let Some(d) = decimals {
        values["decimals"] = json!(d);
    }
    s.create(ACME, USER, "demo:unit", &values).await
}

/// The price `id`'s stored amount and version.
async fn price(s: &Server, id: i64) -> Result<(Json, i64)> {
    let (status, body) = s.get(ACME, USER, "demo:price", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let version = body["record"]["version"].as_i64().ok_or("no version")?;
    Ok((body["record"]["amount"].clone(), version))
}

/// Creates a price of `amount` in `unit`.
async fn create_price(s: &Server, unit: i64, amount: &str) -> Result<(StatusCode, Json)> {
    let body = json!({"values": {"unit": unit, "amount": amount}});
    s.post(ACME, USER, "demo:price", "records", &body).await
}

#[test]
fn an_amount_is_stored_at_its_currencys_decimals_or_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let kg = unit(&s, "kg", None).await?;
        // Padded, and zeros past the decimals dropped.
        for (sent, stored) in [("1.5", "1.50"), ("7", "7.00"), ("-3.100", "-3.10")] {
            let (status, body) = create_price(&s, kg, sent).await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            assert_eq!(body["record"]["amount"], json!(stored), "{sent}");
        }
        // A digit past them is refused at the field, naming no value.
        let refused = create_price(&s, kg, "1.234").await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/amount")
            ),
            "{}",
            refused.1
        );
        assert!(!refused.1.to_string().contains("1.234"), "{}", refused.1);
        // The same on an update; the record keeps its amount.
        let id = s
            .create(
                ACME,
                USER,
                "demo:price",
                &json!({"unit": kg, "amount": "2"}),
            )
            .await?;
        let body = json!({"version": 1, "values": {"amount": "2.345"}});
        let refused = s.patch(ACME, USER, "demo:price", id, &body).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/amount")
            ),
            "{}",
            refused.1
        );
        assert_eq!(price(&s, id).await?, (json!("2.00"), 1));
        let body = json!({"version": 1, "values": {"amount": "2.3"}});
        let (status, body) = s.patch(ACME, USER, "demo:price", id, &body).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["amount"], json!("2.30"), "{body}");
        Ok(())
    })?
}

#[test]
fn a_currency_change_refits_the_amount_or_refuses() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let kg = unit(&s, "kg", None).await?;
        let pc = unit(&s, "pc", Some(0)).await?;
        // Whole amounts follow their new currency down to no decimals.
        let whole = s
            .create(
                ACME,
                USER,
                "demo:price",
                &json!({"unit": kg, "amount": "2"}),
            )
            .await?;
        let body = json!({"version": 1, "values": {"unit": pc}});
        let (status, body) = s.patch(ACME, USER, "demo:price", whole, &body).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["amount"], json!("2"), "{body}");
        // An amount with cents does not fit a currency without them: refused at the amount, though
        // the request named only the currency, and nothing changed.
        let cents = s
            .create(
                ACME,
                USER,
                "demo:price",
                &json!({"unit": kg, "amount": "2.5"}),
            )
            .await?;
        let body = json!({"version": 1, "values": {"unit": pc}});
        let refused = s.patch(ACME, USER, "demo:price", cents, &body).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/amount")
            ),
            "{}",
            refused.1
        );
        assert_eq!(price(&s, cents).await?, (json!("2.50"), 1));
        Ok(())
    })?
}

#[test]
fn a_currencys_decimals_stay_within_0_to_18_and_no_record_write_changes_them() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        for (code, d) in [("aa", 19), ("bb", -1), ("cc", 1_000)] {
            let body = json!({"values": {"code": code, "decimals": d}});
            let refused = s.post(ACME, USER, "demo:unit", "records", &body).await?;
            assert_eq!(
                err(&refused),
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ZN-H872",
                    Some("/values/decimals")
                ),
                "{d}: {}",
                refused.1
            );
        }
        let edge = unit(&s, "dd", Some(18)).await?;
        unit(&s, "ee", Some(0)).await?;
        // Any update naming the decimals is refused before any statement, even to the same value;
        // the other fields still change.
        for d in [18, 3] {
            let body = json!({"version": 1, "values": {"decimals": d}});
            let refused = s.patch(ACME, USER, "demo:unit", edge, &body).await?;
            assert_eq!(
                err(&refused),
                (StatusCode::CONFLICT, "ZN-H873", Some("/values/decimals")),
                "{}",
                refused.1
            );
        }
        let body = json!({"version": 1, "values": {"code": "ff"}});
        let (status, body) = s.patch(ACME, USER, "demo:unit", edge, &body).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["decimals"], json!(18), "{body}");
        Ok(())
    })?
}

/// What changing a currency's decimals from 2 to 3 does to amounts (the change itself is the
/// currency change job's; here the owner's raw update stands in for it).
#[test]
fn raised_decimals_keep_the_stored_amounts_and_pad_new_writes() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let kg = unit(&s, "kg", None).await?;
        let id = s
            .create(
                ACME,
                USER,
                "demo:price",
                &json!({"unit": kg, "amount": "1.5"}),
            )
            .await?;
        assert_eq!(price(&s, id).await?, (json!("1.50"), 1));
        s.owner(&format!(
            "UPDATE demo_unit SET decimals = 3 WHERE id = {kg}"
        ))
        .await?;
        // The stored amount still fits (two decimals are within three) and reads as it was.
        assert_eq!(price(&s, id).await?, (json!("1.50"), 1));
        // New writes pad to three, and a fourth digit is refused.
        let (status, body) = create_price(&s, kg, "2.5").await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["record"]["amount"], json!("2.500"), "{body}");
        let refused = create_price(&s, kg, "2.5001").await?;
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        let body = json!({"version": 1, "values": {"amount": "1.50"}});
        let (status, body) = s.patch(ACME, USER, "demo:price", id, &body).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["amount"], json!("1.500"), "{body}");
        // The decimals themselves still change only through their own route.
        let body = json!({"version": 1, "values": {"decimals": 2}});
        let refused = s.patch(ACME, USER, "demo:unit", kg, &body).await?;
        assert_eq!(err(&refused).1, "ZN-H873", "{}", refused.1);
        Ok(())
    })?
}

// ── the examples' orders: an action's write set, its money argument and a stored compute ──

/// The examples with an order `deposit` (money in the order's currency), the action
/// `take_deposit` (`takeDeposit`: writes its `amount` in its `currency` to each order's deposit,
/// and the amount as the logic saw it to its terms, which no fit touches) and a
/// currency `HID` that salespeople cannot read (rule `seen_currencies`).
const DEPOSIT: Patch<'static> = &|sales| {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    order["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "deposit", "stable_id": 90, "label": "Deposit", "help": "Paid up front",
            "type": { "kind": "money", "currency": "currency" },
        }));
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "take_deposit", "label": "Take deposit", "help": "Records a deposit on each order",
            "function": "takeDeposit", "ai": "never", "records": "many", "roles": ["sales:user"],
            "writes": ["deposit", "terms"],
            "params": [
                { "name": "amount", "label": "Amount", "help": "The deposit",
                  "type": { "kind": "money", "currency": "currency" } },
                { "name": "currency", "label": "Currency", "help": "Its currency",
                  "type": { "kind": "ref", "target": "base:currency" }, "required": true },
            ],
        }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("takeDeposit"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "seen_currencies", "model": "base:currency", "roles": ["sales:user"],
            "filter": ["code", "!=", "HID"], "ops": { "read": true },
        }));
    Ok(())
};

/// An order `number` of Rich for Alice with one line of `price`; its id.
async fn one_order(s: &Server, number: &str, price: &str) -> Result<i64> {
    let body = json!({ "values": order(number, RICH, &[("Pens", "1", price)]) });
    let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
    if status != StatusCode::CREATED {
        return Err(format!("{status} {created}").into());
    }
    created["record"]["id"]
        .as_i64()
        .ok_or_else(|| "no id".into())
}

/// Runs `take_deposit` on order `id` as Alice with `args`.
async fn take_deposit(s: &Server, id: i64, args: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({"ids": [id], "args": args});
    s.post(ACME, ALICE, "sales:order", "actions/take_deposit", &body)
        .await
}

/// The order `id`'s deposit.
async fn deposit(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, "sales:order", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["record"]["deposit"].clone())
}

#[test]
fn an_actions_money_argument_is_fitted_to_its_currency_argument() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let id = one_order(&s, "D1", "10").await?;
        // Padded to the currency's two decimals before the logic sees it.
        let (status, body) =
            take_deposit(&s, id, &json!({"amount": "1.5", "currency": CURRENCY})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(deposit(&s, id).await?, json!("1.50"));
        assert_eq!(
            terms(&s, id).await?,
            json!("Deposit 1.50"),
            "what the logic saw"
        );
        // Checked against the currency argument, not the order's: three decimals never fit two,
        // and cents never fit the yen.
        for (amount, currency) in [("1.505", CURRENCY), ("1.5", 2)] {
            let refused =
                take_deposit(&s, id, &json!({"amount": amount, "currency": currency})).await?;
            assert_eq!(
                err(&refused),
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ZN-H870",
                    Some("/args/amount")
                ),
                "{amount} in {currency}: {}",
                refused.1
            );
        }
        // Fitted to the yen's no decimals for the logic, then to the order's two in its write.
        let (status, body) =
            take_deposit(&s, id, &json!({"amount": "3.00", "currency": 2})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            terms(&s, id).await?,
            json!("Deposit 3"),
            "what the logic saw"
        );
        assert_eq!(deposit(&s, id).await?, json!("3.00"));
        Ok(())
    })?
}

#[test]
fn an_unreadable_currency_argument_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        // Made while Alice can read it, so its id comes from her answer, then hidden from her.
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'HIX', 2)")
            .await?;
        let hid = currency_id(&s, "HIX").await?;
        s.owner("UPDATE base_currency SET code = 'HID' WHERE tenant_id = 1 AND code = 'HIX'")
            .await?;
        let id = one_order(&s, "D2", "10").await?;
        let hidden = take_deposit(&s, id, &json!({"amount": "1.234", "currency": hid})).await?;
        let missing = take_deposit(&s, id, &json!({"amount": "1.234", "currency": 999})).await?;
        assert_eq!(
            err(&hidden),
            (StatusCode::NOT_FOUND, "ZN-H406", Some("/args/currency")),
            "{}",
            hidden.1
        );
        assert_eq!(err(&hidden), err(&missing), "{} / {}", hidden.1, missing.1);
        // Refused before the amount is checked: the same answer whatever it holds.
        let fits = take_deposit(&s, id, &json!({"amount": "1.23", "currency": hid})).await?;
        assert_eq!(err(&fits), err(&hidden), "{}", fits.1);
        assert_eq!(deposit(&s, id).await?, Json::Null);
        Ok(())
    })?
}

#[test]
fn an_actions_write_set_is_fitted_like_a_record_write() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        let id = one_order(&s, "D3", "10").await?;
        let run = |value: &str| {
            let ops = json!([{"op": "update", "model": "sales:order", "id": id.to_string(),
                              "values": {"deposit": value}}]);
            json!({"ids": [id], "args": {"ops": ops.to_string()}})
        };
        let (status, body) = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &run("4.1"))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(deposit(&s, id).await?, json!("4.10"));
        let refused = s
            .post(ACME, MIA, "sales:order", "actions/run_ops", &run("4.125"))
            .await?;
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        assert_eq!(deposit(&s, id).await?, json!("4.10"));
        Ok(())
    })?
}

#[test]
fn a_computed_amount_that_does_not_fit_its_currency_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FREE_TOTAL).await?;
        // The order's total is code that keeps two decimals in any currency; with the currency at
        // none, 7.50 does not fit it, 17.00 does.
        s.owner("UPDATE base_currency SET decimals = 0 WHERE tenant_id = 1")
            .await?;
        let body = json!({ "values": order("C1", RICH, &[("Pens", "1", "7.5")]) });
        let refused = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/total")
            ),
            "{}",
            refused.1
        );
        let body = json!({ "values": order("C2", RICH, &[("Pens", "2", "8.5")]) });
        let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["record"]["total"], json!("17"), "{created}");
        // Through a line's change, the recompute's write refuses it the same way.
        let line = created["record"]["lines"][0].as_i64().ok_or("no line")?;
        let body = json!({"version": 1, "values": {"price": "8.25"}});
        let refused = s
            .patch(ACME, ALICE, "sales:order_line", line, &body)
            .await?;
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        Ok(())
    })?
}

/// The order `id`'s terms: where `takeDeposit` puts the amount as its logic saw it.
async fn terms(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, "sales:order", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["record"]["terms"].clone())
}

/// The id of the currency `code` as Alice reads it through the record API (never a guess at the
/// sequence).
async fn currency_id(s: &Server, code: &str) -> Result<i64> {
    let body = json!({"filter": ["code", "=", code], "fields": ["code"]});
    let (status, found) = s
        .post(ACME, ALICE, "base:currency", "search", &body)
        .await?;
    assert_eq!(status, StatusCode::OK, "{found}");
    found["records"][0]["id"]
        .as_i64()
        .ok_or_else(|| format!("no currency {code}: {found}").into())
}

#[test]
fn a_currency_switch_judges_a_total_whose_code_keeps_two_decimals() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FREE_TOTAL).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // The order's total is code that keeps two decimals in any currency: the switch recomputes it
        // to the value it has, and re-fits that.
        let switch = async |number: &str, price: &str| -> Result<(StatusCode, Json, i64)> {
            let id = one_order(&s, number, price).await?;
            let (status, body) = s.get(ACME, ALICE, "sales:order", id).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let version = body["record"]["version"].as_i64().ok_or("no version")?;
            let patch = json!({"version": version, "values": {"currency": jpy}});
            let (status, body) = s.patch(ACME, ALICE, "sales:order", id, &patch).await?;
            Ok((status, body, id))
        };
        // A whole total fits the yen and follows it down to no decimals.
        let (status, body, _) = switch("S1", "17").await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["total"], json!("17"), "{body}");
        assert_eq!(body["record"]["currency"], json!(jpy), "{body}");
        // Cents never fit it: refused at the total, though the request named only the currency,
        // and the order keeps its currency and its total.
        let (status, body, id) = switch("S2", "10.5").await?;
        assert_eq!(
            err(&(status, body.clone())),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/total")
            ),
            "{body}"
        );
        let (status, kept) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert_eq!(status, StatusCode::OK, "{kept}");
        assert_eq!(kept["record"]["total"], json!("10.50"), "{kept}");
        assert_eq!(kept["record"]["currency"], json!(CURRENCY), "{kept}");
        Ok(())
    })?
}

// ── a switch the same write recomputes after (#912) ──

/// The order `id` as Alice reads it.
async fn read_order(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, "sales:order", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["record"].clone())
}

/// Runs `run_ops` as Mia on order `id` with `ops`.
async fn run_ops(s: &Server, id: i64, ops: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({"ids": [id], "args": {"ops": ops.to_string()}});
    s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)
        .await
}

#[test]
fn a_switch_judges_the_total_its_write_set_recomputes_not_the_stale_one() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FREE_TOTAL).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // An order of one line at `from` whose write set sets the line to `to` and the currency to
        // the yen, in either order; the order's id with the answer.
        let switch = async |number: &str, from: &str, to: &str, line_first: bool| {
            let id = one_order(&s, number, from).await?;
            let find = json!({"filter": ["order", "=", id], "fields": ["price"]});
            let (status, found) = s
                .post(ACME, ALICE, "sales:order_line", "search", &find)
                .await?;
            assert_eq!(status, StatusCode::OK, "{found}");
            let line = found["records"][0]["id"].as_i64().ok_or("no line")?;
            let price = json!({"op": "update", "model": "sales:order_line",
                               "id": line.to_string(), "values": {"price": to}});
            let currency = json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                                  "values": {"currency": jpy}});
            let ops = if line_first {
                json!([price, currency])
            } else {
                json!([currency, price])
            };
            Result::Ok((id, run_ops(&s, id, &ops).await?))
        };
        // The stale total 10.50 never fits the yen, the recomputed 17 does: the switch passes in
        // either order and the total follows the yen down to no decimals.
        for (number, line_first) in [("R1", true), ("R2", false)] {
            let (id, (status, body)) = switch(number, "10.5", "17", line_first).await?;
            assert_eq!(status, StatusCode::OK, "{number}: {body}");
            let order = read_order(&s, id).await?;
            assert_eq!(order["total"], json!("17"), "{number}: {order}");
            assert_eq!(order["currency"], json!(jpy), "{number}: {order}");
        }
        // A recomputed total with cents is refused at the total by the recompute's own write, and
        // so is a total the write set leaves at 10.50 (its line set to the price it had): judged
        // once the recomputes are done. Nothing changes either way.
        for (number, to) in [("R3", "12.5"), ("R4", "10.5")] {
            for line_first in [true, false] {
                let number = format!("{number}{}", u8::from(line_first));
                let (id, refused) = switch(&number, "10.5", to, line_first).await?;
                assert_eq!(
                    err(&refused),
                    (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "ZN-H870",
                        Some("/values/total")
                    ),
                    "{number}: {}",
                    refused.1
                );
                let kept = read_order(&s, id).await?;
                assert_eq!(kept["total"], json!("10.50"), "{number}: {kept}");
                assert_eq!(kept["currency"], json!(CURRENCY), "{number}: {kept}");
            }
        }
        Ok(())
    })?
}

/// [`WHOLE`] with the order's `rate` (a decimal) and `fee`, money in the order's currency stored by
/// `compute`: `deposit * rate` of the same record.
fn with_fee(sales: &mut Json, compute: &Json) -> Result {
    WHOLE(sales)?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    let fields = order["fields"].as_array_mut().ok_or("no fields")?;
    fields.push(json!({
        "name": "rate", "stable_id": 91, "label": "Rate", "help": "Times the deposit",
        "type": { "kind": "decimal", "precision": 16, "scale": 2 },
    }));
    fields.push(json!({
        "name": "fee", "stable_id": 92, "label": "Fee", "help": "The deposit times the rate",
        "type": { "kind": "money", "currency": "currency" }, "readonly": true,
        "compute": compute,
    }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(compute["function"].clone());
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The fee as code that keeps two decimals in any currency (`orderFee`).
const FREE_FEE: Patch<'static> = &|sales| {
    let depends = ["currency", "deposit", "rate"];
    with_fee(
        sales,
        &json!({ "function": "orderFee", "depends": depends, "store": true }),
    )
};

#[test]
fn a_patch_switch_judges_the_same_record_compute_it_sets_off() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FREE_FEE).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let id = one_order(&s, "F1", "17").await?;
        // A PATCH of order `at` with `values` at its current version, and the statements it sent.
        let measured = async |at: i64, values: Json| {
            let version = read_order(&s, at).await?["version"]
                .as_i64()
                .ok_or("no version")?;
            let body = json!({"version": version, "values": values});
            let (answer, sent) = measure(s.patch(ACME, ALICE, "sales:order", at, &body)).await;
            Result::Ok((answer?, sent))
        };
        let patch = async |values: Json| {
            let (answer, _) = measured(id, values).await?;
            Result::Ok(answer)
        };
        let (status, body) = patch(json!({"deposit": "3", "rate": "1.5"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["fee"], json!("4.50"), "{body}");
        // The fee 4.50 never fits the yen: a switch alone and one with the rate it had recompute it
        // to the same 4.50, refused at the fee once the recomputes are done; with a rate giving 7.50,
        // refused by the recompute's write.
        for values in [
            json!({"currency": jpy}),
            json!({"currency": jpy, "rate": "1.5"}),
            json!({"currency": jpy, "rate": "2.5"}),
        ] {
            let refused = patch(values.clone()).await?;
            assert_eq!(
                err(&refused),
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ZN-H870",
                    Some("/values/fee")
                ),
                "{values}: {}",
                refused.1
            );
            let kept = read_order(&s, id).await?;
            assert_eq!(kept["fee"], json!("4.50"), "{values}: {kept}");
            assert_eq!(kept["currency"], json!(CURRENCY), "{values}: {kept}");
        }
        // Orders like F1 before its switch (F2 and F5 with the fee 4.50, F3 and F4 with the fee 6
        // that fits the yen), for the statement counts below.
        let mut like = Vec::new();
        for (number, rate) in [("F2", "1.5"), ("F3", "2"), ("F4", "2"), ("F5", "1.5")] {
            let other = one_order(&s, number, "17").await?;
            let ((status, body), _) =
                measured(other, json!({"deposit": "3", "rate": rate})).await?;
            assert_eq!(status, StatusCode::OK, "{number}: {body}");
            like.push(other);
        }
        let [f2, f3, f4, f5] = like[..] else {
            return Err("four orders".into());
        };
        let ok = |(answer, sent): ((StatusCode, Json), zn_sql::meter::Counts)| {
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
            (answer.1, (sent.statements, sent.round_trips))
        };
        // A rate whose fee fits the yen passes: the fee is judged as recomputed, 6, by the
        // recompute's own write. The switch sends exactly what the same PATCH sends naming the
        // currency the order keeps.
        let (body, switched) = ok(measured(id, json!({"currency": jpy, "rate": "2"})).await?);
        assert_eq!(body["record"]["fee"], json!("6"), "{body}");
        assert_eq!(body["record"]["deposit"], json!("3"), "{body}");
        assert_eq!(body["record"]["currency"], json!(jpy), "{body}");
        let (_, named) = ok(measured(f2, json!({"currency": CURRENCY, "rate": "2"})).await?);
        assert_eq!(switched, named);
        // What naming a currency costs by itself, measured: the same rate change without it.
        let (_, alone) = ok(measured(f5, json!({"rate": "2"})).await?);
        let currency = (named.0 - alone.0, named.1 - alone.1);
        // The same rate with the switch: the fee recomputes to the 6 it held, which no write fits,
        // so the re-fit after the recomputes costs exactly one statement, in its own round trip,
        // more than the same-rate PATCH plus what naming the currency costs.
        let (body, refitted) = ok(measured(f3, json!({"currency": jpy, "rate": "2"})).await?);
        assert_eq!(body["record"]["fee"], json!("6"), "{body}");
        assert_eq!(body["record"]["currency"], json!(jpy), "{body}");
        let (_, kept) = ok(measured(f4, json!({"rate": "2"})).await?);
        assert_eq!(
            refitted,
            (kept.0 + currency.0 + 1, kept.1 + currency.1 + 1),
            "kept {kept:?}, naming the currency {currency:?}"
        );
        Ok(())
    })?
}

// ── a computed amount's re-fit waits for the recomputes (#937, #940) ──

/// [`WHOLE`] with the order's `flat`, money in the order's currency computed by `flatFee` from its
/// currency and terms (`"cents"`: 10.5, anything else 17): a logic compute whose depends reach its
/// currency, so a switch always recomputes it and its re-fit waits for that recompute (#937).
const FLAT: Patch<'static> = &|sales| {
    WHOLE(sales)?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    order["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "flat", "stable_id": 93, "label": "Flat fee", "help": "A fee by the terms",
            "type": { "kind": "money", "currency": "currency" }, "readonly": true,
            "compute": { "function": "flatFee", "depends": ["currency", "terms"], "store": true },
        }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("flatFee"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

/// An order `number` of one line at 17 whose terms are `terms` (its `flat`: 10.50 for `"cents"`,
/// else 17.00); its id.
async fn flat_order(s: &Server, number: &str, terms: &str) -> Result<i64> {
    let id = one_order(s, number, "17").await?;
    let version = read_order(s, id).await?["version"]
        .as_i64()
        .ok_or("no version")?;
    let body = json!({"version": version, "values": {"terms": terms}});
    let (status, body) = s.patch(ACME, ALICE, "sales:order", id, &body).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(id)
}

/// A PATCH of order `id` as Alice with `values` at its current version, and what it sent.
async fn patch_counted(
    s: &Server,
    id: i64,
    values: Json,
) -> Result<((StatusCode, Json), (u32, u32))> {
    let version = read_order(s, id).await?["version"]
        .as_i64()
        .ok_or("no version")?;
    let body = json!({"version": version, "values": values});
    let (answer, sent) = measure(s.patch(ACME, ALICE, "sales:order", id, &body)).await;
    Ok((answer?, (sent.statements, sent.round_trips)))
}

#[test]
fn a_switch_refits_a_computed_amount_its_recompute_leaves_unchanged() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FLAT).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let flat = flat_order(&s, "A1", "cents").await?;
        assert_eq!(read_order(&s, flat).await?["flat"], json!("10.50"));
        // A: the switch recomputes the flat fee to the 10.5 it holds, which writes nothing; the
        // re-fit after the recomputes refuses it, never keeping 10.50 under the yen (#937).
        let (refused, _) = patch_counted(&s, flat, json!({"currency": jpy})).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/flat")
            ),
            "{}",
            refused.1
        );
        let kept = read_order(&s, flat).await?;
        assert_eq!(kept["flat"], json!("10.50"), "{kept}");
        assert_eq!(kept["currency"], json!(CURRENCY), "{kept}");
        // A, a whole fee: unchanged at 17, re-fitted to the yen's no decimals and stored as 17.
        let whole = flat_order(&s, "A2", "whole").await?;
        assert_eq!(read_order(&s, whole).await?["flat"], json!("17.00"));
        let ((status, body), unchanged) =
            patch_counted(&s, whole, json!({"currency": jpy})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["flat"], json!("17"), "{body}");
        assert_eq!(body["record"]["currency"], json!(jpy), "{body}");
        // B: a switch whose recompute changes the fee writes it through the fit, so the re-fit
        // after the recomputes sends nothing. One update either way: the switch whose fee stays
        // sends exactly what the switch whose fee changes sends.
        let moving = flat_order(&s, "B1", "cents").await?;
        let ((status, body), changed) =
            patch_counted(&s, moving, json!({"currency": jpy, "terms": "whole"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["flat"], json!("17"), "{body}");
        assert_eq!(
            unchanged, changed,
            "unchanged {unchanged:?}, changed {changed:?}"
        );
        // B, refused: the recompute's own write refuses a changed fee with cents.
        let cents = flat_order(&s, "B2", "whole").await?;
        let (refused, _) =
            patch_counted(&s, cents, json!({"currency": jpy, "terms": "cents"})).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/flat")
            ),
            "{}",
            refused.1
        );
        let kept = read_order(&s, cents).await?;
        assert_eq!(kept["flat"], json!("17.00"), "{kept}");
        assert_eq!(kept["currency"], json!(CURRENCY), "{kept}");
        // C: a stored amount written with the switch is fitted in the statement, to the new
        // currency; the flat fee goes through A.
        let both = flat_order(&s, "C1", "whole").await?;
        let (refused, _) =
            patch_counted(&s, both, json!({"currency": jpy, "deposit": "3.5"})).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/deposit")
            ),
            "{}",
            refused.1
        );
        let ((status, body), _) =
            patch_counted(&s, both, json!({"currency": jpy, "deposit": "3"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["deposit"], json!("3"), "{body}");
        assert_eq!(body["record"]["flat"], json!("17"), "{body}");
        Ok(())
    })?
}

/// [`FLAT`] with a line `currency` computed from its order's (`lineCurrency`), `line_flat`, money in
/// it computed by `lineFlat` from it and the description (`"cents"`: 10.5, else 17), `copy`, money
/// in it computed by `lineCopy` as the price to two decimals whatever the currency, and `rounded`,
/// money in it by a formula, the price to a whole number, whose depends miss the currency
/// (`sales$order_line$compute$rounded`): a settle's own write of a currency (#940).
const LINE: Patch<'static> = &|sales| {
    FLAT(sales)?;
    let line = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .ok_or("no sales:order_line")?;
    let fields = line["fields"].as_array_mut().ok_or("no fields")?;
    fields.push(json!({
        "name": "currency", "stable_id": 90, "label": "Currency", "help": "The order's currency",
        "type": { "kind": "ref", "target": "base:currency" }, "readonly": true, "required": true,
        "compute": { "function": "lineCurrency", "depends": ["order.currency"], "store": true },
    }));
    fields.push(json!({
        "name": "line_flat", "stable_id": 91, "label": "Line fee", "help": "A fee by the description",
        "type": { "kind": "money", "currency": "currency" }, "readonly": true,
        "compute": { "function": "lineFlat", "depends": ["currency", "description"], "store": true },
    }));
    fields.push(json!({
        "name": "copy", "stable_id": 92, "label": "Copy", "help": "The price to two decimals",
        "type": { "kind": "money", "currency": "currency" }, "readonly": true,
        "compute": { "function": "lineCopy", "depends": ["currency", "price"], "store": true },
    }));
    fields.push(json!({
        "name": "rounded", "stable_id": 97, "label": "Rounded", "help": "The price, a whole number",
        "type": { "kind": "money", "currency": "currency" }, "readonly": true,
        "compute": {
            "function": "sales$order_line$compute$rounded", "depends": ["price"], "store": true,
            "formula": { "op": "round", "args": [{ "field": "price" }], "scale": 0 },
        },
    }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend([
        json!("lineCurrency"),
        json!("lineFlat"),
        json!("lineCopy"),
        json!("sales$order_line$compute$rounded"),
    ]);
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

/// The one line of order `id`: its id and record.
async fn the_line(s: &Server, id: i64) -> Result<(i64, Json)> {
    let fields = ["currency", "line_flat", "copy", "rounded"];
    let find = json!({"filter": ["order", "=", id], "fields": fields});
    let (status, found) = s
        .post(ACME, ALICE, "sales:order_line", "search", &find)
        .await?;
    assert_eq!(status, StatusCode::OK, "{found}");
    let line = found["records"][0].clone();
    Ok((line["id"].as_i64().ok_or("no line")?, line))
}

#[test]
fn a_settle_writing_a_currency_refits_after_the_recomputes() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, LINE).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // An order of two units of one line described `description` at `price` (its total, the
        // sum of the line amounts, a whole number for a price of halves); its id.
        let lined = async |number: &str, description: &str, price: &str| {
            let body = json!({ "values": order(number, RICH, &[(description, "2", price)]) });
            let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            Result::Ok(created["record"]["id"].as_i64().ok_or("no id")?)
        };
        // The order's switch recomputes the line's currency; that write fits `rounded` at once
        // (nothing recomputes it: its value is final) and leaves `line_flat` and `copy` for after
        // their recomputes, which keep 17 and are re-fitted to the yen.
        let id = lined("D1", "whole", "17").await?;
        let (_, line) = the_line(&s, id).await?;
        assert_eq!(
            (&line["currency"], &line["line_flat"], &line["copy"]),
            (&json!(CURRENCY), &json!("17.00"), &json!("17.00")),
            "{line}"
        );
        assert_eq!(line["rounded"], json!("17.00"), "{line}");
        let ((status, body), _) = patch_counted(&s, id, json!({"currency": jpy})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, line) = the_line(&s, id).await?;
        assert_eq!(
            (&line["currency"], &line["line_flat"], &line["copy"]),
            (&json!(jpy), &json!("17"), &json!("17")),
            "{line}"
        );
        assert_eq!(line["rounded"], json!("17"), "{line}");
        // A line fee or a copy left at 10.50 by its recompute is refused after the recomputes.
        // Nothing changes.
        for (number, description, price, field) in [
            ("D2", "cents", "17", "line_flat"),
            ("D3", "whole", "10.5", "copy"),
        ] {
            let id = lined(number, description, price).await?;
            let (refused, _) = patch_counted(&s, id, json!({"currency": jpy})).await?;
            assert_eq!(err(&refused).1, "ZN-H870", "{number}: {}", refused.1);
            assert!(
                refused.1.to_string().contains(field),
                "{number}: {}",
                refused.1
            );
            let (_, line) = the_line(&s, id).await?;
            assert_eq!(line["currency"], json!(CURRENCY), "{number}: {line}");
            assert_eq!(read_order(&s, id).await?["currency"], json!(CURRENCY));
        }
        // A write set setting the line's price and the order's currency, in either order: the
        // copy's group and the rounded price's are due in the same settle round as the line
        // currency's, so the currency's write leaves both for their recomputes (#940), and the
        // switch is judged on the recomputed 17, never the stale 10.50; a recomputed 12.50 is refused.
        for (to, passes) in [("17", true), ("12.5", false)] {
            for line_first in [true, false] {
                let number = format!("D{to}{}", u8::from(line_first));
                let id = lined(&number, "whole", "10.5").await?;
                let (line, _) = the_line(&s, id).await?;
                let price = json!({"op": "update", "model": "sales:order_line",
                                   "id": line.to_string(), "values": {"price": to}});
                let currency = json!({"op": "update", "model": "sales:order",
                                      "id": id.to_string(), "values": {"currency": jpy}});
                let ops = if line_first {
                    json!([price, currency])
                } else {
                    json!([currency, price])
                };
                let (status, body) = run_ops(&s, id, &ops).await?;
                let (_, after) = the_line(&s, id).await?;
                if passes {
                    assert_eq!(status, StatusCode::OK, "{number}: {body}");
                    assert_eq!(after["copy"], json!("17"), "{number}: {after}");
                    assert_eq!(after["rounded"], json!("17"), "{number}: {after}");
                    assert_eq!(after["currency"], json!(jpy), "{number}: {after}");
                } else {
                    assert_eq!(
                        err(&(status, body.clone())).1,
                        "ZN-H870",
                        "{number}: {body}"
                    );
                    assert_eq!(after["copy"], json!("10.50"), "{number}: {after}");
                    assert_eq!(after["rounded"], json!("11.00"), "{number}: {after}");
                    assert_eq!(after["currency"], json!(CURRENCY), "{number}: {after}");
                }
            }
        }
        Ok(())
    })?
}

#[test]
fn the_refits_left_go_in_pages_and_one_unfit_row_refuses_the_whole_write() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FLAT).await?;
        s.state.set_recompute_page(2);
        // A late set only warns: the pages below are of two ids only if it took.
        assert_eq!(s.state.recompute_page(), 2);
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // Five orders in a row with terms `terms`; the first id.
        let five = async |prefix: &str, terms: [&str; 5]| {
            let mut ids = Vec::new();
            for (i, t) in terms.iter().enumerate() {
                ids.push(flat_order(&s, &format!("{prefix}{i}"), t).await?);
            }
            let first = ids[0];
            assert_eq!(ids, (first..first + 5).collect::<Vec<_>>(), "ids in a row");
            Result::Ok(first)
        };
        // One write run (`run_range`) of the five with `values`, and what it sent.
        let range = async |first: i64, values: Json| {
            let body = json!({ "ids": [first], "args": {
                "first": first, "count": 5, "values": values.to_string(),
            } });
            let (answer, sent) =
                measure(s.post(ACME, MIA, "sales:order", "actions/run_range", &body)).await;
            Result::Ok((answer?, (sent.statements, sent.round_trips)))
        };
        // All five fees stay at 17 across the switch: re-fitted after the recomputes in pages of
        // two, three statements in their own round trips; the same run whose fees change to 17
        // writes them in the recompute's three pages instead, and sends exactly as much.
        let whole = five("P", ["whole"; 5]).await?;
        let ((status, body), unchanged) = range(whole, json!({"currency": jpy})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cents = five("Q", ["cents"; 5]).await?;
        let ((status, body), changed) =
            range(cents, json!({"currency": jpy, "terms": "whole"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            unchanged, changed,
            "unchanged {unchanged:?}, changed {changed:?}"
        );
        for id in (whole..whole + 5).chain(cents..cents + 5) {
            let order = read_order(&s, id).await?;
            assert_eq!(
                (&order["flat"], &order["currency"]),
                (&json!("17"), &json!(jpy)),
                "{order}"
            );
        }
        // One fee of 10.50 on the second page refuses the whole write: nothing is kept.
        let mixed = five("M", ["whole", "whole", "cents", "whole", "whole"]).await?;
        let (refused, _) = range(mixed, json!({"currency": jpy})).await?;
        assert_eq!(
            err(&refused).0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            refused.1
        );
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        for id in mixed..mixed + 5 {
            let order = read_order(&s, id).await?;
            assert_eq!(order["currency"], json!(CURRENCY), "{order}");
        }
        Ok(())
    })?
}

#[test]
fn three_decimals_fit_and_a_switch_to_two_refits_them() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        s.owner(
            "INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'KWD', 3), \
             (1, 'TWO', 2)",
        )
        .await?;
        let kwd = currency_id(&s, "KWD").await?;
        let two = currency_id(&s, "TWO").await?;
        let id = one_order(&s, "K1", "1").await?;
        let set = async |values: Json| {
            let (answer, _) = patch_counted(&s, id, values).await?;
            Result::Ok(answer)
        };
        let (status, body) = set(json!({"currency": kwd, "deposit": "1.234"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["deposit"], json!("1.234"), "{body}");
        let refused = set(json!({"deposit": "1.2345"})).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H870",
                Some("/values/deposit")
            ),
            "{}",
            refused.1
        );
        // A switch to two decimals refuses 1.234 and passes 1.230, stored as 1.23.
        let refused = set(json!({"currency": two})).await?;
        assert_eq!(err(&refused).2, Some("/values/deposit"), "{}", refused.1);
        let (status, body) = set(json!({"deposit": "1.23"})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["deposit"], json!("1.230"), "{body}");
        let (status, body) = set(json!({"currency": two})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["deposit"], json!("1.23"), "{body}");
        Ok(())
    })?
}

/// [`DEPOSIT`] with a line `currency` and `rate` computed together by `lineRate` (its order's
/// currency; 2 when its order's terms are `double`, else 1), and `fee`, money in that currency stored
/// by `compute` as price times rate: a settle group writing a currency and an input of an amount in
/// it (#940).
fn with_rate(sales: &mut Json, compute: &Json) -> Result {
    DEPOSIT(sales)?;
    let line = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .ok_or("no sales:order_line")?;
    let fields = line["fields"].as_array_mut().ok_or("no fields")?;
    let both = json!({ "function": "lineRate", "depends": ["order.currency", "order.terms"],
                       "store": true });
    fields.push(json!({
        "name": "currency", "stable_id": 90, "label": "Currency", "help": "The order's currency",
        "type": { "kind": "ref", "target": "base:currency" }, "readonly": true, "required": true,
        "compute": both,
    }));
    fields.push(json!({
        "name": "rate", "stable_id": 91, "label": "Rate", "help": "By the order's terms",
        "type": { "kind": "decimal", "precision": 16, "scale": 2 }, "readonly": true,
        "compute": both,
    }));
    fields.push(json!({
        "name": "fee", "stable_id": 92, "label": "Fee", "help": "The price times the rate",
        "type": { "kind": "money", "currency": "currency" }, "readonly": true,
        "compute": compute,
    }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend([json!("lineRate"), compute["function"].clone()]);
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The line fee as code that keeps two decimals in any currency (`lineFee`).
const FREE_RATE: Patch<'static> = &|sales| {
    let depends = ["currency", "price", "rate"];
    with_rate(
        sales,
        &json!({ "function": "lineFee", "depends": depends, "store": true }),
    )
};

#[test]
fn a_settle_group_writing_a_currency_and_an_input_defers_the_amount_it_feeds() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FREE_RATE).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // An order of `quantity` units at `price` (a whole total either way); the switch to the
        // yen doubles the rate in the same group write as the line currency. The fee's group
        // watches the rate, so that write sets it off: the fee is judged as recomputed, never on
        // the stale value the currency's write found.
        for (number, quantity, price, fee) in
            [("G1", "2", "5.5", Some("11")), ("G2", "4", "5.25", None)]
        {
            let body = json!({ "values": order(number, RICH, &[("Pens", quantity, price)]) });
            let (status, created) = s.post(ACME, ALICE, "sales:order", "records", &body).await?;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            let id = created["record"]["id"].as_i64().ok_or("no id")?;
            let find = json!({"filter": ["order", "=", id], "fields": ["currency", "rate", "fee"]});
            let line = async || {
                let (status, found) = s
                    .post(ACME, ALICE, "sales:order_line", "search", &find)
                    .await?;
                assert_eq!(status, StatusCode::OK, "{found}");
                Result::Ok(found["records"][0].clone())
            };
            let before = line().await?;
            assert_eq!(before["rate"], json!("1.00"), "{before}");
            let (answer, _) =
                patch_counted(&s, id, json!({"currency": jpy, "terms": "double"})).await?;
            let after = line().await?;
            if let Some(fee) = fee {
                assert_eq!(answer.0, StatusCode::OK, "{number}: {}", answer.1);
                assert_eq!(after["fee"], json!(fee), "{number}: {after}");
                assert_eq!(after["currency"], json!(jpy), "{number}: {after}");
            } else {
                // A recomputed 10.50 is refused by the fee's own write: nothing changes.
                assert_eq!(
                    err(&answer),
                    (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "ZN-H870",
                        Some("/values/fee")
                    ),
                    "{number}: {}",
                    answer.1
                );
                assert_eq!(after, before, "{number}");
            }
        }
        Ok(())
    })?
}

/// [`LINE`] with a plain amount on the line in its computed currency (`paid`), and lines deletable
/// only once their stored currency is not the one they were made in.
const PAID: Patch<'static> = &|sales| {
    LINE(sales)?;
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order_line")?
        .push(json!({
            "name": "paid", "stable_id": 93, "label": "Paid", "help": "Paid on the line",
            "type": { "kind": "money", "currency": "currency" },
        }));
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "moved_on", "model": "sales:order_line",
            "filter": ["currency", "!=", CURRENCY], "ops": { "delete": true },
        }));
    Ok(())
};

/// A delete whose rule reads a stored currency settles it in the middle of the set: the amounts in
/// it wait for the end of the set, a plain one and a computed one alike, so a later op that makes
/// them fit is heard, and one that leaves them unfit is refused then.
#[test]
fn a_currency_settled_before_a_delete_leaves_its_amounts_to_the_end_of_the_set() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, PAID).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // An order of two units of one line at 10.50 (its total is whole), 10.50 paid on it, and a
        // line of 1 beside it, which goes.
        let mut n = 0;
        let mut pair = async || {
            n += 1;
            let two = [("Pens", "2", "10.5"), ("Ink", "1", "1")];
            let two = order(&format!("P{n}"), RICH, &two);
            let id = s.create(ACME, ALICE, "sales:order", &two).await?;
            let mut lines = [0, 0];
            for (line, description) in lines.iter_mut().zip(["Pens", "Ink"]) {
                let filter = json!([["order", "=", id], ["description", "=", description]]);
                let find = json!({ "filter": { "and": filter }, "fields": ["price"] });
                let (status, found) = s
                    .post(ACME, ALICE, "sales:order_line", "search", &find)
                    .await?;
                assert_eq!(status, StatusCode::OK, "{found}");
                *line = found["records"][0]["id"].as_i64().ok_or("no line")?;
            }
            let [line, gone] = lines;
            let version = line_record(&s, line).await?["version"].clone();
            let body = json!({"version": version, "values": {"paid": "10.50"}});
            let (status, body) = s
                .patch(ACME, ALICE, "sales:order_line", line, &body)
                .await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            Result::Ok((id, line, gone))
        };
        let switch = |id: i64| {
            json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                   "values": {"currency": jpy}})
        };
        let write = |line: i64, values: Json| {
            json!({"op": "update", "model": "sales:order_line", "id": line.to_string(),
                   "values": values})
        };
        let delete = |line: i64| json!({"op": "delete", "model": "sales:order_line", "id": line.to_string()});
        // Both amounts written to fit after the delete: all apply.
        let (id, line, gone) = pair().await?;
        let fitting = write(line, json!({"price": "100", "paid": "100"}));
        let set = json!([switch(id), delete(gone), fitting]);
        let (status, body) = run_ops(&s, id, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = line_record(&s, line).await?;
        assert_eq!(
            (&after["currency"], &after["paid"], &after["copy"]),
            (&json!(jpy), &json!("100"), &json!("100")),
            "{after}"
        );
        assert_eq!(s.state.run_meter().snapshot().settles_named, 1);
        // Either left at 10.50 is refused at the end, and nothing is written.
        for (what, values) in [
            ("copy", json!({"paid": "100"})),
            ("paid", json!({"price": "100"})),
        ] {
            let (id, line, gone) = pair().await?;
            let set = json!([switch(id), delete(gone), write(line, values)]);
            let refused = run_ops(&s, id, &set).await?;
            assert_eq!(err(&refused).1, "ZN-H870", "{what}: {}", refused.1);
            assert!(
                refused.1.to_string().contains(what),
                "{what}: {}",
                refused.1
            );
            assert_eq!(line_record(&s, line).await?["currency"], json!(CURRENCY));
            assert_eq!(read_order(&s, id).await?["currency"], json!(CURRENCY));
            line_record(&s, gone).await?;
        }
        // Without the switch before it the line stays in its first currency, out of the rule.
        let (id, _, gone) = pair().await?;
        let refused = run_ops(&s, id, &json!([delete(gone), switch(id)])).await?;
        assert_eq!(err(&refused).1, "ZN-H406", "{}", refused.1);
        Ok(())
    })?
}

/// [`LINE`] with lines deletable only by their stored currency and their computed `copy` in it.
const JUDGED: Patch<'static> = &|sales| {
    LINE(sales)?;
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "small_copy", "model": "sales:order_line",
            "filter": { "and": [["currency", "=", CURRENCY], ["copy", "<", "100"]] },
            "ops": { "delete": true },
        }));
    Ok(())
};

/// An amount the rule reads is computed at the delete, so it must fit its currency there, though
/// the row then goes: stricter than the end of the set, which finds the row gone. The values of the
/// deleted row are all the rule reads, so an amount of another line, unfit until a later op writes
/// it, is not computed there and refuses nothing.
#[test]
fn an_amount_a_delete_rule_reads_must_fit_its_currency_at_the_delete() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, JUDGED).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let id = one_order(&s, "J1", "10.5").await?;
        let line = the_line(&s, id).await?.0;
        let other = one_order(&s, "J2", "1").await?;
        let gone = the_line(&s, other).await?.0;
        let price = |price: &str| {
            json!({"op": "update", "model": "sales:order_line", "id": line.to_string(),
                   "values": {"price": price}})
        };
        let switch = json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                            "values": {"currency": jpy}});
        let delete =
            |id: i64| json!({"op": "delete", "model": "sales:order_line", "id": id.to_string()});
        // Unfit there: refused for the amount. Fit there: judged, and out of the rule by its currency.
        for (to, code) in [("11.5", "ZN-H870"), ("11", "ZN-H406")] {
            let set = json!([switch, price(to), delete(line)]);
            let refused = run_ops(&s, id, &set).await?;
            assert_eq!(err(&refused).1, code, "{to}: {}", refused.1);
            assert_eq!(refused.1.to_string().contains("copy"), to == "11.5", "{to}");
            assert_eq!(read_order(&s, id).await?["currency"], json!(CURRENCY));
            line_record(&s, line).await?;
        }
        // Both settles are counted, the one that failed on the amount too.
        let before = s.state.run_meter().snapshot().settles_named;
        assert_eq!(before, 2);
        // The line is in the yen before the set: a switch in it would make due the currency that feeds
        // every copy, and the delete would settle them all.
        let (status, body) = run_ops(&s, id, &json!([price("10"), switch])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let set = json!([price("11.5"), delete(gone), price("100")]);
        let (status, body) = run_ops(&s, id, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(line_record(&s, line).await?["copy"], json!("100"));
        assert_eq!(s.state.run_meter().snapshot().settles_named, before);
        Ok(())
    })?
}

/// Line `id` as Alice reads it.
async fn line_record(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, "sales:order_line", id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["record"].clone())
}

/// The same for a value two computes away: an order may be deleted only while its total is small,
/// and an order moves to a currency without decimals while its two lines, of 10.50 each, go to
/// whole prices one before and one after a delete of another order. The total between them, by code
/// that keeps two decimals, is 20.50, which its currency cannot hold, so the set is refused there;
/// with the delete last the total is 20 and all of it applies.
#[test]
fn a_total_between_two_lines_must_fit_its_currency_at_a_delete_reading_it() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, &|sales| {
            FREE_TOTAL(sales)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "small_order", "model": "sales:order",
                    "filter": ["total", "<", "1000"], "ops": { "delete": true },
                }));
            Ok(())
        })
        .await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let two = order("L1", RICH, &[("Pens", "1", "10.5"), ("Ink", "1", "10.5")]);
        let id = s.create(ACME, ALICE, "sales:order", &two).await?;
        let gone = one_order(&s, "L2", "1").await?;
        let find = json!({"filter": ["order", "=", id], "fields": ["price"]});
        let (status, found) = s
            .post(ACME, ALICE, "sales:order_line", "search", &find)
            .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        let line = |at: usize| {
            let line = found["records"][at]["id"].as_i64().unwrap_or_default();
            json!({"op": "update", "model": "sales:order_line", "id": line.to_string(),
                   "values": {"price": "10"}})
        };
        let switch = json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                            "values": {"currency": jpy}});
        let delete = json!({"op": "delete", "model": "sales:order", "id": gone.to_string()});
        let refused = run_ops(&s, id, &json!([switch, line(0), delete, line(1)])).await?;
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        assert!(refused.1.to_string().contains("total"), "{}", refused.1);
        let kept = read_order(&s, id).await?;
        assert_eq!(
            (&kept["currency"], &kept["total"]),
            (&json!(CURRENCY), &json!("21.00"))
        );
        read_order(&s, gone).await?;
        let set = json!([switch, line(0), line(1), delete]);
        let (status, body) = run_ops(&s, id, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(read_order(&s, id).await?["total"], json!("20"));
        Ok(())
    })?
}

/// [`LINE`] with lines deletable only by their computed `copy`.
const COPIED: Patch<'static> = &|sales| {
    LINE(sales)?;
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "small_copy", "model": "sales:order_line",
            "filter": ["copy", "<", "100"], "ops": { "delete": true },
        }));
    Ok(())
};

/// An amount is fitted to the computed currency the ops so far leave, whether its depends name that
/// currency (`copy`) or miss it (`rounded`, whose decimals show what it was fitted to) (#992): a line
/// in a currency without decimals moves to one with two and takes a price of 10.50, which fits,
/// whether the set deletes nothing, another line, or that line itself under a rule on the amount,
/// which settles it first. The move back is refused.
#[test]
fn an_amount_is_fitted_to_the_currency_the_ops_before_a_delete_leave() -> Result {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Goes {
        Nothing,
        Another,
        Itself,
    }
    zn_sql::block_on(async {
        let s = shop_patched(1_000, COPIED).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let cases = [Goes::Nothing, Goes::Another, Goes::Itself]
            .into_iter()
            .flat_map(|goes| [(goes, false), (goes, true)]);
        for (n, (goes, price_first)) in cases.enumerate() {
            let two = order(&format!("C{n}"), RICH, &[("Pens", "2", "10")]);
            let id = s.create(ACME, ALICE, "sales:order", &two).await?;
            let ((status, body), _) = patch_counted(&s, id, json!({"currency": jpy})).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let (line, before) = the_line(&s, id).await?;
            assert_eq!(before["copy"], json!("10"), "{before}");
            let other = one_order(&s, &format!("K{n}"), "1").await?;
            let another = the_line(&s, other).await?.0;
            let set = |currency: i64| {
                let mut ops = vec![
                    json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                           "values": {"currency": currency}}),
                    json!({"op": "update", "model": "sales:order_line", "id": line.to_string(),
                           "values": {"price": "10.5"}}),
                ];
                if price_first {
                    ops.reverse();
                }
                let gone = match goes {
                    Goes::Nothing => return json!(ops),
                    Goes::Another => another,
                    Goes::Itself => line,
                };
                ops.push(json!({"op": "delete", "model": "sales:order_line",
                                "id": gone.to_string()}));
                json!(ops)
            };
            // Still in the currency without decimals the amount does not fit, and nothing changes.
            let refused = run_ops(&s, id, &set(jpy)).await?;
            assert_eq!(err(&refused).1, "ZN-H870", "{goes:?}: {}", refused.1);
            line_record(&s, line).await?;
            let settles = s.state.run_meter().snapshot().settles_named;
            let (status, body) = run_ops(&s, id, &set(CURRENCY)).await?;
            assert_eq!(status, StatusCode::OK, "{goes:?} {price_first}: {body}");
            let settled = s.state.run_meter().snapshot().settles_named - settles;
            // The line's currency is due and feeds the copy the rule reads, so a delete of another
            // line settles it too.
            assert_eq!(settled, u64::from(goes != Goes::Nothing), "{goes:?}");
            let read = s.get(ACME, ALICE, "sales:order_line", line).await?;
            if goes == Goes::Itself {
                assert_eq!(read.0, StatusCode::NOT_FOUND, "{}", read.1);
                continue;
            }
            let after = &read.1["record"];
            assert_eq!(
                (&after["currency"], &after["copy"], &after["rounded"]),
                (&json!(CURRENCY), &json!("10.50"), &json!("11.00")),
                "{goes:?}: {after}"
            );
        }
        // Moved the other way: 10.50 fits until the currency's own write.
        let id = one_order(&s, "C9", "10").await?;
        let line = the_line(&s, id).await?.0;
        let another = the_line(&s, one_order(&s, "K9", "1").await?).await?.0;
        let set = json!([
            {"op": "update", "model": "sales:order", "id": id.to_string(), "values": {"currency": jpy}},
            {"op": "update", "model": "sales:order_line", "id": line.to_string(), "values": {"price": "10.5"}},
            {"op": "delete", "model": "sales:order_line", "id": another.to_string()},
        ]);
        let refused = run_ops(&s, id, &set).await?;
        assert_eq!(err(&refused).1, "ZN-H870", "{}", refused.1);
        assert_eq!(line_record(&s, line).await?["currency"], json!(CURRENCY));
        line_record(&s, another).await?;
        Ok(())
    })?
}

/// [`LINE`] with its `copy` and `rounded` declared before the line currency.
const COPY_FIRST: Patch<'static> = &|sales| {
    LINE(sales)?;
    let fields = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order_line")?;
    for name in ["copy", "rounded"] {
        let at = fields.iter().position(|f| f["name"] == name);
        let field = fields.remove(at.ok_or("no such field")?);
        fields.insert(0, field);
    }
    Ok(())
};

/// [`LINE`] with the line currency two computes away: the order's `billed` (`billedCurrency`, its
/// currency), then the line's (`lineBilled`).
const BILLED: Patch<'static> = &|sales| {
    LINE(sales)?;
    let model = |id: &'static str| move |m: &&mut Json| m["id"] == id;
    let models = sales["models"].as_array_mut().ok_or("no models")?;
    models
        .iter_mut()
        .find(model("sales:order"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order")?
        .push(json!({
            "name": "billed", "stable_id": 94, "label": "Billed in", "help": "The order's currency",
            "type": { "kind": "ref", "target": "base:currency" }, "readonly": true,
            "compute": { "function": "billedCurrency", "depends": ["currency"], "store": true },
        }));
    let currency = models
        .iter_mut()
        .find(model("sales:order_line"))
        .and_then(|m| m["fields"].as_array_mut())
        .and_then(|f| f.iter_mut().find(|f| f["name"] == "currency"))
        .ok_or("no line currency")?;
    currency["compute"] =
        json!({ "function": "lineBilled", "depends": ["order.billed"], "store": true });
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend([json!("billedCurrency"), json!("lineBilled")]);
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

/// The same at the end of a set, with no delete in it: the amount runs after its currency whether
/// its group is declared first or the currency is due only once another compute has run, and one
/// that does not fit the new currency is refused as ever.
#[test]
fn an_amount_recomputes_after_the_currency_it_is_fitted_to() -> Result {
    for patch in [COPY_FIRST, BILLED] {
        zn_sql::block_on(async {
            let s = shop_patched(1_000, patch).await?;
            s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
                .await?;
            let jpy = currency_id(&s, "JPY").await?;
            let two = order("E1", RICH, &[("Pens", "2", "17")]);
            let id = s.create(ACME, ALICE, "sales:order", &two).await?;
            let line = the_line(&s, id).await?.0;
            let set = |currency: i64, price: &str| {
                json!([
                    {"op": "update", "model": "sales:order", "id": id.to_string(),
                     "values": {"currency": currency}},
                    {"op": "update", "model": "sales:order_line", "id": line.to_string(),
                     "values": {"price": price}},
                ])
            };
            for (currency, price, fitted) in [
                (jpy, "18", Some(("18", "18"))),
                (CURRENCY, "10.5", Some(("10.50", "11.00"))),
                (jpy, "12.5", None),
            ] {
                let (status, body) = run_ops(&s, id, &set(currency, price)).await?;
                let (_, after) = the_line(&s, id).await?;
                if let Some((copy, rounded)) = fitted {
                    assert_eq!(status, StatusCode::OK, "{price}: {body}");
                    assert_eq!(
                        (&after["currency"], &after["copy"], &after["rounded"]),
                        (&json!(currency), &json!(copy), &json!(rounded)),
                        "{price}"
                    );
                } else {
                    assert!(body.to_string().contains("copy"), "{price}: {body}");
                    assert_eq!(err(&(status, body)).1, "ZN-H870", "{price}");
                    assert_eq!(after["copy"], json!("10.50"), "{price}: {after}");
                }
            }
            Result::Ok(())
        })??;
    }
    Ok(())
}

/// [`LINE`] with `discount` and `net` (`lineNet`: `copy` less `discount`, refused below zero) on the
/// line: a compute reading an amount in a computed currency.
const NET: Patch<'static> = &|sales| {
    LINE(sales)?;
    let fields = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order_line")?;
    let decimal = json!({ "kind": "decimal", "precision": 16, "scale": 2 });
    fields.push(json!({
        "name": "discount", "stable_id": 95, "label": "Discount", "help": "Off the copy",
        "type": decimal,
    }));
    fields.push(json!({
        "name": "net", "stable_id": 96, "label": "Net", "help": "The copy less the discount",
        "type": decimal, "readonly": true,
        "compute": { "function": "lineNet", "depends": ["copy", "discount"], "store": true },
    }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("lineNet"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

/// What reads an amount in a computed currency runs after the amount, which runs after its currency:
/// never on the old amount beside the new values of the set, and once.
#[test]
fn a_compute_reading_an_amount_runs_once_after_it_and_its_currency() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, NET).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let mut counts = Vec::new();
        // The first warms the caches. The discount makes the net due from the start, where on the old
        // copy of 10 it would fail (50) or be written twice (5); without one only the copy does. The
        // last two keep the currency.
        for (n, currency, discount, net) in [
            (0, CURRENCY, Some("5"), "95.00"),
            (1, CURRENCY, Some("50"), "50.00"),
            (2, CURRENCY, Some("5"), "95.00"),
            (3, CURRENCY, None, "100.00"),
            (4, jpy, Some("5"), "95.00"),
            (5, jpy, None, "100.00"),
        ] {
            let one = order(&format!("N{n}"), RICH, &[("Pens", "2", "10")]);
            let id = s.create(ACME, ALICE, "sales:order", &one).await?;
            let ((status, body), _) = patch_counted(&s, id, json!({"currency": jpy})).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let line = the_line(&s, id).await?.0;
            let mut values = json!({ "price": "100" });
            if let Some(discount) = discount {
                values["discount"] = json!(discount);
            }
            let set = json!([
                {"op": "update", "model": "sales:order", "id": id.to_string(),
                 "values": {"currency": currency}},
                {"op": "update", "model": "sales:order_line", "id": line.to_string(), "values": values},
            ]);
            let (answer, wire) = zn_testkit::measure(run_ops(&s, id, &set)).await;
            let (status, body) = answer?;
            assert_eq!(status, StatusCode::OK, "{discount:?}: {body}");
            let after = line_record(&s, line).await?;
            assert_eq!(
                (&after["copy"], &after["net"]),
                (
                    &json!(if currency == jpy { "100" } else { "100.00" }),
                    &json!(net)
                ),
                "{after}"
            );
            counts.push(wire.statements);
        }
        // Due from the start or only through the copy's write, the net runs once, with a new currency
        // or without.
        let more = |due: usize, plain: usize| i64::from(counts[due]) - i64::from(counts[plain]);
        assert_eq!(
            [more(1, 3), more(2, 3), more(4, 5)],
            [0, 0, 0],
            "run once: {counts:?}"
        );
        Ok(())
    })?
}

/// A currency computed from the amount in it (its depends name the amount) is a loop with it: they run
/// together, the amount first, and the write ends, with the amount in the new currency.
#[test]
fn a_currency_an_amount_feeds_runs_after_it_and_the_write_ends() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, &|sales| {
            LINE(sales)?;
            sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
                .and_then(|m| m["fields"].as_array_mut())
                .and_then(|f| f.iter_mut().find(|f| f["name"] == "currency"))
                .ok_or("no line currency")?["compute"]["depends"] =
                json!(["rounded", "order.currency"]);
            Ok(())
        })
        .await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        let id = one_order(&s, "F1", "17").await?;
        let line = the_line(&s, id).await?.0;
        for (currency, rounded) in [(jpy, "18"), (CURRENCY, "19.00")] {
            let set = json!([
                {"op": "update", "model": "sales:order", "id": id.to_string(),
                 "values": {"currency": currency}},
                {"op": "update", "model": "sales:order_line", "id": line.to_string(),
                 "values": {"price": rounded}},
            ]);
            let (status, body) = run_ops(&s, id, &set).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let after = line_record(&s, line).await?;
            assert_eq!(
                (&after["currency"], &after["rounded"]),
                (&json!(currency), &json!(rounded)),
                "{after}"
            );
        }
        Ok(())
    })?
}

// ── a total over lines in two currencies (docs/decisions.md 7.20 part 5) | #996 ──

/// Adds `more` to the fields of `model`.
fn add_fields(sales: &mut Json, model: &str, more: Vec<Json>) -> Result {
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == model))
        .ok_or("no such model")?["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .extend(more);
    Ok(())
}

/// The examples with a line `cost`, money in the line's own `cost_in`, and the order's stored
/// `name` of type `kind`, the sum of `path`'s costs cut to `scale` (`sales$order$compute$<name>` in
/// the test logic).
fn with_costs(
    sales: &mut Json,
    name: &str,
    kind: &Json,
    path: &str,
    scale: &Json,
    depends: &[&str],
) -> Result {
    add_fields(
        sales,
        "sales:order_line",
        vec![
            json!({"name": "cost_in", "stable_id": 90, "label": "Cost currency", "help": "What the cost is in",
                   "type": {"kind": "ref", "target": "base:currency"}, "required": true}),
            json!({"name": "cost", "stable_id": 91, "label": "Cost", "help": "What the line costs us",
                   "type": {"kind": "money", "currency": "cost_in"}}),
        ],
    )?;
    let function = format!("sales$order$compute${name}");
    add_fields(
        sales,
        "sales:order",
        vec![
            json!({"name": name, "stable_id": 90, "label": "Costs", "help": "What the lines cost us",
                   "type": kind, "readonly": true,
                   "compute": {"function": function, "store": true, "depends": depends,
                               "formula": {"op": "round", "scale": scale, "args": [
                                   {"op": "sum", "path": path, "of": {"field": "cost"}}]}}}),
        ],
    )?;
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!(function));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// The order's `costs`: money, cut to the order's currency.
const COSTS: Patch<'static> = &|sales| {
    let depends = [
        "lines.cost",
        "lines.cost_in",
        "currency",
        "currency.decimals",
    ];
    let money = json!({"kind": "money", "currency": "currency"});
    let scale = json!("currency");
    with_costs(sales, "costs", &money, "lines", &scale, &depends)
};

/// The shop with `patch` and a second currency, and that currency's id.
async fn costs_shop(patch: Patch<'_>) -> Result<(Server, i64)> {
    let s = shop_patched(1_000, patch).await?;
    s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'USD', 2)")
        .await?;
    let usd = currency_id(&s, "USD").await?;
    Ok((s, usd))
}

/// Sends an order with a line per `(cost, its currency)`.
async fn costed(s: &Server, number: &str, costs: &[(Json, i64)]) -> Result<(StatusCode, Json)> {
    let mut values = order(number, RICH, &vec![("Part", "1", "1"); costs.len()]);
    for (i, (cost, currency)) in costs.iter().enumerate() {
        values["lines"][i]["cost"] = cost.clone();
        values["lines"][i]["cost_in"] = json!(currency);
    }
    let body = json!({ "values": values });
    s.post(ACME, ALICE, "sales:order", "records", &body).await
}

/// The refusal of a mixed total: `422 ZN-H423`, the bundle's code in its text.
fn assert_mixed(answer: &(StatusCode, Json), what: &str) {
    let (status, code, _) = err(answer);
    assert_eq!(
        (status, code),
        (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H423"),
        "{what}: {}",
        answer.1
    );
    assert!(
        answer.1.to_string().contains("ZN-H871"),
        "{what}: {}",
        answer.1
    );
}

/// The ids of order `id`'s lines, in id order.
async fn line_ids(s: &Server, id: i64) -> Result<Vec<i64>> {
    let find = json!({"filter": ["order", "=", id], "fields": ["cost"]});
    let (status, found) = s
        .post(ACME, ALICE, "sales:order_line", "search", &find)
        .await?;
    assert_eq!(status, StatusCode::OK, "{found}");
    let mut ids: Vec<i64> = found["records"]
        .as_array()
        .ok_or("no records")?
        .iter()
        .filter_map(|r| r["id"].as_i64())
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

#[test]
fn a_total_over_two_currencies_is_refused_and_nothing_is_stored() -> Result {
    zn_sql::block_on(async {
        let (s, usd) = costs_shop(COSTS).await?;
        let count = async || -> Result<usize> {
            let find = json!({"filter": ["number", "starts_with", "M"], "fields": ["number"]});
            let (status, found) = s.post(ACME, ALICE, "sales:order", "search", &find).await?;
            assert_eq!(status, StatusCode::OK, "{found}");
            Ok(found["records"].as_array().ok_or("no records")?.len())
        };
        // Two currencies, one that is not the order's, and a line in another currency with no cost:
        // every line counts.
        for (number, lines) in [
            ("M1", vec![(json!("100"), CURRENCY), (json!("100"), usd)]),
            ("M2", vec![(json!("100"), usd), (json!("100"), usd)]),
            ("M3", vec![(json!("100"), CURRENCY), (Json::Null, usd)]),
        ] {
            assert_mixed(&costed(&s, number, &lines).await?, number);
        }
        assert_eq!(count().await?, 0, "nothing of a refused order is stored");
        // One currency adds up.
        let lines = [(json!("100"), CURRENCY), (json!("0.5"), CURRENCY)];
        let (status, body) = costed(&s, "M4", &lines).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["record"]["costs"], json!("100.50"), "{body}");
        assert_eq!(count().await?, 1);
        Ok(())
    })?
}

#[test]
fn a_line_or_order_whose_currency_changes_is_checked() -> Result {
    zn_sql::block_on(async {
        let (s, usd) = costs_shop(COSTS).await?;
        let lines = [(json!("100"), CURRENCY), (json!("100"), CURRENCY)];
        let (status, body) = costed(&s, "L1", &lines).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["record"]["id"].as_i64().ok_or("no id")?;
        let ids = line_ids(&s, id).await?;
        let line = |i: usize| {
            json!({"op": "update", "model": "sales:order_line", "id": ids[i].to_string(),
                   "values": {"cost_in": usd}})
        };
        let own = json!({"op": "update", "model": "sales:order", "id": id.to_string(),
                         "values": {"currency": usd}});
        // One line's currency, no amount touched; the order's own; all but one line.
        for (what, ops) in [
            ("one line", json!([line(0)])),
            ("the order", json!([own])),
            ("the order and one line", json!([own, line(0)])),
            ("both lines", json!([line(0), line(1)])),
        ] {
            assert_mixed(&run_ops(&s, id, &ops).await?, what);
            let kept = read_order(&s, id).await?;
            assert_eq!(
                (&kept["currency"], &kept["costs"]),
                (&json!(CURRENCY), &json!("200.00")),
                "{what}"
            );
        }
        // The order and every line in one write set: judged once all are written, in any order.
        let (status, body) = run_ops(&s, id, &json!([line(0), own, line(1)])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let order = read_order(&s, id).await?;
        assert_eq!(
            (&order["currency"], &order["costs"]),
            (&json!(usd), &json!("200.00")),
            "{order}"
        );
        Ok(())
    })?
}

/// Creates an order of [`costed`] and returns its id and its lines' ids.
async fn costed_order(s: &Server, number: &str, costs: &[(Json, i64)]) -> Result<(i64, Vec<i64>)> {
    let (status, body) = costed(s, number, costs).await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["record"]["id"].as_i64().ok_or("no id")?;
    Ok((id, line_ids(s, id).await?))
}

/// An update of `values` on record `id` of `model`, as an op of `run_ops`.
fn update(model: &str, id: i64, values: &Json) -> Json {
    json!({"op": "update", "model": model, "id": id.to_string(), "values": values})
}

#[test]
fn a_line_moved_to_an_order_in_another_currency_is_refused() -> Result {
    zn_sql::block_on(async {
        let (s, usd) = costs_shop(COSTS).await?;
        let euro = [(json!("100"), CURRENCY), (json!("50"), CURRENCY)];
        let (from, lines) = costed_order(&s, "F1", &euro).await?;
        let (same, _) = costed_order(&s, "F2", &euro[..1]).await?;
        let (dollars, _) = costed_order(&s, "F3", &[]).await?;
        let own = update("sales:order", dollars, &json!({"currency": usd}));
        let (status, body) = run_ops(&s, dollars, &json!([own])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let moved = |to: i64| json!([update("sales:order_line", lines[1], &json!({"order": to}))]);
        assert_mixed(&run_ops(&s, from, &moved(dollars)).await?, "moved");
        assert_eq!(read_order(&s, from).await?["costs"], json!("150.00"));
        assert_eq!(read_order(&s, dollars).await?["costs"], json!("0.00"));
        // To an order in its own currency both totals follow it.
        let (status, body) = run_ops(&s, from, &moved(same)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(read_order(&s, from).await?["costs"], json!("100.00"));
        assert_eq!(read_order(&s, same).await?["costs"], json!("150.00"));
        Ok(())
    })?
}

#[test]
fn a_line_added_to_an_order_is_checked_and_deleting_the_odd_one_lets_the_write_pass() -> Result {
    zn_sql::block_on(async {
        let (s, usd) = costs_shop(COSTS).await?;
        let euro = [(json!("100"), CURRENCY), (json!("50"), CURRENCY)];
        let (id, lines) = costed_order(&s, "A1", &euro).await?;
        let add = |currency: i64| {
            json!([{"op": "create", "model": "sales:order_line", "tmp": "n", "values": {
                "order": id, "description": "Part", "quantity": "1", "price": "1",
                "cost": "25", "cost_in": currency}}])
        };
        assert_mixed(&run_ops(&s, id, &add(usd)).await?, "a line in dollars");
        assert_eq!(line_ids(&s, id).await?, lines, "nothing was added");
        // The order in dollars with one of its lines: refused, and accepted once the other is gone.
        let own = update("sales:order", id, &json!({"currency": usd}));
        let line = update("sales:order_line", lines[0], &json!({"cost_in": usd}));
        let gone = json!({"op": "delete", "model": "sales:order_line", "id": lines[1].to_string()});
        assert_mixed(
            &run_ops(&s, id, &json!([own, line])).await?,
            "one line left",
        );
        let (status, body) = run_ops(&s, id, &json!([own, line, gone])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let order = read_order(&s, id).await?;
        assert_eq!(
            (&order["currency"], &order["costs"]),
            (&json!(usd), &json!("100.00"))
        );
        // And a line in the order's own currency is added up.
        let (status, body) = run_ops(&s, id, &add(usd)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(read_order(&s, id).await?["costs"], json!("125.00"));
        Ok(())
    })?
}

#[test]
fn a_total_over_a_ref_many_is_checked() -> Result {
    zn_sql::block_on(async {
        const SHARED: Patch<'static> = &|sales| {
            let depends = [
                "shared.cost",
                "shared.cost_in",
                "currency",
                "currency.decimals",
            ];
            let money = json!({"kind": "money", "currency": "currency"});
            let scale = json!("currency");
            with_costs(sales, "shared_costs", &money, "shared", &scale, &depends)?;
            add_fields(
                sales,
                "sales:order",
                vec![
                    json!({"name": "shared", "stable_id": 91, "label": "Shared", "help": "Lines it shares",
                           "type": {"kind": "ref_many", "target": "sales:order_line"}}),
                ],
            )
        };
        let (s, usd) = costs_shop(SHARED).await?;
        let mixed = [
            (json!("100"), CURRENCY),
            (json!("50"), CURRENCY),
            (json!("25"), usd),
        ];
        // The lines' own order sums only what it shares, so it may hold both currencies.
        let (_, lines) = costed_order(&s, "R1", &mixed).await?;
        let (id, _) = costed_order(&s, "R2", &[]).await?;
        let share = |ids: &[i64]| json!([update("sales:order", id, &json!({"shared": ids}))]);
        assert_mixed(&run_ops(&s, id, &share(&lines)).await?, "a line in dollars");
        let (status, body) = run_ops(&s, id, &share(&lines[..2])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(read_order(&s, id).await?["shared_costs"], json!("150.00"));
        // A shared line that changes only its currency is checked too.
        let odd = json!([update(
            "sales:order_line",
            lines[0],
            &json!({"cost_in": usd})
        )]);
        assert_mixed(&run_ops(&s, id, &odd).await?, "a shared line's currency");
        Ok(())
    })?
}

#[test]
fn a_total_cut_to_a_whole_number_is_checked_without_the_currency_s_decimals() -> Result {
    zn_sql::block_on(async {
        // The order's own currency comes as its id alone here, and with its decimals in `COSTS`.
        const CUT: Patch<'static> = &|sales| {
            let depends = ["lines.cost", "lines.cost_in", "currency"];
            let money = json!({"kind": "money", "currency": "currency"});
            with_costs(sales, "costs_whole", &money, "lines", &json!(0), &depends)
        };
        let (s, usd) = costs_shop(CUT).await?;
        let mixed = [(json!("100"), CURRENCY), (json!("100"), usd)];
        assert_mixed(&costed(&s, "C1", &mixed).await?, "two currencies");
        let (id, lines) = costed_order(&s, "C2", &[(json!("100"), CURRENCY)]).await?;
        assert_eq!(read_order(&s, id).await?["costs_whole"], json!("100.00"));
        let own = update("sales:order", id, &json!({"currency": usd}));
        assert_mixed(&run_ops(&s, id, &json!([own])).await?, "the order alone");
        let line = update("sales:order_line", lines[0], &json!({"cost_in": usd}));
        let (status, body) = run_ops(&s, id, &json!([own, line])).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

#[test]
fn a_decimal_figure_over_money_needs_one_currency_and_not_the_order_s() -> Result {
    zn_sql::block_on(async {
        const FIGURE: Patch<'static> = &|sales| {
            let depends = ["lines.cost", "lines.cost_in"];
            let decimal = json!({"kind": "decimal", "precision": 14, "scale": 2});
            with_costs(
                sales,
                "costs_figure",
                &decimal,
                "lines",
                &json!(2),
                &depends,
            )
        };
        let (s, usd) = costs_shop(FIGURE).await?;
        let mixed = [(json!("100"), CURRENCY), (json!("100"), usd)];
        assert_mixed(&costed(&s, "D1", &mixed).await?, "two currencies");
        // Both lines in dollars on an order in euro: one currency, so the figure means something.
        let dollars = [(json!("100"), usd), (json!("50"), usd)];
        let (id, lines) = costed_order(&s, "D2", &dollars).await?;
        assert_eq!(read_order(&s, id).await?["costs_figure"], json!("150.00"));
        let line = json!([update(
            "sales:order_line",
            lines[0],
            &json!({"cost_in": CURRENCY})
        )]);
        assert_mixed(&run_ops(&s, id, &line).await?, "one line switched");
        Ok(())
    })?
}

/// A computed line field: its name, its function and its `depends`.
type LineCompute<'a> = (&'a str, &'a str, &'a [&'a str]);

/// [`COSTS`] with the line fields `computes`, computed from the order: `cost_in`, `half` (half of
/// the order's costs) or `via` (a currency on the way to `cost_in`). Fields of one function are one
/// group.
fn follows_order(sales: &mut Json, computes: &[LineCompute<'_>]) -> Result {
    COSTS(sales)?;
    let line = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields of sales:order_line")?;
    for &(name, function, depends) in computes {
        let compute = json!({"function": function, "store": true, "depends": depends});
        if let Some(field) = line.iter_mut().find(|f| f["name"] == name) {
            field["readonly"] = json!(true);
            field["compute"] = compute;
            continue;
        }
        let (stable_id, kind) = if name == "half" {
            (92, json!({"kind": "decimal", "precision": 14, "scale": 2}))
        } else {
            (93, json!({"kind": "ref", "target": "base:currency"}))
        };
        line.push(
            json!({"name": name, "stable_id": stable_id, "label": "Computed", "help": "From the order",
                   "type": kind, "readonly": true, "compute": compute}),
        );
    }
    let functions: std::collections::BTreeSet<&str> = computes.iter().map(|c| c.1).collect();
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend(functions.into_iter().map(|f| json!(f)));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

/// Creates an order whose lines cost `costs`, in the currency they compute from it; returns its id
/// and its lines' ids.
async fn following_order(s: &Server, number: &str, costs: &[&str]) -> Result<(i64, Vec<i64>)> {
    let mut values = order(number, RICH, &vec![("Part", "1", "1"); costs.len()]);
    for (i, cost) in costs.iter().enumerate() {
        values["lines"][i]["cost"] = json!(cost);
    }
    let id = s.create(ACME, ALICE, "sales:order", &values).await?;
    Ok((id, line_ids(s, id).await?))
}

/// The settle runs a total after the currencies its lines compute from the order, so switching the
/// order alone moves its lines and passes the check; so does a line that goes to an order in
/// another currency.
#[test]
fn an_order_and_its_computed_line_currencies_switch_together() -> Result {
    zn_sql::block_on(async {
        const FOLLOWS: Patch<'static> =
            &|sales| follows_order(sales, &[("cost_in", "lineCostIn", &["order.currency"])]);
        let (s, usd) = costs_shop(FOLLOWS).await?;
        let (id, lines) = following_order(&s, "S1", &["100", "50.5"]).await?;
        assert_eq!(read_order(&s, id).await?["costs"], json!("150.50"));
        for to in [usd, CURRENCY, usd] {
            let ((status, body), _) = patch_counted(&s, id, json!({"currency": to})).await?;
            assert_eq!(status, StatusCode::OK, "{to}: {body}");
            assert_eq!(
                (&body["record"]["currency"], &body["record"]["costs"]),
                (&json!(to), &json!("150.50")),
                "{body}"
            );
            for &line in &lines {
                assert_eq!(line_record(&s, line).await?["cost_in"], json!(to));
            }
        }
        // A switch in a set that also writes a cost, and a line moved to an order in euro.
        let (euro, _) = following_order(&s, "S2", &["1"]).await?;
        let cost = update("sales:order_line", lines[0], &json!({"cost": "200"}));
        let own = update("sales:order", id, &json!({"currency": CURRENCY}));
        let back = update("sales:order", id, &json!({"currency": usd}));
        let moved = update("sales:order_line", lines[1], &json!({"order": euro}));
        for (ops, costs) in [
            (json!([cost, own]), ["250.50", "1.00"]),
            (json!([back, moved]), ["200.00", "51.50"]),
        ] {
            let (status, body) = run_ops(&s, id, &ops).await?;
            assert_eq!(status, StatusCode::OK, "{ops}: {body}");
            for (order, costs) in [id, euro].into_iter().zip(costs) {
                assert_eq!(read_order(&s, order).await?["costs"], json!(costs), "{ops}");
            }
        }
        assert_eq!(line_record(&s, lines[1]).await?["cost_in"], json!(CURRENCY));
        Ok(())
    })?
}

/// A delete whose rule reads the total is judged on it as the ops so far leave it, so lines that do
/// not agree there refuse the write, though a later op would make them agree. The delete goes
/// first, or after every currency change, the deleted line's too.
#[test]
fn a_delete_whose_rule_reads_a_total_over_two_currencies_is_refused_there() -> Result {
    zn_sql::block_on(async {
        const SMALL: Patch<'static> = &|sales| {
            COSTS(sales)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "small_costs", "model": "sales:order_line",
                    "filter": ["order.costs", "<", "1000"], "ops": { "delete": true },
                }));
            Ok(())
        };
        let (s, usd) = costs_shop(SMALL).await?;
        let euro = [
            (json!("100"), CURRENCY),
            (json!("50"), CURRENCY),
            (json!("25"), CURRENCY),
        ];
        for (n, accepted) in [false, false, true, true].into_iter().enumerate() {
            let (id, lines) = costed_order(&s, &format!("G{n}"), &euro).await?;
            let own = update("sales:order", id, &json!({"currency": usd}));
            let line = |i: usize| update("sales:order_line", lines[i], &json!({"cost_in": usd}));
            let gone =
                json!({"op": "delete", "model": "sales:order_line", "id": lines[2].to_string()});
            let ops = match n {
                0 => json!([own, gone, line(0), line(1)]),
                // The line that goes still counts at its delete.
                1 => json!([own, line(0), line(1), gone]),
                2 => json!([gone, own, line(0), line(1)]),
                _ => json!([own, line(0), line(1), line(2), gone]),
            };
            let answer = run_ops(&s, id, &ops).await?;
            let after = read_order(&s, id).await?;
            let (currency, costs, left) = if accepted {
                assert_eq!(answer.0, StatusCode::OK, "{n}: {}", answer.1);
                (usd, "150.00", 2)
            } else {
                assert_mixed(&answer, &format!("set {n}"));
                (CURRENCY, "175.00", 3)
            };
            assert_eq!(
                (&after["currency"], &after["costs"]),
                (&json!(currency), &json!(costs)),
                "{n}"
            );
            assert_eq!(line_ids(&s, id).await?.len(), left, "{n}");
        }
        Ok(())
    })?
}

/// One line function that writes the line's currency and reads the order's total feeds the total
/// and is fed by it: a loop, whose groups share a rank. The total comes first there, over lines
/// still in the old currency, and waits for them, so switching the order alone passes as with a
/// function each, which leaves no loop.
#[test]
fn a_line_currency_in_a_loop_with_the_total_switches_with_its_order() -> Result {
    const LOOP: Patch<'static> = &|sales| {
        let depends = ["order.currency", "order.costs"];
        follows_order(
            sales,
            &[
                ("cost_in", "lineLoop", &depends),
                ("half", "lineLoop", &depends),
            ],
        )
    };
    const APART: Patch<'static> = &|sales| {
        follows_order(
            sales,
            &[
                ("cost_in", "lineCostIn", &["order.currency"]),
                ("half", "lineHalf", &["order.costs"]),
            ],
        )
    };
    for patch in [LOOP, APART] {
        zn_sql::block_on(async {
            let (s, usd) = costs_shop(patch).await?;
            let (id, lines) = following_order(&s, "O1", &["100", "50"]).await?;
            assert_eq!(line_record(&s, lines[0]).await?["half"], json!("75.00"));
            // Without a switch the loop settles: the total, then the line, until nothing changes.
            let cost = update("sales:order_line", lines[1], &json!({"cost": "60"}));
            let (status, body) = run_ops(&s, id, &json!([cost])).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            for to in [usd, CURRENCY] {
                let ((status, body), _) = patch_counted(&s, id, json!({"currency": to})).await?;
                assert_eq!(status, StatusCode::OK, "{to}: {body}");
                let after = read_order(&s, id).await?;
                assert_eq!(
                    (&after["currency"], &after["costs"]),
                    (&json!(to), &json!("160.00"))
                );
                for &line in &lines {
                    let line = line_record(&s, line).await?;
                    assert_eq!(
                        (&line["cost_in"], &line["half"]),
                        (&json!(to), &json!("80.00"))
                    );
                }
            }
            Result::Ok(())
        })??;
    }
    Ok(())
}

/// A longer loop, whose total runs last in a run: the line's currency goes through `via`, which
/// only that run's own writes make due. The total waits for it, and when the rows still mix once
/// nothing is left to run, the write is refused as anywhere else.
#[test]
fn a_total_in_a_loop_waits_for_what_its_run_made_due_and_is_refused_when_it_still_mixes() -> Result
{
    zn_sql::block_on(async {
        const VIA: Patch<'static> = &|sales| {
            follows_order(
                sales,
                &[
                    ("via", "lineVia", &["order.currency", "order.costs"]),
                    ("cost_in", "lineViaIn", &["paid_in", "via"]),
                ],
            )?;
            let paid = json!({"name": "paid_in", "stable_id": 94, "label": "Paid in", "help": "Instead of the order's",
                              "type": {"kind": "ref", "target": "base:currency"}});
            add_fields(sales, "sales:order_line", vec![paid])?;
            // The lines before the order, so the total is the last of a run.
            let models = sales["models"].as_array_mut().ok_or("no models")?;
            let order = models.iter().position(|m| m["id"] == "sales:order");
            let order = models.remove(order.ok_or("no order")?);
            models.push(order);
            Ok(())
        };
        let (s, usd) = costs_shop(VIA).await?;
        let (id, lines) = following_order(&s, "V1", &["100", "50"]).await?;
        let ((status, body), _) = patch_counted(&s, id, json!({"currency": usd})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["record"]["costs"], json!("150.00"), "{body}");
        // Back to the euro with one line paid in dollars: it mixes whatever the loop settles.
        let own = update("sales:order", id, &json!({"currency": CURRENCY}));
        let paid = |to: i64| update("sales:order_line", lines[0], &json!({"paid_in": to}));
        for (to, accepted) in [(usd, false), (CURRENCY, true)] {
            let answer = run_ops(&s, id, &json!([own, paid(to)])).await?;
            let currency = if accepted {
                assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
                CURRENCY
            } else {
                assert_mixed(&answer, "one line paid in dollars");
                usd
            };
            let after = read_order(&s, id).await?;
            assert_eq!(
                (&after["currency"], &after["costs"]),
                (&json!(currency), &json!("150.00"))
            );
            for &line in &lines {
                assert_eq!(line_record(&s, line).await?["cost_in"], json!(currency));
            }
        }
        Ok(())
    })?
}

/// Two totals of one loop over the same lines. Each waits for the currencies, and for no longer:
/// once the lines are settled and still mix, neither waits for the other, which would end in a loop
/// that never settles instead of the refusal.
#[test]
fn two_totals_that_wait_on_each_other_are_refused_when_their_rows_still_mix() -> Result {
    zn_sql::block_on(async {
        const TWO: Patch<'static> = &|sales| {
            follows_order(
                sales,
                &[
                    (
                        "via",
                        "lineVia",
                        &["order.currency", "order.costs", "order.costs_figure"],
                    ),
                    ("cost_in", "lineViaIn", &["paid_in", "via"]),
                ],
            )?;
            let paid = json!({"name": "paid_in", "stable_id": 94, "label": "Paid in", "help": "Instead of the order's",
                              "type": {"kind": "ref", "target": "base:currency"}});
            add_fields(sales, "sales:order_line", vec![paid])?;
            // The same sum once more, into a decimal.
            let function = "sales$order$compute$costs_figure";
            let mut figure = sales["models"]
                .as_array()
                .and_then(|m| m.iter().find(|m| m["id"] == "sales:order"))
                .and_then(|m| m["fields"].as_array())
                .and_then(|f| f.iter().find(|f| f["name"] == "costs"))
                .ok_or("no costs")?
                .clone();
            figure["name"] = json!("costs_figure");
            figure["stable_id"] = json!(95);
            figure["type"] = json!({"kind": "decimal", "precision": 14, "scale": 2});
            figure["compute"]["function"] = json!(function);
            figure["compute"]["depends"] = json!(["lines.cost", "lines.cost_in"]);
            figure["compute"]["formula"]["scale"] = json!(2);
            add_fields(sales, "sales:order", vec![figure])?;
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!(function));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            Ok(())
        };
        let (s, usd) = costs_shop(TWO).await?;
        let (id, lines) = following_order(&s, "W1", &["100", "50"]).await?;
        // A switch moves the lines, and both totals follow.
        let ((status, body), _) = patch_counted(&s, id, json!({"currency": usd})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        // One line paid in euro, alone and with a switch of the order: nothing is left to wait for.
        let paid = |to: i64| update("sales:order_line", lines[0], &json!({"paid_in": to}));
        let own = update("sales:order", id, &json!({"currency": CURRENCY}));
        for ops in [json!([paid(CURRENCY)]), json!([own, paid(usd)])] {
            assert_mixed(&run_ops(&s, id, &ops).await?, &ops.to_string());
            let after = read_order(&s, id).await?;
            assert_eq!(
                (&after["currency"], &after["costs"], &after["costs_figure"]),
                (&json!(usd), &json!("150.00"), &json!("150.00"))
            );
            for &line in &lines {
                assert_eq!(line_record(&s, line).await?["cost_in"], json!(usd));
            }
        }
        Ok(())
    })?
}

// ── a money formula cut to its currency | #1086 ──

/// Stores the order's `total` by `compute` in place of the example's formula.
fn total_by(sales: &mut Json, compute: Json) -> Result {
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(compute["function"].clone());
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .and_then(|m| m["fields"].as_array_mut())
        .and_then(|f| f.iter_mut().find(|f| f["name"] == "total"))
        .ok_or("no total")?["compute"] = compute;
    Ok(())
}

/// [`DEPOSIT`] with the order's total by code that keeps two decimals in any currency (`freeTotal`).
/// No check can see that, so the write refuses what its currency does not hold.
const FREE_TOTAL: Patch<'static> = &|sales| {
    DEPOSIT(sales)?;
    let depends = ["currency", "lines.amount"];
    total_by(
        sales,
        json!({ "function": "freeTotal", "depends": depends, "store": true }),
    )
};

/// [`DEPOSIT`] with the order's total by a formula to a whole number (`wholeTotal`), whose depends
/// miss the currency: a switch recomputes nothing of it, so the statements a test counts are those
/// of the amount it is about.
const WHOLE: Patch<'static> = &|sales| {
    DEPOSIT(sales)?;
    let sum = json!({ "op": "sum", "path": "lines", "of": { "field": "amount" } });
    total_by(
        sales,
        json!({
            "function": "wholeTotal", "depends": ["lines.amount"], "store": true,
            "formula": { "op": "round", "args": [sum], "scale": 0 },
        }),
    )
};

/// Adds the currencies `JPY` (no decimals) and `KWD` (three) and returns their ids.
async fn yen_and_dinar(s: &Server) -> Result<(i64, i64)> {
    s.owner(
        "INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0), (1, 'KWD', 3)",
    )
    .await?;
    Ok((currency_id(s, "JPY").await?, currency_id(s, "KWD").await?))
}

/// The example's order works in every currency (#1086): its total is the sum of its lines cut to the
/// decimals of its currency, so lines with cents are stored in yen, an order without lines holds a
/// zero of that currency, and a switch of the order alone takes its total along.
#[test]
fn an_order_total_is_cut_to_the_currency_of_the_order() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        let (jpy, kwd) = yen_and_dinar(&s).await?;
        let lines = [("Pens", "1", "12.34"), ("Ink", "1", "0.5")];
        let held = [
            (jpy, "13", "0"),
            (CURRENCY, "12.84", "0.00"),
            (kwd, "12.840", "0.000"),
        ];
        let mut last = 0;
        for (n, (currency, total, nothing)) in held.into_iter().enumerate() {
            for (number, lines, total) in [
                (format!("T{n}"), &lines[..], total),
                (format!("E{n}"), &lines[..0], nothing),
            ] {
                let mut values = order(&number, RICH, lines);
                values["currency"] = json!(currency);
                let id = s.create(ACME, ALICE, "sales:order", &values).await?;
                let stored = read_order(&s, id).await?;
                assert_eq!(stored["total"], json!(total), "{number}: {stored}");
                if !lines.is_empty() {
                    last = id;
                }
            }
        }
        // The order alone moves, and the total is cut from the lines again: never 13.00 in euro.
        for (currency, total, _) in held {
            let ((status, body), _) =
                patch_counted(&s, last, json!({"currency": currency})).await?;
            assert_eq!(status, StatusCode::OK, "{total}: {body}");
            assert_eq!(
                (&body["record"]["currency"], &body["record"]["total"]),
                (&json!(currency), &json!(total)),
                "{body}"
            );
        }
        Ok(())
    })?
}

/// A write set that changes a line and moves the order to a currency without decimals, in either
/// order: the total is cut from what the set leaves, so what [`FREE_TOTAL`] is refused for passes.
#[test]
fn a_switch_cuts_the_total_its_write_set_recomputes() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        let (jpy, _) = yen_and_dinar(&s).await?;
        for (n, (to, total)) in [("17", "17"), ("12.5", "13"), ("10.5", "11")]
            .into_iter()
            .enumerate()
        {
            for line_first in [true, false] {
                let number = format!("W{n}{}", u8::from(line_first));
                let id = one_order(&s, &number, "10.5").await?;
                let line = line_of(&s, id).await?;
                let mut ops = [
                    update("sales:order_line", line, &json!({"price": to})),
                    update("sales:order", id, &json!({"currency": jpy})),
                ];
                if !line_first {
                    ops.reverse();
                }
                let (status, body) = run_ops(&s, id, &json!(ops)).await?;
                assert_eq!(status, StatusCode::OK, "{number}: {body}");
                let after = read_order(&s, id).await?;
                assert_eq!(
                    (&after["total"], &after["currency"]),
                    (&json!(total), &json!(jpy)),
                    "{number}: {after}"
                );
            }
        }
        Ok(())
    })?
}

/// The fee as a formula cut to the order's currency (`sales$order$compute$fee`).
const FEE: Patch<'static> = &|sales| {
    let depends = ["deposit", "rate", "currency.decimals"];
    with_fee(
        sales,
        &json!({
            "function": "sales$order$compute$fee", "depends": depends, "store": true,
            "formula": { "op": "mul", "args": [{ "field": "deposit" }, { "field": "rate" }],
                         "scale": "currency" },
        }),
    )
};

/// The switches [`FREE_FEE`] is refused for pass with the formula: the fee is cut from its inputs to
/// the new currency, alone, with the rate it had and with another, and back.
#[test]
fn a_patch_switch_cuts_the_same_record_formula_to_the_new_currency() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FEE).await?;
        let (jpy, kwd) = yen_and_dinar(&s).await?;
        for (n, (values, fee)) in [
            (json!({"currency": jpy}), "5"),
            (json!({"currency": jpy, "rate": "1.5"}), "5"),
            (json!({"currency": jpy, "rate": "2.5"}), "8"),
            (json!({"currency": kwd}), "4.500"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = one_order(&s, &format!("F{n}"), "17").await?;
            let inputs = json!({"deposit": "3", "rate": "1.5"});
            let ((status, body), _) = patch_counted(&s, id, inputs).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["record"]["fee"], json!("4.50"), "{body}");
            let ((status, body), _) = patch_counted(&s, id, values.clone()).await?;
            assert_eq!(status, StatusCode::OK, "{values}: {body}");
            assert_eq!(body["record"]["fee"], json!(fee), "{values}: {body}");
            let back = json!({"currency": CURRENCY, "rate": "1.5"});
            let ((status, body), _) = patch_counted(&s, id, back).await?;
            assert_eq!(status, StatusCode::OK, "{values}: {body}");
            assert_eq!(body["record"]["fee"], json!("4.50"), "{values}: {body}");
        }
        Ok(())
    })?
}

/// The line fee as a formula cut to the line's currency (`sales$order_line$compute$fee`).
const RATE: Patch<'static> = &|sales| {
    let depends = ["price", "rate", "currency.decimals"];
    with_rate(
        sales,
        &json!({
            "function": "sales$order_line$compute$fee", "depends": depends, "store": true,
            "formula": { "op": "mul", "args": [{ "field": "price" }, { "field": "rate" }],
                         "scale": "currency" },
        }),
    )
};

/// The settle that [`FREE_RATE`] is refused in passes with the formula: the group writing the line's
/// currency and its rate runs first, and the fee is cut from the new rate to the new currency.
#[test]
fn a_settle_group_writing_a_currency_and_an_input_cuts_the_amount_it_feeds() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, RATE).await?;
        let (jpy, _) = yen_and_dinar(&s).await?;
        for (number, price, before, after) in
            [("G1", "5.5", "5.50", "11"), ("G2", "5.25", "5.25", "11")]
        {
            let id = one_order(&s, number, price).await?;
            let at = line_of(&s, id).await?;
            let line = line_record(&s, at).await?;
            assert_eq!(line["fee"], json!(before), "{number}: {line}");
            let ((status, body), _) =
                patch_counted(&s, id, json!({"currency": jpy, "terms": "double"})).await?;
            assert_eq!(status, StatusCode::OK, "{number}: {body}");
            let line = line_record(&s, at).await?;
            assert_eq!(
                (&line["currency"], &line["fee"]),
                (&json!(jpy), &json!(after)),
                "{number}: {line}"
            );
        }
        Ok(())
    })?
}

/// What the cut costs (rule 17): a create reads the decimals twice, before the insert and in the
/// settle, whatever its lines, and an order whose total has no such cut sends what it always sent
/// (docs/decisions.md 7.20 part 11).
#[test]
fn only_a_total_cut_to_the_currency_reads_its_decimals() -> Result {
    zn_sql::block_on(async {
        for (patch, sent) in [(WHOLE, (21, 20)), (DEPOSIT, (23, 22))] {
            let s = shop_patched(1_000, patch).await?;
            // Alice's first request reads who she is.
            one_order(&s, "B0", "1").await?;
            for count in [1, 40] {
                let lines = vec![("Pens", "1", "2"); count];
                let body = json!({ "values": order(&format!("B{count}"), RICH, &lines) });
                let (answer, counts) =
                    measure(s.post(ACME, ALICE, "sales:order", "records", &body)).await;
                let (status, body) = answer?;
                assert_eq!(status, StatusCode::CREATED, "{body}");
                assert_eq!(
                    (counts.statements, counts.round_trips),
                    sent,
                    "{count} lines: {counts}"
                );
            }
        }
        Ok(())
    })?
}

/// A settle finds its due rows and reads what the compute needs of them in one locking statement
/// (docs/decisions.md 2.2 "Settle pages"): an order another transaction is moving to the yen is
/// waited for, and the total is cut to the currency it has after the wait.
#[test]
fn a_total_that_waited_for_its_order_is_cut_to_the_currency_it_waited_for() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        let (jpy, _) = yen_and_dinar(&s).await?;
        let id = one_order(&s, "V1", "10.5").await?;
        let line = line_of(&s, id).await?;
        let version = line_record(&s, line).await?["version"].clone();
        let other = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        other
            .script(&format!(
                "BEGIN; UPDATE sales_order SET currency = {jpy}, total = 11 WHERE id = {id}"
            ))
            .await?;
        let body = json!({"version": version, "values": {"price": "12.34"}});
        let write = s.patch(ACME, ALICE, "sales:order_line", line, &body);
        let commit = async {
            let mut waits = false;
            for _ in 0..1_000 {
                waits = someone_waits_for_a_row(&s).await;
                if waits {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other.script("COMMIT").await?;
            Result::Ok(waits)
        };
        let (answer, waited) = tokio::join!(write, commit);
        let (status, body) = answer?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(waited?, "the settle waited for the order");
        let order = read_order(&s, id).await?;
        assert_eq!(
            (&order["currency"], &order["total"]),
            (&json!(jpy), &json!("12")),
            "{order}"
        );
        Ok(())
    })?
}

/// The id of the one line of order `id`.
async fn line_of(s: &Server, id: i64) -> Result<i64> {
    let find = json!({"filter": ["order", "=", id], "fields": ["price"]});
    let (status, found) = s
        .post(ACME, ALICE, "sales:order_line", "search", &find)
        .await?;
    assert_eq!(status, StatusCode::OK, "{found}");
    Ok(found["records"][0]["id"].as_i64().ok_or("no line")?)
}
