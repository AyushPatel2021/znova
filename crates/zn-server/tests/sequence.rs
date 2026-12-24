//! Gapless numbering through the record API (docs/decisions.md 7.17, SQ1), on the spec examples with
//! the sales order's `number` numbered as the example declares it (the shared fixture makes it a
//! plain field): a confirm numbers its orders without a gap, each once, in its period; a number is
//! given only on a create and only by an account-wide administrator (`403 ZN-H810`), kept, and raises
//! its series past it; it never changes (`409 ZN-H811`); a numbered order keeps its series
//! (`409 ZN-H812`) while an unnumbered one moves freely; logic never sets one (`logic.contract`).
mod common;

use common::shop::{ALICE, CURRENCY, MIA, RICH, numbered_number, shop_patched};
use common::{ACME, Result, Server, err};
use serde_json::{Value as Json, json};

const ORDER: &str = "sales:order";

async fn shop() -> Result<Server> {
    shop_patched(10_000, &numbered_number).await
}

/// An order of Rich for Alice quoted on `quoted_on`, with `extra` values.
fn quote(quoted_on: &str, extra: &Json) -> Json {
    let mut v = json!({
        "customer": RICH, "currency": CURRENCY, "salesperson": 1, "quoted_on": quoted_on,
        "lines": [{ "description": "Pen", "quantity": "2", "price": "1.50" }],
    });
    if let (Some(v), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
        v.extend(extra.clone());
    }
    v
}

async fn record(s: &Server, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, ALICE, ORDER, id).await?;
    if !status.is_success() {
        return Err(format!("read {id}: {status} {body}").into());
    }
    Ok(body["record"].clone())
}

async fn confirm(s: &Server, ids: &[i64]) -> Result<(axum::http::StatusCode, Json)> {
    s.post(
        ACME,
        ALICE,
        ORDER,
        "actions/confirm",
        &json!({ "ids": ids }),
    )
    .await
}

#[test]
fn a_confirm_numbers_its_orders_once_without_a_gap_in_their_period() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let mut ids = Vec::new();
        for day in ["2026-12-03", "2026-12-09", "2027-01-02", "2026-12-20"] {
            ids.push(
                s.create(ACME, ALICE, ORDER, &quote(day, &json!({})))
                    .await?,
            );
        }
        assert_eq!(
            record(&s, ids[0]).await?["number"],
            Json::Null,
            "a quotation has none"
        );
        let (status, body) = confirm(&s, &ids[..3]).await?;
        assert!(status.is_success(), "{status} {body}");
        let mut december = Vec::new();
        for &id in &ids[..2] {
            december.push(record(&s, id).await?["number"].clone());
        }
        december.sort_by_key(ToString::to_string);
        assert_eq!(december, [json!("ORD-2612-0001"), json!("ORD-2612-0002")]);
        assert_eq!(record(&s, ids[2]).await?["number"], "ORD-2701-0001");
        assert_eq!(record(&s, ids[3]).await?["number"], Json::Null);
        // Confirmed again later (the action's own refusal names it), it keeps its number; the next
        // one of the month continues the series.
        let (status, body) = confirm(&s, &[ids[3]]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, ids[3]).await?["number"], "ORD-2612-0003");
        let (status, body) = confirm(&s, &[ids[0]]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(
            record(&s, ids[0]).await?["number"],
            december[0],
            "a number is drawn once"
        );
        Ok(())
    })?
}

#[test]
fn only_an_administrator_gives_a_number_which_is_kept_and_raises_its_series() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let given = quote("2026-12-03", &json!({ "number": "ORD-2612-0040" }));
        let refused = s
            .post(ACME, ALICE, ORDER, "records", &json!({ "values": given }))
            .await?;
        assert_eq!(
            err(&refused),
            (
                axum::http::StatusCode::FORBIDDEN,
                "ZN-H810",
                Some("/values/number")
            )
        );
        let kept = s.create(ACME, MIA, ORDER, &given).await?;
        assert_eq!(record(&s, kept).await?["number"], "ORD-2612-0040");
        let next = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-10", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[next, kept]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, next).await?["number"], "ORD-2612-0041");
        assert_eq!(record(&s, kept).await?["number"], "ORD-2612-0040");
        // A number of another period than its record's date is refused with the write.
        let other = quote("2027-01-05", &json!({ "number": "ORD-2612-0050" }));
        let refused = s
            .post(ACME, MIA, ORDER, "records", &json!({ "values": other }))
            .await?;
        assert_eq!(
            (refused.0, err(&refused).1),
            (axum::http::StatusCode::CONFLICT, "ZN-H812"),
            "{refused:?}"
        );
        Ok(())
    })?
}

#[test]
fn a_number_never_changes_and_a_numbered_order_keeps_its_series() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let numbered = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let open = s
            .create(ACME, ALICE, ORDER, &quote("2026-12-03", &json!({})))
            .await?;
        let (status, body) = confirm(&s, &[numbered]).await?;
        assert!(status.is_success(), "{status} {body}");
        let patch = |id: i64, values: Json| {
            let s = &s;
            async move {
                let version = record(s, id).await?["version"].clone();
                s.patch(
                    ACME,
                    ALICE,
                    ORDER,
                    id,
                    &json!({ "version": version, "values": values }),
                )
                .await
            }
        };
        let changed = patch(numbered, json!({ "number": "ORD-2612-0009" })).await?;
        assert_eq!(
            err(&changed),
            (
                axum::http::StatusCode::CONFLICT,
                "ZN-H811",
                Some("/values/number")
            )
        );
        for moved in [json!("2027-01-03"), Json::Null] {
            let answer = patch(numbered, json!({ "quoted_on": moved })).await?;
            assert_eq!(
                (answer.0, err(&answer).1),
                (axum::http::StatusCode::CONFLICT, "ZN-H812"),
                "{moved}"
            );
        }
        let inside = patch(numbered, json!({ "quoted_on": "2026-12-31" })).await?;
        assert!(inside.0.is_success(), "{inside:?}");
        assert_eq!(record(&s, numbered).await?["number"], "ORD-2612-0001");
        let free = patch(open, json!({ "quoted_on": "2027-02-01" })).await?;
        assert!(free.0.is_success(), "an unnumbered order moves: {free:?}");
        let (status, body) = confirm(&s, &[open]).await?;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(record(&s, open).await?["number"], "ORD-2702-0001");
        Ok(())
    })?
}

#[test]
fn logic_never_sets_a_number() -> Result {
    zn_sql::block_on(async {
        let s = shop().await?;
        let args = json!({ "number": "Q1", "customer": RICH, "currency": CURRENCY });
        let (status, body) = s
            .post(
                ACME,
                ALICE,
                ORDER,
                "actions/quick_order",
                &json!({ "args": args }),
            )
            .await?;
        assert!(!status.is_success(), "{status} {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("is numbered by its sequence")),
            "{body}"
        );
        Ok(())
    })?
}
