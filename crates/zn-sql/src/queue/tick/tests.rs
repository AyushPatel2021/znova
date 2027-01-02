use super::*;

fn job(kind: &str, key: &str) -> Enqueue {
    Enqueue {
        kind: kind.to_owned(),
        payload: serde_json::json!({ "k": kind }),
        run_as_user: None,
        run_as_role: Some("test:worker".into()),
        max_attempts: 0,
        delay_secs: 0,
        idempotency_key: Some(key.to_owned()),
    }
}

fn st(name: &str, next_at: i64) -> ScheduleState {
    ScheduleState {
        name: name.to_owned(),
        cron: "* * * * *".to_owned(),
        next_at,
        missed: false,
    }
}

#[test]
fn the_tick_items_bind_the_tenant_and_answer_rows_or_counts() {
    let t = TenantId(3);
    let tick = tick_item(t);
    assert_eq!(tick.statement.sql, TICK);
    assert!(tick.rows);
    assert_eq!(
        tick.statement.params,
        vec![Some(Value::Int(i64::from(TICK_LOCK))), Some(Value::Int(3))]
    );
    let states = schedules_item(t);
    assert_eq!(states.statement.sql, SCHEDULES);
    assert!(states.rows);
    let unknown = defer_unknown_item(t, &["a".to_owned()], 600);
    assert_eq!(unknown.statement.sql, DEFER_UNKNOWN);
    assert!(!unknown.rows);
    assert_eq!(
        unknown.statement.params,
        vec![
            Some(Value::Int(3)),
            Some(Value::Int(600)),
            Some(Value::Json(serde_json::json!(["a"]))),
        ]
    );
    let due = defer_due_item(t, 60);
    assert_eq!(due.statement.sql, DEFER_DUE);
    assert_eq!(
        due.statement.params,
        vec![Some(Value::Int(3)), Some(Value::Int(60))]
    );
}

#[test]
fn no_firings_and_no_states_send_no_statement() {
    assert!(firings_item(TenantId(1), &[]).is_none());
    assert!(set_schedules_item(TenantId(1), &[]).is_none());
}

#[test]
fn the_firings_bind_every_job_with_at_least_one_attempt() {
    let item = firings_item(TenantId(2), &[job("a", "k1"), job("b", "k2")])
        .unwrap_or_else(|| panic!("two jobs"));
    assert_eq!(item.statement.sql, FIRINGS);
    assert!(item.rows);
    let Some(Some(Value::Json(Json::Array(list)))) = item.statement.params.get(1) else {
        panic!("the jobs as a JSON array: {:?}", item.statement.params);
    };
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["kind"], "a");
    assert_eq!(list[0]["max_attempts"], 1);
    assert_eq!(list[1]["key"], "k2");
}

#[test]
fn a_state_listed_twice_is_written_once_as_its_last_entry() {
    let item = set_schedules_item(TenantId(1), &[st("a", 1), st("b", 2), st("a", 3)])
        .unwrap_or_else(|| panic!("states"));
    assert_eq!(item.statement.sql, SET_SCHEDULES);
    assert!(!item.rows);
    let Some(Some(Value::Json(Json::Array(list)))) = item.statement.params.get(1) else {
        panic!("the states as a JSON array");
    };
    let got: Vec<(&str, i64)> = list
        .iter()
        .map(|r| {
            (
                r["name"].as_str().unwrap_or(""),
                r["next_at"].as_i64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(got, [("a", 3), ("b", 2)]);
}

#[test]
fn the_firings_answer_splits_ids_and_busy_kinds() {
    let rows = vec![
        vec![None, Some(Value::Int(9))],
        vec![Some(Value::Text("b".into())), None],
        vec![None, Some(Value::Int(4))],
        vec![Some(Value::Text("a".into())), None],
    ];
    let got = firings_of(Some(&Answer::Rows(rows))).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got.enqueued, [4, 9]);
    assert_eq!(got.busy, ["a", "b"]);
    assert_eq!(
        firings_of(Some(&Answer::Rows(vec![]))).ok(),
        Some(Firings::default())
    );
    for bad in [
        vec![vec![None, None]],
        vec![vec![Some(Value::Text("a".into())), Some(Value::Int(1))]],
    ] {
        assert!(firings_of(Some(&Answer::Rows(bad))).is_err());
    }
    assert!(firings_of(Some(&Answer::Count(1))).is_err());
}

#[test]
fn the_tick_answer_is_the_time_or_none() {
    let took = vec![vec![Some(Value::Bool(true)), Some(Value::Int(1_700))]];
    assert_eq!(tick_of(Some(&Answer::Rows(took))).ok(), Some(Some(1_700)));
    let held = vec![vec![Some(Value::Bool(false)), None]];
    assert_eq!(tick_of(Some(&Answer::Rows(held))).ok(), Some(None));
    assert!(tick_of(Some(&Answer::Rows(vec![]))).is_err());
    assert!(tick_of(None).is_err());
}

#[test]
fn the_states_answer_decodes_each_row() {
    let rows = vec![vec![
        Some(Value::Text("a".into())),
        Some(Value::Text("* * * * *".into())),
        Some(Value::Int(60)),
        Some(Value::Bool(true)),
    ]];
    let got = schedules_of(Some(&Answer::Rows(rows))).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].name.as_str(), got[0].next_at, got[0].missed),
        ("a", 60, true)
    );
    assert!(schedules_of(Some(&Answer::Rows(vec![vec![None]]))).is_err());
}

#[test]
fn the_firings_check_the_busy_kinds_before_the_insert_in_one_statement() {
    // The busy probe is the one of BUSY_KINDS (ordered as the ready index), and the insert skips
    // the busy kinds.
    for part in [
        "ORDER BY q.\"kind\", q.\"run_at\", q.\"id\" LIMIT 1",
        "NOT EXISTS (SELECT 1 FROM b WHERE b.\"kind\" = x.\"kind\")",
        "ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING",
    ] {
        assert!(FIRINGS.contains(part), "{part}");
    }
}

// ── a held tenant's states and the wake as wave items | #994 ──

#[test]
fn a_held_tenants_states_say_whether_the_hold_is_still_there() {
    let item = schedules_held_item(TenantId(3));
    assert!(item.rows);
    assert_eq!(item.statement.params, vec![Some(Value::Int(3))]);
    assert!(
        item.statement
            .sql
            .contains(&format!("\"{}\"", crate::across::HOLD_TABLE)),
        "it reads the hold table"
    );
    let row = |held: Option<Value>| {
        vec![
            Some(Value::Text("a".into())),
            Some(Value::Text("* * * * *".into())),
            Some(Value::Int(7)),
            Some(Value::Bool(false)),
            held,
        ]
    };
    for held in [true, false] {
        let answer = Answer::Rows(vec![row(Some(Value::Bool(held)))]);
        let read = schedules_held_of(Some(&answer)).map_err(|e| e.to_string());
        assert_eq!(read, Ok((vec![st("a", 7)], held)));
    }
    // No state: nothing is due, so nothing is decided on it.
    let none = schedules_held_of(Some(&Answer::Rows(vec![]))).map_err(|e| e.to_string());
    assert_eq!(none, Ok((vec![], true)));
    for bad in [None, Some(Answer::Count(1))] {
        assert!(schedules_held_of(bad.as_ref()).is_err_and(|e| e.code() == "ZN-S322"));
    }
    let bare = Answer::Rows(vec![row(None)]);
    assert!(schedules_held_of(Some(&bare)).is_err_and(|e| e.code() == "ZN-S322"));
}

#[test]
fn the_wake_item_is_the_wake_statement_answering_a_count() {
    let wake = wake_missed_item(TenantId(3));
    assert_eq!(wake.statement.sql, WAKE_MISSED);
    assert_eq!(wake.statement.params, vec![Some(Value::Int(3))]);
    assert!(!wake.rows);
}

#[test]
fn the_wait_item_takes_the_ticks_own_lock_and_answers_a_count() {
    let wait = tick_wait_item(TenantId(3));
    assert_eq!(wait.statement.sql, TICK_WAIT);
    assert_eq!(
        wait.statement.params,
        tick_item(TenantId(3)).statement.params,
        "the parameters of the tick's key"
    );
    // Both lock the same expression of them, or the wait would not wait for the tick.
    let key = |sql: &str| {
        let (_, call) = sql.split_once("advisory_xact_lock(")?;
        Some(call.split_once("))")?.0.to_owned())
    };
    let ticks = key(TICK);
    assert!(
        ticks
            .as_deref()
            .is_some_and(|k| k.contains("$1") && k.contains("$2")),
        "{ticks:?}"
    );
    assert_eq!(key(TICK_WAIT), ticks, "the key of the tick");
    assert!(!wait.rows);
}
