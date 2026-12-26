//! The read's pure parts: the cursor, the statement's fragments and parameters, and a page's
//! decoding. The statement itself is proved against Postgres in `tests/audit.rs`.

use serde_json::json;

use super::*;

const T: TenantId = TenantId(4);

fn ts(s: &str) -> Value {
    Value::Timestamp(s.to_owned())
}

#[test]
fn a_cursor_reads_back_as_written_and_nothing_else_reads() {
    let after = After {
        micros: 1_766_000_000_123_456,
        seq: 42,
    };
    assert_eq!(after.text(), "1766000000123456.42");
    assert_eq!(After::parse(&after.text()), Some(after));
    let before_epoch = After { micros: -5, seq: 1 };
    assert_eq!(After::parse(&before_epoch.text()), Some(before_epoch));
    for bad in [
        "",
        ".",
        "1.",
        ".1",
        "1",
        "1.0",
        "1.-2",
        "a.1",
        "1.b",
        "1.2.3",
        "+1.2",
        "1. 2",
        "1.2 ",
        "99999999999999999999.1",
        "1.99999999999999999999",
        "--1.2",
    ] {
        assert_eq!(After::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn a_page_without_filters_binds_the_tenant_the_page_and_the_budget() {
    let st = page_statement(T, &Filter::default(), None, 81, 4096, None);
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(4)),
            Some(Value::Int(81)),
            Some(Value::Int(4096))
        ]
    );
    assert!(st.sql.contains("a.tenant_id = $1::int8"), "{}", st.sql);
    assert!(st.sql.contains("LIMIT $2::int8"), "{}", st.sql);
    assert!(st.sql.contains("w.run <= $3::int8"), "{}", st.sql);
    assert!(st.sql.contains("SELECT NULL::int8"), "{}", st.sql);
    for absent in [
        "AND a.kind",
        "AND a.actor",
        "AND a.subject",
        "AND a.at >=",
        "AND a.at <",
        "AND (a.at, a.seq) <",
    ] {
        assert!(!st.sql.contains(absent), "{absent}: {}", st.sql);
    }
    assert!(
        st.sql.contains("ORDER BY a.at DESC, a.seq DESC"),
        "{}",
        st.sql
    );
}

#[test]
fn each_filter_is_its_own_fragment_and_parameter_in_count_and_page() {
    let filter = Filter {
        kind: Some(Kind::UserRoles),
        actor: Some(7),
        subject: Some("users:user/9".to_owned()),
        from: Some("2026-01-01T00:00:00Z".to_owned()),
        to: Some("2026-02-01T00:00:00Z".to_owned()),
    };
    let after = After { micros: 10, seq: 3 };
    let st = page_statement(T, &filter, Some(after), 11, 1000, Some(50));
    let filters = [
        Some(Value::Text("user.roles".to_owned())),
        Some(Value::Int(7)),
        Some(Value::Text("users:user/9".to_owned())),
        Some(ts("2026-01-01T00:00:00Z")),
        Some(ts("2026-02-01T00:00:00Z")),
    ];
    let mut want = vec![Some(Value::Int(4))];
    want.extend(filters.iter().cloned());
    want.push(Some(Value::Int(51)));
    want.extend(filters.iter().cloned());
    want.extend([
        Some(Value::Int(10)),
        Some(Value::Int(3)),
        Some(Value::Int(11)),
        Some(Value::Int(1000)),
    ]);
    assert_eq!(st.params, want);
    for part in [
        "a.kind = $2::text",
        "a.actor = $3::int8",
        "a.subject = $4::text",
        "a.at >= $5::timestamptz",
        "a.at < $6::timestamptz",
        "LIMIT $7::int8) AS x",
        "a.kind = $8::text",
        "a.at < $12::timestamptz",
        "(a.at, a.seq) < ('epoch'::timestamptz + $13::int8 * interval '1 microsecond', $14::int8)",
        "a.at <= 'epoch'::timestamptz + $13::int8 * interval '1 microsecond' AND (a.at",
        "LIMIT $15::int8) AS p",
        "w.run <= $16::int8",
    ] {
        assert!(st.sql.contains(part), "{part}: {}", st.sql);
    }
}

#[test]
fn a_count_is_capped_one_past_or_exact() {
    let filter = Filter {
        actor: Some(2),
        ..Filter::default()
    };
    let capped = count_statement(T, &filter, Some(10_000));
    assert_eq!(
        capped.params,
        vec![
            Some(Value::Int(4)),
            Some(Value::Int(2)),
            Some(Value::Int(10_001))
        ]
    );
    assert!(capped.sql.contains("LIMIT $3::int8"), "{}", capped.sql);
    let exact = count_statement(T, &filter, None);
    assert_eq!(exact.params, vec![Some(Value::Int(4)), Some(Value::Int(2))]);
    assert!(!exact.sql.contains("LIMIT"), "{}", exact.sql);
}

fn row(seq: i64, read: i64, detail: Option<Json>) -> Row {
    vec![
        Some(Value::Int(3)),
        Some(Value::Int(1000 + seq)),
        Some(Value::Int(seq)),
        Some(ts("2026-03-01T00:00:00Z")),
        Some(Value::Text("user.disable".to_owned())),
        Some(Value::Int(7)),
        Some(Value::Text("api".to_owned())),
        None,
        detail.map(Value::Json),
        Some(Value::Int(read)),
    ]
}

fn empty(count: Option<i64>) -> Row {
    let mut r = vec![count.map(Value::Int)];
    r.extend(std::iter::repeat_n(None, 9));
    r
}

#[test]
fn an_empty_page_carries_its_count_and_no_records() {
    let page = decode_page(&[empty(Some(0))], 5, Some(10)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        page,
        Page {
            records: vec![],
            more: false,
            count: Some(Counted {
                n: 0,
                capped: false
            }),
            ..Page::default()
        }
    );
    let page = decode_page(&[empty(None)], 5, None).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(page, Page::default());
    assert!(decode_page(&[], 5, Some(10)).is_err());
}

#[test]
fn the_row_past_the_page_says_more_and_is_left_out() {
    let rows = [
        row(9, 3, Some(json!({"a": 1}))),
        row(8, 3, None),
        row(7, 3, None),
    ];
    let page = decode_page(&rows, 2, None).unwrap_or_else(|e| panic!("{e}"));
    assert!(page.more);
    assert_eq!(page.records.len(), 2);
    let first = &page.records[0];
    assert_eq!(
        (
            first.seq,
            first.actor,
            first.via.as_str(),
            first.subject.as_deref()
        ),
        (9, Some(7), "api", None)
    );
    assert_eq!(first.detail, Some(json!({"a": 1})));
    assert_eq!(
        first.after,
        After {
            micros: 1009,
            seq: 9
        }
    );
    assert_eq!(page.records[1].detail, None);
    // A whole page with nothing after it.
    let page = decode_page(&rows[..2], 2, None).unwrap_or_else(|e| panic!("{e}"));
    assert!(page.more, "the statement read 3 rows");
    let rows = [row(9, 2, None), row(8, 2, None)];
    let page = decode_page(&rows, 2, None).unwrap_or_else(|e| panic!("{e}"));
    assert!(!page.more);
}

#[test]
fn rows_cut_by_the_answer_budget_say_more() {
    // The statement read 4 rows but kept 1: the rest passed the byte budget.
    let page = decode_page(&[row(9, 4, None)], 10, None).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(page.records.len(), 1);
    assert!(page.more);
}

#[test]
fn a_count_past_its_cap_is_capped() {
    let mut r = row(9, 1, None);
    r[0] = Some(Value::Int(11));
    let page = decode_page(&[r], 10, Some(10)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        page.count,
        Some(Counted {
            n: 10,
            capped: true
        })
    );
}

#[test]
fn another_shape_is_an_error() {
    let mut wrong = row(9, 1, None);
    wrong[5] = Some(Value::Text("7".to_owned()));
    assert!(decode_page(&[wrong], 10, None).is_err());
    let mut short = row(9, 1, None);
    short.pop();
    assert!(decode_page(&[short], 10, None).is_err());
    let mut subject = row(9, 1, None);
    subject[7] = Some(Value::Int(1));
    assert!(decode_page(&[subject], 10, None).is_err());
    let mut detail = row(9, 1, None);
    detail[8] = Some(Value::Text("x".to_owned()));
    assert!(decode_page(&[detail], 10, None).is_err());
    assert!(counted(Some(&Some(Value::Text("1".to_owned()))), 5).is_err());
    assert!(counted(None, 5).is_err());
}

#[test]
fn bounds_outside_one_to_the_renderer_limit_are_refused() {
    assert!(bound("x", 1).is_ok());
    assert!(bound("x", MAX_LIMIT).is_ok());
    for bad in [0, MAX_LIMIT + 1] {
        let e = bound("x", bad).err().map(|e| e.code());
        assert_eq!(e, Some("ZN-S390"), "{bad}");
    }
}

#[test]
fn a_cursor_time_is_taken_from_year_1_to_year_9999_only() {
    for micros in [MIN_MICROS, MIN_MICROS + 1, 0, MAX_MICROS - 1, MAX_MICROS] {
        let after = After { micros, seq: 1 };
        assert_eq!(After::parse(&after.text()), Some(after), "{micros}");
    }
    for micros in [MIN_MICROS - 1, MAX_MICROS + 1, i64::MIN, i64::MAX] {
        let text = format!("{micros}.1");
        assert_eq!(After::parse(&text), None, "{text}");
    }
    // The edges are the first and the last microsecond of those years.
    assert_eq!(MIN_MICROS, -62_135_596_800 * 1_000_000);
    assert_eq!(MAX_MICROS, 253_402_300_800 * 1_000_000 - 1);
    assert_eq!(
        After::parse(&format!("1.{}", i64::MAX)).map(|a| a.seq),
        Some(i64::MAX)
    );
}
