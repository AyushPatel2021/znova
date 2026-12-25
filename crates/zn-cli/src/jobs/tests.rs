use zn_jobs::{Left, Requeued};
use zn_sql::queue::RequeueScope;

use super::*;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.to_owned()).collect()
}

fn page(taken: &[i64], left: &[i64], more: bool, record: Option<i64>) -> Requeued {
    Requeued {
        taken: taken.to_vec(),
        left: left
            .iter()
            .map(|&id| Left {
                id,
                code: "ZN-J842",
                why: "kind \"zn.sweep\" is framework work\nand runs as the framework only".into(),
            })
            .collect(),
        last: taken.iter().chain(left).max().copied(),
        more,
        record,
        kind: Some("zn.sweep".into()),
        retries: 0,
    }
}

#[test]
fn the_arguments_name_one_job_or_one_kind() -> Result<(), CliError> {
    let r = parse_requeue(&strings(&["Example.TEST", "--id", "7"]))?;
    assert_eq!(r.host, "example.test");
    assert_eq!(r.scope, RequeueScope::Id(7));
    assert_eq!((r.after, r.dry_run, r.json), (0, false, false));
    let r = parse_requeue(&strings(&[
        "example.test",
        "--kind",
        "zn.sweep",
        "--after",
        "41",
        "--dry-run",
        "--json",
    ]))?;
    assert_eq!(r.scope, RequeueScope::Kind("zn.sweep".into()));
    assert_eq!((r.after, r.dry_run, r.json), (41, true, true));
    Ok(())
}

#[test]
fn bad_arguments_are_usage_errors_naming_the_problem() {
    let cases: [(&[&str], &str, &str); 10] = [
        (&[], "ZN-C701", "needs the tenant's host"),
        (&["h.test"], "ZN-C701", "exactly one of --id"),
        (
            &["h.test", "--id", "1", "--kind", "k"],
            "ZN-C701",
            "exactly one of --id",
        ),
        (
            &["h.test", "--id", "1", "--after", "3"],
            "ZN-C701",
            "--after goes with --kind",
        ),
        (&["h.test", "--id", "0"], "ZN-C701", "at least 1"),
        (&["h.test", "--id", "x"], "ZN-C701", "not \"x\""),
        (
            &["h.test", "--kind", "k", "--after", "-1"],
            "ZN-C701",
            "at least 0",
        ),
        (&["h.test", "--kind", " "], "ZN-C701", "needs a job kind"),
        (&["h.test", "--kind", "a\u{202e}b"], "ZN-C711", "U+202E"),
        (
            &["not a host", "--id", "1"],
            "ZN-C707",
            "is not a host name",
        ),
    ];
    for (args, code, text) in cases {
        match parse_requeue(&strings(args)) {
            Err(e) => {
                assert_eq!(e.code(), code, "{args:?}: {e}");
                assert!(e.to_string().contains(text), "{args:?}: {e}");
            }
            Ok(r) => panic!("{args:?} parsed as {r:?}"),
        }
    }
}

#[test]
fn a_page_line_names_its_counts_its_cursor_and_its_record() -> Result<(), CliError> {
    let mut out = Vec::new();
    write_page(&mut out, 1, &page(&[3, 5, 9], &[7], true, Some(12)), false)?;
    write_page(&mut out, 2, &page(&[], &[], false, None), false)?;
    write_page(&mut out, 3, &page(&[11], &[], false, None), true)?;
    let mut retried = page(&[1], &[], false, Some(4));
    retried.retries = 2;
    write_page(&mut out, 4, &retried, false)?;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(
        text,
        "page 1: requeued 3 (ids 3..9), left 1, next --after 9, audit record 12\n\
         \x20 job 7 left dead: ZN-J842: kind \"zn.sweep\" is framework work\\u{a}and runs as the \
         framework only\n\
         page 2: requeued 0, left 0, last page, no audit record\n\
         page 3: would requeue 1 (ids 11..11), left 0, last page, dry run: nothing changed\n\
         page 4: requeued 1 (ids 1..1), left 0, last page, audit record 4, after 2 retries\n"
    );
    Ok(())
}

#[test]
fn a_json_page_is_the_route_answer() {
    let a = answer(&page(&[3, 5], &[7], true, Some(12)));
    assert_eq!(
        a,
        json!({
            "taken": [3, 5],
            "left": [{"id": 7, "code": "ZN-J842",
                      "why": "kind \"zn.sweep\" is framework work\nand runs as the framework only"}],
            "next": 7,
            "more": true,
            "record": 12,
            "kind": "zn.sweep",
            "retries": 0,
        })
    );
    let a = answer(&page(&[], &[], false, None));
    assert_eq!(a["next"], Value::Null);
    assert_eq!(a["record"], Value::Null);
}

#[test]
fn a_requeue_error_keeps_its_own_code() {
    let e = CliError::from(zn_jobs::RequeueError::Missing(4));
    assert_eq!((e.code(), e.status()), ("ZN-J840", 1));
    assert!(e.to_string().starts_with("ZN-J840: no dead job 4"), "{e}");
}
