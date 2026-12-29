use serde_json::json;

use super::*;

fn ident(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{e}"))
}

fn code<T: std::fmt::Debug>(r: Result<T, RenderError>) -> Option<&'static str> {
    r.err().map(|e| e.code())
}

#[test]
fn every_state_reads_back_and_only_the_five_are_live() {
    for text in STATES {
        let state = JobState::parse(text).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(state.as_str(), text);
        assert_eq!(state.live(), LIVE.contains(&text));
    }
    assert_eq!(
        JobState::parse("wandering").err().map(|e| e.code()),
        Some("ZN-S322")
    );
}

#[test]
fn a_page_above_the_lock_cap_is_refused_before_sending() {
    assert_eq!(capped(10, 10), Ok(()));
    assert_eq!(
        capped(11, 10),
        Err(DbError::LockCapSetting { asked: 11, max: 10 })
    );
}

#[test]
fn statements_asked_out_of_shape_are_refused_with_their_code() {
    let (from, table, column) = (ident("t_a"), ident("t_b"), ident("a"));
    let edge = WalkEdge {
        from: &from,
        table: &table,
        column: &column,
    };
    let Cursor::Walk(walk) = Cursor::start() else {
        panic!("a start is a walk")
    };
    let next = Cursor::start();
    assert_eq!(
        code(walk_statement(1, 2, edge, &walk, 0, &next)),
        Some("ZN-S399")
    );
    assert_eq!(
        code(walk_statement(1, 2, edge, &walk, 5, &Cursor::Fence)),
        Some("ZN-S399")
    );
    assert_eq!(
        code(escape_statement(1, 2, 5, &Cursor::Fence)),
        Some("ZN-S399")
    );
    let tables = vec!["t_a".to_owned()];
    let reach = Reach {
        schema: "public",
        tables: &tables,
        expected: &[],
    };
    let edges = [0u8; 32];
    assert_eq!(
        code(adopt_statement(
            1,
            2,
            (&edges, &edges),
            &reach,
            &Cursor::Recount,
            &Cursor::Recount
        )),
        Some("ZN-S399")
    );
    // A cursor above its octets is refused before it is bound.
    let long = Cursor::Refused {
        refusal: Some(super::super::cursor::Refusal {
            model: "zt_task".to_owned(),
            constraint: "c".repeat(600),
        }),
        clean: super::super::cursor::Clean::Work,
    };
    assert_eq!(code(cursor(&long)), Some("ZN-S399"));
}

#[test]
fn a_walk_reads_the_roots_at_level_zero_and_its_own_generation_after() {
    let (from, table, column) = (ident("t_a"), ident("t_b"), ident("a"));
    let edge = WalkEdge {
        from: &from,
        table: &table,
        column: &column,
    };
    let at = |level: i64| Walk {
        s0: 4,
        level,
        edge: 0,
        after: None,
        joined: 0,
        found: 0,
    };
    let params = |level: i64| {
        walk_statement(1, 2, edge, &at(level), 5, &Cursor::start())
            .unwrap_or_else(|e| panic!("{e}"))
            .params
    };
    // $4 the sources' round, $8 the children's, $12 the generation's first.
    let rounds = |p: &[Option<Value>]| (p[3].clone(), p[7].clone(), p[11].clone());
    assert_eq!(rounds(&params(0)), (int(0), int(4), int(4)));
    assert_eq!(rounds(&params(1)), (int(4), int(5), int(4)));
    assert_eq!(rounds(&params(3)), (int(6), int(7), int(4)));
    let sql = walk_statement(1, 2, edge, &at(0), 5, &Cursor::start())
        .unwrap_or_else(|e| panic!("{e}"))
        .sql;
    assert!(sql.contains("FROM \"t_b\" AS c WHERE c.tenant_id = $1::int8 AND c.\"a\" = s.id"));
    assert!(
        !sql.contains("<table>") && !sql.contains("<column>"),
        "every placeholder filled: {sql}"
    );
}

#[test]
fn hex_is_lowercase_and_reads_back() {
    let mut bytes = [0u8; 32];
    bytes[0] = 0xab;
    bytes[31] = 0x01;
    let text = hex(&bytes);
    assert_eq!(text.len(), 64);
    assert!(text.starts_with("ab00") && text.ends_with("01"));
    assert_eq!(unhex(&text), Some(bytes));
    assert_eq!(unhex("ab"), None, "too short");
    assert_eq!(unhex(&"zz".repeat(32)), None, "not hex");
}

fn row() -> Row {
    vec![
        Some(Value::Text("contacts_contact".into())),
        Some(Value::Int(4)),
        Some(Value::Text("fencing".into())),
        Some(Value::Int(2)),
        Some(Value::Json(json!({"p": "fence"}))),
        Some(Value::Text("00".repeat(32))),
        Some(Value::Int(900)),
        Some(Value::Bool(true)),
        Some(Value::Int(31)),
        Some(Value::Int(2_500_000)),
    ]
}

#[test]
fn the_job_read_decodes_its_row() {
    let got = job_row(&row()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        got,
        JobRow {
            model: "contacts_contact".into(),
            starter: Some(4),
            state: JobState::Fencing,
            round: 2,
            cursor: Some(Cursor::Fence),
            edges: [0; 32],
            fence_xid: Some(900),
            fenced: true,
            queue_job: Some(31),
            idle: Duration::from_millis(2500),
        }
    );
    let mut never = row();
    never[4] = None;
    never[6] = None;
    never[7] = Some(Value::Bool(false));
    let got = job_row(&never).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((got.cursor, got.fence_xid, got.fenced), (None, None, false));
}

#[test]
fn a_job_read_of_another_shape_is_refused() {
    let bad = |at: usize, cell: Option<Value>| {
        let mut r = row();
        r[at] = cell;
        job_row(&r).err().map(|e| e.code())
    };
    assert_eq!(
        bad(2, Some(Value::Text("wandering".into()))),
        Some("ZN-S322")
    );
    assert_eq!(
        bad(4, Some(Value::Json(json!({"p": "wander"})))),
        Some("ZN-S322")
    );
    assert_eq!(bad(5, Some(Value::Text("00".into()))), Some("ZN-S322"));
    assert_eq!(bad(3, None), Some("ZN-S322"), "no round");
    assert_eq!(bad(9, None), Some("ZN-S322"), "no age");
    let short = row()[..9].to_vec();
    assert_eq!(job_row(&short).err().map(|e| e.code()), Some("ZN-S322"));
}

#[test]
fn constants_become_quoted_literals() {
    assert_eq!(quoted(&LIVE_QUEUE), "'ready', 'running', 'parked', 'held'");
}

#[test]
fn past_is_the_phase_after_the_point_of_no_return() {
    let derived: Vec<&str> = PHASE
        .iter()
        .copied()
        .filter(|s| !super::super::BEFORE_NO_RETURN.contains(s))
        .collect();
    assert_eq!(PAST.to_vec(), derived);
}

#[test]
fn the_live_queue_states_are_every_queue_state_but_done_and_dead() {
    use std::collections::BTreeSet;
    let mut ours: BTreeSet<&str> = LIVE_QUEUE.into_iter().collect();
    assert_eq!(ours.len(), LIVE_QUEUE.len(), "no state twice");
    ours.extend(["done", "dead"]);
    let queue: BTreeSet<&str> = crate::queue::STATES.into_iter().collect();
    assert_eq!(ours, queue);
}

#[test]
fn the_phase_move_and_the_route_read_one_holder_rule() {
    let moved = phase_sql();
    assert!(moved.contains(&in_phase("o", "q", "o.id IN (SELECT d.id FROM d)")));
    assert!(moved.contains(&fencing_before("o", "q", "me")));
    assert!(moved.contains("a AS MATERIALIZED"));
    let route = super::super::route::status_sql();
    assert!(route.contains(&in_phase("a", "q", "true")));
    assert!(route.contains(&fencing_before("a", "q", "j")));
    // Neither derives the states past the point of no return itself any more.
    assert!(in_phase("o", "q", "true").contains(&quoted(&PAST)));
}

#[test]
fn ended_is_every_state_that_is_not_live() {
    let derived: Vec<&str> = STATES
        .iter()
        .copied()
        .filter(|s| !LIVE.contains(s))
        .collect();
    assert_eq!(ENDED.to_vec(), derived);
}

#[test]
fn a_revival_cap_above_the_largest_is_refused_before_sending() {
    let revive = |cap: u32| Revive {
        cap,
        period: Duration::from_hours(1),
    };
    assert!(revisit_statement(1, 10, 3, revive(MAX_REVIVALS)).is_ok());
    assert_eq!(
        code(revisit_statement(1, 10, 3, revive(MAX_REVIVALS + 1))),
        Some("ZN-S399")
    );
}
