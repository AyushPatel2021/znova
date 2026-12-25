//! The noting rules and the appends' refusals; the records themselves are proved against Postgres
//! in `tests/audit_users.rs`.

use super::*;

const T: TenantId = TenantId(1);

fn count(a: &UserAudits) -> usize {
    a.appends(T, BodyLimit::default())
        .unwrap_or_else(|e| panic!("{e}"))
        .len()
}

#[test]
fn nothing_noted_appends_nothing() {
    let a = UserAudits::new(Some(3));
    assert_eq!(count(&a), 0);
}

#[test]
fn an_active_marker_written_unchanged_notes_nothing() {
    let mut a = UserAudits::new(Some(3));
    a.active("base:user", 2, true, true);
    a.active("base:user", 2, false, false);
    assert_eq!(count(&a), 0);
    a.active("base:user", 2, true, false);
    a.active("base:user", 2, false, true);
    assert_eq!(count(&a), 2);
}

#[test]
fn every_kind_is_one_append_in_the_order_noted() {
    let mut a = UserAudits::new(None).via("job");
    a.created("base:user", 5, true, &[1, 2]);
    a.roles("base:user", 5, &Links::Set(vec![3]));
    a.roles(
        "base:user",
        5,
        &Links::Delta {
            add: vec![4],
            remove: vec![3],
        },
    );
    a.active("base:user", 5, true, false);
    assert_eq!(a.via, "job");
    assert_eq!(count(&a), 4);
    assert_eq!(
        a.records
            .iter()
            .map(|(_, _, n)| n.clone())
            .collect::<Vec<_>>()[3],
        Noted::Active(false)
    );
}

#[test]
fn a_record_the_log_refuses_is_refused_before_anything_is_sent() {
    let mut bad = UserAudits::new(Some(3));
    bad.created("Base:User", 5, true, &[]);
    let e = bad.appends(T, BodyLimit::default()).map(|_| ());
    assert_eq!(e.map_err(|e| e.code()), Err("ZN-A562"));
    let mut big = UserAudits::new(Some(3));
    let scattered: Vec<i64> = (0..1_000).map(|i| i64::MAX - 2 * i).collect();
    big.roles("base:user", 5, &Links::Set(scattered));
    // The largest role list fits the default (#631); a setting below its body refuses it.
    assert!(big.appends(T, BodyLimit::default()).is_ok());
    let small = BodyLimit::new(16_384).expect("a limit in range");
    let e = big.appends(T, small).map(|_| ());
    assert_eq!(e.map_err(|e| e.code()), Err("ZN-A563"));
    // A subject is a user id from 1 (a caller's user 0 is dropped, below).
    let mut nobody = UserAudits::new(Some(3));
    nobody.active("base:user", 0, true, false);
    let e = nobody.appends(T, BodyLimit::default()).map(|_| ());
    assert_eq!(e.map_err(|e| e.code()), Err("ZN-A562"));
}

#[test]
fn a_caller_with_no_user_yet_writes_with_no_actor() {
    // `zn tenant create` acts as user 0 while it makes the first administrator.
    let mut a = UserAudits::new(Some(0));
    a.created("base:user", 1, true, &[1]);
    let appends = a.appends(T, BodyLimit::default());
    assert_eq!(appends.map(|v| v.len()).ok(), Some(1));
    assert_eq!(UserAudits::new(Some(0)).actor, None);
    assert_eq!(UserAudits::new(Some(1)).actor, Some(1));
}

#[test]
fn a_write_for_an_operator_names_it_and_no_actor_whatever_its_path() {
    let operator = Via::cli("ops").unwrap_or_else(|e| panic!("{e}"));
    for path in ["api", "action", "job"] {
        let a = UserAudits::new(Some(4))
            .for_operator(Some(&operator))
            .via(path);
        let who = a.who().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(who, (None, operator.clone()), "{path}");
    }
    // Without one, the calling user and the path.
    let a = UserAudits::new(Some(4)).for_operator(None).via("action");
    let who = a.who().unwrap_or_else(|e| panic!("{e}"));
    let action = Via::named("action").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(who, (Some(4), action));
    // The writer's next records keep the operator (`Writer::audits` makes them the same way).
    let mut a = UserAudits::new(Some(0)).for_operator(Some(&operator));
    a.created("base:user", 1, true, &[1]);
    assert_eq!(
        a.appends(T, BodyLimit::default()).map(|v| v.len()).ok(),
        Some(1)
    );
}
