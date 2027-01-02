//! The order a write's stored computes run in (docs/decisions.md 2.3 "One settle order"), end to end:
//! what can still change an input runs first, whatever is due from the start, so a compute never
//! reads a value about to change and is written once, however long the chain; computes in a loop run
//! together until nothing changes, and what reads the loop runs after it. A trigger logs each
//! computed column the settle writes, in order.
mod common;

use std::fmt::Write as _;

use axum::http::StatusCode;
use common::shop::{MIA, shop_patched};
use common::{ACME, Result, Server, err};
use serde_json::{Value as Json, json};

const ORDER: &str = "sales:order";
const LINE: &str = "sales:order_line";

/// Adds `fields` to `model` and what they compute to the bundle's exports.
fn add(sales: &mut Json, model: &str, fields: Vec<Json>) -> Result {
    let exports = sales["logic"]["exports"]
        .as_array_mut()
        .ok_or("no exports")?;
    exports.extend(
        fields
            .iter()
            .map(|f| f["compute"]["function"].clone())
            .filter(|f| !f.is_null()),
    );
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == model))
        .and_then(|m| m["fields"].as_array_mut())
        .ok_or("no fields")?
        .extend(fields);
    Ok(())
}

/// A field `name` of the kind `kind`.
fn plain(name: &str, id: u32, kind: &Json) -> Json {
    json!({ "name": name, "stable_id": id, "label": name, "help": name, "type": kind })
}

/// A stored compute `name` by `function` over `depends`.
fn computed(name: &str, id: u32, kind: &Json, function: &str, depends: &[&str]) -> Json {
    let mut field = plain(name, id, kind);
    field["readonly"] = json!(true);
    field["compute"] = json!({ "function": function, "depends": depends, "store": true });
    if kind["kind"] == "text" {
        field["pii"] = json!(false);
    }
    field
}

/// Logs what the settle writes to the `columns` (table, column) from now on, in order.
async fn log(s: &Server, columns: &[(&str, &str)]) -> Result {
    let mut sql = String::from(
        "CREATE TABLE settle_log (at bigint GENERATED ALWAYS AS IDENTITY, what text, id bigint);
         CREATE FUNCTION settle_wrote() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $f$
         BEGIN INSERT INTO settle_log (what, id) VALUES (TG_ARGV[0], NEW.id); RETURN NULL; END $f$;",
    );
    for (table, column) in columns {
        write!(
            sql,
            "CREATE TRIGGER wrote_{column} AFTER UPDATE OF \"{column}\" ON {table}
             FOR EACH ROW EXECUTE FUNCTION settle_wrote('{column}');"
        )?;
    }
    s.owner(&sql).await
}

/// Fails unless the SQL `value` over the log reads `want`; then empties the log.
async fn logged(s: &Server, value: &str, want: &str) -> Result {
    s.owner(&format!(
        "DO $$ DECLARE got text; BEGIN SELECT {value} INTO got FROM settle_log;
         IF got IS DISTINCT FROM '{want}' THEN RAISE EXCEPTION 'logged: %', got; END IF; END $$;
         TRUNCATE settle_log"
    ))
    .await
}

/// Every write of the log, in order.
const EACH: &str = "string_agg(what || ' ' || id, ', ' ORDER BY at)";

/// Runs `ops` as Mia.
async fn run(s: &Server, ops: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
    s.post(ACME, MIA, ORDER, "actions/run_ops", &body).await
}

fn update(model: &str, id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": model, "id": id.to_string(), "values": values })
}

async fn record(s: &Server, model: &str, id: i64) -> Result<Json> {
    let (status, body) = s.get(ACME, MIA, model, id).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body["record"].clone())
}

/// Orders 1 to `count`, each in the currency `currency`.
async fn orders(s: &Server, count: i64, currency: i64) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
           SELECT {a}, 'R' || n, 1, {currency}, 1, 'draft' FROM generate_series(1, {count}) n"
    ))
    .await
}

/// A line `currency` (its order's), `copy` (its whole price in it, whose depends miss it), `net`
/// (that less the `discount`) and `bill` (`net`, refused under 50 in currency 1), and what the order's
/// lines are dealt in (`dealt`).
fn billed(sales: &mut Json) -> Result {
    let decimal = json!({ "kind": "decimal", "precision": 16, "scale": 2 });
    let mut currency = computed(
        "currency",
        40,
        &json!({ "kind": "ref", "target": "base:currency" }),
        "lineCurrency",
        &["order.currency"],
    );
    currency["required"] = json!(true);
    let mut copy = computed(
        "copy",
        41,
        &json!({ "kind": "money", "currency": "currency" }),
        "sales$order_line$compute$copy",
        &["price"],
    );
    copy["compute"]["formula"] =
        json!({ "op": "round", "args": [{ "field": "price" }], "scale": 0 });
    let line = vec![
        computed("bill", 44, &decimal, "lineBill", &["net", "currency"]),
        computed("net", 43, &decimal, "lineNet", &["copy", "discount"]),
        copy,
        currency,
        plain("discount", 42, &decimal),
    ];
    add(sales, LINE, line)?;
    let dealt = computed(
        "dealt",
        45,
        &json!({ "kind": "text" }),
        "dealt",
        &["lines.copy", "lines.currency"],
    );
    add(sales, ORDER, vec![dealt])
}

/// A currency and a price change in one set: the currency, the amount fitted to it, what the amount
/// feeds and then what reads both, on the line and on its order (whose model comes first), each once,
/// though the currency's own write makes the last two due at once. `bill` would refuse the new
/// currency beside the old net, so a set that ends right goes through.
#[test]
fn what_reads_an_amount_and_its_currency_runs_after_both_once() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, &billed).await?;
        s.owner("INSERT INTO base_currency (tenant_id, code, decimals) VALUES (1, 'JPY', 0)")
            .await?;
        let find = json!({ "filter": ["code", "=", "JPY"], "fields": ["code"] });
        let (_, found) = s.post(ACME, MIA, "base:currency", "search", &find).await?;
        let jpy = found["records"][0]["id"].as_i64().ok_or("no JPY")?;
        orders(&s, 1, jpy).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount,
               currency, copy, net, bill) VALUES ({a}, 1, 'A', 1, 10, 10, {jpy}, 10, 10, 10)"
        ))
        .await?;
        let line = "sales_order_line";
        log(
            &s,
            &[
                (line, "currency"),
                (line, "copy"),
                (line, "net"),
                (line, "bill"),
                ("sales_order", "dealt"),
            ],
        )
        .await?;
        let set = |price: &str| {
            json!([
                update(ORDER, 1, &json!({ "currency": 1 })),
                update(LINE, 1, &json!({ "price": price }))
            ])
        };
        // The bill refuses what it reads when the set leaves it so.
        let refused = run(&s, &set("20")).await?;
        assert!(!refused.0.is_success(), "{refused:?}");
        logged(&s, "count(*)::text", "0").await?;
        let (status, body) = run(&s, &set("100")).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = record(&s, LINE, 1).await?;
        assert_eq!(
            (&after["copy"], &after["net"], &after["bill"]),
            (&json!("100.00"), &json!("100.00"), &json!("100.00"))
        );
        assert_eq!(record(&s, ORDER, 1).await?["dealt"], json!("1 100"));
        logged(&s, EACH, "currency 1, copy 1, dealt 1, net 1, bill 1").await
    })?
}

/// `parent`, `parts` and `weight` of an order, with the computes `named` of it, and the line's
/// `share`.
fn tree(sales: &mut Json, named: &[&str]) -> Result {
    let int = json!({ "kind": "int" });
    let mut fields = vec![
        plain(
            "parent",
            50,
            &json!({ "kind": "ref", "target": ORDER, "on_delete": "cascade" }),
        ),
        plain(
            "parts",
            51,
            &json!({ "kind": "children", "target": ORDER, "inverse": "parent" }),
        ),
        plain("weight", 52, &int),
    ];
    let all = [
        computed("size", 53, &int, "sizeOf", &["weight", "parts.whole"]),
        computed("whole", 54, &int, "wholeOf", &["size"]),
        computed("path", 55, &int, "pathOf", &["weight", "parent.path"]),
    ];
    fields.extend(
        all.into_iter()
            .filter(|f| named.iter().any(|n| f["name"] == *n)),
    );
    add(sales, ORDER, fields)?;
    if named.contains(&"whole") {
        let share = computed("share", 56, &int, "shareOf", &["order.whole"]);
        add(sales, LINE, vec![share])?;
    }
    Ok(())
}

/// Two computes of a loop (an order's `size` reads its parts' `whole`, which reads their `size`) run
/// together until nothing changes, and the share reading the loop from outside runs after it, once,
/// though order 1's `whole` is written twice: by its part 2, then by part 3's own part 4.
#[test]
fn what_reads_a_loop_runs_once_after_it() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, &|sales| tree(sales, &["size", "whole"])).await?;
        orders(&s, 4, 1).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "UPDATE sales_order SET weight = 0, size = 0, whole = 0,
               parent = CASE id WHEN 2 THEN 1 WHEN 3 THEN 1 WHEN 4 THEN 3 END;
             INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount,
               share) VALUES ({a}, 1, 'A', 1, 1, 1, 0)"
        ))
        .await?;
        let order = "sales_order";
        log(
            &s,
            &[
                (order, "size"),
                (order, "whole"),
                ("sales_order_line", "share"),
            ],
        )
        .await?;
        let set = json!([
            update(ORDER, 2, &json!({ "weight": 3 })),
            update(ORDER, 4, &json!({ "weight": 5 })),
        ]);
        let (status, body) = run(&s, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(record(&s, ORDER, 1).await?["whole"], json!(8));
        assert_eq!(record(&s, LINE, 1).await?["share"], json!(8));
        logged(
            &s,
            "count(*) FILTER (WHERE what = 'whole' AND id = 1) || ' ' ||
             count(*) FILTER (WHERE what = 'share') || ' ' ||
             (max(at) = max(at) FILTER (WHERE what = 'share'))",
            "2 1 true",
        )
        .await?;
        Ok(())
    })?
}

/// A compute reading itself on another row (an order's `path` reads its parent's) runs down the
/// chain in one group, each row once.
#[test]
fn a_chain_of_one_compute_writes_each_row_once() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(1_000, &|sales| tree(sales, &["path"])).await?;
        orders(&s, 5, 1).await?;
        s.owner("UPDATE sales_order SET weight = 0, path = 0, parent = nullif(id - 1, 0)")
            .await?;
        log(&s, &[("sales_order", "path")]).await?;
        let set = json!([update(ORDER, 1, &json!({ "weight": 7 }))]);
        let (status, body) = run(&s, &set).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(record(&s, ORDER, 5).await?["path"], json!(7));
        logged(&s, EACH, "path 1, path 2, path 3, path 4, path 5").await
    })?
}

/// Two computes that both fail on what the set leaves: the set is refused for the one of the lower
/// rank, the line's, though the order's is due from the start too and its model comes first.
#[test]
fn of_two_failing_computes_the_one_of_the_lower_rank_answers() -> Result {
    zn_sql::block_on(async {
        let text = json!({ "kind": "text" });
        let s = shop_patched(1_000, &|sales| {
            let line = computed("line_fails", 40, &text, "lineFails", &["order.terms"]);
            add(sales, LINE, vec![line])?;
            let order = computed("order_fails", 41, &text, "orderFails", &["terms", "total"]);
            add(sales, ORDER, vec![order])
        })
        .await?;
        orders(&s, 1, 1).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({a}, 1, 'A', 1, 1, 1)"
        ))
        .await?;
        let refused = run(&s, &json!([update(ORDER, 1, &json!({ "terms": "both" }))])).await?;
        assert!(!refused.0.is_success(), "{refused:?}");
        let text = refused.1.to_string();
        assert!(
            text.contains("lineFails") && !text.contains("orderFails"),
            "{:?} {text}",
            err(&refused)
        );
        assert_eq!(record(&s, ORDER, 1).await?["terms"], Json::Null);
        Ok(())
    })?
}
