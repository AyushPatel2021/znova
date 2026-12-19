//! Write sets applied in runs (docs/decisions.md 8 "Write budgets", CLAUDE.md rule 17): consecutive
//! updates of one model and field set, or deletes of one model, are written together in two
//! statements, and answer and write exactly what the same write set applied op by op does. Every
//! case runs on two servers over the same data: one with the default lock cap, which writes runs,
//! and one whose pool locks one row per statement (`ZN_LOCK_CAP` 1), which applies every op alone.
//! Their answers (status and body), the orders they leave (every field but the timestamps) and the
//! logic they run (a broken credit limit names the same records) must be equal, including when the
//! failing op is not the lowest id of its run.
mod common;

use axum::http::StatusCode;
use common::shop::{MIA, shop_capped};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};

/// Orders `R1` to `R8` (ids 1 to 8) of customer Rich for Alice; `R2` has a total of 50, over
/// customer Tight's credit limit of 20.
async fn orders(s: &Server) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
           SELECT {a}, 'R' || n, 1, 1, 1, 'draft' FROM generate_series(1, 8) n;
         UPDATE sales_order SET total = 50 WHERE tenant_id = {a} AND number = 'R2'"
    ))
    .await
}

/// The server that writes runs, and the one that applies every op alone, over the same data.
async fn pair() -> Result<[Server; 2]> {
    let runs = shop_capped(zn_sql::db::LOCK_CAP).await?;
    let alone = shop_capped(1).await?;
    for s in [&runs, &alone] {
        orders(s).await?;
    }
    Ok([runs, alone])
}

/// Runs the write set `ops` through the test action `run_ops` as Mia: the answer and what it sent.
async fn run(s: &Server, ops: &Json) -> Result<((StatusCode, Json), zn_testkit::Counts)> {
    let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
    let (answer, sent) =
        zn_testkit::measure(s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)).await;
    let (status, mut body) = answer?;
    unrequested(&mut body);
    Ok(((status, body), sent))
}

/// `body` without its request id, which differs on every request.
fn unrequested(body: &mut Json) {
    if let Some(o) = body.as_object_mut() {
        o.remove("request");
    }
}

/// Orders 1 to 12 as Mia reads them, without the timestamps (each server wrote at its own time).
async fn state(s: &Server) -> Result<Vec<(StatusCode, Json)>> {
    let mut out = Vec::new();
    for id in 1..=12 {
        let (status, mut read) = s.get(ACME, MIA, "sales:order", id).await?;
        unrequested(&mut read);
        if let Some(record) = read.get_mut("record").and_then(Json::as_object_mut) {
            record.remove("created_at");
            record.remove("updated_at");
        }
        out.push((status, read));
    }
    Ok(out)
}

/// Runs `ops` on both servers and checks that they answer and write the same; the answer and the
/// statements each sent.
async fn same(
    pair: &[Server; 2],
    what: &str,
    ops: &Json,
) -> Result<((StatusCode, Json), [zn_testkit::Counts; 2])> {
    let [runs, alone] = pair;
    let (answer, together) = run(runs, ops).await?;
    let (alone_answer, apart) = run(alone, ops).await?;
    assert_eq!(answer, alone_answer, "{what}: the answers");
    assert_eq!(
        state(runs).await?,
        state(alone).await?,
        "{what}: the orders"
    );
    Ok((answer, [together, apart]))
}

fn update(id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": "sales:order", "id": id.to_string(), "values": values })
}

fn delete(id: i64) -> Json {
    json!({ "op": "delete", "model": "sales:order", "id": id.to_string() })
}

/// The error code and message of an answer.
fn error(answer: &(StatusCode, Json)) -> (StatusCode, &str, &str) {
    let e = &answer.1;
    (
        answer.0,
        e["code"].as_str().unwrap_or(""),
        e["message"].as_str().unwrap_or(""),
    )
}

#[test]
fn a_run_of_updates_writes_what_its_ops_write_one_at_a_time() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        // Op order is not id order; the run writes all three in two statements.
        let terms = json!({ "terms": "Run", "customer": "1" });
        let ops = json!([update(3, &terms), update(1, &terms), update(2, &terms)]);
        let (answer, [together, apart]) = same(&pair, "three updates", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(
            answer.1["updated"],
            json!([
                { "model": "sales:order", "id": 3 },
                { "model": "sales:order", "id": 1 },
                { "model": "sales:order", "id": 2 },
            ])
        );
        assert!(
            together.statements + 2 < apart.statements,
            "the run sends fewer: {together:?} against {apart:?}"
        );
        // The credit limit check runs over the same records: order 2 (total 50) breaks Tight's.
        let tight = json!({ "customer": "2" });
        let ops = json!([update(3, &tight), update(1, &tight), update(2, &tight)]);
        let (answer, _) = same(&pair, "a broken credit limit", &ops).await?;
        assert_eq!(error(&answer).1, "ZN-H422", "{}", answer.1);
        let violations = answer.1["violations"].as_array().ok_or("no violations")?;
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert_eq!(violations[0]["record"], json!(2));
        // The same record twice ends the run before its second write; both are applied in order.
        let ops = json!([
            update(3, &json!({ "terms": "A" })),
            update(3, &json!({ "terms": "B" })),
            update(4, &json!({ "terms": "B" })),
        ]);
        let (answer, _) = same(&pair, "a record twice", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let (_, read) = pair[0].get(ACME, MIA, "sales:order", 3).await?;
        assert_eq!(read["record"]["terms"], json!("B"));
        // Updates around a create: three runs and the create between them.
        let ops = json!([
            update(5, &json!({ "terms": "C" })),
            { "op": "create", "model": "sales:order", "tmp": "n",
              "values": { "number": "X1", "customer": "1", "currency": "1" } },
            update(6, &json!({ "terms": "C" })),
            update(7, &json!({ "terms": "C" })),
            delete(8),
        ]);
        let (answer, _) = same(&pair, "a create between runs", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(
            answer.1["created"],
            json!([{ "model": "sales:order", "id": 9 }])
        );
        Ok(())
    })?
}

#[test]
fn a_failing_op_of_a_run_answers_in_op_order_not_id_order() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let terms = json!({ "terms": "Late" });
        // Two missing records after a present one: the first in op order is named, not the lowest.
        let ops = json!([update(4, &terms), update(901, &terms), update(900, &terms)]);
        let (answer, _) = same(&pair, "missing records", &ops).await?;
        let (status, code, message) = error(&answer);
        assert_eq!(
            (status, code),
            (StatusCode::NOT_FOUND, "ZN-H406"),
            "{message}"
        );
        assert!(message.contains("901"), "{message}");
        // A missing record before a value naming a contact the caller cannot read (Hidden, 4)...
        let ops = json!([
            update(6, &json!({ "customer": "1" })),
            update(901, &json!({ "customer": "1" })),
            update(5, &json!({ "customer": "4" })),
        ]);
        let (answer, _) = same(&pair, "missing, then unreadable", &ops).await?;
        assert!(error(&answer).2.contains("901"), "{}", answer.1);
        // ...and after it: the unreadable contact answers first.
        let ops = json!([
            update(6, &json!({ "customer": "1" })),
            update(5, &json!({ "customer": "4" })),
            update(901, &json!({ "customer": "1" })),
        ]);
        let (answer, _) = same(&pair, "unreadable, then missing", &ops).await?;
        let (_, code, message) = error(&answer);
        assert_eq!(code, "ZN-H406", "{message}");
        assert!(!message.contains("901"), "{message}");
        // An op breaking the write-set rules after a run: the run's own failure comes first.
        let ops = json!([
            update(901, &terms),
            update(7, &terms),
            update(8, &json!({ "nope": 1 })),
        ]);
        let (answer, _) = same(&pair, "missing, then a broken rule", &ops).await?;
        assert!(error(&answer).2.contains("901"), "{}", answer.1);
        let ops = json!([
            update(6, &terms),
            update(7, &terms),
            update(8, &json!({ "nope": 1 }))
        ]);
        let (answer, _) = same(&pair, "a broken rule after a run", &ops).await?;
        let (_, code, message) = error(&answer);
        assert_eq!(code, "ZN-H423", "{message}");
        assert!(message.contains("op 2:"), "{message}");
        // Deletes: the same order of answers, and a run that writes.
        let ops = json!([delete(7), delete(901), delete(900)]);
        let (answer, _) = same(&pair, "missing deletes", &ops).await?;
        assert!(error(&answer).2.contains("901"), "{}", answer.1);
        let ops = json!([delete(8), delete(6), delete(7)]);
        let (answer, [together, apart]) = same(&pair, "three deletes", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(
            together.statements + 2 < apart.statements,
            "the run sends fewer: {together:?} against {apart:?}"
        );
        Ok(())
    })?
}

/// A confirm (an action without `when`) of orders, one of which another request is changing: its
/// run skips the held row and applies its ops one at a time, so it answers as before, `409 ZN-H415`
/// once the other change commits a new version, and writes nothing.
#[test]
fn a_run_with_a_record_changed_meanwhile_answers_as_before() -> Result {
    use zn_sql::query::{Cond, TableRef, Update, Value};
    zn_sql::block_on(async {
        let s = shop_capped(zn_sql::db::LOCK_CAP).await?;
        orders(&s).await?;
        let ident = |n: &str| zn_sql::Ident::new(n).unwrap_or_else(|e| panic!("{n}: {e}"));
        let other = s.db.db().begin(s.acme).await?;
        let held = other
            .update(&Update {
                tenant: s.acme,
                from: TableRef {
                    table: ident("sales_order"),
                    alias: ident("o"),
                },
                columns: vec![ident("state"), ident("version")],
                computed: Vec::new(),
                rows: vec![(
                    2,
                    vec![Some(Value::Text("cancelled".into())), Some(Value::Int(2))],
                )],
                filter: Cond::True,
            })
            .await?;
        assert_eq!(held, 1, "the other request holds order 2");
        let body = json!({ "ids": [1, 2, 3] });
        let confirm = s.post(
            ACME,
            common::shop::ALICE,
            "sales:order",
            "actions/confirm",
            &body,
        );
        let commit = async {
            while !common::someone_waits_for_a_row(&s).await {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other.commit().await
        };
        let (answer, committed) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(confirm, commit)
        })
        .await?;
        committed?;
        let (status, mut body) = answer?;
        unrequested(&mut body);
        let (code, message) = (
            error(&(status, body.clone())).1.to_owned(),
            body["message"].clone(),
        );
        assert_eq!(
            (status, code.as_str()),
            (StatusCode::CONFLICT, "ZN-H415"),
            "{body}"
        );
        assert!(message.to_string().contains("record 2"), "{body}");
        for (id, state) in [(1, "draft"), (2, "cancelled"), (3, "draft")] {
            let (_, read) = s.get(ACME, MIA, "sales:order", id).await?;
            assert_eq!(read["record"]["state"], json!(state), "order {id}");
        }
        Ok(())
    })?
}
