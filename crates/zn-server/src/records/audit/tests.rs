//! The audit read's pure parts: the filter and cursor a body gives, the right's rule and a
//! record's answer. The routes are proved against Postgres in `tests/audit.rs`.

use serde_json::json;
use zn_sql::Ident;
use zn_sql::audit::Kind;
use zn_sql::query::{CmpOp, Col, Value};

use super::*;

fn map(v: &Json) -> &Map<String, Json> {
    v.as_object().unwrap_or_else(|| panic!("an object: {v}"))
}

fn refusal(body: &Json) -> (String, Option<String>) {
    match filter(map(body)).and_then(|_| after(map(body))) {
        Ok(_) => panic!("{body} was taken"),
        Err(e) => (e.code.to_owned(), e.pointer),
    }
}

#[test]
fn a_full_filter_reads_each_part() {
    let body = json!({
        "kind": "user.roles",
        "actor": 7,
        "subject": "users:user/9",
        "from": "2026-01-01T00:00:00Z",
        "to": "2026-02-01T00:00:00.5+05:30",
    });
    let f = filter(map(&body)).unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        f,
        Filter {
            kind: Some(Kind::UserRoles),
            actor: Some(7),
            subject: Some("users:user/9".to_owned()),
            from: Some("2026-01-01T00:00:00Z".to_owned()),
            to: Some("2026-02-01T00:00:00.5+05:30".to_owned()),
        }
    );
    let none = json!({"kind": null, "actor": null, "subject": null, "from": null, "to": null});
    assert_eq!(filter(map(&none)).ok(), Some(Filter::default()));
    assert_eq!(filter(map(&json!({}))).ok(), Some(Filter::default()));
}

#[test]
fn every_kind_is_taken_by_its_name() {
    for k in KINDS {
        let body = json!({ "kind": k.as_str() });
        assert_eq!(filter(map(&body)).ok().and_then(|f| f.kind), Some(k));
    }
}

#[test]
fn a_value_the_read_does_not_take_is_refused_at_its_pointer() {
    let long = "x".repeat(usize::try_from(SUBJECT_CHARS_MAX).unwrap_or(0) + 1);
    let cases = [
        (json!({"kind": "user.made"}), "/kind"),
        (json!({"kind": 3}), "/kind"),
        (json!({"actor": 0}), "/actor"),
        (json!({"actor": -1}), "/actor"),
        (json!({"actor": "7"}), "/actor"),
        (json!({"actor": 1.5}), "/actor"),
        (json!({"subject": ""}), "/subject"),
        (json!({"subject": long}), "/subject"),
        (json!({"subject": "a\u{0}b"}), "/subject"),
        (json!({"subject": 9}), "/subject"),
        (json!({"from": "2026-01-01"}), "/from"),
        (json!({"from": "2026-13-01T00:00:00Z"}), "/from"),
        (json!({"to": "yesterday"}), "/to"),
        (json!({"to": 0}), "/to"),
        (json!({"after": "1"}), "/after"),
        (json!({"after": 12}), "/after"),
        (json!({"after": "1.0"}), "/after"),
        (json!({"after": format!("1.{}", "1".repeat(70))}), "/after"),
    ];
    for (body, pointer) in cases {
        assert_eq!(
            refusal(&body),
            (AUDIT_SEARCH.to_owned(), Some(pointer.to_owned())),
            "{body}"
        );
    }
    let longest = "é".repeat(usize::try_from(SUBJECT_CHARS_MAX).unwrap_or(0));
    assert!(
        filter(map(&json!({ "subject": longest }))).is_ok(),
        "characters, not bytes"
    );
}

#[test]
fn a_cursor_a_page_answered_is_taken_back() {
    let a = After { micros: 5, seq: 2 };
    let body = json!({ "after": a.text() });
    assert_eq!(after(map(&body)).ok(), Some(Some(a)));
    assert_eq!(after(map(&json!({}))).ok(), Some(None));
}

#[test]
fn only_an_unnarrowed_update_right_reads_the_log() {
    assert!(administers(Some(&Cond::True)));
    assert!(!administers(None));
    assert!(!administers(Some(&Cond::False)));
    let narrowed = Cond::Cmp {
        col: Col {
            alias: Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
            column: Ident::new("id").unwrap_or_else(|e| panic!("{e}")),
        },
        op: CmpOp::Eq,
        value: Value::Int(3),
    };
    assert!(!administers(Some(&narrowed)));
}

#[test]
fn a_record_answers_its_columns_and_detail_never_a_hash() {
    let r = Record {
        seq: 4,
        at: "2026-03-01T00:00:00Z".to_owned(),
        kind: "user.disable".to_owned(),
        actor: None,
        via: "api".to_owned(),
        subject: Some("users:user/9".to_owned()),
        detail: Some(json!({"disabled": true})),
        after: After { micros: 1, seq: 4 },
    };
    assert_eq!(
        record(&r),
        json!({
            "seq": 4,
            "at": "2026-03-01T00:00:00Z",
            "kind": "user.disable",
            "actor": null,
            "via": "api",
            "subject": "users:user/9",
            "detail": {"disabled": true},
        })
    );
}
