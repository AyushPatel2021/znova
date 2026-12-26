//! The attach guard's checks, built without a database: grouping, the refusal's pointer, the kept
//! file and the cutoff.

use std::time::{Duration, SystemTime};

use zn_sql::query::{Cond, Probe, TenantId, Verdict};
use zn_sql::{DbError, render};

use super::*;
use crate::records::demo;

const T: TenantId = TenantId(4);
const DAY: Duration = Duration::from_hours(24);

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn attach<'a>(field: &'a Field, pointer: &str, id: i64) -> Attach<'a> {
    Attach {
        field,
        pointer: pointer.to_owned(),
        id,
    }
}

#[test]
fn nothing_to_attach_builds_no_guard_and_no_user_is_refused_before_any_statement() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no demo:item");
    };
    let Some(file) = item.field("attachment") else {
        panic!("no attachment");
    };
    let none = Attaching::new(T, Some(3), (DAY, at(10 * 86_400)), &[(item, &[])], None);
    assert!(matches!(none, Ok(None)));
    let one = [attach(file, "/values/attachment", 9)];
    let e = Attaching::new(T, None, (DAY, at(10 * 86_400)), &[(item, &one)], None).err();
    assert_eq!(
        e.map(|e| (e.status, e.code, e.pointer)),
        Some((
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-F246",
            Some("/values/attachment".to_owned())
        ))
    );
}

#[test]
fn one_check_per_model_and_field_lists_every_id_and_the_verdict_points_at_the_first_named() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no demo:item");
    };
    let Some(file) = item.field("attachment") else {
        panic!("no attachment");
    };
    let parent = [attach(file, "/values/attachment", 9)];
    let more = [
        attach(file, "/values/lines/0/attachment", 11),
        attach(file, "/values/lines/1/attachment", 12),
    ];
    let a = Attaching::new(
        T,
        Some(3),
        (DAY, at(10 * 86_400)),
        &[(item, &parent), (item, &more)],
        None,
    );
    let Ok(Some(a)) = a else {
        panic!("no guard");
    };
    assert_eq!(a.guard().tenant, T);
    let [check] = a.guard().checks.as_slice() else {
        panic!("{:?}", a.guard().checks);
    };
    assert_eq!((check.verdict, check.op), (Verdict::Reference, 0));
    let Probe::Absent { from, ids, ok } = &check.rows else {
        panic!("{:?}", check.rows);
    };
    assert_eq!(from.table.as_str(), "zn_file");
    assert_eq!(ids, &[9, 11, 12]);
    assert!(!matches!(ok, Cond::Or(_)), "a create keeps nothing: {ok:?}");
    let pointer = |ids: Vec<i64>, op: u32| {
        a.answer(&DbError::Verdict {
            verdict: Verdict::Reference,
            op,
            ids,
        })
        .and_then(|e| e.pointer)
    };
    assert_eq!(
        pointer(vec![12, 11], 0).as_deref(),
        Some("/values/lines/0/attachment")
    );
    assert_eq!(
        pointer(vec![12], 0).as_deref(),
        Some("/values/lines/1/attachment")
    );
    // A verdict naming no listed id still answers at the check's first value.
    assert_eq!(pointer(vec![77], 0).as_deref(), Some("/values/attachment"));
    // Another op, another verdict or another error is not this guard's.
    assert_eq!(pointer(vec![9], 1), None);
    let missing = DbError::Verdict {
        verdict: Verdict::Missing,
        op: 0,
        ids: vec![9],
    };
    assert!(a.answer(&missing).is_none());
    assert!(a.answer(&DbError::Decode("x".into())).is_none());
}

#[test]
fn the_probe_names_model_field_uploader_and_cutoff_and_an_update_keeps_its_own_file() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no demo:item");
    };
    let Some(file) = item.field("attachment") else {
        panic!("no attachment");
    };
    let one = [attach(file, "/values/attachment", 9)];
    let keep = Keep {
        model: item,
        rows: Cond::True,
        id: 21,
    };
    let built = Attaching::new(
        T,
        Some(3),
        (DAY, at(10 * 86_400)),
        &[(item, &one)],
        Some(&keep),
    );
    let Ok(Some(a)) = built else {
        panic!("no guard");
    };
    let st = render::guard(a.guard()).unwrap_or_else(|e| panic!("{e}"));
    let sql = &st.sql;
    for part in [
        "FROM \"zn_file\" AS \"zn_f\"",
        "\"zn_f\".\"model\" = ",
        "\"zn_f\".\"field\" = ",
        "\"zn_f\".\"created_by\" = ",
        "\"zn_f\".\"created_at\" > ",
        "EXISTS (SELECT 1 FROM \"demo_item\"",
        ".\"attachment__file\" = \"zn_f\".\"id\"",
        "'ZNV04'",
    ] {
        assert!(sql.contains(part), "{part} in {sql}");
    }
    let texts: Vec<String> = st
        .params
        .iter()
        .filter_map(|p| match p {
            Some(Value::Text(t) | Value::Timestamp(t)) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"demo:item".to_owned()), "{texts:?}");
    assert!(texts.contains(&field_key(file)), "{texts:?}");
    // Nine days after the epoch: ten days less the grace of one.
    assert!(
        texts.iter().any(|t| t.starts_with("1970-01-10T00:00:00")),
        "{texts:?}"
    );
    assert!(st.params.contains(&Some(Value::Int(3))), "the uploader");
    assert!(st.params.contains(&Some(Value::Int(21))), "the kept record");
}

#[test]
fn the_grace_is_the_settings_or_the_default_without_a_store() {
    assert_eq!(grace(None), DAY);
}
