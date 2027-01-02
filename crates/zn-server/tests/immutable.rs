//! Locked records (docs/decisions.md 2.2 "Locked records"): a record its model's `immutable_when`
//! matches refuses updates and deletes with `409 ZN-H449`, on every write path, judged on the record
//! before the write's first write of it and again under its row lock. Only a caller who may read it,
//! inside the write's scope, learns it is locked; a write that succeeds sends what it sent without the
//! condition.
//!
//! The example's order declares no condition, so each test adds one. Most use the order's terms: an
//! order with the terms `Final` is locked, any other is not.
mod common;

use axum::http::StatusCode;
use common::jobs::{EXPIRE, add, ident, job, order_state, quick, quotation, worker_of};
use common::shop::{ALICE, BOB, CURRENCY, MIA, Patch, RICH, TIGHT, numbered_number, shop_patched};
use common::{ACME, Result, Server, err, someone_waits_for_a_row};
use serde_json::{Value as Json, json};
use zn_jobs::{NewJob, Outcome, RunAs, Worker};
use zn_sql::db::LOCK_CAP;
use zn_sql::query::{Cond, TableRef, Update, Value};
use zn_testkit::measure;

const ORDER: &str = "sales:order";
const LINE: &str = "sales:order_line";
/// An order nobody has.
const NO_ORDER: i64 = 9999;

/// The condition most tests lock orders with.
fn is_final() -> Json {
    json!(["terms", "=", "Final"])
}

/// Declares `when` as the `immutable_when` of `model` of the sales manifest.
fn lock(sales: &mut Json, model: &str, when: &Json) -> Result {
    sales["models"]
        .as_array_mut()
        .and_then(|models| models.iter_mut().find(|m| m["id"] == model))
        .ok_or("no such model")?["capabilities"]["immutable_when"] = when.clone();
    Ok(())
}

/// Orders 1 to 10 of customer Rich, drafts. Alice's: 1, 2, 3 (lines 1 and 2: 5 and 10), 4 `Final`
/// (line 3: 4), 5 (lines 4 and 5: 5 each), 6 `Final`. Bob's: `SH7` `Final` and `SH8`, which Alice
/// reads and may not change, then 9 `Final` and 10, which she does not read.
async fn orders(s: &Server) -> Result {
    let a = s.acme.0;
    s.owner(&format!(
        "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, terms)
           SELECT {a}, CASE WHEN n IN (7, 8) THEN 'SH' ELSE 'R' END || n, 1, 1,
                  CASE WHEN n > 6 THEN 2 ELSE 1 END, 'draft',
                  CASE WHEN n IN (4, 6, 7, 9) THEN 'Final' END
           FROM generate_series(1, 10) n;
         INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
           VALUES ({a}, 3, 'A', 1, 5, 5), ({a}, 3, 'B', 2, 5, 10), ({a}, 4, 'C', 1, 4, 4),
                  ({a}, 5, 'D', 1, 5, 5), ({a}, 5, 'E', 1, 5, 5);
         UPDATE sales_order SET total = 15 WHERE tenant_id = {a} AND id = 3;
         UPDATE sales_order SET total = 4 WHERE tenant_id = {a} AND id = 4;
         UPDATE sales_order SET total = 10 WHERE tenant_id = {a} AND id = 5"
    ))
    .await
}

/// [`orders`] on the shop changed by `patch`, writing runs of at most `cap` rows, warmed by one
/// write of order 1 (its host and zone caches, its logic runtime).
async fn shop_of(cap: u32, patch: Patch<'_>) -> Result<Server> {
    let s = shop_patched(cap, patch).await?;
    orders(&s).await?;
    let warm = run(&s, &json!([update(1, &json!({ "terms": "Warm" }))])).await?;
    assert_eq!(warm.0, StatusCode::OK, "the warm-up: {}", warm.1);
    Ok(s)
}

/// [`shop_of`] with `when` as the `immutable_when` of `model`.
async fn locking(model: &str, when: &Json) -> Result<Server> {
    shop_of(LOCK_CAP, &|sales| lock(sales, model, when)).await
}

/// An answer without its request id, which differs on every request.
fn unrequested((status, mut body): (StatusCode, Json)) -> (StatusCode, Json) {
    if let Some(o) = body.as_object_mut() {
        o.remove("request");
    }
    (status, body)
}

/// A day an op writes, as logic writes one: whole days since 1970-01-01. This is 2026-12-01.
fn op_day() -> Json {
    json!({ "quoted_on": 20_788 })
}

/// Runs the write set `ops` through the test action `run_ops` as Mia.
async fn run(s: &Server, ops: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({ "ids": [1], "args": { "ops": ops.to_string() } });
    s.post(ACME, MIA, ORDER, "actions/run_ops", &body)
        .await
        .map(unrequested)
}

fn update_of(model: &str, id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": model, "id": id.to_string(), "values": values })
}

fn update(id: i64, values: &Json) -> Json {
    update_of(ORDER, id, values)
}

fn delete(id: i64) -> Json {
    json!({ "op": "delete", "model": ORDER, "id": id.to_string() })
}

/// Record `id` of `model` as Mia reads it, `null` when it is gone.
async fn read(s: &Server, model: &str, id: i64) -> Result<Json> {
    let (_, body) = s.get(ACME, MIA, model, id).await?;
    Ok(body["record"].clone())
}

/// `PATCH` of record `id` of `model` as `user`, at the version Mia reads (1 for no record).
async fn patch(
    s: &Server,
    user: &str,
    model: &str,
    id: i64,
    values: &Json,
) -> Result<(StatusCode, Json)> {
    let version = read(s, model, id).await?["version"].as_i64().unwrap_or(1);
    let body = json!({ "version": version, "values": values });
    s.patch(ACME, user, model, id, &body).await.map(unrequested)
}

/// That `answer` says record `id` is locked.
fn refused(answer: &(StatusCode, Json), id: i64, what: &str) {
    assert_eq!(
        (answer.0, err(answer).1, answer.1["message"].as_str()),
        (
            StatusCode::CONFLICT,
            "ZN-H449",
            Some(format!("record {id} is locked and can no longer change").as_str())
        ),
        "{what}: {}",
        answer.1
    );
}

/// That `answer` is a success.
fn passed(answer: &(StatusCode, Json), what: &str) {
    assert!(answer.0.is_success(), "{what}: {} {}", answer.0, answer.1);
}

#[test]
fn a_locked_record_refuses_update_and_delete() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        let before = read(&s, ORDER, 4).await?;
        let day = json!({ "quoted_on": "2026-12-01" });
        for user in [ALICE, MIA] {
            refused(&patch(&s, user, ORDER, 4, &day).await?, 4, user);
        }
        // A stale version does not hide the lock: reading again would not help.
        let stale = json!({ "version": 99, "values": day });
        let stale = s.patch(ACME, ALICE, ORDER, 4, &stale).await?;
        refused(&stale, 4, "a stale version");
        refused(
            &s.delete(ACME, MIA, ORDER, 4).await?,
            4,
            "a delete by its route",
        );
        refused(&run(&s, &json!([delete(4)])).await?, 4, "a delete by an op");
        assert_eq!(read(&s, ORDER, 4).await?, before, "nothing was written");
        // An order without terms: the condition is unknown for it, so it is not locked.
        passed(&patch(&s, ALICE, ORDER, 3, &day).await?, "an update");
        passed(&s.delete(ACME, MIA, ORDER, 3).await?, "a delete");
        assert_eq!(read(&s, ORDER, 3).await?, Json::Null);
        Ok(())
    })?
}

#[test]
fn a_links_only_update_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = shop_of(LOCK_CAP, &|sales| {
            lock(sales, ORDER, &is_final())?;
            sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == ORDER))
                .and_then(|m| m["fields"].as_array_mut())
                .ok_or("no order fields")?
                .push(json!({
                    "name": "reviewers", "stable_id": 91, "label": "Reviewers",
                    "help": "Roles that review the order",
                    "type": { "kind": "ref_many", "target": "base:role" },
                }));
            Ok(())
        })
        .await?;
        let add = json!({ "reviewers": { "add": [1] } });
        let before = read(&s, ORDER, 4).await?;
        refused(&patch(&s, MIA, ORDER, 4, &add).await?, 4, "a link added");
        assert_eq!(read(&s, ORDER, 4).await?, before, "no link was made");
        passed(&patch(&s, MIA, ORDER, 5, &add).await?, "an open order");
        Ok(())
    })?
}

#[test]
fn posting_passes_and_unposting_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        passed(
            &patch(&s, ALICE, ORDER, 3, &json!({ "terms": "Final" })).await?,
            "the change that locks it",
        );
        for back in [json!("Open"), Json::Null] {
            let undone = patch(&s, ALICE, ORDER, 3, &json!({ "terms": back })).await?;
            refused(&undone, 3, "the change back");
        }
        assert_eq!(read(&s, ORDER, 3).await?["terms"], "Final");
        Ok(())
    })?
}

/// A write set goes on with a record it locked or created locked, to its delete.
#[test]
fn later_ops_of_the_posting_set_pass() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        let day = op_day();
        let post = json!({ "terms": "Final" });
        let set = json!([update(3, &post), update(3, &day), update(5, &post)]);
        passed(&run(&s, &set).await?, "a second write of it");
        let written = read(&s, ORDER, 3).await?;
        assert_eq!(
            (&written["terms"], &written["quoted_on"]),
            (&json!("Final"), &json!("2026-12-01"))
        );
        // The next set finds it locked.
        refused(
            &run(&s, &json!([update(3, &day)])).await?,
            3,
            "the next set",
        );
        // A run holding both kinds: order 2 is this set's own by then, order 6 was locked before it.
        let mixed = json!([update(2, &post), update(2, &day), update(6, &day)]);
        refused(
            &run(&s, &mixed).await?,
            6,
            "own and locked records together",
        );
        assert_eq!(read(&s, ORDER, 2).await?["terms"], Json::Null);
        let set = json!([
            { "op": "create", "model": ORDER, "tmp": "o", "values": {
                "number": "N1", "customer": RICH, "currency": CURRENCY, "terms": "Final" } },
            { "op": "update", "model": ORDER, "id": { "tmp": "o" }, "values": day },
            update(2, &post),
            delete(2),
        ]);
        passed(&run(&s, &set).await?, "a record created locked");
        assert_eq!(read(&s, ORDER, 2).await?, Json::Null);
        Ok(())
    })?
}

/// `user`'s `PATCH` (with `values`) or `DELETE` (without) of order `id`: the answer with the id
/// replaced, and the statements and round trips it sent.
async fn blind(
    s: &Server,
    user: &str,
    id: i64,
    values: Option<&Json>,
) -> Result<((StatusCode, String), (u32, u32))> {
    let (answer, sent) = match values {
        Some(values) => {
            let body = json!({ "version": 1, "values": values });
            measure(s.patch(ACME, user, ORDER, id, &body)).await
        }
        None => measure(s.delete(ACME, user, ORDER, id)).await,
    };
    let (status, body) = unrequested(answer?);
    let text = body
        .to_string()
        .replace(&format!("record {id} "), "record N ");
    Ok(((status, text), (sent.statements, sent.round_trips)))
}

/// A locked order the caller does not read, or reads and may not change or delete, answers as the
/// same order would unlocked, and as none at all, and the server sends the same for each.
#[test]
fn a_locked_record_out_of_reach_answers_like_a_missing_one() -> Result {
    zn_sql::block_on(async {
        // Alice may delete any order, also Bob's, which she does not read.
        let s = shop_of(LOCK_CAP, &|sales| {
            for grant in sales["access"].as_array_mut().ok_or("no access")? {
                if grant["model"] == ORDER && grant["role"] == "sales:user" {
                    grant["delete"] = json!(true);
                }
            }
            lock(sales, ORDER, &is_final())
        })
        .await?;
        let day = json!({ "quoted_on": "2026-12-01" });
        let missing = blind(&s, ALICE, NO_ORDER, Some(&day)).await?;
        assert_eq!(missing.0.0, StatusCode::NOT_FOUND, "{missing:?}");
        assert!(missing.0.1.contains("ZN-H406"), "{missing:?}");
        // 9 and 10 are hidden from her, 7 and 8 readable only.
        for id in [9, 10, 7, 8] {
            let answer = blind(&s, ALICE, id, Some(&day)).await?;
            assert_eq!(answer, missing, "an update of order {id}");
        }
        let missing = blind(&s, ALICE, NO_ORDER, None).await?;
        assert!(missing.0.1.contains("ZN-H406"), "{missing:?}");
        let hidden = blind(&s, ALICE, 9, None).await?;
        assert_eq!(hidden, missing, "a delete of a locked order she cannot see");
        // Confirmed orders are out of everyone's delete scope, locked or not.
        s.owner("UPDATE sales_order SET state = 'confirmed' WHERE id IN (2, 6)")
            .await?;
        let missing = blind(&s, MIA, NO_ORDER, None).await?;
        for id in [2, 6] {
            assert_eq!(blind(&s, MIA, id, None).await?, missing, "order {id}");
        }
        // Whoever may read and write it is told.
        refused(&patch(&s, BOB, ORDER, 7, &day).await?, 7, "its salesperson");
        Ok(())
    })?
}

#[test]
fn the_answer_names_no_condition_and_no_value() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &json!(["customer.name", "=", "Canary Ltd"])).await?;
        s.owner("UPDATE contacts_contact SET name = 'Canary Ltd' WHERE id = 1")
            .await?;
        let answer = patch(&s, ALICE, ORDER, 3, &json!({ "terms": "Canary terms" })).await?;
        refused(&answer, 3, "a condition through a relation");
        let keys: Vec<&String> = answer.1.as_object().ok_or("no body")?.keys().collect();
        assert_eq!(keys, ["code", "fix", "message"], "{}", answer.1);
        let text = answer.1.to_string();
        for word in ["Canary", "customer", "name", "terms", "immutable"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
        Ok(())
    })?
}

/// In a run, and op by op, the first op of a locked record answers, whatever the order of the ids,
/// and nothing of the set is written.
#[test]
fn a_run_with_one_locked_record_answers_the_first_failing_op() -> Result {
    zn_sql::block_on(async {
        let day = op_day();
        let updates = json!([
            update(3, &day),
            update(6, &day),
            update(4, &day),
            update(5, &day)
        ]);
        let deletes = json!([delete(3), delete(6), delete(4), delete(5)]);
        let mut answers = Vec::new();
        for cap in [LOCK_CAP, 1] {
            let s = shop_of(cap, &|sales| lock(sales, ORDER, &is_final())).await?;
            let mut before = Vec::new();
            for id in 3..=6 {
                before.push(read(&s, ORDER, id).await?);
            }
            for (what, ops) in [("updates", &updates), ("deletes", &deletes)] {
                let answer = run(&s, ops).await?;
                refused(&answer, 6, what);
                answers.push(answer);
                for (id, was) in (3..=6).zip(&before) {
                    assert_eq!(&read(&s, ORDER, id).await?, was, "{what}: order {id}");
                }
            }
            // Without a locked record the run stays one.
            let open = json!([update(3, &day), update(5, &day)]);
            passed(&run(&s, &open).await?, "a run of open orders");
            let runs = s.state.run_meter().snapshot().together;
            assert_eq!(runs, u64::from(cap > 1), "runs written together");
        }
        let (together, alone) = answers.split_at(2);
        assert_eq!(together, alone, "the same answers op by op");
        Ok(())
    })?
}

/// A record an action's `when` leaves out answers with the action's code, a locked one with the lock's;
/// the other records of the action stay as they were.
#[test]
fn an_actions_when_and_a_lock_give_their_own_codes() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        s.owner("UPDATE sales_order SET state = 'cancelled' WHERE id = 2")
            .await?;
        let confirm = async |ids: &[i64]| {
            let body = json!({ "ids": ids });
            s.post(ACME, ALICE, ORDER, "actions/confirm_draft", &body)
                .await
        };
        assert_eq!(err(&confirm(&[2]).await?).1, "ZN-H427", "its state");
        refused(&confirm(&[4]).await?, 4, "a locked quotation");
        refused(&confirm(&[3, 4]).await?, 4, "one locked among two");
        assert_eq!(read(&s, ORDER, 3).await?["state"], "draft");
        Ok(())
    })?
}

/// A quotation of Rich, dated, with one line.
fn quote() -> Json {
    json!({
        "customer": RICH, "currency": CURRENCY, "salesperson": 1, "quoted_on": "2026-12-03",
        "lines": [{ "description": "Pen", "quantity": "2", "price": "1.50" }],
    })
}

/// The numbered shop with orders locked by `when`, and the id of a confirmed order of company 1,
/// numbered.
async fn numbered(when: &Json) -> Result<(Server, i64)> {
    let s = shop_patched(LOCK_CAP, &|sales| {
        numbered_number(sales)?;
        lock(sales, ORDER, when)
    })
    .await?;
    let id = s.create(ACME, ALICE, ORDER, &quote()).await?;
    s.owner(&format!(
        "UPDATE sales_order SET company = 1 WHERE id = {id}"
    ))
    .await?;
    let confirmed = s
        .post(
            ACME,
            ALICE,
            ORDER,
            "actions/confirm",
            &json!({ "ids": [id] }),
        )
        .await?;
    passed(&confirmed, "the confirm");
    Ok((s, id))
}

#[test]
fn a_number_is_drawn_at_posting() -> Result {
    zn_sql::block_on(async {
        let (s, id) = numbered(&json!(["state", "=", "confirmed"])).await?;
        let order = read(&s, ORDER, id).await?;
        assert_eq!(
            (&order["number"], &order["state"]),
            (&json!("ORD-2612-0001"), &json!("confirmed")),
            "the number is filled in after the order is locked"
        );
        let later = patch(&s, ALICE, ORDER, id, &json!({ "terms": "x" })).await?;
        refused(&later, id, "a later change");
        Ok(())
    })?
}

/// A numbered order keeps its series (`ZN-H812`); one that is locked says so instead, and one the same
/// set locked still answers for its series.
#[test]
fn a_locked_numbered_record_does_not_answer_for_its_series() -> Result {
    zn_sql::block_on(async {
        let away = json!({ "company": null });
        let (s, id) = numbered(&json!(["customer.name", "=", "Tight"])).await?;
        let open = patch(&s, ALICE, ORDER, id, &away).await?;
        assert_eq!(err(&open).1, "ZN-H812", "not locked: {open:?}");
        s.owner(&format!(
            "UPDATE sales_order SET customer = {TIGHT} WHERE id = {id}"
        ))
        .await?;
        refused(&patch(&s, ALICE, ORDER, id, &away).await?, id, "locked");

        let (s, id) = numbered(&is_final()).await?;
        let set = json!([update(id, &json!({ "terms": "Final" })), update(id, &away)]);
        let body = json!({ "ids": [id], "args": { "ops": set.to_string() } });
        let own = s.post(ACME, MIA, ORDER, "actions/run_ops", &body).await?;
        assert_eq!(err(&own).1, "ZN-H812", "its own record: {own:?}");
        Ok(())
    })?
}

/// What follows a locked order's lines is still written: its stored total is no change by a caller.
#[test]
fn a_settle_still_writes_a_locked_records_compute() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        let more = patch(&s, ALICE, LINE, 3, &json!({ "quantity": "3" })).await?;
        passed(&more, "a line whose own model locks nothing");
        let order = read(&s, ORDER, 4).await?;
        assert_eq!(
            (&order["total"], &order["terms"]),
            (&json!("12.00"), &json!("Final"))
        );
        Ok(())
    })?
}

/// A condition through a relation reads what the ops before it left: lines first, then the order.
#[test]
fn a_condition_through_a_relation_is_judged_in_op_order() -> Result {
    zn_sql::block_on(async {
        let s = locking(LINE, &json!(["order.terms", "=", "Final"])).await?;
        let post = update(3, &json!({ "terms": "Final" }));
        let line = update_of(LINE, 1, &json!({ "description": "Changed" }));
        let first = run(&s, &json!([post, line])).await?;
        refused(&first, 1, "the order first");
        assert_eq!(read(&s, ORDER, 3).await?["terms"], Json::Null);
        passed(&run(&s, &json!([line, post])).await?, "the lines first");
        refused(&run(&s, &json!([line])).await?, 1, "the next set");
        Ok(())
    })?
}

/// A condition on a stored compute is judged on what the earlier ops leave, both ways.
#[test]
fn a_condition_on_a_stored_compute_reads_the_settled_value() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &json!(["total", ">", 12])).await?;
        let day = op_day();
        let quantity = |line, n: &str| update_of(LINE, line, &json!({ "quantity": n }));
        // Order 4 goes from 4 to 40, order 3 from 15 to 10.
        let over = run(&s, &json!([quantity(3, "10"), update(4, &day)])).await?;
        refused(&over, 4, "a total that rose");
        let run_of_two = json!([quantity(3, "10"), update(4, &day), update(5, &day)]);
        refused(&run(&s, &run_of_two).await?, 4, "the same in a run");
        let settles = s.state.run_meter().snapshot().settles_named;
        let under = run(&s, &json!([quantity(2, "1"), update(3, &day)])).await?;
        passed(&under, "a total that fell");
        assert_eq!(s.state.run_meter().snapshot().settles_named, settles + 1);
        // Nothing is due: nothing is settled before the write.
        passed(&run(&s, &json!([update(5, &day)])).await?, "nothing due");
        assert_eq!(s.state.run_meter().snapshot().settles_named, settles + 1);
        Ok(())
    })?
}

/// Two lines of order 5 whose own updates raise the total that locks them: the second is judged after
/// the first, so they do not go as one run.
#[test]
fn updates_that_change_what_their_lock_reads_go_op_by_op() -> Result {
    zn_sql::block_on(async {
        let when = json!(["order.total", ">", 12]);
        let quantity = |line| update_of(LINE, line, &json!({ "quantity": "2" }));
        let rename = |line| update_of(LINE, line, &json!({ "description": "Renamed" }));
        let mut answers = Vec::new();
        for cap in [LOCK_CAP, 1] {
            let s = shop_of(cap, &|sales| lock(sales, LINE, &when)).await?;
            let answer = run(&s, &json!([quantity(4), quantity(5)])).await?;
            refused(&answer, 5, "the second line");
            answers.push(answer);
            assert_eq!(
                read(&s, LINE, 4).await?["quantity"],
                read(&s, LINE, 5).await?["quantity"]
            );
            assert_eq!(s.state.run_meter().snapshot().together, 0);
            // A field the total does not read keeps the run together.
            passed(&run(&s, &json!([rename(4), rename(5)])).await?, "names");
            let runs = s.state.run_meter().snapshot().together;
            assert_eq!(runs, u64::from(cap > 1));
        }
        assert_eq!(answers[0], answers[1], "the same answer op by op");
        // Without the condition the two quantities are one run.
        let s = shop_of(LOCK_CAP, &|_| Ok(())).await?;
        let free = run(&s, &json!([quantity(4), quantity(5)])).await?;
        passed(&free, "no condition");
        assert_eq!(s.state.run_meter().snapshot().together, 1);
        Ok(())
    })?
}

/// Two undated orders of one customer whose numbering fills their date, which locks the customer's
/// other orders: the date is written by no op, and still the second is judged after the first.
#[test]
fn a_date_a_numbering_fills_counts_as_written_by_its_run() -> Result {
    zn_sql::block_on(async {
        for cap in [LOCK_CAP, 1] {
            let s = shop_patched(cap, &|sales| {
                numbered_number(sales)?;
                sales["extensions"]
                    .as_array_mut()
                    .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
                    .and_then(|contact| contact["fields"].as_array_mut())
                    .ok_or("no contact extension")?
                    .push(json!({
                        "name": "dated_orders", "stable_id": 3, "label": "Dated orders",
                        "help": "How many orders have a date", "type": { "kind": "int" },
                        "readonly": true,
                        "compute": { "function": "datedOrders", "depends": ["orders.quoted_on"],
                                     "store": true },
                    }));
                let exports = sales["logic"]["exports"]
                    .as_array_mut()
                    .ok_or("no exports")?;
                exports.push(json!("datedOrders"));
                exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                lock(sales, ORDER, &json!(["customer.dated_orders", ">", 0]))
            })
            .await?;
            let mut undated = quote();
            undated["quoted_on"] = Json::Null;
            let mut ids = Vec::new();
            for _ in 0..2 {
                ids.push(s.create(ACME, ALICE, ORDER, &undated).await?);
            }
            let confirm = |id| update(id, &json!({ "state": "confirmed" }));
            let both = json!([confirm(ids[0]), confirm(ids[1])]);
            refused(&run(&s, &both).await?, ids[1], "the second order");
            assert_eq!(s.state.run_meter().snapshot().together, 0);
            for &id in &ids {
                let order = read(&s, ORDER, id).await?;
                assert_eq!(
                    (&order["number"], &order["quoted_on"]),
                    (&Json::Null, &Json::Null)
                );
            }
            passed(&run(&s, &json!([confirm(ids[0])])).await?, "one alone");
            assert!(read(&s, ORDER, ids[0]).await?["quoted_on"].is_string());
        }
        Ok(())
    })?
}

/// Two lines of order 5 whose own deletes lower the total that locks them, from 10 to 5: the second is
/// judged after the first, in a run as op by op.
#[test]
fn deletes_that_change_what_their_lock_reads_go_op_by_op() -> Result {
    zn_sql::block_on(async {
        let when = json!(["order.total", "<", 8]);
        let delete = |id: i64| json!({ "op": "delete", "model": LINE, "id": id.to_string() });
        for cap in [LOCK_CAP, 1] {
            let s = shop_of(cap, &|sales| lock(sales, LINE, &when)).await?;
            let answer = run(&s, &json!([delete(4), delete(5)])).await?;
            refused(&answer, 5, "the second line");
            assert_eq!(s.state.run_meter().snapshot().together, 0);
            for id in [4, 5] {
                assert_ne!(read(&s, LINE, id).await?, Json::Null, "line {id} stays");
            }
        }
        Ok(())
    })?
}

/// A run over a record the set locked and an open one, then one over records a run locked: each is
/// written together, and the lock judges neither.
#[test]
fn runs_over_records_the_set_locked_stay_runs() -> Result {
    zn_sql::block_on(async {
        let s = locking(ORDER, &is_final()).await?;
        let day = op_day();
        let post = json!({ "terms": "Final" });
        let together = || s.state.run_meter().snapshot().together;
        let mixed = json!([update(2, &post), update(2, &day), update(5, &day)]);
        passed(&run(&s, &mixed).await?, "own and open records together");
        assert_eq!(together(), 1, "the two days are one run");
        let twice = json!([
            update(3, &post),
            update(1, &post),
            update(3, &day),
            update(1, &day)
        ]);
        passed(&run(&s, &twice).await?, "records a run locked");
        assert_eq!(together(), 3, "both pairs are runs");
        Ok(())
    })?
}

/// Writes that succeed send the same with a condition as without one, alone and in runs, and a write
/// that finds no record sends one statement more, in one round trip more.
#[test]
fn a_condition_costs_a_successful_write_nothing() -> Result {
    zn_sql::block_on(async {
        let day = json!({ "quoted_on": "2026-12-01" });
        let op_day = op_day();
        let mut sent: Vec<Vec<(&str, u32, u32)>> = Vec::new();
        for locked in [false, true] {
            let s = shop_of(LOCK_CAP, &|sales| {
                if locked {
                    lock(sales, ORDER, &is_final())?;
                }
                Ok(())
            })
            .await?;
            let mut counts = Vec::new();
            let body = json!({ "version": 1, "values": day });
            let (answer, n) = measure(s.patch(ACME, ALICE, ORDER, 2, &body)).await;
            passed(&answer?, "an update");
            counts.push(("an update", n.statements, n.round_trips));
            for (what, ops) in [
                (
                    "a run of updates",
                    json!([update(2, &op_day), update(3, &op_day), update(5, &op_day)]),
                ),
                ("one op", json!([update(2, &op_day)])),
                ("a run of deletes", json!([delete(3), delete(5)])),
            ] {
                let (answer, n) = measure(run(&s, &ops)).await;
                passed(&answer?, what);
                counts.push((what, n.statements, n.round_trips));
            }
            let (answer, n) = measure(s.delete(ACME, MIA, ORDER, 2)).await;
            passed(&answer?, "a delete");
            counts.push(("a delete", n.statements, n.round_trips));
            for (what, values) in [("no order to update", Some(&day)), ("none to delete", None)] {
                let (_, (statements, trips)) = blind(&s, MIA, NO_ORDER, values).await?;
                let more = u32::from(!locked);
                counts.push((what, statements + more, trips + more));
            }
            sent.push(counts);
        }
        assert_eq!(sent[0], sent[1], "without the condition, with it");
        Ok(())
    })?
}

/// Sets `column` of order `id` to `value` in a transaction that stays open, holding its row.
async fn hold(s: &Server, id: i64, column: &str, value: &str) -> Result<zn_sql::Tx> {
    let tx = s.db.db().begin(s.acme).await?;
    let held = tx
        .update(&Update {
            tenant: s.acme,
            from: TableRef {
                table: ident("sales_order"),
                alias: ident("o"),
            },
            columns: vec![ident(column)],
            computed: Vec::new(),
            rows: vec![(id, vec![Some(Value::Text(value.to_owned()))])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(held, 1, "the other transaction holds order {id}");
    Ok(tx)
}

/// Commits `tx` once some session waits for a row it holds (seen in `pg_locks`).
async fn commit_when_awaited(s: &Server, tx: zn_sql::Tx) -> Result {
    while !someone_waits_for_a_row(s).await {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tx.commit().await?;
    Ok(())
}

/// Another request locks order 3 after this write read it open and while it waits for its row: the
/// write is judged again on the row as it then is.
#[test]
fn a_posting_that_commits_between_the_read_and_the_write_is_refused() -> Result {
    zn_sql::block_on(async {
        let day = json!({ "quoted_on": "2026-12-01" });
        let op_day = op_day();
        for what in [
            "a patch",
            "a delete",
            "a run of updates",
            "a run of deletes",
        ] {
            let s = locking(ORDER, &is_final()).await?;
            let tx = hold(&s, 3, "terms", "Final").await?;
            let write = async {
                match what {
                    "a patch" => {
                        let body = json!({ "version": 1, "values": day });
                        s.patch(ACME, ALICE, ORDER, 3, &body).await
                    }
                    "a delete" => s.delete(ACME, MIA, ORDER, 3).await,
                    "a run of updates" => {
                        run(&s, &json!([update(5, &op_day), update(3, &op_day)])).await
                    }
                    _ => run(&s, &json!([delete(5), delete(3)])).await,
                }
            };
            let before = read(&s, ORDER, 5).await?;
            let (answer, committed) =
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    tokio::join!(write, commit_when_awaited(&s, tx))
                })
                .await?;
            committed?;
            refused(&answer?, 3, what);
            let order = read(&s, ORDER, 3).await?;
            assert_eq!(
                (&order["terms"], &order["quoted_on"]),
                (&json!("Final"), &Json::Null),
                "{what}: as the other request left it"
            );
            assert_eq!(read(&s, ORDER, 5).await?, before, "{what}: order 5");
        }
        Ok(())
    })?
}

fn as_manager(kind: &str) -> NewJob {
    NewJob::new(kind, json!({}), RunAs::Role("sales:manager".into()))
}

/// The shop with orders locked by `when` and a worker, without the orders of [`orders`].
async fn scheduled(when: &Json) -> Result<(Server, Worker)> {
    let s = shop_patched(LOCK_CAP, &|sales| lock(sales, ORDER, when)).await?;
    let worker = worker_of(&s, quick()).await?;
    Ok((s, worker))
}

/// The outcome of job `id`, alone in one pass of `worker`.
async fn pass(s: &Server, worker: &Worker, id: i64) -> Result<Outcome> {
    match worker.pass(s.acme).await?.outcomes[..] {
        [(ran, outcome)] if ran == id => Ok(outcome),
        ref other => Err(format!("job {id}: {other:?}").into()),
    }
}

/// An order of a schedule's page locked while the page ran: the page tries again, and its next read
/// leaves the order out.
#[test]
fn a_page_record_locked_meanwhile_is_retried_and_then_left_out() -> Result {
    zn_sql::block_on(async {
        for kind in [EXPIRE, "sales:purge_drafts"] {
            let (s, worker) = scheduled(&json!(["state", "=", "cancelled"])).await?;
            let order = quotation(&s, "Q1", 40).await?;
            let id = add(&s, &as_manager(kind)).await?;
            let tx = hold(&s, order, "state", "cancelled").await?;
            let (first, committed) =
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    tokio::join!(pass(&s, &worker, id), commit_when_awaited(&s, tx))
                })
                .await?;
            committed?;
            assert_eq!(first?, Outcome::Retried, "{kind}");
            let error = job(&s, id).await?.1.unwrap_or_default();
            assert!(error.contains("ZN-H449"), "{kind}: {error}");
            assert_eq!(pass(&s, &worker, id).await?, Outcome::Done, "{kind}");
            assert_eq!(order_state(&s, s.acme, order).await?, "cancelled", "{kind}");
        }
        Ok(())
    })?
}

/// A schedule whose own filter keeps locked orders never gets past them: it ends after its attempts.
#[test]
fn a_schedule_whose_filter_keeps_locked_records_dies_after_its_attempts() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = scheduled(&is_final()).await?;
        let order = quotation(&s, "Q1", 40).await?;
        s.owner("UPDATE sales_order SET terms = 'Final'").await?;
        let id = add(&s, &as_manager("sales:purge_drafts")).await?;
        let mut retries = 0;
        let last = loop {
            match pass(&s, &worker, id).await? {
                Outcome::Retried if retries < 100 => retries += 1,
                other => break other,
            }
        };
        assert_eq!(last, Outcome::Buried);
        assert!(retries > 0, "it tried again first");
        assert_eq!(order_state(&s, s.acme, order).await?, "draft", "kept");
        Ok(())
    })?
}

/// A run as a role has no user and no company of its own, so a condition on either locks every record
/// for it; a caller who has them is judged by them.
#[test]
fn a_role_run_is_refused_on_a_condition_naming_the_user_or_company() -> Result {
    zn_sql::block_on(async {
        for (field, key, other) in [("salesperson", "user", MIA), ("company", "company", ALICE)] {
            let (s, worker) = scheduled(&json!([field, "=", { "$ctx": key }])).await?;
            let order = quotation(&s, "Q1", 40).await?;
            let id = add(&s, &as_manager(EXPIRE)).await?;
            assert_eq!(pass(&s, &worker, id).await?, Outcome::Retried, "{field}");
            let error = job(&s, id).await?.1.unwrap_or_default();
            assert!(error.contains("ZN-H449"), "{field}: {error}");
            assert_eq!(order_state(&s, s.acme, order).await?, "draft", "{field}");
            let open = patch(&s, other, ORDER, order, &json!({ "terms": "x" })).await?;
            passed(&open, field);
        }
        Ok(())
    })?
}
