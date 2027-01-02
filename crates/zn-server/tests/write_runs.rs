//! Write sets applied in runs (docs/decisions.md 2.3 "Writes in runs", CLAUDE.md rule 17):
//! consecutive updates of one model and field set, or deletes of one model, are written together in
//! two statements, and answer and write exactly what the same write set applied op by op does. Every
//! case runs on two servers over the same data: one with the default lock cap, which writes runs,
//! and one whose pool locks one row per statement (`ZN_LOCK_CAP` 1), which applies every op alone,
//! through the path every write took before runs. Their answers (status and body), the rows they
//! leave (every column of every order and line but `updated_at`, so the computed amounts and totals
//! too) and the logic they run (a broken credit limit names the same records) must be equal,
//! including when the failing op is not the lowest id of its run. Where a run cannot be proven to
//! answer the same (decisions 2.3 "Writes in runs" lists why), both send the same statements: the
//! run went op by op. There is no change log on tenant tables yet to compare as well.
mod common;

use axum::http::StatusCode;
use common::shop::{MIA, Patch, shop_capped, shop_patched, shop_wide};
use common::{ACME, Result, Server};
use serde_json::{Value as Json, json};
use zn_sql::query::{Col, Cond, Delete, Select, TableRef, Update, Value};

/// Orders `R1` to `R8` (ids 1 to 8) of customer Rich for Alice, created at a fixed time; `R2` has a
/// total of 50, over customer Tight's credit limit of 20; order 3 has lines 1 and 2 (5 and 10) and
/// order 4 line 3 (4), with their totals.
async fn orders(s: &Server) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
           SELECT {a}, 'R' || n, 1, 1, 1, 'draft' FROM generate_series(1, 8) n;
         UPDATE sales_order SET total = 50 WHERE tenant_id = {a} AND number = 'R2';
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
           VALUES ({a}, 3, 'A', 1, 5, 5), ({a}, 3, 'B', 2, 5, 10), ({a}, 4, 'C', 1, 4, 4);
         UPDATE sales_order SET total = 15 WHERE tenant_id = {a} AND id = 3;
         UPDATE sales_order SET total = 4 WHERE tenant_id = {a} AND id = 4;
         UPDATE sales_order SET created_at = '2000-01-01T00:00:00Z' WHERE tenant_id = {a};
         UPDATE sales_order_line SET created_at = '2000-01-01T00:00:00Z' WHERE tenant_id = {a}"
    ))
    .await
}

/// The server that writes runs, and the one that applies every op alone, over the same data.
async fn pair() -> Result<[Server; 2]> {
    pair_with(&|_| Ok(())).await
}

/// [`pair`] with the sales manifest changed by `patch`, each server warmed by one write (its host
/// and zone caches, its logic runtime).
async fn pair_with(patch: Patch<'_>) -> Result<[Server; 2]> {
    let runs = shop_patched(zn_sql::db::LOCK_CAP, patch).await?;
    let alone = shop_patched(1, patch).await?;
    for s in [&runs, &alone] {
        orders(s).await?;
        let (answer, _) = run(s, &json!([update(1, &json!({ "terms": "Warm" }))])).await?;
        assert_eq!(answer.0, StatusCode::OK, "the warm-up: {}", answer.1);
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

/// Every order and line of tenant Acme as JSON, one row per line in id order, without `updated_at`
/// and, for a record the test created, without `created_at` (each server wrote at its own time).
/// The owner copies them into a table the test reads back (an owner connection runs scripts only).
async fn state(s: &Server) -> Result<Vec<Option<Value>>> {
    let a = s.acme.0;
    let app = common::app_role()?;
    let rows = |table: &str| {
        format!(
            "(SELECT coalesce(string_agg(j::text, E'\\n' ORDER BY id), '') FROM (SELECT id, \
             to_jsonb(t) - 'updated_at' - CASE WHEN t.created_at > '2001-01-01T00:00:00Z' \
             THEN 'created_at' ELSE '' END AS j FROM {table} t WHERE tenant_id = {a}) r)"
        )
    };
    s.owner(&format!(
        "DROP TABLE IF EXISTS zn_t_rows;
         CREATE TABLE zn_t_rows AS SELECT {a}::bigint AS tenant_id, {} AS orders, {} AS lines;
         GRANT SELECT ON zn_t_rows TO \"{}\"",
        rows("sales_order"),
        rows("sales_order_line"),
        app.ident().as_str()
    ))
    .await?;
    let id = |n: &str| zn_sql::Ident::new(n);
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: id("r")?,
            column: id(c)?,
        })
    };
    let tx = s.db.db().begin(s.acme).await?;
    let got = tx
        .select(&Select {
            tenant: s.acme,
            from: TableRef {
                table: id("zn_t_rows")?,
                alias: id("r")?,
            },
            columns: vec![col("orders")?, col("lines")?],
            filter: Cond::True,
            order: Vec::new(),
            limit: Some(1),
            offset: None,
        })
        .await?;
    tx.rollback().await?;
    got.into_iter().next().ok_or_else(|| "no rows".into())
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
    assert_eq!(state(runs).await?, state(alone).await?, "{what}: the rows");
    Ok((answer, [together, apart]))
}

/// [`same`], and both servers sent the same statements: the run went op by op.
async fn op_by_op(pair: &[Server; 2], what: &str, ops: &Json) -> Result<(StatusCode, Json)> {
    let (answer, [together, apart]) = same(pair, what, ops).await?;
    assert_eq!(
        (together.statements, together.round_trips),
        (apart.statements, apart.round_trips),
        "{what}: op by op, {together:?} against {apart:?}"
    );
    Ok(answer)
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
                old: Vec::new(),
                money: Vec::new(),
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

fn update_line(id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": "sales:order_line", "id": id.to_string(), "values": values })
}

/// A run of three line updates writes the rows, the computed amounts and totals and makes due the
/// same logic as the same three updates sent as three write sets of one op each.
#[test]
fn a_run_writes_what_three_write_sets_of_one_op_write() -> Result {
    zn_sql::block_on(async {
        let [runs, alone] = pair().await?;
        let ops = [
            update_line(3, &json!({ "quantity": "3" })),
            update_line(1, &json!({ "quantity": "4" })),
            update_line(2, &json!({ "quantity": "5" })),
        ];
        let (answer, together) = run(&runs, &json!(ops)).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let mut apart = zn_testkit::Counts::default();
        for op in &ops {
            let (answer, sent) = run(&alone, &json!([op])).await?;
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
            apart.statements += sent.statements;
        }
        assert_eq!(state(&runs).await?, state(&alone).await?, "the rows");
        assert!(
            together.statements < apart.statements,
            "{together:?} against {apart:?}"
        );
        // The amounts and totals the logic computed: 4 x 5 + 5 x 5 on order 3, 3 x 4 on order 4.
        for (id, total) in [(3, "45.00"), (4, "12.00")] {
            let (_, read) = runs.get(ACME, MIA, "sales:order", id).await?;
            assert_eq!(read["record"]["total"], json!(total), "order {id}");
        }
        // The same records due through a relation: line 1 takes order 3 over Rich's limit of 1000.
        let ops = json!([
            update_line(3, &json!({ "quantity": "2" })),
            update_line(1, &json!({ "quantity": "300" })),
        ]);
        let pair = [runs, alone];
        let (answer, _) = same(&pair, "a broken limit through the lines", &ops).await?;
        assert_eq!(error(&answer).1, "ZN-H422", "{}", answer.1);
        let violations = answer.1["violations"].as_array().ok_or("no violations")?;
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert_eq!(violations[0]["record"], json!(3));
        Ok(())
    })?
}

/// A field of a unique rule: Postgres checks it row by row, so which op of a run collides first
/// could depend on the order it meets the rows. The run goes op by op. The request gave the action
/// its ops as one text, no number, so no field is pointed at.
#[test]
fn a_run_setting_a_unique_field_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let number = |n: &str| json!({ "number": n });
        let ops = json!([
            update(3, &number("X3")),
            update(4, &number("X4")),
            update(5, &number("X5"))
        ]);
        let answer = op_by_op(&pair, "new numbers", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let ops = json!([update(6, &number("R7")), update(7, &number("R6"))]);
        let answer = op_by_op(&pair, "swapped numbers", &ops).await?;
        let (status, code, pointer) = common::err(&answer);
        assert_eq!(
            (status, code, pointer),
            (StatusCode::CONFLICT, "ZN-H416", None),
            "{}",
            answer.1
        );
        Ok(())
    })?
}

/// A required field set empty: `ZN-H410` from one op and `ZN-H409` from another would answer by the
/// order Postgres meets the rows, so the run goes op by op (a run would send its locking read and
/// its update, op by op sends the first op's three statements and the second's two).
#[test]
fn a_run_emptying_a_required_field_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let ops = json!([
            update(3, &json!({ "customer": "1" })),
            update(4, &json!({ "customer": null })),
            update(5, &json!({ "customer": null }))
        ]);
        let answer = op_by_op(&pair, "an empty customer", &ops).await?;
        assert_eq!(common::err(&answer).1, "ZN-H410", "{}", answer.1);
        Ok(())
    })?
}

/// `sales:order.origin`, a reference of an order to the order it came from.
fn origin(sales: &mut Json) -> Result {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    order["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "origin", "stable_id": 90, "label": "Origin",
            "help": "The order this one came from",
            "type": { "kind": "ref", "target": "sales:order", "on_delete": "set_null" },
        }));
    Ok(())
}

/// A reference of the model to itself: an earlier op of a run could change what the caller reads
/// in a later op's value, and a delete could empty a later row. Updates writing the reference and
/// deletes go op by op; updates of other fields still write one run.
#[test]
fn a_run_on_a_model_referencing_itself_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&origin).await?;
        let ops = json!([delete(8), delete(6), delete(7)]);
        let answer = op_by_op(&pair, "deletes of orders", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let ops = json!([
            update(3, &json!({ "origin": "1" })),
            update(4, &json!({ "origin": "3" })),
            update(5, &json!({ "origin": "4" }))
        ]);
        let answer = op_by_op(&pair, "a reference to orders", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let terms = json!({ "terms": "Run" });
        let ops = json!([update(3, &terms), update(4, &terms), update(5, &terms)]);
        let (answer, [together, apart]) = same(&pair, "other fields", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(
            together.statements + 2 < apart.statements,
            "{together:?} against {apart:?}"
        );
        Ok(())
    })?
}

/// A rule whose filter reads the orders table in a subquery (an order changes only while the order
/// it came from is not cancelled): an earlier op of a run could change what a later op's scope
/// reads, so the run goes op by op.
#[test]
fn a_run_whose_scope_reads_its_own_table_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&|sales| {
            origin(sales)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "open_origin", "model": "sales:order",
                    "filter": { "or": [["origin", "=", null], ["origin.state", "!=", "cancelled"]] },
                    "ops": { "update": true },
                }));
            Ok(())
        })
        .await?;
        let terms = json!({ "terms": "Scoped" });
        let ops = json!([update(3, &terms), update(4, &terms), update(5, &terms)]);
        let answer = op_by_op(&pair, "a scope reading orders", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// A run whose locking read skips a row another transaction holds goes op by op; there the first
/// op meets a database error (its customer, deleted by that transaction, is gone once it commits),
/// and the answer is that op's, `422 ZN-H411`, as before runs, never the held order's `ZN-H415`.
/// The run sent its reference check, its savepoint with its locking read, and the rollback to the
/// savepoint with the read that tells a held row from a gone one before going op by op: five
/// statements in three round trips more than op by op alone.
#[test]
fn an_earlier_ops_database_error_answers_after_a_skipped_row() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let mut answers = Vec::new();
        let mut sent = Vec::new();
        for s in &pair {
            let ident = |n: &str| zn_sql::Ident::new(n).unwrap_or_else(|e| panic!("{n}: {e}"));
            let table = |t: &str| TableRef {
                table: ident(t),
                alias: ident("t"),
            };
            let other = s.db.db().begin(s.acme).await?;
            let held = other
                .update(&Update {
                    tenant: s.acme,
                    from: table("sales_order"),
                    columns: vec![ident("terms")],
                    computed: Vec::new(),
                    rows: vec![(4, vec![Some(Value::Text("Held".into()))])],
                    filter: Cond::True,
                    old: Vec::new(),
                    money: Vec::new(),
                })
                .await?;
            let gone = other
                .delete(&Delete {
                    tenant: s.acme,
                    from: table("contacts_contact"),
                    ids: vec![3],
                    filter: Cond::True,
                })
                .await?;
            assert_eq!((held, gone), (1, 1), "the other request holds order 4");
            let elsewhere = json!({ "customer": "3" });
            let ops = json!([
                update(3, &elsewhere),
                update(4, &elsewhere),
                update(5, &elsewhere)
            ]);
            let commit = async {
                while !common::someone_waits_for_a_row(s).await {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                other.commit().await
            };
            let (ran, committed) =
                tokio::time::timeout(std::time::Duration::from_secs(20), async {
                    tokio::join!(run(s, &ops), commit)
                })
                .await?;
            committed?;
            let (answer, counts) = ran?;
            answers.push(answer);
            sent.push((counts.statements, counts.round_trips));
        }
        let [together, alone] = &answers[..] else {
            return Err("two answers".into());
        };
        assert_eq!(together, alone, "the answers");
        assert_eq!(
            sent.first().map(|(n, r)| (n - 5, r - 3)),
            sent.get(1).copied(),
            "replayed: {sent:?}"
        );
        assert_eq!(
            common::err(together),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H411", None),
            "{}",
            together.1
        );
        assert_eq!(state(&pair[0]).await?, state(&pair[1]).await?, "the rows");
        Ok(())
    })?
}

// ── Review of runs: the bind limit, the savepoint, every static reason, the counters ──

/// Runs the write set `ops` through `run_ops` on the records `ids`, as [`run`] does on order 1.
async fn run_on(
    s: &Server,
    ids: &[i64],
    ops: &Json,
) -> Result<((StatusCode, Json), zn_testkit::Counts)> {
    let body = json!({ "ids": ids, "args": { "ops": ops.to_string() } });
    let (answer, sent) =
        zn_testkit::measure(s.post(ACME, MIA, "sales:order", "actions/run_ops", &body)).await;
    let (status, mut body) = answer?;
    unrequested(&mut body);
    Ok(((status, body), sent))
}

/// [`op_by_op`] for `run_ops` on the records `ids`.
async fn op_by_op_on(
    pair: &[Server; 2],
    what: &str,
    ids: &[i64],
    ops: &Json,
) -> Result<(StatusCode, Json)> {
    let [runs, alone] = pair;
    let (answer, together) = run_on(runs, ids, ops).await?;
    let (alone_answer, apart) = run_on(alone, ids, ops).await?;
    assert_eq!(answer, alone_answer, "{what}: the answers");
    assert_eq!(state(runs).await?, state(alone).await?, "{what}: the rows");
    assert_eq!(
        (together.statements, together.round_trips),
        (apart.statements, apart.round_trips),
        "{what}: op by op, {together:?} against {apart:?}"
    );
    Ok(answer)
}

/// A field `def` added to the model `model` of the sales manifest.
fn add_field(sales: &mut Json, model: &str, def: Json) -> Result {
    sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == model))
        .ok_or("no model")?["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(def);
    Ok(())
}

/// The test action `run_ops` runs only on records that meet `when`.
fn run_ops_when(sales: &mut Json, when: Json) -> Result {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    let action = order["actions"]
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|a| a["name"] == "run_ops"))
        .ok_or("no run_ops")?;
    action["when"] = when;
    Ok(())
}

/// The ids among `rows` a transaction other than the request's locks at once (`SKIP LOCKED`): the
/// rows nobody else holds.
async fn free_rows(s: &Server, rows: &[i64]) -> Result<Vec<i64>> {
    let id = |n: &str| zn_sql::Ident::new(n);
    let probe = s.db.db().begin(s.acme).await?;
    let got = probe
        .select_for_update_skip_locked(&Select {
            tenant: s.acme,
            from: TableRef {
                table: id("sales_order")?,
                alias: id("t")?,
            },
            columns: vec![Col {
                alias: id("t")?,
                column: id("id")?,
            }],
            filter: Cond::In {
                col: Col {
                    alias: id("t")?,
                    column: id("id")?,
                },
                values: rows.iter().copied().map(Value::Int).collect(),
                negated: false,
            },
            order: Vec::new(),
            limit: None,
            offset: None,
        })
        .await?;
    probe.rollback().await?;
    Ok(got
        .into_iter()
        .filter_map(|r| match r.into_iter().next() {
            Some(Some(Value::Int(i))) => Some(i),
            _ => None,
        })
        .collect())
}

/// MUST 2 of the review (decisions 2.3 "Writes in runs", "Locks"): a run whose locking read skips
/// a row another transaction holds rolls back to its savepoint before its ops go one at a time. So
/// while the replay waits for that row, the request holds what op by op holds and nothing more: the
/// row its earlier op wrote (3) and the record its action locked before the run (5, under `when`,
/// read again by the run's read and kept), never the later row the read locked (6), which another
/// transaction takes at once. The answer is the one op by op gives.
#[test]
fn a_replayed_run_holds_only_the_locks_its_ops_hold() -> Result {
    zn_sql::block_on(async {
        let s = shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            run_ops_when(sales, json!(["state", "=", "draft"]))
        })
        .await?;
        orders(&s).await?;
        let (warm, _) = run_on(&s, &[1], &json!([update(1, &json!({ "terms": "W" }))])).await?;
        assert_eq!(warm.0, StatusCode::OK, "{}", warm.1);
        let ident = |n: &str| zn_sql::Ident::new(n).unwrap_or_else(|e| panic!("{n}: {e}"));
        let other = s.db.db().begin(s.acme).await?;
        let held = other
            .update(&Update {
                tenant: s.acme,
                from: TableRef {
                    table: ident("sales_order"),
                    alias: ident("t"),
                },
                columns: vec![ident("terms")],
                computed: Vec::new(),
                rows: vec![(4, vec![Some(Value::Text("Held".into()))])],
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await?;
        assert_eq!(held, 1, "the other request holds order 4");
        let terms = json!({ "terms": "Replayed" });
        let ops = json!([
            update(3, &terms),
            update(4, &terms),
            update(5, &terms),
            update(6, &terms)
        ]);
        let probe = async {
            while !common::someone_waits_for_a_row(&s).await {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let free = free_rows(&s, &[3, 5, 6]).await;
            other.commit().await?;
            free
        };
        let (ran, free) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(run_on(&s, &[5], &ops), probe)
        })
        .await?;
        assert_eq!(free?, [6], "only the row the read alone locked is free");
        let (answer, _) = ran?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        for id in [3, 4, 5, 6] {
            let (_, read) = s.get(ACME, MIA, "sales:order", id).await?;
            assert_eq!(read["record"]["terms"], json!("Replayed"), "order {id}");
        }
        let runs = s.state.run_meter().snapshot();
        assert_eq!((runs.skipped, runs.together), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// The most rows one update of `terms` (and the version, time and user the server sets) on
/// `sales_order` binds under a condition that binds nothing: what the server cuts a run at for Mia,
/// whose update scope on orders is every order.
fn terms_rows_max(s: &Server) -> Result<usize> {
    let id = |n: &str| zn_sql::Ident::new(n);
    let q = Update {
        tenant: s.acme,
        from: TableRef {
            table: id("sales_order")?,
            alias: id("t")?,
        },
        columns: vec![
            id("terms")?,
            id("version")?,
            id("updated_at")?,
            id("updated_by")?,
        ],
        computed: Vec::new(),
        rows: vec![(1, vec![Some(Value::Int(0)); 4])],
        filter: Cond::And(vec![Cond::True]),
        old: Vec::new(),
        money: Vec::new(),
    };
    Ok(zn_sql::render::update_rows_max(&q)?)
}

/// MUST 1 of the review: a run is cut where its update would bind more values than Postgres takes
/// (`zn_sql::render::MAX_PARAMS`), whatever the lock cap. With the cap far above, a run of exactly
/// the bind limit is one update, as a run of two is; one row more is that update and the last op
/// alone (its version read and its update). Both answer as their ops one at a time would.
#[test]
fn a_run_is_cut_at_the_bind_limit() -> Result {
    zn_sql::block_on(async {
        // A write set of 13,000 ops is far over the logic's default result budget (32 MiB as
        // counted for parsing). Its writers bound one statement at 15 s, not 5 s: one update of
        // 13,107 rows is half a second here and ran past 5 s once on a shared CI runner
        // (`shop_wide`).
        let s = shop_wide(1_000_000, 1 << 30).await?;
        orders(&s).await?;
        let max = terms_rows_max(&s)?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
               SELECT {a}, 'B' || n, 1, 1, 1, 'draft' FROM generate_series(1, {}) n;
             ANALYZE sales_order",
            max + 1
        ))
        .await?;
        let range = async |count: usize, terms: &str| {
            let body = json!({ "ids": [1], "args": {
                "first": 1, "count": count, "values": json!({ "terms": terms }).to_string(),
            } });
            let (answer, sent) =
                zn_testkit::measure(s.post(ACME, MIA, "sales:order", "actions/run_range", &body))
                    .await;
            let (status, body) = answer?;
            assert_eq!(status, StatusCode::OK, "{count}: {body}");
            Result::Ok(sent)
        };
        range(2, "W").await?;
        let two = range(2, "Two").await?;
        let at = range(max, "At").await?;
        let over = range(max + 1, "Over").await?;
        assert_eq!(
            (at.statements, at.round_trips),
            (two.statements, two.round_trips),
            "a run of {max} is one update: {at:?} against {two:?}"
        );
        assert_eq!(
            (over.statements, over.round_trips),
            (two.statements + 2, two.round_trips + 2),
            "{} rows are a run and one op: {over:?} against {two:?}",
            max + 1
        );
        let last = i64::try_from(max + 1)?;
        for id in [1, last] {
            let (_, read) = s.get(ACME, MIA, "sales:order", id).await?;
            assert_eq!(read["record"]["terms"], json!("Over"), "order {id}");
        }
        let runs = s.state.run_meter().snapshot();
        assert_eq!(runs.together, 4, "{runs:?}");
        Ok(())
    })?
}

/// The principal model (`base:user`): a write to a principal record can rename or end a credential,
/// so a run of user updates goes op by op, and the counter of ops sent alone counts both.
#[test]
fn a_run_on_the_principal_model_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let user = |id: i64| {
            json!({ "op": "update", "model": "base:user", "id": id.to_string(),
                    "values": { "tz": "Europe/Paris" } })
        };
        let answer = op_by_op(&pair, "user updates", &json!([user(1), user(2)])).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(pair[0].state.run_meter().snapshot().static_ops, 2);
        Ok(())
    })?
}

/// A `ref_many` field written by every op: its links are written per record, so the run goes op by
/// op.
#[test]
fn a_run_writing_links_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&|sales| {
            add_field(
                sales,
                "sales:order",
                json!({ "name": "reviewers", "stable_id": 91, "label": "Reviewers",
                        "help": "Roles that review the order",
                        "type": { "kind": "ref_many", "target": "base:role" } }),
            )
        })
        .await?;
        let ops = json!([
            update(3, &json!({ "reviewers": ["1"] })),
            update(4, &json!({ "reviewers": ["2"] })),
            update(5, &json!({ "reviewers": ["1", "2"] }))
        ]);
        let answer = op_by_op(&pair, "links", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// A value naming a record whose read scope reads the run's own table (a contact is read while it
/// has a draft order): an earlier op of the run could change what the caller reads there, so the
/// run goes op by op.
#[test]
fn a_run_naming_records_read_through_its_table_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&|sales| {
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "draft_customers", "model": "contacts:contact",
                    "filter": { "or": [["name", "!=", null], ["orders.state", "=", "draft"]] },
                    "ops": { "read": true },
                }));
            Ok(())
        })
        .await?;
        let tight = json!({ "customer": "2" });
        let ops = json!([update(5, &tight), update(6, &tight), update(7, &tight)]);
        let answer = op_by_op(&pair, "a target scope reading orders", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// `within_credit_limit` with `depends` extended by `path`.
fn depends_on(sales: &mut Json, path: &str) -> Result {
    origin(sales)?;
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    let rule = order["constraints"]
        .as_array_mut()
        .and_then(|c| c.iter_mut().find(|c| c["name"] == "within_credit_limit"))
        .ok_or("no within_credit_limit")?;
    rule["depends"]
        .as_array_mut()
        .ok_or("no depends")?
        .push(json!(path));
    Ok(())
}

/// A logic path that walks back through the run's model (an order's check depends on the order it
/// came from): which records a run makes due could differ from its ops one at a time, so the run
/// goes op by op. Also when the path ends on a field only the server sets (`updated_at`), which the
/// run notes as its ops do.
#[test]
fn a_run_under_a_logic_path_through_its_model_twice_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let terms = json!({ "terms": "Walked" });
        let ops = json!([update(3, &terms), update(4, &terms), update(5, &terms)]);
        for path in ["origin.terms", "origin.updated_at"] {
            let pair = pair_with(&|sales| depends_on(sales, path)).await?;
            let answer = op_by_op(&pair, path, &ops).await?;
            assert_eq!(answer.0, StatusCode::OK, "{path}: {}", answer.1);
        }
        Ok(())
    })?
}

/// Deletes whose cascade comes back to the model (an order's delete removes its lines, a line's
/// delete removes the orders that name it), and deletes under a restricting reference (a line naming
/// an order blocks its delete): which op fails first, or what a later op finds, could differ from
/// the ops one at a time, so the deletes go op by op, `ZN-H417` included.
#[test]
fn deletes_under_a_cascade_cycle_or_a_restriction_go_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&|sales| {
            add_field(
                sales,
                "sales:order",
                json!({ "name": "parent_line", "stable_id": 92, "label": "Parent line",
                        "help": "The line this order delivers",
                        "type": { "kind": "ref", "target": "sales:order_line", "on_delete": "cascade" } }),
            )
        })
        .await?;
        let answer = op_by_op(
            &pair,
            "a cascade cycle",
            &json!([delete(8), delete(6), delete(7)]),
        )
        .await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let pair = pair_with(&|sales| {
            add_field(
                sales,
                "sales:order_line",
                json!({ "name": "alt_order", "stable_id": 93, "label": "Other order",
                        "help": "An order this line also belongs to",
                        "type": { "kind": "ref", "target": "sales:order", "on_delete": "restrict" } }),
            )
        })
        .await?;
        for s in &pair {
            let a = s.acme.0;
            s.owner(&format!(
                "UPDATE sales_order_line SET alt_order = 6 WHERE tenant_id = {a} AND id = 3"
            ))
            .await?;
        }
        let answer = op_by_op(
            &pair,
            "a restriction",
            &json!([delete(7), delete(6), delete(8)]),
        )
        .await?;
        assert_eq!(common::err(&answer).1, "ZN-H417", "{}", answer.1);
        let answer = op_by_op(&pair, "no restriction met", &json!([delete(7), delete(8)])).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// An action guard (`when`) that reads the run's own table (the order an order came from is not
/// cancelled): an earlier op of the run could change what a later op's guard reads, so the run on
/// the action's own records goes op by op.
#[test]
fn a_run_under_a_guard_reading_its_own_table_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&|sales| {
            origin(sales)?;
            run_ops_when(
                sales,
                json!({ "or": [["origin", "=", null], ["origin.state", "!=", "cancelled"]] }),
            )
        })
        .await?;
        let terms = json!({ "terms": "Guarded" });
        let ops = json!([update(3, &terms), update(4, &terms), update(5, &terms)]);
        let answer = op_by_op_on(&pair, "a guard reading orders", &[3, 4, 5], &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// Two ops of a run naming a record the caller cannot read (or that is missing, which answers
/// alike): the first in op order answers, naming its own record (with no pointer, as one at a time:
/// an unreadable record is a missing one), whichever field names it; and the counters say why each
/// run went op by op.
#[test]
fn the_first_unreadable_value_of_a_run_answers() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let values = |customer: &str, salesperson: &str| json!({ "customer": customer, "salesperson": salesperson });
        for (second, third, named) in [
            (values("4", "1"), values("1", "999"), "record 4 "),
            (values("1", "999"), values("4", "1"), "record 999 "),
        ] {
            let ops = json!([
                update(3, &values("1", "1")),
                update(4, &second),
                update(5, &third)
            ]);
            let (answer, _) = same(&pair, named, &ops).await?;
            let (status, code, message) = error(&answer);
            assert_eq!(
                (status, code),
                (StatusCode::NOT_FOUND, "ZN-H406"),
                "{message}"
            );
            assert!(message.contains(named), "{named}: {message}");
        }
        let terms = json!({ "terms": "Gone" });
        let (answer, _) = same(
            &pair,
            "a missing record",
            &json!([update(6, &terms), update(901, &terms)]),
        )
        .await?;
        assert_eq!(common::err(&answer).1, "ZN-H406", "{}", answer.1);
        let runs = pair[0].state.run_meter().snapshot();
        assert_eq!(
            (
                runs.unreadable,
                runs.mismatched,
                runs.skipped,
                runs.together
            ),
            (2, 1, 0, 0),
            "{runs:?}"
        );
        assert_eq!(
            pair[1].state.run_meter().snapshot(),
            zn_server::records::RunStat::default(),
            "a lock cap of 1 writes no run"
        );
        Ok(())
    })?
}

// ── Follow-ups of runs: a short write, the delete lock, the savepoint cap ──

/// A rule on orders for update and delete that reads another table: the customer is not named
/// `Blocked`.
fn unblocked_customers(sales: &mut Json) -> Result {
    sales["rules"]
        .as_array_mut()
        .ok_or("no rules")?
        .push(json!({
            "name": "unblocked_customer", "model": "sales:order",
            "filter": ["customer.name", "!=", "Blocked"],
            "ops": { "update": true, "delete": true },
        }));
    Ok(())
}

/// The condition of a `DO` block on a lock of `sales_order` in this test's database.
fn order_table_lock(granted: bool, mode: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'relation' AND granted = {granted} \
         AND mode = '{mode}' AND relation = 'sales_order'::regclass \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))"
    )
}

/// Runs `ops` on `s` while another transaction holds `sales_order` in `SHARE` mode, which a
/// locking read and plain reads pass and an `UPDATE` or `DELETE` waits for: once the request's
/// write waits, that transaction renames customer Tight (order 4's) to `Blocked` and commits, so
/// the write runs on a snapshot where order 4 is out of the rule's reach while the read before it
/// locked it in reach.
async fn blocked_between(
    s: &Server,
    ops: &Json,
) -> Result<((StatusCode, Json), zn_testkit::Counts)> {
    let a = s.acme.0;
    s.owner(&format!(
        "UPDATE contacts_contact SET name = 'Tight' WHERE tenant_id = {a} AND id = 2;
         UPDATE sales_order SET customer = 2 WHERE tenant_id = {a} AND id = 4"
    ))
    .await?;
    let waiting = order_table_lock(false, "RowExclusiveLock");
    let script = format!(
        "BEGIN;
         LOCK TABLE sales_order IN SHARE MODE;
         DO $zn$ BEGIN
           FOR i IN 1..2000 LOOP
             EXIT WHEN {waiting};
             PERFORM pg_sleep(0.01);
           END LOOP;
           IF NOT {waiting} THEN RAISE EXCEPTION 'the write never waited'; END IF;
         END $zn$;
         UPDATE contacts_contact SET name = 'Blocked' WHERE tenant_id = {a} AND id = 2;
         COMMIT"
    );
    let blocker = s.owner(&script);
    let held = format!(
        "DO $zn$ BEGIN IF NOT {} THEN RAISE EXCEPTION 'not yet'; END IF; END $zn$",
        order_table_lock(true, "ShareLock")
    );
    let request = async {
        while s.owner(&held).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        run(s, ops).await
    };
    let (renamed, ran) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(blocker, request)
    })
    .await?;
    renamed?;
    ran
}

/// P2 of whole-system review 2026-12-19b (decisions 2.3 "Writes in runs", "A short write"): a
/// run's scope reads another table, and a commit between its locking read and its write takes a
/// row out of reach, so the write, on a newer snapshot, meets fewer rows than the read locked. The
/// run rolls back to its savepoint (the part written undone, the read's locks back), takes back
/// what its notes made due and goes op by op, answering what op by op answers in the same race:
/// the first op is written, the second finds order 4 out of reach, `404 ZN-H406`. Before, an
/// update run answered `500` there. The same for a delete run.
#[test]
fn a_run_whose_write_meets_fewer_rows_than_it_locked_goes_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair_with(&unblocked_customers).await?;
        let terms = json!({ "terms": "Short" });
        for (what, ops, extra) in [
            (
                "updates",
                json!([update(3, &terms), update(4, &terms)]),
                (4, 3),
            ),
            ("deletes", json!([delete(3), delete(4)]), (8, 5)),
        ] {
            let mut answers = Vec::new();
            let mut sent = Vec::new();
            for s in &pair {
                let (answer, counts) = blocked_between(s, &ops).await?;
                answers.push(answer);
                sent.push((counts.statements, counts.round_trips));
            }
            // The run costs what op by op alone costs plus the savepoint and the locking read
            // (one round trip, two statements), the write and the rollback (one each), and for
            // deletes the reads their notes repeat: the walk, a cursor declared with its first page
            // behind its lock (one round trip, three statements; a walk declared before the rollback
            // goes with it and the ops alone declare new ones), and one more read: the fixed price
            // of a short write.
            let [
                (together_statements, together_trips),
                (alone_statements, alone_trips),
            ] = sent[..]
            else {
                return Err("two counts".into());
            };
            assert_eq!(
                (
                    together_statements - alone_statements,
                    together_trips - alone_trips
                ),
                extra,
                "{what}: statements and round trips over op by op: {sent:?}"
            );
            let [together, alone] = &answers[..] else {
                return Err("two answers".into());
            };
            assert_eq!(together, alone, "{what}: the answers");
            assert_eq!(
                error(together),
                (StatusCode::NOT_FOUND, "ZN-H406", "record 4 is not found"),
                "{what}: {}",
                together.1
            );
            assert_eq!(
                state(&pair[0]).await?,
                state(&pair[1]).await?,
                "{what}: the rows"
            );
        }
        let runs = pair[0].state.run_meter().snapshot();
        assert_eq!((runs.mismatched, runs.together), (2, 0), "{runs:?}");
        Ok(())
    })?
}

/// P2 of whole-system review 2026-12-19b (decisions 2.3 "Writes in runs", "Locks"): a delete run
/// locks `FOR UPDATE`, the mode its `DELETE` needs, so a row a concurrent insert points at (its
/// foreign key check holds the row `FOR KEY SHARE`) is skipped and the run goes op by op, the
/// read's locks given back. While the replayed delete of that row waits, a later row of the run
/// (5) is free, as op by op leaves it; before, the read locked it `FOR NO KEY UPDATE`, which does
/// not conflict with the insert's lock, and the `DELETE` waited for the row holding every later
/// one, so an inserter that then updates one of them deadlocked. Answers and rows equal op by op.
#[test]
fn a_delete_run_skips_a_row_a_concurrent_insert_points_at() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let ops = json!([delete(3), delete(4), delete(5)]);
        let mut answers = Vec::new();
        for s in &pair {
            let ident = |n: &str| zn_sql::Ident::new(n).unwrap_or_else(|e| panic!("{n}: {e}"));
            let other = s.db.db().begin(s.acme).await?;
            let line = other
                .insert(&zn_sql::query::Insert {
                    tenant: s.acme,
                    table: ident("sales_order_line"),
                    alias: ident("sales_order_line"),
                    columns: ["order", "description", "quantity", "price", "amount"]
                        .map(ident)
                        .to_vec(),
                    computed: Vec::new(),
                    rows: vec![vec![
                        Some(Value::Int(4)),
                        Some(Value::Text("Late".into())),
                        Some(Value::Decimal("1".into())),
                        Some(Value::Decimal("1".into())),
                        Some(Value::Decimal("1".into())),
                    ]],
                    returning: vec![ident("id")],
                    money: Vec::new(),
                })
                .await?;
            assert_eq!(
                line.len(),
                1,
                "the other request points a new line at order 4"
            );
            let probe = async {
                while !common::someone_waits_for_a_row(s).await {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                let free = free_rows(s, &[3, 5]).await;
                other.commit().await?;
                free
            };
            let (ran, free) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                tokio::join!(run(s, &ops), probe)
            })
            .await?;
            assert_eq!(
                free?,
                [5],
                "while order 4's delete waits, only order 5 is free"
            );
            answers.push(ran?.0);
        }
        let [together, alone] = &answers[..] else {
            return Err("two answers".into());
        };
        assert_eq!(together, alone, "the answers");
        assert_eq!(together.0, StatusCode::OK, "{}", together.1);
        assert_eq!(state(&pair[0]).await?, state(&pair[1]).await?, "the rows");
        let runs = pair[0].state.run_meter().snapshot();
        assert_eq!((runs.skipped, runs.together), (1, 0), "{runs:?}");
        Ok(())
    })?
}

/// P3 of whole-system review 2026-12-19b (decisions 2.3 "Writes in runs", "Locks"): one
/// transaction sets at most 64 savepoints (`zn_sql::db::SAVEPOINTS`, counted on the transaction),
/// so of 66 runs the first 64 are written together and the last two go op by op, counted as
/// `savepoints`, with the answers and rows of op by op.
#[test]
fn runs_past_the_savepoints_of_a_transaction_go_op_by_op() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let runs = zn_sql::db::SAVEPOINTS + 2;
        let ops: Vec<Json> = (0..runs)
            .flat_map(|n| {
                let terms = json!({ "terms": format!("T{n}") });
                [update(1, &terms), update(2, &terms)]
            })
            .collect();
        let (answer, _) = same(&pair, "66 runs", &Json::Array(ops)).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let last = format!("T{}", runs - 1);
        for id in [1, 2] {
            let (_, read) = pair[0].get(ACME, MIA, "sales:order", id).await?;
            assert_eq!(read["record"]["terms"], json!(last), "order {id}");
        }
        let meter = pair[0].state.run_meter().snapshot();
        assert_eq!(
            (meter.together, meter.savepoints, meter.static_ops),
            (64, 2, 0),
            "{meter:?}"
        );
        Ok(())
    })?
}

/// Records updated then deleted in the same set (#702): the deletes go as one run, after the
/// updated records' scope is checked, and answer and write what op by op does.
#[test]
fn a_run_deleting_records_the_set_updated_writes_what_op_by_op_writes() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        let ops = json!([
            update(5, &json!({ "terms": "Goes" })),
            update(6, &json!({ "terms": "Goes" })),
            update(7, &json!({ "terms": "Stays" })),
            delete(5),
            delete(6),
            delete(8),
        ]);
        let (answer, _) = same(&pair, "updated then deleted", &ops).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        Ok(())
    })?
}

/// A write set deleting two orders is charged for the orders and the three lines their walk
/// reaches (#743), the same whether the deletes go as one run or op by op; and a delete the
/// database refuses (`ZN-H417`, a line restricting its order) stays charged at its reserve: the
/// order and the two lines its walk reached.
#[test]
fn a_write_sets_deletes_are_charged_for_the_rows_their_walks_reach() -> Result {
    zn_sql::block_on(async {
        let pair = pair().await?;
        for s in &pair {
            let before = s.state.writes().stats().rows;
            let (answer, _) = run(s, &json!([delete(3), delete(4)])).await?;
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
            assert_eq!(
                s.state.writes().stats().rows - before,
                5,
                "two orders, three lines"
            );
        }
        let pair = pair_with(&|sales| {
            add_field(
                sales,
                "sales:order_line",
                json!({ "name": "alt_order", "stable_id": 93, "label": "Other order",
                        "help": "An order this line also belongs to",
                        "type": { "kind": "ref", "target": "sales:order", "on_delete": "restrict" } }),
            )
        })
        .await?;
        for s in &pair {
            let a = s.acme.0;
            s.owner(&format!(
                "UPDATE sales_order_line SET alt_order = 3 WHERE tenant_id = {a} AND id = 3"
            ))
            .await?;
            let before = s.state.writes().stats().rows;
            let answer = s.delete(ACME, MIA, "sales:order", 3).await?;
            assert_eq!(common::err(&answer).1, "ZN-H417", "{}", answer.1);
            assert_eq!(
                s.state.writes().stats().rows - before,
                3,
                "the order, two lines"
            );
        }
        Ok(())
    })?
}
