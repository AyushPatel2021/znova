//! The action endpoint with the spec examples (docs/decisions.md 2.2): roles and read access, record
//! ids through the caller's scope, arguments, write sets applied as the caller (with `tmp` labels),
//! and the rules on what an action may write.
mod common;

use axum::http::StatusCode;
use common::shop::{ALICE, BOB, CURRENCY, MIA, RICH, STRANGER, TIGHT, order, shop};
use common::{ACME, Result, Server, err, someone_waits_for_a_row};
use serde_json::{Value as Json, json};
use zn_sql::Ident;
use zn_sql::query::{Cond, TableRef, Update, Value};

async fn act(s: &Server, user: &str, name: &str, body: &Json) -> Result<(StatusCode, Json)> {
    s.post(ACME, user, "sales:order", &format!("actions/{name}"), body)
        .await
}

/// Creates an order for Alice and returns its id.
async fn alice_order(s: &Server, number: &str) -> Result<i64> {
    s.create(
        ACME,
        ALICE,
        "sales:order",
        &order(number, RICH, &[("Pen", "1", "2")]),
    )
    .await
}

#[test]
fn confirm_and_cancel_write_through_the_callers_access() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let a = alice_order(&s, "A1").await?;
        let b = alice_order(&s, "A2").await?;
        let (status, done) = act(&s, ALICE, "confirm", &json!({ "ids": [a] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            done["updated"],
            json!([{ "model": "sales:order", "id": a }])
        );
        assert_eq!(
            (&done["ai"], &done["action"]),
            (&json!("confirm"), &json!("confirm"))
        );
        assert_eq!(done["messages"], json!([]));
        let (_, read) = s.get(ACME, ALICE, "sales:order", a).await?;
        assert_eq!(read["record"]["state"], json!("confirmed"));
        assert!(read["record"]["ordered_at"].is_string(), "{read}");
        assert_eq!(read["record"]["version"], json!(2));
        // An order past the quotation stage is named, not changed.
        let (status, done) = act(&s, ALICE, "confirm", &json!({ "ids": [a, b] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            done["messages"],
            json!(["Already past the quotation stage: A1"])
        );
        // Cancel takes its required reason; the action's own module may set the read-only field.
        let answer = act(&s, ALICE, "cancel", &json!({ "ids": [b] })).await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H410",
                Some("/args/reason")
            )
        );
        let answer = act(
            &s,
            ALICE,
            "cancel",
            &json!({ "ids": [b], "args": { "why": "x" } }),
        )
        .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H407", Some("/args/why"))
        );
        let answer = act(
            &s,
            ALICE,
            "cancel",
            &json!({ "ids": [b], "args": { "reason": 4 } }),
        )
        .await?;
        assert_eq!(
            err(&answer),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H409",
                Some("/args/reason")
            )
        );
        let (status, done) = act(
            &s,
            ALICE,
            "cancel",
            &json!({ "ids": [b], "args": { "reason": "Out of stock" } }),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let (_, read) = s.get(ACME, ALICE, "sales:order", b).await?;
        assert_eq!(
            (&read["record"]["state"], &read["record"]["cancel_reason"]),
            (&json!("cancelled"), &json!("Out of stock"))
        );
        Ok(())
    })?
}

#[test]
fn records_and_roles_are_checked_before_anything_runs() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let a = alice_order(&s, "R1").await?;
        // Bob cannot read Alice's order: the whole call is not found, nothing runs.
        let answer = act(&s, BOB, "confirm", &json!({ "ids": [a] })).await?;
        assert_eq!(err(&answer), (StatusCode::NOT_FOUND, "ZN-H406", None));
        let (_, read) = s.get(ACME, ALICE, "sales:order", a).await?;
        assert_eq!(read["record"]["state"], json!("draft"));
        // Without one of the action's roles, or for an unknown action or model, it does not exist.
        for (user, model, name) in [
            (STRANGER, "sales:order", "confirm"),
            (ALICE, "sales:order", "nope"),
            (ALICE, "sales:nope", "confirm"),
        ] {
            let path = format!("actions/{name}");
            let answer = s
                .post(ACME, user, model, &path, &json!({ "ids": [a] }))
                .await?;
            assert_eq!(
                err(&answer),
                (StatusCode::NOT_FOUND, "ZN-H424", None),
                "{user} {model} {name}"
            );
        }
        // The number of ids follows `records`.
        let answer = act(&s, ALICE, "confirm", &json!({})).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/ids"))
        );
        let answer = act(&s, ALICE, "quick_order", &json!({ "ids": [a] })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/ids"))
        );
        let answer = act(&s, ALICE, "confirm", &json!({ "ids": [a], "extra": 1 })).await?;
        assert_eq!(err(&answer).1, "ZN-H402");
        Ok(())
    })?
}

#[test]
fn a_write_set_creates_an_order_with_its_lines_through_labels() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let args = json!({ "number": "Q1", "customer": RICH, "currency": CURRENCY });
        let (status, done) = act(&s, ALICE, "quick_order", &json!({ "args": args })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["messages"], json!(["created Q1"]));
        let created = done["created"].as_array().ok_or("created")?;
        assert_eq!(created.len(), 3);
        let order = created[0]["id"].as_i64().ok_or("order id")?;
        let (_, read) = s.get(ACME, ALICE, "sales:order", order).await?;
        // Defaults, computes through the new lines and the salesperson from params.
        assert_eq!(
            (
                &read["record"]["total"],
                &read["record"]["salesperson"],
                &read["record"]["state"]
            ),
            (&json!("17.00"), &json!(1), &json!("draft"))
        );
        assert!(read["record"]["quoted_on"].is_string());
        // The credit limit holds for action writes too: everything rolls back.
        s.owner(&format!(
            "UPDATE contacts_contact SET credit_limit = 10 WHERE id = {TIGHT}"
        ))
        .await?;
        let args = json!({ "number": "Q2", "customer": TIGHT, "currency": CURRENCY });
        let answer = act(&s, ALICE, "quick_order", &json!({ "args": args })).await?;
        assert_eq!(err(&answer).1, "ZN-H422", "{}", answer.1);
        let (_, count) = s
            .post(ACME, ALICE, "sales:order", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(1));
        // A `ref` argument the caller cannot read is not found.
        let args = json!({ "number": "Q3", "customer": 999, "currency": CURRENCY });
        let answer = act(&s, ALICE, "quick_order", &json!({ "args": args })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", Some("/args/customer"))
        );
        Ok(())
    })?
}

#[test]
fn an_op_outside_the_rules_is_a_contract_breach() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let answer = act(&s, ALICE, "rename_role", &json!({})).await?;
        assert_eq!(err(&answer).0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err(&answer).1, "ZN-H423");
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("ZN-L604")
                && message.contains("read-only and declared by another module"),
            "{message}"
        );
        Ok(())
    })?
}

/// The server does not send mail yet: an action returning `send_mail`, alone or after a create in the
/// same set, is a contract breach and commits nothing.
#[test]
fn a_send_mail_op_is_refused_and_commits_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let a = alice_order(&s, "S1").await?;
        for (name, body) in [
            ("send_quote", json!({ "ids": [a] })),
            ("mail_new_order", json!({})),
        ] {
            let answer = act(&s, ALICE, name, &body).await?;
            assert_eq!(err(&answer).0, StatusCode::INTERNAL_SERVER_ERROR, "{name}");
            assert_eq!(err(&answer).1, "ZN-H423", "{name}");
            let message = answer.1["message"].as_str().unwrap_or_default();
            assert!(
                message.contains("ZN-L604") && message.contains("does not send mail yet"),
                "{name}: {message}"
            );
        }
        // Only the order made above exists: the create before the refused send was rolled back.
        let (_, count) = s
            .post(ACME, ALICE, "sales:order", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(1));
        Ok(())
    })?
}

#[test]
fn write_set_rules_and_logic_failures_answer_with_their_codes() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let bad = |case: &str| json!({ "args": { "case": case } });
        for case in ["computed", "unknown", "system", "empty", "label"] {
            let answer = act(&s, ALICE, "bad_op", &bad(case)).await?;
            assert_eq!(err(&answer).0, StatusCode::INTERNAL_SERVER_ERROR, "{case}");
            assert_eq!(err(&answer).1, "ZN-H423", "{case}");
            let message = answer.1["message"].as_str().unwrap_or_default();
            assert!(message.contains("ZN-L604"), "{case}: {message}");
        }
        let answer = act(&s, ALICE, "bad_op", &bad("throw")).await?;
        assert_eq!(
            (err(&answer).0, err(&answer).1),
            (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H423")
        );
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("no stock for B1") && message.contains("ZN-L603"),
            "{message}"
        );
        let (_, count) = s
            .post(ACME, ALICE, "sales:order", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(0), "nothing written");
        Ok(())
    })?
}

#[test]
fn a_stored_id_equal_to_a_new_records_id_is_still_checked() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        // Orders 1 to 3 exist, so the action's new order gets id 4: the id of the contact nobody
        // may read. Naming that contact by its plain id must still be refused.
        for n in ["H1", "H2", "H3"] {
            alice_order(&s, n).await?;
        }
        let body = json!({ "args": { "case": "hidden", "target": 4 } });
        let answer = act(&s, ALICE, "bad_op", &body).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{}",
            answer.1
        );
        let (_, count) = s
            .post(ACME, ALICE, "sales:order", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(3));
        Ok(())
    })?
}

/// An action with `when` runs only on records that meet it; unreadable records stay "not found".
#[test]
fn an_action_runs_only_on_the_records_its_when_admits() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let a = alice_order(&s, "W1").await?;
        let b = alice_order(&s, "W2").await?;
        let (status, done) = act(&s, ALICE, "confirm_draft", &json!({ "ids": [a] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        // `a` is confirmed now: the whole call is refused, naming it, and `b` is left alone.
        let answer = act(&s, ALICE, "confirm_draft", &json!({ "ids": [b, a] })).await?;
        assert_eq!(err(&answer), (StatusCode::CONFLICT, "ZN-H427", None));
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(&format!("record {a}")) && !message.contains("confirmed"),
            "{message}"
        );
        let (_, read) = s.get(ACME, ALICE, "sales:order", b).await?;
        assert_eq!(read["record"]["state"], json!("draft"));
        // A record the caller cannot read is not found, whether or not it meets the condition.
        for id in [a, b] {
            let answer = act(&s, BOB, "confirm_draft", &json!({ "ids": [id] })).await?;
            assert_eq!(err(&answer), (StatusCode::NOT_FOUND, "ZN-H406", None));
        }
        let (status, done) = act(&s, ALICE, "confirm_draft", &json!({ "ids": [b] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        Ok(())
    })?
}

/// An action that declares `writes` may set no other field of its model's records.
#[test]
fn an_action_sets_only_the_fields_its_writes_list() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let a = alice_order(&s, "T1").await?;
        let (status, done) = act(&s, ALICE, "set_terms", &json!({ "ids": [a] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let answer = act(
            &s,
            ALICE,
            "set_terms",
            &json!({ "ids": [a], "args": { "state": true } }),
        )
        .await?;
        assert_eq!(
            (err(&answer).0, err(&answer).1),
            (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H423")
        );
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("ZN-L604")
                && message.contains("\"state\", which the action's writes do not list"),
            "{message}"
        );
        let (_, read) = s.get(ACME, ALICE, "sales:order", a).await?;
        assert_eq!(read["record"]["state"], json!("draft"), "nothing written");
        Ok(())
    })?
}

/// Two runs never both apply: a record another transaction moves out of the action's `when` while the
/// run waits for its row lock is refused with `ZN-H427` (the `when` is part of the update's filter, not
/// only checked before the transaction), and the other transaction's change stands.
#[test]
fn a_record_changed_while_the_action_waits_is_refused() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let id = alice_order(&s, "R1").await?;
        let other = s.db.db().begin(s.acme).await?;
        let locked = other
            .update(&Update {
                tenant: s.acme,
                from: TableRef {
                    table: Ident::new("sales_order")?,
                    alias: Ident::new("o")?,
                },
                columns: vec![Ident::new("state")?],
                computed: Vec::new(),
                rows: vec![(id, vec![Some(Value::Text("cancelled".to_owned()))])],
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await?;
        assert_eq!(locked, 1, "the other transaction holds order {id}");
        let body = json!({ "ids": [id] });
        let run = act(&s, ALICE, "confirm_draft", &body);
        let commit = async {
            let waited = std::time::Instant::now();
            while !someone_waits_for_a_row(&s).await {
                assert!(
                    waited.elapsed() < std::time::Duration::from_secs(20),
                    "the action never waited for the row"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other.commit().await
        };
        let (answer, committed) = tokio::join!(run, commit);
        committed?;
        let answer = answer?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H427", None),
            "{}",
            answer.1
        );
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert_eq!(
            read["record"]["state"],
            json!("cancelled"),
            "left as the other run set it"
        );
        Ok(())
    })?
}

/// The spec example's `reopen` (`when: state = cancelled`): a quotation is refused, a cancelled order
/// goes back to a quotation without its reason, and a second run is refused.
#[test]
fn reopen_runs_only_on_cancelled_orders() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let id = alice_order(&s, "RO1").await?;
        let ids = json!({ "ids": [id] });
        assert_eq!(
            err(&act(&s, ALICE, "reopen", &ids).await?),
            (StatusCode::CONFLICT, "ZN-H427", None)
        );
        let cancel = json!({ "ids": [id], "args": { "reason": "Too late" } });
        assert_eq!(act(&s, ALICE, "cancel", &cancel).await?.0, StatusCode::OK);
        let (status, done) = act(&s, ALICE, "reopen", &ids).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
        assert_eq!(
            (&read["record"]["state"], &read["record"]["cancel_reason"]),
            (&json!("draft"), &Json::Null)
        );
        assert_eq!(
            err(&act(&s, ALICE, "reopen", &ids).await?),
            (StatusCode::CONFLICT, "ZN-H427", None)
        );
        Ok(())
    })?
}

/// Runs action `name` as `user` on order `id` while another transaction holds the order, moving it
/// out of `when: state = draft`; that transaction commits once the action waits for the row.
async fn raced(s: &Server, user: &str, name: &str, id: i64) -> Result<(StatusCode, Json)> {
    let other = s.db.db().begin(s.acme).await?;
    let locked = other
        .update(&Update {
            tenant: s.acme,
            from: TableRef {
                table: Ident::new("sales_order")?,
                alias: Ident::new("o")?,
            },
            columns: vec![Ident::new("state")?],
            computed: Vec::new(),
            rows: vec![(id, vec![Some(Value::Text("cancelled".to_owned()))])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(locked, 1, "the other transaction holds order {id}");
    let body = json!({ "ids": [id] });
    let path = format!("actions/{name}");
    let run = s.post(ACME, user, "sales:order", &path, &body);
    let commit = async {
        let waited = std::time::Instant::now();
        while !someone_waits_for_a_row(s).await {
            assert!(
                waited.elapsed() < std::time::Duration::from_secs(20),
                "the action never waited for the row"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        other.commit().await
    };
    let (answer, committed) = tokio::join!(run, commit);
    committed?;
    answer
}

/// How many orders of the tenant are numbered `number`, read straight from the database.
async fn numbered(s: &Server, number: &str) -> Result<usize> {
    let rows =
        s.db.db()
            .select(&zn_sql::query::Select {
                tenant: s.acme,
                from: TableRef {
                    table: Ident::new("sales_order")?,
                    alias: Ident::new("o")?,
                },
                columns: vec![zn_sql::query::Col {
                    alias: Ident::new("o")?,
                    column: Ident::new("id")?,
                }],
                filter: Cond::Cmp {
                    col: zn_sql::query::Col {
                        alias: Ident::new("o")?,
                        column: Ident::new("number")?,
                    },
                    op: zn_sql::query::CmpOp::Eq,
                    value: Value::Text(number.to_owned()),
                },
                order: vec![],
                limit: None,
                offset: None,
            })
            .await?;
    Ok(rows.len())
}

/// An action that writes none of its records (it creates another order) is still refused when one
/// of them leaves `when` while it waits: the batch load locks them with the condition.
#[test]
fn an_action_writing_only_other_records_is_refused_when_its_record_changed() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let id = alice_order(&s, "L1").await?;
        let answer = raced(&s, ALICE, "note_draft", id).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H427", None),
            "{}",
            answer.1
        );
        assert_eq!(numbered(&s, "N1").await?, 0, "the action did not run");
        // On a quotation it runs, and creates the other order.
        let quote = alice_order(&s, "L2").await?;
        let (status, done) = act(&s, ALICE, "note_draft", &json!({ "ids": [quote] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(numbered(&s, "N1").await?, 1);
        Ok(())
    })?
}

/// A deleting action whose record left `when` while it waited answers `409 ZN-H427`, never
/// `404 ZN-H406` for a record the caller reads.
#[test]
fn a_deleting_action_whose_record_changed_is_a_conflict_not_missing() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let id = alice_order(&s, "D1").await?;
        let answer = raced(&s, MIA, "purge_draft", id).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H427", None),
            "{}",
            answer.1
        );
        let (status, read) = s.get(ACME, MIA, "sales:order", id).await?;
        assert_eq!(
            (status, &read["record"]["state"]),
            (StatusCode::OK, &json!("cancelled")),
            "left in place"
        );
        let quote = alice_order(&s, "D2").await?;
        let (status, done) = act(&s, MIA, "purge_draft", &json!({ "ids": [quote] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            s.get(ACME, MIA, "sales:order", quote).await?.0,
            StatusCode::NOT_FOUND
        );
        Ok(())
    })?
}

/// The batch load's row lock waits at most the writer lane's `lock_timeout` (2 s by default,
/// decisions 8 "Limits per lane"): an action on a record another transaction holds past it answers
/// `409 ZN-H454` and changes nothing; once the holder lets go the same action runs.
#[test]
fn an_action_waits_for_a_held_record_only_up_to_the_lock_bound() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let id = alice_order(&s, "W1").await?;
        let other = s.db.db().begin(s.acme).await?;
        let locked = other
            .update(&Update {
                tenant: s.acme,
                from: TableRef {
                    table: Ident::new("sales_order")?,
                    alias: Ident::new("o")?,
                },
                columns: vec![Ident::new("state")?],
                computed: Vec::new(),
                rows: vec![(id, vec![Some(Value::Text("draft".to_owned()))])],
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await?;
        assert_eq!(locked, 1, "the other transaction holds order {id}");
        let ids = json!({ "ids": [id] });
        let started = std::time::Instant::now();
        let answer = act(&s, ALICE, "confirm_draft", &ids).await?;
        let took = started.elapsed();
        other.rollback().await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H454", None),
            "{}",
            answer.1
        );
        assert!(
            took >= std::time::Duration::from_millis(1900)
                && took < std::time::Duration::from_secs(10),
            "{took:?}"
        );
        let (status, done) = act(&s, ALICE, "confirm_draft", &ids).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        Ok(())
    })?
}

/// An action whose write set puts one of its records out of the caller's update scope is refused
/// with `ZN-H403` and rolled back whole (the scope checks after the write are one statement per model
/// and scope): Alice hands one of three orders to Bob, so it leaves `own_orders`. Without that one,
/// the same action on the same orders is applied.
#[test]
fn an_action_moving_one_record_out_of_scope_changes_none() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let mut ids = Vec::new();
        for number in ["H1", "H2", "H3"] {
            ids.push(alice_order(&s, number).await?);
        }
        let before = held_by(&s, &ids).await?;
        assert_eq!(before.len(), 3, "{before:?}");
        let body = json!({ "ids": ids, "args": { "order": ids[1], "user": 2 } });
        let answer = act(&s, ALICE, "hand_over", &body).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{answer:?}"
        );
        assert_eq!(held_by(&s, &ids).await?, before);
        // The happy path: no order handed over, every one noted.
        let body = json!({ "ids": ids, "args": { "order": 0, "user": 2 } });
        let (status, done) = act(&s, ALICE, "hand_over", &body).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let after = held_by(&s, &ids).await?;
        assert!(
            after.iter().all(|(_, terms, _)| terms == "Handed over"),
            "{after:?}"
        );
        Ok(())
    })?
}

/// Each order's salesperson, terms and version, as Mia (who reads every order) reads them.
async fn held_by(s: &Server, ids: &[i64]) -> Result<Vec<(Json, Json, Json)>> {
    let (_, read) = s
        .post(
            ACME,
            MIA,
            "sales:order",
            "read",
            &json!({ "ids": ids, "fields": ["salesperson", "terms", "version"] }),
        )
        .await?;
    let rows = read["records"].as_array().ok_or("no records")?;
    Ok(rows
        .iter()
        .map(|r| {
            let who = &r["salesperson"];
            let who = if who["id"].is_null() { who } else { &who["id"] };
            (who.clone(), r["terms"].clone(), r["version"].clone())
        })
        .collect())
}

#[test]
fn an_action_whose_records_are_over_the_logic_input_limit_answers_503_and_writes_nothing() -> Result
{
    zn_sql::block_on(async {
        // `confirm` reads each order's state and number: one order's batch is about 70 bytes,
        // eight are over 300.
        let config = zn_runtime::PoolConfig {
            threads: 2,
            limits: zn_runtime::Limits {
                input_bytes: 300,
                ..zn_runtime::Limits::default()
            },
            ..zn_runtime::PoolConfig::default()
        };
        let (s, _) = common::shop::shop_with(false, config).await?;
        let mut ids = Vec::new();
        for n in 1..=8 {
            ids.push(alice_order(&s, &format!("A{n}")).await?);
        }
        let answer = act(&s, ALICE, "confirm", &json!({ "ids": ids })).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H423", None)
        );
        let message = answer.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("ZN-L612") && message.contains("over the input limit of 300 bytes"),
            "{message}"
        );
        for &id in &ids {
            let (_, read) = s.get(ACME, ALICE, "sales:order", id).await?;
            assert_eq!(
                (&read["record"]["state"], &read["record"]["version"]),
                (&json!("draft"), &json!(1)),
                "nothing written: {read}"
            );
        }
        // One order fits.
        let (status, done) = act(&s, ALICE, "confirm", &json!({ "ids": [ids[0]] })).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        Ok(())
    })?
}

// ── A record written then deleted in one write set | #702 ──

/// Runs the write set `ops` through the test action `run_ops` as `user`, on order `anchor`.
async fn run_ops(s: &Server, user: &str, anchor: i64, ops: &Json) -> Result<(StatusCode, Json)> {
    let body = json!({ "ids": [anchor], "args": { "ops": ops.to_string() } });
    act(s, user, "run_ops", &body).await
}

/// Whether order `id` is there (Mia reads every order).
async fn exists(s: &Server, id: i64) -> Result<bool> {
    let (status, _) = s.get(ACME, MIA, "sales:order", id).await?;
    Ok(status.is_success())
}

fn update_op(id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": "sales:order", "id": id.to_string(), "values": values })
}

fn delete_op(id: i64) -> Json {
    json!({ "op": "delete", "model": "sales:order", "id": id.to_string() })
}

/// An update or a create followed by a delete of the same record in one write set applies when
/// each op alone would: the record is checked against the update's (or create's) scope just before
/// its delete, not after it is gone. Also inside a run of deletes beside a record not written
/// before, and beside an update whose record stays, which is still checked after the write.
#[test]
fn a_record_updated_or_created_then_deleted_in_one_set_is_deleted() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let anchor = alice_order(&s, "D0").await?;
        let mut ids = Vec::new();
        for number in ["D1", "D2", "D3", "D4"] {
            ids.push(alice_order(&s, number).await?);
        }
        let [one, kept, two, three] = ids[..] else {
            return Err("four orders".into());
        };
        let ops = json!([
            update_op(one, &json!({ "terms": "Last words" })),
            delete_op(one)
        ]);
        let (status, done) = run_ops(&s, MIA, anchor, &ops).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            done["deleted"],
            json!([{ "model": "sales:order", "id": one }])
        );
        assert!(!exists(&s, one).await?);
        let ops = json!([
            { "op": "create", "model": "sales:order", "tmp": "n",
              "values": { "number": "D5", "customer": "1", "currency": "1", "salesperson": "1" } },
            { "op": "delete", "model": "sales:order", "id": { "tmp": "n" } },
        ]);
        let (status, done) = run_ops(&s, MIA, anchor, &ops).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        let made = done["created"][0]["id"].as_i64().ok_or("created id")?;
        assert_eq!(
            done["deleted"],
            json!([{ "model": "sales:order", "id": made }])
        );
        assert!(!exists(&s, made).await?);
        // Two updates, then a run of two deletes: one of a record updated before, one not.
        let ops = json!([
            update_op(kept, &json!({ "terms": "Stays" })),
            update_op(two, &json!({ "terms": "Goes" })),
            delete_op(two),
            delete_op(three),
        ]);
        let (status, done) = run_ops(&s, MIA, anchor, &ops).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(!exists(&s, two).await? && !exists(&s, three).await?);
        let after = held_by(&s, &[kept]).await?;
        assert_eq!(
            after.first().map(|(_, terms, _)| terms),
            Some(&json!("Stays"))
        );
        Ok(())
    })?
}

/// An update that keeps its record in the caller's update scope but takes it out of the delete
/// scope (`confirmed_kept`: a confirmed order is never deleted) makes the delete after it answer
/// exactly as a delete of a missing record does (rule 19), and nothing is written.
#[test]
fn a_delete_after_an_update_out_of_the_delete_scope_answers_not_found() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let anchor = alice_order(&s, "E0").await?;
        let one = alice_order(&s, "E1").await?;
        let before = held_by(&s, &[one]).await?;
        let ops = json!([
            update_op(one, &json!({ "state": "confirmed" })),
            delete_op(one)
        ]);
        let answer = run_ops(&s, MIA, anchor, &ops).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{answer:?}"
        );
        let missing = 999_999;
        let ops = json!([
            update_op(one, &json!({ "state": "confirmed" })),
            delete_op(missing)
        ]);
        let gone = run_ops(&s, MIA, anchor, &ops).await?;
        assert_eq!(err(&gone), err(&answer), "{gone:?}");
        assert_eq!(
            answer.1["message"]
                .as_str()
                .map(|m| m.replace(&one.to_string(), "N")),
            gone.1["message"]
                .as_str()
                .map(|m| m.replace(&missing.to_string(), "N")),
        );
        assert_eq!(held_by(&s, &[one]).await?, before, "rolled back");
        let (_, read) = s.get(ACME, MIA, "sales:order", one).await?;
        assert_eq!(read["record"]["state"], json!("draft"));
        Ok(())
    })?
}

/// The shop where `sales:user` (Alice) also deletes orders and runs `run_ops`: her update scope is
/// `own_orders`, her delete scope every order not confirmed.
async fn alice_deletes() -> Result<Server> {
    common::shop::shop_patched(zn_sql::db::LOCK_CAP, &alice_deletes_patch).await
}

/// The manifest change of [`alice_deletes`].
fn alice_deletes_patch(sales: &mut Json) -> Result {
    let grant = sales["access"]
        .as_array_mut()
        .and_then(|a| {
            a.iter_mut()
                .find(|g| g["model"] == "sales:order" && g["role"] == "sales:user")
        })
        .ok_or("no grant of sales:user on sales:order")?;
    grant["delete"] = json!(true);
    let run = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .and_then(|m| m["actions"].as_array_mut())
        .and_then(|a| a.iter_mut().find(|a| a["name"] == "run_ops"))
        .ok_or("no action run_ops")?;
    run["roles"] = json!(["sales:manager", "sales:user"]);
    Ok(())
}

/// The refusal stays for a write that really leaves the caller's scope: Alice hands an order to
/// Bob (out of `own_orders`) and deletes it, or deletes another order, in the same set; both answer
/// `ZN-H403` in op order and write nothing, although she may delete either order. Without the hand
/// over, the same update and delete apply.
#[test]
fn a_write_leaving_the_callers_scope_is_refused_though_a_delete_follows() -> Result {
    zn_sql::block_on(async {
        let s = alice_deletes().await?;
        let anchor = alice_order(&s, "F0").await?;
        let one = alice_order(&s, "F1").await?;
        let other = alice_order(&s, "F2").await?;
        let before = held_by(&s, &[one, other]).await?;
        let away = update_op(one, &json!({ "salesperson": "2" }));
        for (what, ops) in [
            ("the same record", json!([away, delete_op(one)])),
            ("another record", json!([away, delete_op(other)])),
        ] {
            let answer = run_ops(&s, ALICE, anchor, &ops).await?;
            assert_eq!(
                err(&answer),
                (StatusCode::FORBIDDEN, "ZN-H403", None),
                "{what}: {answer:?}"
            );
            assert_eq!(held_by(&s, &[one, other]).await?, before, "{what}");
        }
        let ops = json!([update_op(one, &json!({ "terms": "Mine" })), delete_op(one)]);
        let (status, done) = run_ops(&s, ALICE, anchor, &ops).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(!exists(&s, one).await? && exists(&s, other).await?);
        Ok(())
    })?
}

/// The statements of a set deleting records it wrote (rule 17): each run of deletes sends the
/// check of its written records before it, in place of the check after the write, so one update
/// then a delete of the same order sends what an update then a delete of another order sends, and
/// two such pairs, interleaved, send one statement more than two updates and two other deletes (two
/// checks before their deletes against one after the write for both updated orders).
#[test]
fn a_written_record_deleted_in_its_set_moves_its_check_before_the_delete() -> Result {
    zn_sql::block_on(async {
        let (s, _) = shop(false).await?;
        let anchor = alice_order(&s, "G0").await?;
        let mut ids = Vec::new();
        for i in 1..=12 {
            ids.push(alice_order(&s, &format!("G{i}")).await?);
        }
        let terms = json!({ "terms": "Counted" });
        let sent = |ops: Json| {
            let s = &s;
            async move {
                let (answer, counts) = zn_testkit::measure(run_ops(s, MIA, anchor, &ops)).await;
                let (status, body) = answer?;
                assert_eq!(status, StatusCode::OK, "{body}");
                Ok::<_, Box<dyn std::error::Error>>(counts.statements)
            }
        };
        // Warm the caches and the runtime.
        sent(json!([update_op(ids[0], &terms)])).await?;
        let same = sent(json!([update_op(ids[1], &terms), delete_op(ids[1])])).await?;
        let other = sent(json!([update_op(ids[2], &terms), delete_op(ids[3])])).await?;
        assert_eq!(same, other, "one pair");
        let pairs = sent(json!([
            update_op(ids[4], &terms),
            delete_op(ids[4]),
            update_op(ids[5], &terms),
            delete_op(ids[5]),
        ]))
        .await?;
        let others = sent(json!([
            update_op(ids[6], &terms),
            delete_op(ids[7]),
            update_op(ids[8], &terms),
            delete_op(ids[9]),
        ]))
        .await?;
        assert_eq!(pairs, others + 1, "two interleaved pairs");
        Ok(())
    })?
}

/// A scope that reads a stored compute is checked before the delete on its settled value: here every
/// update of a line must leave its amount (stored, quantity times price) under 100, and Alice raises
/// a line's quantity so its amount becomes 2,000, then deletes the line: `ZN-H403`, and nothing is
/// written. Raised to 20, the update stays in its scope and the line is deleted.
#[test]
fn an_update_out_of_a_scope_on_a_stored_compute_is_refused_though_a_delete_follows() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            alice_deletes_patch(sales)?;
            sales["rules"]
                .as_array_mut()
                .ok_or("no rules")?
                .push(json!({
                    "name": "small_lines", "model": "sales:order_line",
                    "filter": ["amount", "<", "100"], "ops": { "update": true },
                }));
            Ok(())
        })
        .await?;
        let anchor = alice_order(&s, "K0").await?;
        let order = alice_order(&s, "K1").await?;
        let line = line_of(&s, order).await?;
        let set = |quantity: &str| {
            json!([
                line_update(line, &json!({ "quantity": quantity })),
                line_delete(line)
            ])
        };
        let answer = run_ops(&s, ALICE, anchor, &set("1000")).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::FORBIDDEN, "ZN-H403", None),
            "{answer:?}"
        );
        let (status, read) = s.get(ACME, ALICE, "sales:order_line", line).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(
            (&read["record"]["quantity"], &read["record"]["amount"]),
            (&json!("1.0000"), &json!("2.00"))
        );
        let (status, done) = run_ops(&s, ALICE, anchor, &set("10")).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(record(&s, "sales:order_line", line).await?.is_null());
        Ok(())
    })?
}

/// The id of the first line of order `order`, as Alice reads it.
async fn line_of(s: &Server, order: i64) -> Result<i64> {
    let (_, lines) = s
        .post(ACME, ALICE, "sales:order_line", "search", &json!({}))
        .await?;
    Ok(lines["records"]
        .as_array()
        .ok_or("no lines")?
        .iter()
        .find(|l| {
            let of = &l["order"];
            of == &json!(order) || of["id"] == json!(order)
        })
        .and_then(|l| l["id"].as_i64())
        .ok_or("no line of the order")?)
}

/// A delete whose own scope reads a stored compute is judged on its settled value also for a record
/// the set wrote: a line may be deleted only while its amount is under 100 and its quantity at
/// least 1,000, and its update scope is plain. Alice raises a line's quantity to 1,000 (its amount
/// becomes 2,000), then deletes it: the update stands in its scope, so the delete answers, as one of
/// a missing record, and nothing is written. At a price that keeps the amount at 10 both apply.
#[test]
fn a_delete_whose_scope_reads_a_stored_compute_is_judged_on_the_settled_value() -> Result {
    zn_sql::block_on(async {
        let bulk = json!({ "and": [["amount", "<", "100"], ["quantity", ">=", "1000"]] });
        let s = delete_rule("sales:order_line", &bulk).await?;
        let anchor = alice_order(&s, "L0").await?;
        let (_, lines) = order_with(&s, "L1", &["2"]).await?;
        let line = lines[0];
        let set = |values: Json| json!([line_update(line, &values), line_delete(line)]);
        let answer = run_ops(&s, ALICE, anchor, &set(json!({ "quantity": "1000" }))).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{answer:?}"
        );
        let kept = record(&s, "sales:order_line", line).await?;
        assert_eq!(
            (&kept["quantity"], &kept["amount"]),
            (&json!("1.0000"), &json!("2.00"))
        );
        let cheap = json!({ "quantity": "1000", "price": "0.01" });
        let (status, done) = run_ops(&s, ALICE, anchor, &set(cheap)).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(record(&s, "sales:order_line", line).await?.is_null());
        Ok(())
    })?
}

/// The shop where sales adds the action `contact_ops` (`runOps`, `sales:manager`) to
/// `contacts:contact` through its extension of that model: contacts, the model's owner, ships no
/// logic, so only the sales bundle can run it.
fn contact_ops_patch(sales: &mut Json) -> Result {
    let ext = sales["extensions"]
        .as_array_mut()
        .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
        .ok_or("no extension of contacts:contact")?;
    ext["actions"] = json!([{
        "name": "contact_ops", "label": "Contact ops", "help": "Applies the write set it is given",
        "function": "runOps", "ai": "never", "records": "one", "roles": ["sales:manager"],
        "targets": ["current", "pane"],
        "params": [
            { "name": "ops", "label": "Ops", "help": "The write set as JSON text",
              "type": { "kind": "text" }, "required": true, "pii": false },
        ],
    }]);
    Ok(())
}

/// An action another module's extension adds is that module's (decisions 2.2 "Actions"): its bundle
/// runs the function and the write set is applied as that module sees the models, so Mia's call on
/// a contact updates a sales order. Its declared targets change nothing in the answer.
#[test]
fn an_action_an_extension_adds_runs_in_the_extending_modules_bundle() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &contact_ops_patch).await?;
        let id = alice_order(&s, "X1").await?;
        let ops = json!([update_op(
            id,
            &json!({ "terms": "Agreed with the contact" })
        )]);
        let body = json!({ "ids": [RICH], "args": { "ops": ops.to_string() } });
        let answer = s
            .post(ACME, MIA, "contacts:contact", "actions/contact_ops", &body)
            .await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(answer.1["action"], json!("contact_ops"));
        assert!(answer.1.get("open").is_none(), "{}", answer.1);
        let (_, read) = s.get(ACME, MIA, "sales:order", id).await?;
        assert_eq!(read["record"]["terms"], json!("Agreed with the contact"));
        // Alice holds no sales:manager: the action is not hers to run, as for an owned action.
        let refused = s
            .post(
                ACME,
                ALICE,
                "contacts:contact",
                "actions/contact_ops",
                &body,
            )
            .await?;
        assert_eq!(err(&refused).0, StatusCode::NOT_FOUND, "{}", refused.1);
        Ok(())
    })?
}

/// The shop of [`contact_ops_patch`] with `credit_limit`, the field sales adds to the contact,
/// read-only.
fn read_only_credit_patch(sales: &mut Json) -> Result {
    contact_ops_patch(sales)?;
    let field = sales["extensions"]
        .as_array_mut()
        .and_then(|e| e.iter_mut().find(|e| e["target"] == "contacts:contact"))
        .and_then(|e| e["fields"].as_array_mut())
        .and_then(|f| f.iter_mut().find(|f| f["name"] == "credit_limit"))
        .ok_or("no credit_limit on the contact")?;
    field["readonly"] = json!(true);
    Ok(())
}

/// An action an extension adds writes as its declaring module sees the models (decisions 2.2
/// "Actions an extension adds"): sales may set the read-only `credit_limit` it declares on the
/// contact, but a read-only field another module declares (base's role `key`) is a contract breach,
/// `ZN-H423` with `ZN-L604`, and nothing of the set is written.
#[test]
fn an_extension_action_writes_read_only_fields_as_its_own_module_sees_them() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &read_only_credit_patch).await?;
        // Contacts are updated by their owner (`own_contacts`): Mia owns Rich here.
        s.owner(&format!(
            "UPDATE contacts_contact SET owner = 3 WHERE tenant_id = {} AND id = {RICH}",
            s.acme.0
        ))
        .await?;
        let body = |ops: &Json| json!({ "ids": [RICH], "args": { "ops": ops.to_string() } });
        let credit = |value: &str| {
            json!({ "op": "update", "model": "contacts:contact", "id": RICH.to_string(),
                    "values": { "credit_limit": value } })
        };
        let own = json!([credit("750.00")]);
        let answer = s
            .post(
                ACME,
                MIA,
                "contacts:contact",
                "actions/contact_ops",
                &body(&own),
            )
            .await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let (_, read) = s.get(ACME, MIA, "contacts:contact", RICH).await?;
        assert_eq!(read["record"]["credit_limit"], json!("750.00"), "{read}");
        let other = json!([
            credit("1.00"),
            { "op": "update", "model": "base:role", "id": "1", "values": { "key": "sales:root" } },
        ]);
        let refused = s
            .post(
                ACME,
                MIA,
                "contacts:contact",
                "actions/contact_ops",
                &body(&other),
            )
            .await?;
        assert_eq!(
            err(&refused),
            (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H423", None),
            "{refused:?}"
        );
        let message = refused.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("ZN-L604")
                && message.contains("base:role.key is read-only and declared by another module"),
            "{message}"
        );
        let (_, read) = s.get(ACME, MIA, "contacts:contact", RICH).await?;
        assert_eq!(read["record"]["credit_limit"], json!("750.00"), "{read}");
        Ok(())
    })?
}

// ── The screen an action's answer opens | #919 ──

/// The test actions `open_set` (targets `current`, `pane`), `open_plain` (no targets, so `current`
/// alone) and `open_terms` (`writes: ["terms"]`): each answers the write set its `set` argument holds
/// as JSON text (`openSet`).
fn open_patch(sales: &mut Json) -> Result {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    let action = |name: &str| {
        json!({
            "name": name, "label": name, "help": "Answers the write set it is given",
            "function": "openSet", "ai": "never", "records": "none", "roles": ["sales:user"],
            "params": [
                { "name": "set", "label": "Set", "help": "The write set as JSON text",
                  "type": { "kind": "text" }, "required": true, "pii": false },
            ],
        })
    };
    let mut targeted = action("open_set");
    targeted["targets"] = json!(["current", "pane"]);
    let mut terms = action("open_terms");
    terms["writes"] = json!(["terms"]);
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .extend([targeted, action("open_plain"), terms]);
    Ok(())
}

async fn open_shop() -> Result<Server> {
    common::shop::shop_patched(zn_sql::db::LOCK_CAP, &open_patch).await
}

/// Alice runs action `name` answering the write set `set`.
async fn open_with(s: &Server, name: &str, set: &Json) -> Result<(StatusCode, Json)> {
    act(
        s,
        ALICE,
        name,
        &json!({ "args": { "set": set.to_string() } }),
    )
    .await
}

/// A create of an order Alice may make, declaring `tmp`.
fn create_op(number: &str, tmp: &str) -> Json {
    json!({ "op": "create", "model": "sales:order", "tmp": tmp, "values": {
        "number": number, "customer": RICH.to_string(), "currency": CURRENCY.to_string(),
    } })
}

/// The answer's `open` (docs/decisions.md 2.2): the action's model when the set names none, the
/// keys as given otherwise, a label resolved to the id its create made. A target the action
/// declares passes (`open_plain`'s `current` by default). The host never reads the record an `open`
/// names, so one the caller cannot read answers exactly as one it reads (rule 19).
#[test]
fn an_action_answer_opens_the_screen_its_set_names() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let cases = [
            ("open_set", json!({}), json!({ "model": "sales:order" })),
            (
                "open_set",
                json!({ "view": "sales:order_list", "target": "pane",
                        "filter": ["state", "=", "draft"] }),
                json!({ "model": "sales:order", "view": "sales:order_list", "target": "pane",
                        "filter": ["state", "=", "draft"] }),
            ),
            (
                "open_set",
                json!({ "model": "contacts:contact", "view": "contacts:contact_form",
                        "filter": { "and": [["name", "=", "Rich"]] } }),
                json!({ "model": "contacts:contact", "view": "contacts:contact_form",
                        "filter": { "and": [["name", "=", "Rich"]] } }),
            ),
            (
                "open_plain",
                json!({ "target": "current", "view": "sales:order_list" }),
                json!({ "model": "sales:order", "target": "current", "view": "sales:order_list" }),
            ),
        ];
        for (name, open, expected) in cases {
            let answer = open_with(&s, name, &json!({ "ops": [], "open": open })).await?;
            assert_eq!(answer.0, StatusCode::OK, "{name} {open}: {}", answer.1);
            assert_eq!(answer.1["open"], expected, "{name} {open}");
        }
        // A set that opens nothing answers no `open`.
        let answer = open_with(&s, "open_set", &json!({ "ops": [] })).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert!(answer.1.get("open").is_none(), "{}", answer.1);
        // A label: the id the create made.
        let set = json!({ "ops": [create_op("O1", "o")],
                          "open": { "id": { "tmp": "o" }, "view": "sales:order_form" } });
        let answer = open_with(&s, "open_set", &set).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let made = &answer.1["created"][0]["id"];
        assert!(made.is_i64(), "{}", answer.1);
        assert_eq!(
            answer.1["open"],
            json!({ "model": "sales:order", "id": made, "view": "sales:order_form" })
        );
        // Contact 4 (Hidden) has a company Alice does not work in and 999 does not exist: each
        // answers as a contact she reads does, the opened screen's own read decides.
        let hidden = json!({ "ops": [], "open": { "model": "contacts:contact", "id": 4 } });
        let missing = json!({ "ops": [], "open": { "model": "contacts:contact", "id": "999" } });
        let readable = json!({ "ops": [], "open": { "model": "contacts:contact", "id": RICH } });
        for (set, id) in [(hidden, 4), (missing, 999), (readable, RICH)] {
            let answer = open_with(&s, "open_set", &set).await?;
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
            assert_eq!(
                answer.1["open"],
                json!({ "model": "contacts:contact", "id": id })
            );
        }
        Ok(())
    })?
}

/// An `open` the action cannot answer is a module contract breach (`ZN-H423`, 500) and rolls back
/// the create before it: a target the action does not declare (`ZN-L630`, an unknown word too), and
/// a screen that does not resolve (`ZN-L632`). The message names the action, the words and the
/// names, never a value of the set.
#[test]
fn an_open_the_action_cannot_answer_is_refused_and_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let cases = [
            ("open_set", json!({ "target": "new" }), "ZN-L630", "\"new\""),
            (
                "open_set",
                json!({ "target": "sideways" }),
                "ZN-L630",
                "current, pane",
            ),
            (
                "open_plain",
                json!({ "target": "pane" }),
                "ZN-L630",
                "it declares current",
            ),
            (
                "open_set",
                json!({ "model": "other:thing" }),
                "ZN-L632",
                "not installed",
            ),
            (
                "open_set",
                json!({ "model": "contacts:contact", "view": "sales:order_list" }),
                "ZN-L632",
                "not a view of",
            ),
            (
                "open_set",
                json!({ "view": "sales:nothing" }),
                "ZN-L632",
                "does not exist",
            ),
            (
                "open_set",
                json!({ "id": 1, "filter": ["state", "=", "draft"] }),
                "ZN-L632",
                "an id and a filter",
            ),
            (
                "open_set",
                json!({ "filter": ["no_such_field", "=", "Kept-Private-7"] }),
                "ZN-L632",
                "ZN-F2",
            ),
            (
                "open_set",
                json!({ "model": "contacts:contact", "id": { "tmp": "o" } }),
                "ZN-L632",
                "a contacts:contact is expected",
            ),
            (
                "open_set",
                json!({ "id": { "tmp": "nope" } }),
                "ZN-L632",
                "no create op",
            ),
            (
                "open_set",
                json!({ "id": "9007199254740992" }),
                "ZN-L632",
                "past 2^53 - 1",
            ),
        ];
        for (name, open, code, says) in cases {
            let set = json!({ "ops": [create_op("R1", "o")], "open": open });
            let answer = open_with(&s, name, &set).await?;
            assert_eq!(
                (err(&answer).0, err(&answer).1),
                (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H423"),
                "{name} {open}: {}",
                answer.1
            );
            let message = answer.1["message"].as_str().unwrap_or_default();
            assert!(
                message.contains(code) && message.contains(says),
                "{name} {open}: {message}"
            );
            assert!(!message.contains("Kept-Private-7"), "{message}");
            assert!(!message.contains("R1"), "{message}");
        }
        let (_, count) = s
            .post(ACME, MIA, "sales:order", "count", &json!({}))
            .await?;
        // Mia reads every order: none is left.
        assert_eq!(count["count"], json!(0), "every create rolled back");
        Ok(())
    })?
}

/// `open` costs no statement (CLAUDE.md rule 17): the same set with and without it sends as many,
/// a filter compiled in process included.
#[test]
fn an_open_sends_no_statement() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let mut counts = Vec::new();
        for (i, open) in [
            None,
            Some(json!({ "id": { "tmp": "o" }, "view": "sales:order_form", "target": "pane" })),
            Some(json!({ "view": "sales:order_list",
                         "filter": { "and": [["state", "=", "draft"], ["customer.name", "starts_with", "Ri"]] } })),
        ]
        .into_iter()
        .enumerate()
        {
            let set_of = |n: usize| {
                let mut set = json!({ "ops": [create_op(&format!("C{i}{n}"), "o")] });
                if let Some(open) = &open {
                    set["open"] = open.clone();
                }
                set
            };
            // The first call warms the caches; count the second.
            open_with(&s, "open_set", &set_of(0)).await?;
            let (answer, sent) = zn_testkit::measure(open_with(&s, "open_set", &set_of(1))).await;
            let answer = answer?;
            assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
            assert_eq!(answer.1.get("open").is_some(), open.is_some());
            counts.push((sent.statements, sent.round_trips));
        }
        assert!(counts.iter().all(|c| *c == counts[0]), "{counts:?}");
        Ok(())
    })?
}

/// A keyed action replays its answer whole, `open` included, and writes once.
#[test]
fn a_keyed_action_replays_the_same_open() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let set = json!({ "ops": [create_op("K1", "o")],
                          "open": { "id": { "tmp": "o" }, "target": "pane" } });
        let body = json!({ "args": { "set": set.to_string() } });
        let call = || {
            axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/api/v1/models/sales:order/actions/open_set")
                .header(axum::http::header::HOST, ACME)
                .header("x-test-user", ALICE)
                .header("idempotency-key", "open-919")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_string()))
        };
        let (status, _, first) = s.send(call()?).await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert!(first["open"]["id"].is_i64(), "{first}");
        let (status, headers, again) = s.send(call()?).await?;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert!(
            headers
                .get("idempotent-replayed")
                .is_some_and(|v| v == "true")
        );
        assert_eq!(again["open"], first["open"]);
        let (_, count) = s
            .post(ACME, MIA, "sales:order", "count", &json!({}))
            .await?;
        assert_eq!(count["count"], json!(1));
        Ok(())
    })?
}

/// The log lines of this test binary, captured once (the canary test below).
fn open_logs() -> &'static (zn_obs::queue::Memory, Option<zn_server::logging::Logs>) {
    static LOGS: std::sync::OnceLock<(zn_obs::queue::Memory, Option<zn_server::logging::Logs>)> =
        std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let memory = zn_obs::queue::Memory::default();
        let started = zn_server::logging::start(
            Some("info"),
            tracing::Level::INFO,
            zn_server::logging::Format::Json,
            1 << 16,
            64 << 20,
            Box::new(memory.clone()),
        );
        assert!(started.is_ok(), "{started:?}");
        (memory, started.ok())
    })
}

/// A value in a refused `open`'s filter never reaches the answer or a log line (CLAUDE.md rule 19):
/// the refusal names the filter's codes and pointers only, whether the path, the shape or the value
/// (a text compared with a money field) is refused. The happy path is asserted too: the
/// refusal was logged, so the capture saw the line the canary would be in.
#[test]
fn a_refused_open_filter_value_reaches_no_answer_and_no_log() -> Result {
    open_logs();
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let canary = format!("canary-{}-open", s.acme.0 * 7919 + 104_729);
        // Each filter with the code its refusal names: the path, the grammar, then the value stage.
        for (filter, code) in [
            (json!(["no_such_field", "=", canary]), "ZN-F201"),
            (
                json!({ "and": [["number", "like", canary], ["state", "in", [canary]]], "x": canary }),
                "ZN-F200",
            ),
            (json!(["total", ">", canary]), "ZN-F204"),
        ] {
            let set = json!({ "ops": [], "open": { "filter": filter } });
            let answer = open_with(&s, "open_set", &set).await?;
            assert_eq!(
                (err(&answer).0, err(&answer).1),
                (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H423"),
                "{}",
                answer.1
            );
            let message = answer.1["message"].as_str().unwrap_or_default();
            assert!(
                message.contains("ZN-L632") && message.contains(code),
                "{code}: {message}"
            );
            assert!(!answer.1.to_string().contains(&canary), "{}", answer.1);
        }
        let (memory, logs) = open_logs();
        if let Some(l) = logs {
            assert!(
                l.flush(std::time::Duration::from_secs(5)),
                "the log queue did not drain"
            );
        }
        let text = memory.text();
        assert!(
            text.contains("module logic failed") && text.contains("ZN-L632"),
            "the refusal was not logged"
        );
        assert!(!text.contains(&canary), "a filter value reached a log line");
        Ok(())
    })?
}

/// Rule 9 is the opened screen's (docs/decisions.md 2.2): an `open` filter on a field Alice cannot
/// read answers, as the declaring module wrote it, while the same filter on her record list is
/// refused. `company.name` goes through `base:company`, which `sales:user` does not read.
#[test]
fn an_open_filter_on_an_unreadable_field_answers_and_the_list_refuses_it() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let filter = json!(["company.name", "=", "Acme"]);
        let set = json!({ "ops": [], "open": { "filter": filter, "view": "sales:order_list" } });
        let answer = open_with(&s, "open_set", &set).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(
            answer.1["open"],
            json!({ "model": "sales:order", "filter": filter, "view": "sales:order_list" })
        );
        let list = s
            .post(
                ACME,
                ALICE,
                "sales:order",
                "search",
                &json!({ "filter": filter }),
            )
            .await?;
        assert_eq!(
            (err(&list).0, err(&list).1),
            (StatusCode::BAD_REQUEST, "ZN-F201"),
            "{}",
            list.1
        );
        Ok(())
    })?
}

/// A name module logic gives (a model, field, view, mail or target) is echoed in its refusal up to
/// the longest name the registry holds (`MAX_ID_BYTES`, 128) and never past it: one byte longer and
/// the refusal names its length only (CLAUDE.md rules 18 and 19). Each refusal answers `ZN-H423`.
#[test]
fn a_refused_name_is_echoed_only_up_to_the_longest_registry_name() -> Result {
    zn_sql::block_on(async {
        let s = open_shop().await?;
        let max = zn_engine::registry::MAX_ID_BYTES;
        let update = |name: &str| {
            let mut op = json!({ "op": "update", "model": "sales:order", "id": "1", "values": {} });
            op["values"][name] = json!("x");
            op
        };
        let cases: Vec<Case> = vec![
            (
                "open_set",
                Box::new(|v| json!({ "ops": [], "open": { "target": v } })),
                name_of,
                "ZN-L630",
            ),
            (
                "open_set",
                Box::new(|v| json!({ "ops": [], "open": { "model": v } })),
                id_of,
                "ZN-L632",
            ),
            (
                "open_set",
                Box::new(|v| json!({ "ops": [], "open": { "view": v } })),
                id_of,
                "ZN-L632",
            ),
            (
                "open_set",
                Box::new(|v| json!({ "ops": [{ "op": "create", "model": v, "values": {} }] })),
                id_of,
                "ZN-L604",
            ),
            (
                "open_set",
                Box::new(|v| json!({ "ops": [create_with(v)] })),
                name_of,
                "ZN-L604",
            ),
            // `open_terms` writes only `terms`: another key is refused before the field is looked up.
            (
                "open_terms",
                Box::new(move |v| json!({ "ops": [update(v)] })),
                name_of,
                "ZN-L604",
            ),
            (
                "open_set",
                Box::new(|v| json!({ "ops": [{ "op": "send_mail", "mail": v, "record": "1" }] })),
                id_of,
                "ZN-L604",
            ),
        ];
        for (action, set, make, code) in &cases {
            for (n, echoed) in [(max, true), (max + 1, false)] {
                let value = make(n);
                let answer = open_with(&s, action, &set(&value)).await?;
                assert_eq!(
                    (err(&answer).0, err(&answer).1),
                    (StatusCode::INTERNAL_SERVER_ERROR, "ZN-H423"),
                    "{action} {n}: {}",
                    answer.1
                );
                let message = answer.1["message"].as_str().unwrap_or_default();
                assert!(message.contains(code), "{action} {n}: {message}");
                assert_eq!(message.contains(&value), echoed, "{action} {n}: {message}");
                if !echoed {
                    assert!(
                        message
                            .contains("129 bytes, longer than any name the registry holds (128)"),
                        "{action} {n}: {message}"
                    );
                }
            }
        }
        Ok(())
    })?
}

/// A create of an order Alice may make, also setting field `name`.
fn create_with(name: &str) -> Json {
    let mut op = create_op("E1", "o");
    op["values"][name] = json!("x");
    op
}

/// A model or view id of `n` bytes (at least 3).
fn id_of(n: usize) -> String {
    format!("x:{}", "y".repeat(n - 2))
}

/// A plain name of `n` bytes.
fn name_of(n: usize) -> String {
    "z".repeat(n)
}

/// An action, the write set it answers holding a name, how the name of `n` bytes is made, and the
/// logic code its refusal carries.
type Case = (
    &'static str,
    Box<dyn Fn(&str) -> Json>,
    fn(usize) -> String,
    &'static str,
);

// ── The SDK's `ctx.open` end to end: an action's answer opens what it made | #919 ──

/// The sales example's `duplicate` (targets `current` and `new`) copies Alice's order with its line,
/// and its answer opens the copy: the bundle's `ctx.open({ record: copy })` writes the copy's label,
/// and the host answers the id its create made, under the action's model and no target (`current`).
/// Salespeople read companies here: `duplicate` reads and copies the order's company, and an action
/// with a path the caller cannot read is not found (`ZN-H424`).
#[test]
fn the_duplicate_action_opens_the_copy_it_made() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &common::shop::companies_readable)
            .await?;
        let original = s
            .create(
                ACME,
                ALICE,
                "sales:order",
                &json!({ "number": "D1", "customer": RICH, "currency": CURRENCY, "salesperson": 1,
                         "terms": "Net 30",
                         "lines": [{ "description": "Pen", "quantity": "2", "price": "1.50" }] }),
            )
            .await?;
        let answer = act(&s, ALICE, "duplicate", &json!({ "ids": [original] })).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let created = answer.1["created"].as_array().ok_or("created")?;
        assert_eq!(created.len(), 2, "the copy and its line: {}", answer.1);
        let copy = created[0]["id"].as_i64().ok_or("copy id")?;
        assert_ne!(copy, original);
        assert_eq!(
            answer.1["open"],
            json!({ "model": "sales:order", "id": copy })
        );
        // The screen it opens is the draft copy, which Alice reads with the original's terms and line.
        let (status, read) = s.get(ACME, ALICE, "sales:order", copy).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(
            (
                &read["record"]["state"],
                &read["record"]["terms"],
                &read["record"]["customer"]
            ),
            (&json!("draft"), &json!("Net 30"), &json!(RICH))
        );
        let line = created[1]["id"].as_i64().ok_or("line id")?;
        assert_eq!(
            created[1]["model"],
            json!("sales:order_line"),
            "{}",
            answer.1
        );
        let (status, read) = s.get(ACME, ALICE, "sales:order_line", line).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(
            (
                &read["record"]["order"],
                &read["record"]["description"],
                &read["record"]["quantity"],
                &read["record"]["price"]
            ),
            // Decimals read at their scale of four.
            (
                &json!(copy),
                &json!("Pen"),
                &json!("2.0000"),
                &json!("1.5000")
            )
        );
        Ok(())
    })?
}

// ── A delete judged on settled stored values | docs/decisions.md 2.3 "Writes in runs" ──

/// The shop of [`alice_deletes`] with the delete rule `filter` on `model`.
async fn delete_rule(model: &str, filter: &Json) -> Result<Server> {
    common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
        alice_deletes_patch(sales)?;
        sales["rules"]
            .as_array_mut()
            .ok_or("no rules")?
            .push(json!({
                "name": "deletable", "model": model, "filter": filter, "ops": { "delete": true },
            }));
        Ok(())
    })
    .await
}

/// An order of Alice with one line per price, and the ids of its lines in that order.
async fn order_with(s: &Server, number: &str, prices: &[&str]) -> Result<(i64, Vec<i64>)> {
    let lines: Vec<(&str, &str, &str)> = prices.iter().map(|p| ("Pen", "1", *p)).collect();
    let id = s
        .create(ACME, ALICE, "sales:order", &order(number, RICH, &lines))
        .await?;
    let body = json!({ "filter": ["order", "=", id] });
    let (_, found) = s
        .post(ACME, ALICE, "sales:order_line", "search", &body)
        .await?;
    let mut ids: Vec<i64> = found["records"]
        .as_array()
        .ok_or("no lines")?
        .iter()
        .filter_map(|l| l["id"].as_i64())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids.len(), prices.len(), "{found}");
    Ok((id, ids))
}

fn line_update(id: i64, values: &Json) -> Json {
    json!({ "op": "update", "model": "sales:order_line", "id": id.to_string(), "values": values })
}

fn line_delete(id: i64) -> Json {
    json!({ "op": "delete", "model": "sales:order_line", "id": id.to_string() })
}

/// What Mia reads of record `id` of `model`, `null` when it is not there.
async fn record(s: &Server, model: &str, id: i64) -> Result<Json> {
    let (status, read) = s.get(ACME, MIA, model, id).await?;
    Ok(if status.is_success() {
        read["record"].clone()
    } else {
        Json::Null
    })
}

/// A delete is judged on the stored values an earlier op of its set changes, though that op wrote
/// other records: here an order may be deleted only while its total is under 100, and Alice raises
/// a line of it first, two computes away (the line's amount, then the order's total). The delete
/// answers as one of a missing record and nothing is written. An order out of the rule until an
/// earlier op deletes its dearest line goes with the same set.
#[test]
fn a_delete_is_judged_on_the_stored_values_an_earlier_op_changes() -> Result {
    zn_sql::block_on(async {
        let s = delete_rule("sales:order", &json!(["total", "<", "100"])).await?;
        let anchor = alice_order(&s, "S0").await?;
        let (one, lines) = order_with(&s, "S1", &["2"]).await?;
        let line = lines[0];
        let set = json!([
            line_update(line, &json!({ "quantity": "1000" })),
            delete_op(one)
        ]);
        let answer = run_ops(&s, ALICE, anchor, &set).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{answer:?}"
        );
        let kept = record(&s, "sales:order_line", line).await?;
        assert_eq!(
            (&kept["quantity"], &kept["amount"]),
            (&json!("1.0000"), &json!("2.00"))
        );
        assert_eq!(
            record(&s, "sales:order", one).await?["total"],
            json!("2.00")
        );
        let (dear, lines) = order_with(&s, "S2", &["2", "99"]).await?;
        let answer = run_ops(&s, ALICE, anchor, &json!([delete_op(dear)])).await?;
        assert_eq!(err(&answer).1, "ZN-H406", "{answer:?}");
        let set = json!([line_delete(lines[1]), delete_op(dear)]);
        let (status, done) = run_ops(&s, ALICE, anchor, &set).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(!exists(&s, dear).await?);
        Ok(())
    })?
}

/// The same through a related path: a line may be deleted only while its order's total is under
/// 100, and an earlier op raises another line of that order.
#[test]
fn a_delete_rule_on_a_related_stored_value_is_judged_after_the_earlier_op() -> Result {
    zn_sql::block_on(async {
        let s = delete_rule("sales:order_line", &json!(["order.total", "<", "100"])).await?;
        let anchor = alice_order(&s, "T0").await?;
        let (one, lines) = order_with(&s, "T1", &["2", "3"]).await?;
        let set = |quantity: &str| {
            json!([
                line_update(lines[0], &json!({ "quantity": quantity })),
                line_delete(lines[1])
            ])
        };
        let answer = run_ops(&s, ALICE, anchor, &set("1000")).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{answer:?}"
        );
        assert_eq!(
            record(&s, "sales:order", one).await?["total"],
            json!("5.00")
        );
        let (status, done) = run_ops(&s, ALICE, anchor, &set("10")).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            record(&s, "sales:order", one).await?["total"],
            json!("20.00")
        );
        Ok(())
    })?
}

/// Deletes of one run that change the stored value their own rule reads are judged one by one: a
/// line may be deleted only while its order's total is over 2, so of an order of two lines of 2.00
/// only one may go, and the set deleting both is refused whole; of three lines two may go.
#[test]
fn a_run_of_deletes_changing_the_value_its_rule_reads_is_judged_one_by_one() -> Result {
    zn_sql::block_on(async {
        let s = delete_rule("sales:order_line", &json!(["order.total", ">", "2"])).await?;
        let anchor = alice_order(&s, "U0").await?;
        let (two, lines) = order_with(&s, "U1", &["2", "2"]).await?;
        let set = json!([line_delete(lines[0]), line_delete(lines[1])]);
        let answer = run_ops(&s, ALICE, anchor, &set).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::NOT_FOUND, "ZN-H406", None),
            "{answer:?}"
        );
        assert_eq!(
            record(&s, "sales:order", two).await?["total"],
            json!("4.00")
        );
        assert!(!record(&s, "sales:order_line", lines[0]).await?.is_null());
        let (three, lines) = order_with(&s, "U2", &["2", "2", "2"]).await?;
        let set = json!([line_delete(lines[0]), line_delete(lines[1])]);
        let before = s.state.run_meter().snapshot();
        let (status, done) = run_ops(&s, ALICE, anchor, &set).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            record(&s, "sales:order", three).await?["total"],
            json!("2.00")
        );
        // Both ops of the run went alone, and one settle ran, between them.
        let after = s.state.run_meter().snapshot();
        assert_eq!(after.unsettled_ops, before.unsettled_ops + 2);
        assert_eq!(after.settles_named, before.settles_named + 1);
        assert_eq!(after.settles_every, 0);
        Ok(())
    })?
}

/// A record the set updated and a later delete of the same run beside it: the update's scope reads
/// the order's total, which the run's own deletes lower, and is judged before the first of them, so
/// the set applies; with the total in the delete rule too, the second delete is judged after the
/// first and refused.
#[test]
fn a_written_records_scope_is_judged_before_the_runs_first_delete() -> Result {
    zn_sql::block_on(async {
        for (what, ops, refused) in [
            ("the update alone", json!({ "update": true }), false),
            ("both", json!({ "update": true, "delete": true }), true),
        ] {
            let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
                alice_deletes_patch(sales)?;
                sales["rules"]
                    .as_array_mut()
                    .ok_or("no rules")?
                    .push(json!({
                        "name": "of_worth", "model": "sales:order_line",
                        "filter": ["order.total", ">", "2"], "ops": ops,
                    }));
                Ok(())
            })
            .await?;
            let anchor = alice_order(&s, "V0").await?;
            let (_, lines) = order_with(&s, "V1", &["2", "2"]).await?;
            let set = json!([
                line_update(lines[1], &json!({ "description": "Seen" })),
                line_delete(lines[0]),
                line_delete(lines[1]),
            ]);
            let answer = run_ops(&s, ALICE, anchor, &set).await?;
            if refused {
                assert_eq!(
                    err(&answer),
                    (StatusCode::NOT_FOUND, "ZN-H406", None),
                    "{what}: {answer:?}"
                );
            } else {
                assert_eq!(answer.0, StatusCode::OK, "{what}: {answer:?}");
            }
            for line in &lines {
                let gone = record(&s, "sales:order_line", *line).await?.is_null();
                assert_eq!(gone, !refused, "{what}");
            }
        }
        Ok(())
    })?
}

/// The statements of `ops` run as Alice, which must succeed.
async fn sent(s: &Server, anchor: i64, ops: &Json) -> Result<u32> {
    let (answer, counts) = zn_testkit::measure(run_ops(s, ALICE, anchor, ops)).await;
    let (status, body) = answer?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(counts.statements)
}

/// What five sets of line updates and deletes send under a delete rule `filter` on the lines, as
/// Alice: a delete after one that made its order's total due, a run of three, then one, two and
/// four pairs of an update of a line of one order (its amount and that order's total due) and a
/// delete of a line of another order.
async fn delete_costs(s: &Server) -> Result<[u32; 5]> {
    let anchor = alice_order(s, "W0").await?;
    let (_, a) = order_with(s, "W1", &["2"; 12]).await?;
    let (_, b) = order_with(s, "W2", &["2"; 12]).await?;
    let more = json!({ "quantity": "2" });
    // Warm the caches and the runtime.
    let warm = json!([line_update(a[0], &more), line_delete(b[0])]);
    sent(s, anchor, &warm).await?;
    let other = json!([
        line_delete(a[1]),
        update_op(anchor, &json!({ "terms": "Between" })),
        line_delete(b[1]),
    ]);
    let run = json!([line_delete(a[2]), line_delete(a[3]), line_delete(b[2])]);
    let pairs = |n: usize, from: usize| {
        let ops: Vec<Json> = (from..from + n)
            .flat_map(|i| [line_update(a[4 + i], &more), line_delete(b[3 + i])])
            .collect();
        json!(ops)
    };
    Ok([
        sent(s, anchor, &other).await?,
        sent(s, anchor, &run).await?,
        sent(s, anchor, &pairs(1, 0)).await?,
        sent(s, anchor, &pairs(2, 1)).await?,
        sent(s, anchor, &pairs(4, 3)).await?,
    ])
}

/// `stored` less `plain`, set by set.
fn more_than(stored: [u32; 5], plain: [u32; 5]) -> Vec<i64> {
    stored
        .iter()
        .zip(&plain)
        .map(|(s, p)| i64::from(*s) - i64::from(*p))
        .collect()
}

/// A delete rule on a stored value of the deleted row itself costs what one on a plain field does
/// (rule 17) while no op of the set can have changed that row's value, and one statement more per
/// delete while that value is due for another row: whether the caller reads the deleted one, asked
/// before anything depends on it. Nothing is settled.
#[test]
fn a_delete_rule_on_the_rows_own_stored_value_costs_what_a_plain_one_does() -> Result {
    zn_sql::block_on(async {
        let stored = delete_rule("sales:order_line", &json!(["amount", "<", "100"])).await?;
        let plain = delete_rule("sales:order_line", &json!(["quantity", "<", "100"])).await?;
        let (costs, plain) = (delete_costs(&stored).await?, delete_costs(&plain).await?);
        let more = more_than(costs, plain);
        assert_eq!(more, [0, 0, 1, 2, 4], "{costs:?} {plain:?}");
        let runs = stored.state.run_meter().snapshot();
        assert_eq!((runs.settles_named, runs.settles_every), (0, 0));
        assert_eq!(runs.unsettled_ops, 0);
        Ok(())
    })?
}

/// Under a rule on a related stored value (the total of the line's order) each delete settles what
/// is due of it, since which rows a path reaches is known only by a statement, and a run goes op by
/// op, since its deletes change the total: the growth decisions 2.3 accepts.
#[test]
fn a_delete_rule_on_a_related_stored_value_settles_it_before_each_delete() -> Result {
    zn_sql::block_on(async {
        let stored = delete_rule("sales:order_line", &json!(["order.total", "<", "1000"])).await?;
        let plain = delete_rule("sales:order_line", &json!(["order.number", "!=", "-"])).await?;
        let (costs, plain) = (delete_costs(&stored).await?, delete_costs(&plain).await?);
        // A group run is five statements (the rows there, the load, the stored values, the write and
        // the walk on). The total of one order more; the run's three totals one by one, two more
        // than together, and its ops one by one, five more. The pairs run the amount and the totals
        // together before each delete and the last total at the end, two group runs per pair and
        // one, where the plain rule leaves two for the end whatever the pairs.
        let more = more_than(costs, plain);
        assert_eq!(more, [5, 15, 5, 15, 35], "{costs:?} {plain:?}");
        let runs = stored.state.run_meter().snapshot();
        assert_eq!((runs.unsettled_ops, runs.settles_every), (3, 0));
        Ok(())
    })?
}

/// A delete of a line the caller cannot read answers as one of a line that is not there, with the
/// same statements, also when stored values are settled before it: unless the caller reads the
/// row, what is settled follows from what the rules read and what is due, never from the record.
#[test]
fn an_unreadable_record_answers_like_a_missing_one_after_a_settle() -> Result {
    zn_sql::block_on(async {
        for filter in [
            json!(["order.total", "<", "1000"]),
            json!(["amount", "<", "1000"]),
        ] {
            let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
                alice_deletes_patch(sales)?;
                sales["rules"].as_array_mut().ok_or("no rules")?.extend([
                    json!({
                        "name": "deletable", "model": "sales:order_line", "filter": filter,
                        "ops": { "delete": true },
                    }),
                    json!({
                        "name": "own_lines", "model": "sales:order_line", "roles": ["sales:user"],
                        "filter": ["order.salesperson", "=", { "$ctx": "user" }],
                        "ops": { "read": true },
                    }),
                ]);
                Ok(())
            })
            .await?;
            let anchor = alice_order(&s, "Z0").await?;
            let (_, mine) = order_with(&s, "Z1", &["2"; 4]).await?;
            let mut bobs = order("Z2", RICH, &[("Pen", "1", "2")]);
            bobs["salesperson"] = json!(2);
            let bobs = s.create(ACME, BOB, "sales:order", &bobs).await?;
            let find = json!({ "filter": ["order", "=", bobs] });
            let (_, found) = s
                .post(ACME, BOB, "sales:order_line", "search", &find)
                .await?;
            let hidden = found["records"][0]["id"].as_i64().ok_or("no line")?;
            let (status, body) = s.get(ACME, ALICE, "sales:order_line", hidden).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            let more = json!({ "quantity": "3" });
            // Warm the caches and the runtime.
            let warm = json!([line_update(mine[0], &more), line_delete(mine[1])]);
            sent(&s, anchor, &warm).await?;
            let mut answers = Vec::new();
            for id in [hidden, 999_999] {
                let before = s.state.run_meter().snapshot().settles_named;
                let set = json!([line_update(mine[2], &more), line_delete(id)]);
                let (answer, counts) = zn_testkit::measure(run_ops(&s, ALICE, anchor, &set)).await;
                let (status, mut body) = answer?;
                assert_eq!(
                    s.state.run_meter().snapshot().settles_named,
                    before + 1,
                    "{filter}"
                );
                // The message names the id the caller sent, nothing else about the record.
                assert_eq!(body["message"], json!(format!("record {id} is not found")));
                body["message"] = Json::Null;
                body["request"] = Json::Null;
                answers.push((status, body, counts.statements));
            }
            assert_eq!(answers[0], answers[1], "{filter}");
            assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{answers:?}");
            assert_eq!(answers[0].1["code"], json!("ZN-H406"));
            let kept = s.get(ACME, BOB, "sales:order_line", hidden).await?;
            assert_eq!(kept.0, StatusCode::OK, "{}", kept.1);
        }
        Ok(())
    })?
}

/// The records of an action are deleted under its `when`, which is judged like a rule: the action
/// runs only on orders of more than 2.00, and its set deletes a line of the order before the order
/// itself, which leaves an order of two lines out of it and one of three in.
#[test]
fn a_when_on_a_stored_value_is_judged_at_the_delete() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
            alice_deletes_patch(sales)?;
            sales["models"]
                .as_array_mut()
                .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
                .and_then(|m| m["actions"].as_array_mut())
                .and_then(|a| a.iter_mut().find(|a| a["name"] == "run_ops"))
                .ok_or("no action run_ops")?["when"] = json!(["total", ">", "2"]);
            Ok(())
        })
        .await?;
        let set = |line: i64, order: i64| json!([line_delete(line), delete_op(order)]);
        let (two, lines) = order_with(&s, "X1", &["2", "2"]).await?;
        let answer = run_ops(&s, ALICE, two, &set(lines[0], two)).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H427", None),
            "{answer:?}"
        );
        assert_eq!(
            record(&s, "sales:order", two).await?["total"],
            json!("4.00")
        );
        let (three, lines) = order_with(&s, "X2", &["2", "2", "2"]).await?;
        let (status, done) = run_ops(&s, ALICE, three, &set(lines[0], three)).await?;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert!(!exists(&s, three).await?);
        Ok(())
    })?
}

/// The check of a written record deleted in its set is one statement before the delete, whatever
/// its scope reads (rule 17): it takes the place of the check after the write, or comes on top of
/// it when another written record of the same scope stays. The same under a rule on a stored value,
/// none of them due, as under one on a plain field.
#[test]
fn a_written_records_check_on_a_stored_value_costs_what_a_plain_one_does() -> Result {
    zn_sql::block_on(async {
        for field in ["amount", "quantity"] {
            let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &|sales| {
                alice_deletes_patch(sales)?;
                sales["rules"]
                    .as_array_mut()
                    .ok_or("no rules")?
                    .push(json!({
                        "name": "small", "model": "sales:order_line",
                        "filter": [field, "<", "100"], "ops": { "update": true, "delete": true },
                    }));
                Ok(())
            })
            .await?;
            let anchor = alice_order(&s, "Y0").await?;
            let (_, l) = order_with(&s, "Y1", &["2"; 12]).await?;
            let seen = |id: i64| line_update(id, &json!({ "description": "Seen" }));
            sent(&s, anchor, &json!([seen(l[0]), line_delete(l[0])])).await?;
            let alone = sent(&s, anchor, &json!([seen(l[1]), line_delete(l[1])])).await?;
            let other = sent(&s, anchor, &json!([seen(l[2]), line_delete(l[3])])).await?;
            assert_eq!(alone, other, "{field}: in place of the one after the write");
            let set = json!([seen(l[4]), seen(l[5]), line_delete(l[4])]);
            let beside = sent(&s, anchor, &set).await?;
            let set = json!([seen(l[6]), seen(l[7]), line_delete(l[8])]);
            let others = sent(&s, anchor, &set).await?;
            assert_eq!(beside, others + 1, "{field}: beside one that stays");
            assert_eq!(s.state.run_meter().snapshot().settles_named, 0);
        }
        Ok(())
    })?
}

// ── What an action writes, end to end through the bundle's records runtime | #977, #980 ──

/// The action `write_orders` (`writeOrders`, `sales:manager`) on orders with the test relation
/// `labels` to tags; the manager may make tags and contacts and delete lines.
fn write_patch(sales: &mut Json) -> Result {
    let order = sales["models"]
        .as_array_mut()
        .and_then(|m| m.iter_mut().find(|m| m["id"] == "sales:order"))
        .ok_or("no sales:order")?;
    order["fields"]
        .as_array_mut()
        .ok_or("no fields")?
        .push(json!({
            "name": "labels", "stable_id": 90, "label": "Labels", "help": "Tags of the order",
            "type": { "kind": "ref_many", "target": "contacts:tag" },
        }));
    order["actions"]
        .as_array_mut()
        .ok_or("no actions")?
        .push(json!({
            "name": "write_orders", "label": "Write orders", "help": "Writes two orders and what they link",
            "function": "writeOrders", "ai": "never", "records": "many", "roles": ["sales:manager"],
            "reads": ["customer", "labels", "lines", "number"],
        }));
    sales["access"].as_array_mut().ok_or("no access")?.extend([
        json!({ "model": "contacts:tag", "role": "sales:manager", "read": true, "create": true }),
        json!({ "model": "contacts:contact", "role": "sales:manager", "read": true, "create": true }),
        json!({ "model": "sales:order_line", "role": "sales:manager", "read": true, "delete": true }),
    ]);
    Ok(())
}

/// The bundle's ops apply in the order the action wrote them, and each names the record it was given:
/// a tag made after the order's first change is linked, two orders trade their unique numbers through
/// a third, a line deleted under its own model takes no order with it, and a new contact keeps a json
/// value that has an `id` and its link to the new tag.
#[test]
fn an_actions_writes_reach_the_records_they_name_in_the_order_written() -> Result {
    zn_sql::block_on(async {
        let s = common::shop::shop_patched(zn_sql::db::LOCK_CAP, &write_patch).await?;
        let lines = [("Pen", "1", "2"), ("Ink", "1", "3")];
        let first = s
            .create(ACME, ALICE, "sales:order", &order("A1", RICH, &lines))
            .await?;
        let second = alice_order(&s, "A2").await?;
        let (_, before) = s
            .post(
                ACME,
                ALICE,
                "sales:order_line",
                "search",
                &json!({ "filter": ["order", "=", first] }),
            )
            .await?;
        assert_eq!(
            before["records"].as_array().map(Vec::len),
            Some(2),
            "{before}"
        );

        let answer = act(&s, MIA, "write_orders", &json!({ "ids": [first, second] })).await?;
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        let created = answer.1["created"].as_array().ok_or("created")?;
        let made = |model: &str| {
            created
                .iter()
                .find(|c| c["model"] == model)
                .and_then(|c| c["id"].as_i64())
                .ok_or("not created")
        };
        let (tag, contact) = (made("contacts:tag")?, made("contacts:contact")?);

        let (status, a) = s.get(ACME, MIA, "sales:order", first).await?;
        assert_eq!(status, StatusCode::OK, "{a}");
        let a = &a["record"];
        assert_eq!(
            (&a["number"], &a["terms"]),
            (&json!("A2"), &json!("Net 30"))
        );
        assert_eq!(ids_of(&a["labels"]), [tag], "{a}");
        let (status, b) = s.get(ACME, MIA, "sales:order", second).await?;
        assert_eq!(status, StatusCode::OK, "{b}");
        let b = &b["record"];
        assert_eq!(
            (&b["number"], &b["terms"]),
            (
                &json!("A1"),
                &json!("Labels: 1, lines: 1, ZN-M052 ZN-M052 ZN-M052")
            )
        );

        let (_, after) = s
            .post(ACME, ALICE, "sales:order_line", "search", &json!({}))
            .await?;
        let left: Vec<&Json> = after["records"]
            .as_array()
            .ok_or("no lines")?
            .iter()
            .map(|l| &l["description"])
            .collect();
        assert_eq!(left.len(), 2, "one line of each order: {after}");

        let (status, c) = s.get(ACME, MIA, "contacts:contact", contact).await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        let c = &c["record"];
        assert_eq!(
            (&c["extra"]["id"], &c["extra"]["name"]),
            (&json!(5), &json!("Kept"))
        );
        let (mut deep, mut levels) = (&c["extra"]["deep"], 1);
        while let Some(next) = deep.get(0) {
            (deep, levels) = (next, levels + 1);
        }
        assert_eq!((deep, levels), (&json!({}), 122), "the whole json value");
        assert_eq!(ids_of(&c["tags"]), [tag], "{c}");
        Ok(())
    })?
}

/// The ids of a `ref_many` value as the API answers it: ids, or records with their display.
fn ids_of(value: &Json) -> Vec<i64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_i64().or_else(|| v["id"].as_i64()))
        .collect()
}

// ── What logic is given (docs/sandbox-threats.md R20) ──

/// A same-origin `POST` to `path` from a client socket, with `cookie` when signed in: its status, the
/// session cookie it sets and its body.
async fn post_signed(
    s: &Server,
    path: &str,
    cookie: Option<&str>,
    body: &Json,
) -> Result<(StatusCode, Option<String>, Json)> {
    use axum::body::Body;
    use axum::extract::{ConnectInfo, Request};
    use axum::http::header;

    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, ACME)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    let mut req = req.body(Body::from(body.to_string()))?;
    let client: std::net::SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(client));
    let (status, headers, body) = s.send(req).await?;
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|c| c.trim().to_owned());
    Ok((status, cookie, body))
}

/// An action run by a signed-in user gets the fixed params and its arguments, and nothing of the
/// session that carried the request: the action throws all it was given, the argument proves the text
/// arrived, and neither the cookie's token nor the hash stored for it is in the answer.
#[test]
fn an_action_is_given_its_fixed_params_and_no_session_token() -> Result {
    zn_sql::block_on(async {
        let patch = |sales: &mut Json| -> Result {
            sales["models"]
                .as_array_mut()
                .and_then(|models| models.iter_mut().find(|m| m["id"] == "sales:order"))
                .and_then(|order| order["actions"].as_array_mut())
                .ok_or("no actions of sales:order")?
                .push(json!({
                    "name": "show_params", "label": "Show params", "help": "Throws the params it is given",
                    "function": "showParams", "ai": "never", "records": "none", "roles": ["sales:user"],
                    "params": [
                        { "name": "note", "label": "Note", "help": "Any text",
                          "type": { "kind": "string", "max": 32 }, "required": true, "pii": false },
                    ],
                }));
            Ok(())
        };
        let (s, auth) = common::shop::shop_signed_patched(&patch).await?;
        let (auth, by) = (auth.ok_or("no auth")?, common::by()?);
        let secret = ["fixture", "alice", "opaque", "value"].join("-");
        auth.set_password(s.acme, 1, "alice@example.org", &secret, false, &by)
            .await?;
        let login = json!({ "login": "alice@example.org", "password": secret });
        let (status, cookie, answer) = post_signed(&s, "/api/v1/auth/login", None, &login).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let cookie = cookie.ok_or("no session cookie")?;
        let token = zn_auth::token::from_cookie_header(&cookie).ok_or("no token")?;
        let stored = zn_auth::token::presented(token).ok_or("not a session token")?;

        let args = json!({ "note": "canary-argument" });
        let (status, _, answer) = post_signed(
            &s,
            "/api/v1/models/sales:order/actions/show_params",
            Some(&cookie),
            &json!({ "args": args }),
        )
        .await?;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::UNPROCESSABLE_ENTITY, &json!("ZN-H423")),
            "{answer}"
        );
        let message = answer["message"].as_str().ok_or("no message")?;
        let thrown = message
            .find('{')
            .zip(message.rfind('}'))
            .and_then(|(from, to)| message.get(from..=to))
            .ok_or("no params in the message")?;
        let params: Json = serde_json::from_str(thrown)?;
        let keys: Vec<&str> = params
            .as_object()
            .ok_or("the params are an object")?
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["args", "companies", "company", "now", "today", "tz", "user"]
        );
        assert_eq!((&params["args"], &params["user"]), (&args, &json!("1")));
        let whole = answer.to_string();
        assert!(
            !whole.contains(token) && !whole.contains(&stored),
            "the session reached logic"
        );
        Ok(())
    })?
}
