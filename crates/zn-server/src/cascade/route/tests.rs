use serde_json::json;
use zn_sql::cascade::{Ahead, JobState, JobStatus};

use super::{BEHIND_ANOTHER, answer, job_id};

fn status(ahead: Option<Ahead>, code: Option<&str>) -> JobStatus {
    JobStatus {
        state: JobState::Fencing,
        deleted: 0,
        code: code.map(str::to_owned),
        cursor: None,
        ahead,
    }
}

fn ahead(mine: bool, live: bool) -> Ahead {
    Ahead {
        id: mine.then_some(41),
        state: mine.then_some(JobState::Checking),
        code: mine.then(|| "ZN-J732".to_owned()),
        mine,
        live,
    }
}

#[test]
fn job_ids_are_positive_numbers() {
    assert_eq!(job_id("12"), Some(12));
    for bad in ["0", "-1", "x", "", "1.5", "99999999999999999999", " 1"] {
        assert_eq!(job_id(bad), None, "{bad:?}");
    }
}

#[test]
fn a_job_alone_reads_its_kind_state_and_count() {
    let mut s = status(None, None);
    s.state = JobState::Walking;
    s.deleted = 3;
    assert_eq!(
        answer(&s),
        json!({ "kind": "delete", "state": "walking", "done": 3 })
    );
    assert_eq!(
        answer(&status(None, Some("ZN-H422"))),
        json!({ "kind": "delete", "state": "fencing", "done": 0, "code": "ZN-H422" })
    );
}

#[test]
fn a_job_ahead_of_the_callers_own_is_named() {
    assert_eq!(
        answer(&status(Some(ahead(true, true)), None))["waiting"],
        json!({ "job": 41, "state": "checking", "code": "ZN-J732" })
    );
    let mut quiet = ahead(true, true);
    quiet.code = None;
    assert_eq!(
        answer(&status(Some(quiet), None))["waiting"],
        json!({ "job": 41, "state": "checking" })
    );
}

#[test]
fn another_users_job_ahead_is_named_by_nothing() {
    let waiting = answer(&status(Some(ahead(false, true)), None))["waiting"].clone();
    assert_eq!(waiting, json!({ "detail": BEHIND_ANOTHER }));
    // Even a row that carried the other job's id (the statement leaves it out) names nothing.
    let mut leaked = ahead(false, true);
    leaked.id = Some(41);
    leaked.state = Some(JobState::Checking);
    assert_eq!(
        answer(&status(Some(leaked), None))["waiting"],
        json!({ "detail": BEHIND_ANOTHER })
    );
}

#[test]
fn a_stale_mark_reads_retrying_for_anyone() {
    for mine in [true, false] {
        assert_eq!(
            answer(&status(Some(ahead(mine, false)), None))["waiting"],
            json!({ "retrying": true })
        );
    }
}
