//! Logic over a required field without a value (docs/decisions.md 5 "Logic over an empty value",
//! #1083), as `zn_app`. Such a value is in a record made while a bridge waited; here the owner frees
//! the column and empties it, on the shop's own fields made required by a patch. A stored compute and
//! a constraint pass the record over and count it, the write that fills the value runs them, and only
//! a write that would leave its own record without a required computed value is refused.
mod common;

use axum::http::StatusCode;
use common::settle::holds;
use common::shop::{ALICE, CURRENCY, MIA, RICH, TIGHT, order, shop_patched};
use common::{ACME, Result, Server, err};
use serde_json::{Value as Json, json};
use zn_logic::EmptyStats;

const ORDER: &str = "sales:order";
const LINE: &str = "sales:order_line";

fn list<'a>(json: &'a mut Json, key: &str) -> Result<&'a mut Vec<Json>> {
    json[key]
        .as_array_mut()
        .ok_or_else(|| format!("no {key}").into())
}

/// Makes `fields` of `model` required.
fn require(sales: &mut Json, model: &str, fields: &[&str]) -> Result {
    let model = list(sales, "models")?
        .iter_mut()
        .find(|m| m["id"] == model)
        .ok_or("no such model")?;
    for name in fields {
        let field = list(model, "fields")?
            .iter_mut()
            .find(|f| f["name"] == *name)
            .ok_or("no such field")?;
        field["required"] = json!(true);
    }
    Ok(())
}

/// The shop with the required fields `line` of its order lines and `order` of its orders.
async fn requiring(line: &[&str], order: &[&str]) -> Result<Server> {
    shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        require(sales, LINE, line)?;
        require(sales, ORDER, order)
    })
    .await
}

/// The shop with the stored `sales:order.crew` (`crewOf`: how many people its customer has, by
/// their names), and contact 101, one of Rich's people, without a name.
async fn crewed(required: bool) -> Result<Server> {
    let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales: &mut Json| {
        let exports = list(&mut sales["logic"], "exports")?;
        exports.push(json!("crewOf"));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        let order = list(sales, "models")?
            .iter_mut()
            .find(|m| m["id"] == ORDER)
            .ok_or("no order")?;
        list(order, "fields")?.push(json!({
            "name": "crew", "stable_id": 90, "label": "Crew", "help": "The customer's people",
            "type": {"kind": "int"}, "readonly": true, "required": required,
            "compute": {"function": "crewOf", "depends": ["customer.people.name"], "store": true}
        }));
        Ok(())
    })
    .await?;
    let a = s.acme.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{a}', false);
         ALTER TABLE contacts_contact ALTER COLUMN name DROP NOT NULL;
         INSERT INTO contacts_contact (tenant_id, id, name, owner, parent) OVERRIDING SYSTEM VALUE
           VALUES ({a}, 101, NULL, 1, {RICH});"
    ))
    .await?;
    Ok(s)
}

/// Frees `columns` of `table` and runs `sql` as the owner of Acme's records.
async fn loosen(s: &Server, table: &str, columns: &[&str], sql: &str) -> Result {
    let free: Vec<String> = columns
        .iter()
        .map(|c| format!("ALTER COLUMN {c} DROP NOT NULL"))
        .collect();
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{}', false); ALTER TABLE {table} {}; {sql};",
        s.acme.0,
        free.join(", ")
    ))
    .await
}

/// An order of `customer` with `lines`: its id and its lines' ids.
async fn ordered(
    s: &Server,
    customer: i64,
    lines: &[(&str, &str, &str)],
) -> Result<(i64, Vec<i64>)> {
    let body = json!({ "values": order("E1", customer, lines) });
    let (status, made) = s.post(ACME, ALICE, ORDER, "records", &body).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let ids = made["record"]["lines"].as_array().into_iter().flatten();
    let ids = ids.filter_map(Json::as_i64).collect();
    Ok((made["record"]["id"].as_i64().ok_or("no id")?, ids))
}

/// Writes `values` to record `id` of `model` at its current version, as Alice.
async fn write(s: &Server, model: &str, id: i64, values: &Json) -> Result<(StatusCode, Json)> {
    let (_, now) = s.get(ACME, ALICE, model, id).await?;
    let body = json!({ "version": now["record"]["version"], "values": values });
    s.patch(ACME, ALICE, model, id, &body).await
}

/// [`write`] that must go through, and the record it answers.
async fn written(s: &Server, model: &str, id: i64, values: &Json) -> Result<Json> {
    let (status, mut answer) = write(s, model, id, values).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(answer["record"].take())
}

async fn total(s: &Server, id: i64) -> Result<Json> {
    let (_, mut o) = s.get(ACME, ALICE, ORDER, id).await?;
    Ok(o["record"]["total"].take())
}

/// The records passed over so far: (computes, constraints).
fn passed(s: &Server) -> (u64, u64) {
    let EmptyStats {
        computes,
        constraints,
    } = s.state.runtime().empty_stats();
    (computes, constraints)
}

#[test]
fn a_compute_keeps_its_stored_value_until_the_field_it_reads_is_filled() -> Result {
    zn_sql::block_on(async {
        let s = requiring(&["price"], &[]).await?;
        let (id, lines) = ordered(&s, RICH, &[("Pen", "2", "5"), ("Ink", "1", "4")]).await?;
        let empty = format!(
            "UPDATE sales_order_line SET price = NULL WHERE id = {}",
            lines[0]
        );
        loosen(&s, "sales_order_line", &["price"], &empty).await?;
        // The line's amount is due and its price is empty: the amount stays as stored.
        let line = written(&s, LINE, lines[0], &json!({"quantity": "3"})).await?;
        assert_eq!(
            (&line["amount"], &line["quantity"]),
            (&json!("10.00"), &json!("3")),
            "{line}"
        );
        assert_eq!(total(&s, id).await?, json!("14.00"));
        assert_eq!(passed(&s), (1, 0));
        // The other line of the order is computed as ever.
        let other = written(&s, LINE, lines[1], &json!({"quantity": "2"})).await?;
        assert_eq!(other["amount"], json!("8.00"), "{other}");
        assert_eq!(total(&s, id).await?, json!("18.00"));
        // The write that fills the value computes both the amount and the total.
        let line = written(&s, LINE, lines[0], &json!({"price": "5"})).await?;
        assert_eq!(line["amount"], json!("15.00"), "{line}");
        assert_eq!(total(&s, id).await?, json!("23.00"));
        assert_eq!(passed(&s), (1, 0), "counted once, when it was passed over");
        Ok(())
    })?
}

#[test]
fn one_page_computes_the_records_beside_an_empty_one() -> Result {
    zn_sql::block_on(async {
        let s = requiring(&["price"], &[]).await?;
        let lines = [("Pen", "1", "5"), ("Ink", "1", "4"), ("Cap", "1", "3")];
        let (id, lines) = ordered(&s, RICH, &lines).await?;
        let empty = format!(
            "UPDATE sales_order_line SET price = NULL WHERE id = {}",
            lines[1]
        );
        loosen(&s, "sales_order_line", &["price"], &empty).await?;
        // One write set, so the three lines are one page of the compute.
        let ops: Vec<Json> = lines
            .iter()
            .map(|id| {
                json!({"op": "update", "model": LINE, "id": id.to_string(),
                             "values": {"quantity": "10"}})
            })
            .collect();
        let args = json!({ "ids": [id], "args": { "ops": serde_json::to_string(&ops)? } });
        let (status, done) = s.post(ACME, MIA, ORDER, "actions/run_ops", &args).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        for (id, amount) in lines.iter().zip(["50.00", "4.00", "30.00"]) {
            let (_, line) = s.get(ACME, ALICE, LINE, *id).await?;
            assert_eq!(line["record"]["amount"], json!(amount), "{line}");
        }
        assert_eq!(passed(&s), (1, 0));
        Ok(())
    })?
}

#[test]
fn a_write_is_refused_only_when_its_own_record_stays_without_a_required_compute() -> Result {
    zn_sql::block_on(async {
        let s = requiring(&["price", "amount"], &["total"]).await?;
        let (id, lines) = ordered(&s, RICH, &[("Pen", "2", "5"), ("Ink", "1", "4")]).await?;
        loosen(
            &s,
            "sales_order_line",
            &["price", "amount"],
            "UPDATE sales_order_line SET price = NULL",
        )
        .await?;
        // The amount is stored already: the line is not left without one.
        let line = written(&s, LINE, lines[0], &json!({"quantity": "3"})).await?;
        assert_eq!(line["amount"], json!("10.00"), "{line}");
        // Without it, the same write is refused, and says what to fill.
        loosen(
            &s,
            "sales_order",
            &["total"],
            "UPDATE sales_order_line SET amount = NULL; \
               UPDATE sales_order SET total = NULL",
        )
        .await?;
        let refused = write(&s, LINE, lines[0], &json!({"quantity": "7"})).await?;
        assert_eq!(
            err(&refused),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H410",
                Some("/values/price")
            ),
            "{}",
            refused.1
        );
        let fix = refused.1["fix"].as_str().ok_or("no fix")?;
        assert!(
            fix.contains("\"price\"") && fix.contains(&lines[0].to_string()),
            "{fix}"
        );
        let kept = format!(
            "(SELECT quantity = 3 FROM sales_order_line WHERE id = {})",
            lines[0]
        );
        assert!(
            holds(&s, &kept).await,
            "nothing of a refused write is stored"
        );
        // A write that sets no compute off goes through.
        written(&s, LINE, lines[0], &json!({"description": "Pencil"})).await?;
        // Two empty lines are filled one after the other: the order's total reads the second one's
        // empty amount, and the order is not the record written.
        let line = written(&s, LINE, lines[0], &json!({"price": "5"})).await?;
        assert_eq!(line["amount"], json!("15.00"), "{line}");
        assert_eq!(total(&s, id).await?, Json::Null);
        written(&s, LINE, lines[1], &json!({"price": "4"})).await?;
        assert_eq!(total(&s, id).await?, json!("19.00"));
        Ok(())
    })?
}

#[test]
fn a_constraint_is_judged_by_the_write_that_fills_what_it_reads() -> Result {
    zn_sql::block_on(async {
        let s = requiring(&[], &["total"]).await?;
        let (id, lines) = ordered(&s, RICH, &[("Pen", "2", "50")]).await?;
        loosen(
            &s,
            "sales_order",
            &["total"],
            "UPDATE sales_order SET total = NULL",
        )
        .await?;
        // The rule on the customer's credit limit reads the total: not judged, and counted.
        written(&s, ORDER, id, &json!({"customer": TIGHT})).await?;
        assert_eq!(passed(&s), (0, 1));
        // The line's write makes the total, so now the rule is judged, and broken.
        let broken = write(&s, LINE, lines[0], &json!({"quantity": "3"})).await?;
        assert_eq!(err(&broken).1, "ZN-H422", "{}", broken.1);
        assert_eq!(total(&s, id).await?, Json::Null);
        written(&s, LINE, lines[0], &json!({"quantity": "0.1"})).await?;
        assert_eq!(total(&s, id).await?, json!("5.00"));
        assert_eq!(passed(&s), (0, 1), "a refused write counts nothing");
        Ok(())
    })?
}

#[test]
fn a_create_leaves_an_optional_compute_empty_over_a_record_without_the_value() -> Result {
    zn_sql::block_on(async {
        let s = crewed(false).await?;
        let (id, _) = ordered(&s, RICH, &[]).await?;
        let crew = |is: &str| format!("(SELECT crew {is} FROM sales_order WHERE id = {id})");
        assert!(holds(&s, &crew("IS NULL")).await);
        assert_eq!(passed(&s), (1, 0));
        // Naming the person computes the order that was left.
        written(&s, "contacts:contact", 101, &json!({"name": "First"})).await?;
        assert!(holds(&s, &crew("= 1")).await);
        assert_eq!(passed(&s), (1, 0));
        // A customer without people has no record that lacks a name: computed.
        let values = json!({"values": {"number": "E2", "customer": TIGHT, "currency": CURRENCY}});
        let (status, made) = s.post(ACME, ALICE, ORDER, "records", &values).await?;
        assert_eq!(
            (status, &made["record"]["crew"]),
            (StatusCode::CREATED, &json!(0)),
            "{made}"
        );
        assert_eq!(passed(&s), (1, 0));
        Ok(())
    })?
}

/// The answer names the record without the value only to a caller who may read it.
#[test]
fn a_create_is_refused_over_a_required_compute_and_names_only_what_the_caller_reads() -> Result {
    zn_sql::block_on(async {
        let s = crewed(true).await?;
        let values = json!({"values": {"number": "E1", "customer": RICH, "currency": CURRENCY}});
        let refused = s.post(ACME, ALICE, ORDER, "records", &values).await?;
        let at = (
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-H410",
            Some("/values/crew"),
        );
        assert_eq!(err(&refused), at, "{}", refused.1);
        let fix = refused.1["fix"].as_str().ok_or("no fix")?;
        assert!(
            fix.contains("\"name\"") && fix.contains("101 of contacts:contact"),
            "{fix}"
        );
        // In a company Alice does not work in, she reads it no more.
        let a = s.acme.0;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{a}', false);
             UPDATE contacts_contact SET company = 2, owner = NULL WHERE id = 101;"
        ))
        .await?;
        let refused = s.post(ACME, ALICE, ORDER, "records", &values).await?;
        assert_eq!(err(&refused), at, "{}", refused.1);
        let told = refused.1.to_string();
        assert!(refused.1["fix"].is_null(), "{told}");
        for name in ["101", "contacts:contact", "\\\"name\\\""] {
            assert!(!told.contains(name), "{name}: {told}");
        }
        assert!(holds(&s, "(SELECT count(*) = 0 FROM sales_order)").await);
        Ok(())
    })?
}

#[test]
fn an_action_takes_a_record_without_the_value_as_it_is() -> Result {
    zn_sql::block_on(async {
        let s = requiring(&[], &["number"]).await?;
        let (id, _) = ordered(&s, RICH, &[("Pen", "1", "1")]).await?;
        loosen(
            &s,
            "sales_order",
            &["number"],
            "UPDATE sales_order SET number = NULL",
        )
        .await?;
        // `confirm` reads the state and the number.
        let args = json!({ "ids": [id] });
        let (status, done) = s.post(ACME, ALICE, ORDER, "actions/confirm", &args).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let (_, now) = s.get(ACME, ALICE, ORDER, id).await?;
        assert_eq!(now["record"]["state"], json!("confirmed"), "{now}");
        assert_eq!(passed(&s), (0, 0));
        Ok(())
    })?
}
