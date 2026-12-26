//! The requeue's checks without a database: the page setting, the body check, the principal and the
//! codes. The pages themselves are proved against Postgres in `tests/requeue.rs`.

use super::*;

fn vars(value: Option<&str>) -> impl Fn(&str) -> Option<String> {
    let value = value.map(str::to_owned);
    move |name| (name == REQUEUE_PAGE_VAR).then(|| value.clone()).flatten()
}

#[test]
fn the_page_setting_holds_its_range_and_refuses_one_past_each_end() {
    assert_eq!(RequeuePage::from_vars(vars(None)), Ok(RequeuePage::DEFAULT));
    assert_eq!(RequeuePage::DEFAULT.get(), 500);
    assert_eq!(RequeuePage::default(), RequeuePage::DEFAULT);
    for rows in [MIN_REQUEUE_PAGE, MAX_REQUEUE_PAGE] {
        let text = rows.to_string();
        assert_eq!(
            RequeuePage::from_vars(vars(Some(&text))).map(RequeuePage::get),
            Ok(rows)
        );
    }
    for bad in ["0", "1001", "-1", "ten", ""] {
        let refused = RequeuePage::from_vars(vars(Some(bad)));
        assert_eq!(
            refused.as_ref().map(|_| ()).map_err(RequeueError::code),
            Err("ZN-J844"),
            "{bad}"
        );
        assert!(
            refused.is_err_and(|e| e.to_string().starts_with(
                "ZN-J844: ZN_JOBS_REQUEUE_PAGE must be a whole number between 1 and 1000"
            )),
            "{bad}"
        );
    }
    let long = "9".repeat(80);
    assert_eq!(
        RequeuePage::from_vars(vars(Some(&long))),
        Err(RequeueError::Page("9".repeat(32)))
    );
}

#[test]
fn the_largest_record_of_a_page_must_fit_the_body_limit() {
    let via = Via::cli("ops on host").map_err(|e| e.to_string());
    let Ok(via) = via else { panic!("via") };
    let kind = RequeueScope::Kind("sales:sync".into());
    let largest = RequeuePage::new(MAX_REQUEUE_PAGE).map_err(|e| e.to_string());
    let Ok(largest) = largest else { panic!("page") };
    assert_eq!(
        requeue_body(&via, &kind, largest, BodyLimit::DEFAULT),
        Ok(())
    );
    assert_eq!(
        requeue_body(&via, &RequeueScope::Id(1), largest, BodyLimit::DEFAULT),
        Ok(())
    );
    let small = BodyLimit::new(1024).map_err(|e| e.to_string());
    let Ok(small) = small else { panic!("limit") };
    let refused = requeue_body(&via, &kind, largest, small);
    assert!(
        matches!(refused, Err(RequeueError::Body { limit: 1024, page: 1000, bytes }) if bytes > 1024),
        "{refused:?}"
    );
    assert!(refused.is_err_and(
        |e| e.code() == "ZN-J844" && e.to_string().contains("ZN_AUDIT_BODY_BYTES (1024)")
    ));
    let long = RequeueScope::Kind("k".repeat(SUBJECT_CHARS_MAX as usize + 1));
    assert!(
        requeue_body(&via, &long, largest, BodyLimit::DEFAULT)
            .is_err_and(|e| e.code().starts_with("ZN-A"))
    );
}

#[test]
fn a_row_names_its_principal_as_the_worker_reads_it() {
    let row = |user: Option<i64>, role: Option<&str>| Picked {
        id: 1,
        kind: "k".into(),
        run_as_user: user,
        run_as_role: role.map(str::to_owned),
    };
    assert_eq!(run_as(&row(None, None)), Ok(RunAs::Framework));
    assert_eq!(run_as(&row(Some(3), None)), Ok(RunAs::User(3)));
    assert_eq!(run_as(&row(None, Some("r"))), Ok(RunAs::Role("r".into())));
    assert!(run_as(&row(Some(3), Some("r"))).is_err());
}

#[test]
fn a_try_is_repeated_on_a_lock_wait_or_a_deadlock_only() {
    let query = |state: &str| DbError::Query {
        sqlstate: Some(state.to_owned()),
        constraint: None,
        message: "x".into(),
    };
    for state in ["55P03", "40P01"] {
        assert!(matches!(Try::of(query(state), 4), Try::Again(_)), "{state}");
    }
    assert!(matches!(
        Try::of(query("23505"), 4),
        Try::Stop(RequeueError::Database(_))
    ));
    let guard = DbError::Verdict {
        verdict: zn_sql::query::Verdict::from_sqlstate("ZNV01", 0)
            .unwrap_or_else(|| panic!("ZNV01 is a verdict")),
        op: 0,
        ids: vec![2],
    };
    assert!(matches!(
        Try::of(guard, 4),
        Try::Stop(RequeueError::Count { after: 4 })
    ));
    // Another verdict is no count of the requeue's guard.
    let other = DbError::Verdict {
        verdict: zn_sql::query::Verdict::Version,
        op: 0,
        ids: vec![2],
    };
    assert!(matches!(
        Try::of(other, 4),
        Try::Stop(RequeueError::Database(_))
    ));
}

#[test]
fn every_refusal_carries_its_code_and_never_a_payload() {
    let all = [
        (RequeueError::Missing(9), "ZN-J840"),
        (RequeueError::NoHandler("sales:sync".into()), "ZN-J841"),
        (
            RequeueError::Shape {
                id: 9,
                why: "kind runs as a role".into(),
            },
            "ZN-J842",
        ),
        (
            RequeueError::Locked {
                after: 40,
                tries: 4,
                error: DbError::Query {
                    sqlstate: Some("55P03".into()),
                    constraint: None,
                    message: "lock".into(),
                },
            },
            "ZN-J843",
        ),
        (RequeueError::Page("0".into()), "ZN-J844"),
        (
            RequeueError::Body {
                bytes: 2000,
                limit: 1024,
                page: 1000,
            },
            "ZN-J844",
        ),
        (RequeueError::Count { after: 40 }, "ZN-J845"),
        (
            RequeueError::Database(DbError::Decode("x".into())),
            "ZN-J701",
        ),
    ];
    for (e, c) in &all {
        assert_eq!(e.code(), *c);
        assert!(e.to_string().starts_with(&format!("{c}: ")), "{e}");
    }
    assert!(all[3].0.to_string().ends_with("run again with --after 40"));
    assert!(std::error::Error::source(&all[3].0).is_some());
    assert!(std::error::Error::source(&all[0].0).is_none());
}
