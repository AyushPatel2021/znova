#![allow(clippy::unwrap_used)]

use super::*;
use crate::db::{Lane, Limits, Waits, parse_config};
use crate::ident::Ident;
use crate::query::{Check, Cond, Probe, TableRef, Value, Verdict};

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn table() -> TableRef {
    TableRef {
        table: id("demo_item"),
        alias: id("a"),
    }
}

/// A writer lane that never connects (nothing here sends).
fn lane(lock_cap: u32) -> Leased {
    let base = parse_config("host=localhost").unwrap();
    Leased {
        lock_cap,
        ..Leased::new(
            &base,
            Lane::Write,
            1,
            Limits::WRITE,
            Waits {
                connection: std::time::Duration::from_secs(1),
                per_tenant: 1,
            },
        )
    }
}

fn delete(tenant: i64, ids: Vec<i64>) -> Item {
    Item::Delete(Delete {
        tenant: TenantId(tenant),
        from: table(),
        ids,
        filter: Cond::True,
    })
}

fn guard(ids: Vec<i64>) -> Item {
    Item::Guard(Guard {
        tenant: TenantId(1),
        checks: vec![Check {
            verdict: Verdict::Missing,
            op: 0,
            rows: Probe::Rows {
                from: table(),
                ids,
                fail: Cond::True,
            },
        }],
    })
}

fn lock(cap: u32) -> Item {
    Item::Lock(Lock {
        tenant: TenantId(1),
        from: table(),
        rows: Cond::True,
        cap,
    })
}

#[test]
fn push_answers_positions_in_order() {
    let mut w = Wave::new();
    assert!(w.is_empty());
    assert_eq!(w.push(delete(1, vec![1])), 0);
    assert_eq!(w.push(guard(vec![1])), 1);
    assert_eq!(w.len(), 2);
    let statements = prepare(&w.items, TenantId(1), &lane(10), false).unwrap();
    assert!(statements[0].sql.starts_with("DELETE FROM"));
    assert!(statements[1].sql.starts_with("SELECT zn_guard("));
}

#[test]
fn a_wave_is_refused_whole_before_sending() {
    let refused = |items: &[Item], empty_ok| prepare(items, TenantId(1), &lane(10), empty_ok).err();
    // Empty: nothing to send, except as the end of a transaction.
    let e = refused(&[], false).unwrap();
    assert_eq!(
        (e.code(), e.at, e.outcome),
        ("ZN-S316", None, Outcome::RolledBack)
    );
    assert!(refused(&[], true).is_none());
    // At the limit and one above.
    let full: Vec<Item> = (0..MAX_WAVE_ITEMS)
        .map(|i| delete(1, vec![i64::try_from(i).unwrap() + 1]))
        .collect();
    assert!(refused(&full, false).is_none());
    let over: Vec<Item> = (0..=MAX_WAVE_ITEMS)
        .map(|i| delete(1, vec![i64::try_from(i).unwrap() + 1]))
        .collect();
    let e = refused(&over, false).unwrap();
    assert_eq!(e.code(), "ZN-S316");
    assert!(e.to_string().contains("65 statements, more than 64"), "{e}");
    // The first bad statement is named by its position.
    let e = refused(&[delete(1, vec![1]), delete(2, vec![1])], false).unwrap();
    assert_eq!((e.code(), e.at), ("ZN-S323", Some(1)));
    assert!(e.to_string().ends_with("(statement 1 of the wave)"), "{e}");
    let e = refused(&[delete(1, vec![1]), delete(1, vec![])], false).unwrap();
    assert_eq!((e.code(), e.at), ("ZN-S302", Some(1)));
    let e = refused(&[guard(vec![])], false).unwrap();
    assert_eq!((e.code(), e.at), ("ZN-S317", Some(0)));
}

#[test]
fn a_lock_cap_above_the_pool_setting_is_refused() {
    let at = |cap, setting| prepare(&[lock(cap)], TenantId(1), &lane(setting), false).err();
    assert!(at(10, 10).is_none());
    let e = at(11, 10).unwrap();
    assert_eq!(e.code(), "ZN-S334");
    assert_eq!(e.error, DbError::LockCapSetting { asked: 11, max: 10 });
    assert_eq!(at(0, 10).unwrap().code(), "ZN-S317");
}

#[test]
fn answers_of_the_wrong_shape_are_refused() {
    let count = |item: &Item| answer(item, Raw::Count(3));
    assert_eq!(count(&delete(1, vec![1])), Ok(Answer::Count(3)));
    assert_eq!(count(&guard(vec![1])), Ok(Answer::Done));
    let e = count(&lock(5)).unwrap_err();
    assert_eq!(e.code(), "ZN-S322");
    assert!(e.to_string().contains("a lock in a wave"), "{e}");
    let e = answer(&delete(1, vec![1]), Raw::Rows(Vec::new())).unwrap_err();
    assert_eq!(e.code(), "ZN-S322");
}

#[test]
fn every_item_names_its_kind_and_answer_shape() {
    let kinds: Vec<(&str, bool)> = [delete(1, vec![1]), guard(vec![1]), lock(1)]
        .iter()
        .map(|i| (i.kind(), i.rows()))
        .collect();
    assert_eq!(kinds, [("delete", false), ("guard", false), ("lock", true)]);
    let insert = |returning: Vec<Ident>| {
        Item::Insert(Insert {
            tenant: TenantId(1),
            table: id("demo_item"),
            alias: id("demo_item"),
            columns: vec![id("name")],
            computed: Vec::new(),
            rows: vec![vec![Some(Value::Text("x".into()))]],
            returning,
            money: Vec::new(),
        })
    };
    assert!(!insert(vec![]).rows());
    assert!(insert(vec![id("id")]).rows());
}

#[test]
fn the_counters_tell_commits_verdicts_and_unknown_outcomes_apart() {
    let c = Counters::default();
    c.sent(4);
    c.ended(Ok(&Answers::default()), Some(End::Commit));
    c.sent(2);
    c.ended(Ok(&Answers::default()), None);
    let failed = |error, outcome| WaveError {
        at: Some(0),
        error,
        outcome,
    };
    c.ended(
        Err(&failed(
            DbError::Verdict {
                verdict: Verdict::Version,
                op: 1,
                ids: vec![2],
            },
            Outcome::RolledBack,
        )),
        Some(End::Commit),
    );
    c.ended(
        Err(&failed(DbError::LockCap { cap: 3 }, Outcome::RolledBack)),
        None,
    );
    c.ended(
        Err(&failed(
            DbError::CommitUnknown("x".into()),
            Outcome::Unknown,
        )),
        Some(End::Commit),
    );
    c.prepared.fetch_add(2, Ordering::Relaxed);
    assert_eq!(
        c.snapshot(),
        WaveStats {
            waves: 2,
            statements: 6,
            committed: 1,
            failed: 3,
            verdicts: 2,
            unknown: 1,
            prepared: 2,
        }
    );
}

/// A fake request: `Pending` for `waits` polls, then `answer`; counts its polls.
fn request(
    polls: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    waits: usize,
    answer: Result<u32, &'static str>,
) -> Pin<Box<dyn Future<Output = Result<u32, &'static str>> + Send + 'static>> {
    let polls = polls.clone();
    let mut seen = 0;
    Box::pin(std::future::poll_fn(move |cx| {
        polls.fetch_add(1, Ordering::Relaxed);
        if seen < waits {
            seen += 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(answer)
    }))
}

#[tokio::test]
async fn together_answers_in_order_and_sends_nothing_behind_a_request_the_client_refused() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    let refused = |r: &Result<u32, &'static str>| r.is_err();
    let counters: Vec<Arc<AtomicUsize>> = (0..4).map(|_| Arc::default()).collect();
    // Every request waits for its answer: all answer, in order.
    let all = together(
        vec![
            request(&counters[0], 2, Ok(1)),
            request(&counters[1], 1, Ok(2)),
            request(&counters[2], 3, Err("refused by the server")),
        ],
        refused,
    )
    .await;
    assert_eq!(
        all,
        [Some(Ok(1)), Some(Ok(2)), Some(Err("refused by the server"))]
    );
    // The second fails on its first poll (never queued): the third and fourth are never polled,
    // the first, already sent, still gets its answer.
    let counters: Vec<Arc<AtomicUsize>> = (0..4).map(|_| Arc::default()).collect();
    let cut = together(
        vec![
            request(&counters[0], 1, Ok(1)),
            request(&counters[1], 0, Err("not queued")),
            request(&counters[2], 1, Ok(3)),
            request(&counters[3], 0, Ok(4)),
        ],
        refused,
    )
    .await;
    assert_eq!(cut, [Some(Ok(1)), Some(Err("not queued")), None, None]);
    let polls: Vec<usize> = counters.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    assert_eq!(polls, [2, 1, 0, 0]);
    // A request ready on its first poll with a success does not stop the rest.
    let counters: Vec<Arc<AtomicUsize>> = (0..2).map(|_| Arc::default()).collect();
    let fine = together(
        vec![
            request(&counters[0], 0, Ok(1)),
            request(&counters[1], 0, Ok(2)),
        ],
        refused,
    )
    .await;
    assert_eq!(fine, [Some(Ok(1)), Some(Ok(2))]);
}

// ── an opening wave of prepared generic statements | prepared lease (#661) ──

fn lease_text() -> Statement {
    Statement {
        sql: crate::queue::LEASE.to_owned(),
        params: vec![],
    }
}

#[test]
fn only_an_opening_wave_of_generic_statements_runs_prepared_on_a_generic_plan() {
    let other = Statement {
        sql: "SELECT 1".to_owned(),
        params: vec![],
    };
    let plain = "BEGIN; SELECT set_config('zn.tenant', '1', true)";
    let generic = Begin::opening(plain.to_owned(), &[lease_text()], None);
    assert!(generic.generic);
    assert_eq!(generic.sql, format!("{plain}{FORCE_GENERIC}"));
    assert_eq!(generic.statements, 2, "the settings stay one statement");
    for wave in [vec![], vec![lease_text(), other.clone()], vec![other]] {
        let b = Begin::opening(plain.to_owned(), &wave, None);
        assert!(!b.generic, "{wave:?}");
        assert_eq!(b.sql, plain);
    }
    // A wave that also ends its transaction runs unnamed, the lease's text alone included.
    for end in [End::Commit, End::Rollback] {
        let b = Begin::opening(plain.to_owned(), &[lease_text()], Some(end));
        assert!(!b.generic, "{end:?}");
        assert_eq!(b.sql, plain);
    }
    // The resend after a stale statement rolls the aborted transaction back in the same message.
    let again = generic.after_rollback();
    assert_eq!(again.sql, format!("ROLLBACK; {plain}{FORCE_GENERIC}"));
    assert_eq!((again.statements, again.generic), (3, true));
}

#[test]
fn a_wave_is_resent_only_for_a_prepared_statement_refused_as_stale() {
    let failed_at = |at: Option<usize>, sqlstate: &str| -> Result<Answers, Failed> {
        Err(Failed {
            error: WaveError {
                at,
                error: DbError::Query {
                    sqlstate: Some(sqlstate.to_owned()),
                    constraint: None,
                    message: "x".to_owned(),
                },
                outcome: Outcome::RolledBack,
            },
            fresh: false,
        })
    };
    let hits = [Some(Generic::Lease), None];
    assert_eq!(
        stale(&failed_at(Some(0), "26000"), &hits),
        Some(Generic::Lease)
    );
    assert_eq!(
        stale(&failed_at(Some(0), "0A000"), &hits),
        Some(Generic::Lease)
    );
    // Another failure of the prepared statement, a stale code on an unnamed one, or none at all.
    assert_eq!(stale(&failed_at(Some(0), "40001"), &hits), None);
    assert_eq!(stale(&failed_at(Some(1), "26000"), &hits), None);
    assert_eq!(stale(&failed_at(None, "26000"), &hits), None);
    assert_eq!(stale(&failed_at(Some(5), "26000"), &hits), None);
    assert_eq!(stale(&Ok(Answers::default()), &hits), None);
}
