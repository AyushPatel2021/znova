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
use common::shop::{MIA, Patch, shop_capped, shop_patched};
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
/// could depend on the order it meets the rows. The run goes op by op, and the pointer stays.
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
            (StatusCode::CONFLICT, "ZN-H416", Some("/values/number")),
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
/// The run sent its reference check, its savepoint with its locking read, the rollback to the
/// savepoint and the read that tells a held row from a gone one before going op by op: five
/// statements more than op by op alone.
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
            sent.push(counts.statements);
        }
        let [together, alone] = &answers[..] else {
            return Err("two answers".into());
        };
        assert_eq!(together, alone, "the answers");
        assert_eq!(
            sent.first().map(|n| n - 5),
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
