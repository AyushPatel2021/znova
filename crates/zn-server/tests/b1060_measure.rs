//! Scratch measurement, never committed: 200 order deletes in one write set.
use std::io::Write as _;
mod common;
use common::shop::{MIA, shop_patched};
use common::{ACME, Result};
use serde_json::{Value as Json, json};
use zn_testkit::measure;

#[test]
fn two_hundred_deletes() -> Result {
    zn_sql::block_on(async {
        for (what, when) in [
            ("no condition", None),
            ("own column", Some(json!(["description", "=", "Kept"]))),
            ("order.terms", Some(json!(["order.terms", "=", "Final"]))),
        ] {
            let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
                if let Some(when) = &when {
                    sales["models"]
                        .as_array_mut()
                        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order_line"))
                        .ok_or("no line")?["capabilities"]["immutable_when"] = when.clone();
                }
                Ok(())
            })
            .await?;
            let a = s.acme.0;
            s.owner(&format!(
                "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
                   SELECT {a}, 'R' || n, 1, 1, 1, 'draft' FROM generate_series(1, 210) n;
                 INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
                   SELECT {a}, n, 'A', 1, 5, 5 FROM generate_series(1, 210) n"
            ))
            .await?;
            let set = |from: i64, to: i64| -> Json {
                let ops: Vec<Json> = (from..=to).map(|id| json!({ "op": "delete", "model": "sales:order", "id": id.to_string() })).collect();
                json!({ "ids": [210], "args": { "ops": json!(ops).to_string() } })
            };
            s.post(ACME, MIA, "sales:order", "actions/run_ops", &set(201, 202))
                .await?;
            let before = std::time::Instant::now();
            let (answer, n) =
                measure(s.post(ACME, MIA, "sales:order", "actions/run_ops", &set(1, 200))).await;
            let (status, body) = answer?;
            writeln!(
                std::io::stdout().lock(),
                "MEASURED {what}: {status} {} statements {} trips {:?} {}",
                n.statements,
                n.round_trips,
                before.elapsed(),
                if status.is_success() {
                    String::new()
                } else {
                    body.to_string()
                }
            )?;
        }
        Ok(())
    })?
}
