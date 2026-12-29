use super::*;

#[test]
fn a_scheduled_run_takes_every_part_and_a_follow_up_its_own() {
    assert_eq!(sweep_parts(&json!({})), SWEEP_PARTS.to_vec());
    assert_eq!(
        SWEEP_PARTS.last(),
        Some(&SWEEP_CASCADE),
        "the cascade part runs last"
    );
    assert_eq!(
        sweep_parts(&json!({ PARTS_KEY: ["keys", "sessions"] })),
        [SWEEP_SESSIONS, SWEEP_KEYS],
        "in run order"
    );
    assert_eq!(
        sweep_parts(&json!({ PARTS_KEY: ["jobs", "later_part", 7] })),
        [SWEEP_JOBS],
        "names this release does not know are left out"
    );
    assert_eq!(
        sweep_parts(&json!({ PARTS_KEY: "jobs" })),
        Vec::<&str>::new()
    );
    assert_eq!(sweep_parts(&json!({ PARTS_KEY: [] })), Vec::<&str>::new());
    // A follow-up of the earlier form: request keys alone.
    assert_eq!(
        sweep_parts(&json!({ LEGACY_KEYS_ONLY: true })),
        [SWEEP_KEYS]
    );
    assert_eq!(
        sweep_parts(&json!({ LEGACY_KEYS_ONLY: false })),
        SWEEP_PARTS.to_vec()
    );
}

#[test]
fn full_pages_are_counted_apart_from_deleted_rows() {
    let mut swept = Swept::default();
    // Full is the caller's word: a full page may delete fewer rows than it read.
    swept.page(SWEEP_SESSIONS, 2, true);
    swept.page(SWEEP_FAILURES, 1, false);
    swept.page(SWEEP_JOBS, 0, false);
    swept.page(SWEEP_KEYS, 5, true);
    swept.page(SWEEP_CASCADE, 3, false);
    assert_eq!(swept.full(), [SWEEP_SESSIONS, SWEEP_KEYS]);
    assert_eq!(
        SWEEP_PARTS.map(|p| swept.deleted(p)),
        [2, 1, 0, 5, 3],
        "rows per part"
    );
    assert_eq!(Swept::default().deleted(SWEEP_JOBS), 0);
    assert_eq!(Swept::default().full(), Vec::<&str>::new());
    assert_eq!(follow_up_key(42), "zn.sweep:more:42");
}

#[test]
fn the_sweep_settings_are_checked_at_their_limits() {
    let with = |keep_done: Duration, keep_dead: Duration, page: u32| {
        check_sweep(&SweepConfig {
            keep_done,
            keep_dead,
            page,
        })
        .map_err(|e| e.to_string())
    };
    assert_eq!(check_sweep(&SweepConfig::default()), Ok(()));
    assert_eq!(with(MIN_KEEP, MIN_KEEP, MIN_SWEEP_PAGE), Ok(()));
    assert_eq!(with(MAX_KEEP, MAX_KEEP, MAX_SWEEP_PAGE), Ok(()));
    let under = Duration::from_secs(24 * 3600 - 1);
    for (done, dead, page, wanted) in [
        (
            under,
            KEEP_DEAD,
            SWEEP_PAGE,
            "ZN-J721: ZN_JOBS_KEEP_DONE_H must be between 24 and 8760, not 23",
        ),
        (
            MAX_KEEP + Duration::from_hours(1),
            KEEP_DEAD,
            SWEEP_PAGE,
            "ZN-J721: ZN_JOBS_KEEP_DONE_H must be between 24 and 8760, not 8761",
        ),
        (
            KEEP_DONE,
            under,
            SWEEP_PAGE,
            "ZN-J721: ZN_JOBS_KEEP_DEAD_H must be between 24 and 8760, not 23",
        ),
        (
            KEEP_DONE,
            MAX_KEEP + Duration::from_hours(1),
            SWEEP_PAGE,
            "ZN-J721: ZN_JOBS_KEEP_DEAD_H must be between 24 and 8760, not 8761",
        ),
        (
            KEEP_DONE,
            KEEP_DEAD,
            MIN_SWEEP_PAGE - 1,
            "ZN-J721: ZN_JOBS_SWEEP_PAGE must be between 100 and 10000, not 99",
        ),
        (
            KEEP_DONE,
            KEEP_DEAD,
            MAX_SWEEP_PAGE + 1,
            "ZN-J721: ZN_JOBS_SWEEP_PAGE must be between 100 and 10000, not 10001",
        ),
    ] {
        assert_eq!(with(done, dead, page), Err(wanted.to_owned()));
    }
}
