//! Money on the write paths (docs/decisions.md 7.20 parts 2 and 4): every money value a write sends
//! is fitted to its currency's decimals in the writing statement (padded, zeros past them dropped,
//! `422 ZN-H870` for a digit past them), a currency change re-fits the amounts naming it, a
//! currency's decimals stay within 0 to 18 (`422 ZN-H872`) and never change through a record write
//! (`409 ZN-H873`), and an action's money argument is fitted to the decimals its currency argument's
//! readable statement reads. Through the record API (the demo fixture's `demo:price` in a
//! `demo:unit`), an action's write set, an action's arguments and a stored compute's result (the
//! examples' orders), as `zn_app`.
mod common;

use axum::http::StatusCode;
use common::shop::{ALICE, CURRENCY, MIA, Patch, RICH, order, shop_patched};
use common::{ACME, Result, Server, USER, err};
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
        let s = shop_patched(1_000, DEPOSIT).await?;
        // The order's total is the sum of its lines rounded to two decimals; with the currency at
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
fn a_currency_switch_refits_a_formula_total_without_a_cut() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, DEPOSIT).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let jpy = currency_id(&s, "JPY").await?;
        // The order's total is the sum of its lines rounded to two digits, no cut to the currency:
        // nothing recomputes it on a switch, so the switch re-fits it as stored.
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
        let s = shop_patched(1_000, DEPOSIT).await?;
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

/// [`DEPOSIT`] with the order's `rate` (a decimal) and `fee`, money in the order's currency
/// computed as `deposit * rate` cut to two decimals: a same-record formula without a cut to the
/// currency (`sales$order$compute$fee` in the test logic).
const FEE: Patch<'static> = &|sales| {
    DEPOSIT(sales)?;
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
        "compute": {
            "function": "sales$order$compute$fee", "depends": ["deposit", "rate"], "store": true,
            "formula": { "op": "mul", "args": [{ "field": "deposit" }, { "field": "rate" }], "scale": 2 },
        },
    }));
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.push(json!("sales$order$compute$fee"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
};

#[test]
fn a_patch_switch_judges_the_same_record_formula_it_recomputes() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, FEE).await?;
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
        // The stale fee 4.50 never fits the yen: a switch alone is refused at the fee, in its own
        // statement; with the rate it had, the fee recomputes to the same 4.50, refused once the
        // recomputes are done; with a rate giving 7.50, refused by the recompute's write.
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
