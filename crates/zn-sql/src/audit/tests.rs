//! The audit log's pure parts: the canonical body bytes and their limits, the kinds, `via`, the
//! settings, the append's statement and its answers, a page's decoding, the anchor line and its
//! check, and the migration's ops in order. The SQL itself is proved against Postgres in
//! `tests/audit.rs`.

use std::fmt::Write as _;

use serde_json::{Map, Value as Json};

use super::verify::{Cursor, check_anchor, cutoff, decode_page, page_statement};
use super::*;
use crate::db::Answer;
use crate::query::{TenantId, Value};

const T: TenantId = TenantId(4);

fn role(name: &str) -> AppRole {
    AppRole::new(Ident::new(name).unwrap_or_else(|e| panic!("{e}")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn detail(pairs: &[(&str, Json)]) -> Map<String, Json> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap_or_else(|e| panic!("{e}"))
}

fn ok<T, E: std::fmt::Display>(r: Result<T, E>) -> T {
    r.unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn a_body_is_compact_json_with_sorted_keys_and_ascii_only() {
    let body = ok(Body::new(
        Kind::UserRoles,
        Some(12),
        ok(Via::named("maintain")),
        Some("user:12"),
        detail(&[
            ("zeta", Json::from(1)),
            ("alpha", Json::from("caf\u{e9} \u{1f600} \"q\" \\ \n\u{7f}")),
            ("nested", serde_json::json!({"b": [1, null, true], "a": {}})),
        ]),
    ));
    let bytes = body.bytes();
    assert!(bytes.iter().all(|b| (b' '..=b'~').contains(b)), "{bytes:?}");
    assert_eq!(
        text(&bytes),
        "{\"actor\":12,\"detail\":{\"alpha\":\"caf\\u00e9 \\ud83d\\ude00 \\\"q\\\" \\\\ \\n\\u007f\",\
         \"nested\":{\"a\":{},\"b\":[1,null,true]},\"zeta\":1},\"kind\":\"user.roles\",\
         \"subject\":\"user:12\",\"via\":\"maintain\"}"
    );
    // The escapes read back as the same text.
    let doc: Json = ok(serde_json::from_slice(&bytes));
    assert_eq!(
        doc["detail"]["alpha"],
        "caf\u{e9} \u{1f600} \"q\" \\ \n\u{7f}"
    );
    assert_eq!(body.kind(), Kind::UserRoles);
    // No actor and no subject are nulls, never left out.
    let bare = ok(Body::new(
        Kind::KeyRewrap,
        None,
        ok(Via::cli(" ops ")),
        None,
        Map::new(),
    ));
    assert_eq!(
        text(&bare.bytes()),
        "{\"actor\":null,\"detail\":{},\"kind\":\"key.rewrap\",\"subject\":null,\"via\":\"cli:ops\"}"
    );
}

#[test]
fn a_body_refuses_what_the_log_keeps_none_of() {
    let via = || ok(Via::cli("ops"));
    let code = |r: Result<Body, AuditError>| r.map(|_| ()).unwrap_err().code();
    assert_eq!(
        code(Body::new(
            Kind::UserCreate,
            Some(0),
            via(),
            None,
            Map::new()
        )),
        "ZN-A562"
    );
    assert_eq!(
        code(Body::new(
            Kind::UserCreate,
            Some(-3),
            via(),
            None,
            Map::new()
        )),
        "ZN-A562"
    );
    let long = "s".repeat(SUBJECT_CHARS_MAX as usize + 1);
    assert_eq!(
        code(Body::new(
            Kind::UserCreate,
            None,
            via(),
            Some(&long),
            Map::new()
        )),
        "ZN-A562"
    );
    let edge = "\u{e9}".repeat(SUBJECT_CHARS_MAX as usize);
    assert!(Body::new(Kind::UserCreate, None, via(), Some(&edge), Map::new()).is_ok());
    assert_eq!(
        code(Body::new(
            Kind::UserCreate,
            None,
            via(),
            Some("a\0"),
            Map::new()
        )),
        "ZN-A562"
    );
    for nul in [
        detail(&[("k", Json::from("a\0"))]),
        detail(&[("k\0", Json::from(1))]),
        detail(&[("k", serde_json::json!([["\u{0}"]]))]),
        detail(&[("k", serde_json::json!({"x\u{0}": 1}))]),
    ] {
        assert_eq!(
            code(Body::new(Kind::UserCreate, None, via(), None, nul)),
            "ZN-A562"
        );
    }
    assert!(
        Body::new(
            Kind::UserCreate,
            Some(1),
            via(),
            None,
            detail(&[("n", serde_json::json!([1.5, false, null]))])
        )
        .is_ok()
    );
}

#[test]
fn via_is_an_operator_or_a_framework_name_within_its_length() {
    assert_eq!(ok(Via::cli("  ops\t")).as_str(), "cli:ops");
    assert_eq!(Via::cli("   ").map(|_| ()).unwrap_err().code(), "ZN-A562");
    assert_eq!(Via::cli("a\0b").map(|_| ()).unwrap_err().code(), "ZN-A562");
    let fits = "o".repeat(VIA_CHARS_MAX as usize - 4);
    assert!(Via::cli(&fits).is_ok());
    let over = "o".repeat(VIA_CHARS_MAX as usize - 3);
    assert_eq!(Via::cli(&over).map(|_| ()).unwrap_err().code(), "ZN-A562");
    assert_eq!(
        ok(Via::named("maintain:retention_2")).as_str(),
        "maintain:retention_2"
    );
    for bad in ["", "Maintain", "a b", "a-b", "\u{e9}"] {
        assert_eq!(
            Via::named(bad).map(|_| ()).unwrap_err().code(),
            "ZN-A562",
            "{bad:?}"
        );
    }
}

#[test]
fn every_kind_is_a_framework_name_listed_once() {
    let names: Vec<&str> = KINDS.iter().map(|k| k.as_str()).collect();
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), KINDS.len());
    for (kind, name) in KINDS.iter().zip(&names) {
        assert_eq!(kind.to_string(), *name);
        assert!(name.len() <= KIND_CHARS_MAX as usize);
        // The writer's pattern: lowercase words with `_`, joined by dots.
        let words: Vec<&str> = name.split('.').collect();
        assert!(words.len() >= 2, "{name}");
        assert!(
            words
                .iter()
                .all(|w| w.starts_with(|c: char| c.is_ascii_lowercase())
                    && w.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')),
            "{name}"
        );
    }
}

#[test]
fn the_largest_hold_release_fits_the_default_limit() {
    // Every field at its longest, every character the widest escape (a pair of `\u` for each).
    let wide = "\u{1f600}";
    let text = wide.repeat(HOLD_RELEASE_TEXT_MAX);
    let name = wide.repeat(HOLD_RELEASE_NAME_MAX);
    let body = ok(Body::hold_release(&text, &name, &name, &text, &name));
    let bytes = body.bytes();
    assert!(
        bytes.len() <= BodyLimit::DEFAULT.get() as usize,
        "{}",
        bytes.len()
    );
    let doc: Json = ok(serde_json::from_slice(&bytes));
    assert_eq!(doc["kind"], "tenant.hold_release");
    assert_eq!(doc["subject"], "tenant");
    assert_eq!(doc["actor"], Json::Null);
    let keys: Vec<&String> = doc["detail"]
        .as_object()
        .map_or_else(Vec::new, |m| m.keys().collect());
    assert_eq!(keys, ["code", "held_at", "reason", "released_as"]);
    // One character more in any field is refused.
    let over = wide.repeat(HOLD_RELEASE_TEXT_MAX + 1);
    let long = wide.repeat(HOLD_RELEASE_NAME_MAX + 1);
    for refused in [
        Body::hold_release(&over, "c", "t", "r", "r"),
        Body::hold_release("o", "c", "t", &over, "r"),
        Body::hold_release("o", &long, "t", "r", "r"),
        Body::hold_release("o", "c", &long, "r", "r"),
        Body::hold_release("o", "c", "t", "r", &long),
    ] {
        assert_eq!(refused.map(|_| ()).unwrap_err().code(), "ZN-A562");
    }
}

#[test]
fn the_settings_take_their_range_and_refuse_the_rest() {
    let none = |_: &str| None;
    assert_eq!(ok(BodyLimit::from_vars(none)), BodyLimit::DEFAULT);
    assert_eq!(ok(BodyLimit::parse(" 1024 ")).get(), 1_024);
    assert_eq!(ok(BodyLimit::parse("1048576")).get(), 1_048_576);
    for bad in ["1023", "1048577", "", "16k", "-1", "99999999999999999999"] {
        assert_eq!(
            BodyLimit::parse(bad).unwrap_err().code(),
            "ZN-A560",
            "{bad:?}"
        );
    }
    let quoted = BodyLimit::parse(&"9".repeat(100)).unwrap_err().to_string();
    assert!(
        quoted.contains(&"9".repeat(32)) && !quoted.contains(&"9".repeat(33)),
        "{quoted}"
    );
    assert_eq!(BodyLimit::new(1_023).unwrap_err().code(), "ZN-A560");
    let set = |v: &'static str| move |name: &str| (name == BodyLimit::VAR).then(|| v.to_owned());
    assert_eq!(ok(BodyLimit::from_vars(set("2048"))).get(), 2_048);

    assert_eq!(ok(VerifyPage::from_vars(none)), VerifyPage::DEFAULT);
    assert_eq!(ok(VerifyPage::parse("100")).get(), 100);
    assert_eq!(ok(VerifyPage::parse("100000")).get(), 100_000);
    for bad in ["99", "100001", "x", ""] {
        assert_eq!(
            VerifyPage::parse(bad).unwrap_err().code(),
            "ZN-A566",
            "{bad:?}"
        );
    }
    assert_eq!(VerifyPage::new(99).unwrap_err().code(), "ZN-A566");
    assert_eq!(VerifyPage::default(), VerifyPage::DEFAULT);

    assert_eq!(
        ok(VerifyStatement::from_vars(none)),
        VerifyStatement::DEFAULT
    );
    assert_eq!(ok(VerifyStatement::parse("1000")).get().as_millis(), 1_000);
    assert_eq!(
        ok(VerifyStatement::parse("3600000")).get().as_millis(),
        3_600_000
    );
    for bad in ["999", "3600001", "1s", ""] {
        assert_eq!(
            VerifyStatement::parse(bad).unwrap_err().code(),
            "ZN-A567",
            "{bad:?}"
        );
    }
    assert_eq!(VerifyStatement::default(), VerifyStatement::DEFAULT);
    for e in [
        BodyLimit::parse("1").unwrap_err(),
        VerifyPage::parse("1").unwrap_err(),
        VerifyStatement::parse("1").unwrap_err(),
    ] {
        assert!(e.to_string().starts_with(e.code()), "{e}");
    }
}

#[test]
fn an_append_is_one_statement_of_the_body_bytes_refused_above_the_limit() {
    let body = ok(Body::new(
        Kind::SecretDelete,
        Some(3),
        ok(Via::cli("ops")),
        Some("secret:9"),
        Map::new(),
    ));
    let fixed = ok(append(T, &body, BodyLimit::DEFAULT));
    assert_eq!(fixed.tenant, T);
    assert!(fixed.rows);
    assert_eq!(fixed.statement.sql, "SELECT zn_audit_append($1::bytea)");
    let hex = body.bytes().iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    });
    assert_eq!(
        fixed.statement.params,
        vec![Some(Value::Text(format!("\\x{hex}")))]
    );
    // Its Debug names the kind of statement, never the body.
    let debug = format!("{fixed:?}");
    assert!(
        debug.contains("audit append") && !debug.contains(&hex) && !debug.contains("secret:9"),
        "{debug}"
    );

    let big = detail(&[("note", Json::from("n".repeat(1_100)))]);
    let body = ok(Body::new(
        Kind::SecretSet,
        None,
        ok(Via::cli("ops")),
        None,
        big,
    ));
    let limit = ok(BodyLimit::new(1_024));
    let refused = append(T, &body, limit).unwrap_err();
    assert_eq!(refused.code(), "ZN-A563");
    assert!(
        refused.to_string().contains("ZN_AUDIT_BODY_BYTES"),
        "{refused}"
    );
    // Exactly at the limit passes.
    let len = u32::try_from(body.bytes().len()).unwrap_or(u32::MAX);
    assert!(append(T, &body, ok(BodyLimit::new(len))).is_ok());
    assert!(append(T, &body, ok(BodyLimit::new(len - 1))).is_err());
}

#[test]
fn the_answer_of_an_append_is_its_seq() {
    let rows = |rows: Vec<Vec<Option<Value>>>| Answer::Rows(rows);
    assert_eq!(
        ok(appended(Some(&rows(vec![vec![Some(Value::Int(7))]])))),
        7
    );
    for wrong in [
        None,
        Some(Answer::Count(1)),
        Some(rows(vec![])),
        Some(rows(vec![
            vec![Some(Value::Int(1))],
            vec![Some(Value::Int(2))],
        ])),
        Some(rows(vec![vec![None]])),
        Some(rows(vec![vec![Some(Value::Text("7".to_owned()))]])),
    ] {
        assert_eq!(
            appended(wrong.as_ref()).unwrap_err().code(),
            "ZN-A565",
            "{wrong:?}"
        );
    }
}

#[test]
fn a_failed_append_maps_to_its_refusal() {
    let query = |state: &str, constraint: Option<&str>| DbError::Query {
        sqlstate: Some(state.to_owned()),
        constraint: constraint.map(str::to_owned),
        message: "m".to_owned(),
    };
    let code = |e: &DbError| body_error(e).map(|a| a.code());
    assert_eq!(code(&query("ZA561", None)), Some("ZN-A561"));
    assert_eq!(code(&query("ZA562", None)), Some("ZN-A562"));
    assert_eq!(code(&query("23514", None)), Some("ZN-A564"));
    assert_eq!(code(&query("23514", Some("zn_audit__body__ck"))), None);
    assert_eq!(code(&query("40001", None)), None);
    assert_eq!(code(&DbError::Decode("x".to_owned())), None);
}

#[test]
fn every_refusal_has_its_code_and_names_no_body() {
    let cases = [
        (
            AuditError::BodyLimit {
                given: "1".to_owned(),
            },
            "ZN-A560",
        ),
        (AuditError::MissingHead, "ZN-A561"),
        (AuditError::Body("why".to_owned()), "ZN-A562"),
        (AuditError::TooLarge { bytes: 9, limit: 8 }, "ZN-A563"),
        (AuditError::NoPartition, "ZN-A564"),
        (
            AuditError::Append(DbError::Decode("x".to_owned())),
            "ZN-A565",
        ),
        (
            AuditError::VerifyPage {
                given: "1".to_owned(),
            },
            "ZN-A566",
        ),
        (
            AuditError::VerifyStatement {
                given: "1".to_owned(),
            },
            "ZN-A567",
        ),
        (AuditError::AnchorLine("why".to_owned()), "ZN-A575"),
        (AuditError::Read(DbError::Decode("x".to_owned())), "ZN-A576"),
        (AuditError::Declaration("why".to_owned()), "ZN-A577"),
    ];
    for (e, code) in cases {
        assert_eq!(e.code(), code);
        assert!(e.to_string().starts_with(&format!("{code}: ")), "{e}");
    }
    let breaks = [
        (Break::Hash, "ZN-A568"),
        (Break::Link, "ZN-A569"),
        (Break::Gap, "ZN-A570"),
        (Break::Column, "ZN-A571"),
        (Break::Head, "ZN-A572"),
        (Break::Future, "ZN-A573"),
        (Break::Anchor, "ZN-A574"),
        (Break::Start, "ZN-A578"),
    ];
    for (why, code) in breaks {
        assert_eq!(why.code(), code);
        let at = Broken {
            seq: 3,
            at: Some("2026-01-01T00:00:00Z".to_owned()),
            why,
        };
        assert_eq!(&at.to_string()[..18], &format!("{code}: broken at")[..18]);
        assert!(
            at.to_string().contains("seq 3 (2026-01-01T00:00:00Z)"),
            "{at}"
        );
        let bare = Broken {
            seq: 0,
            at: None,
            why,
        };
        assert!(!bare.to_string().contains('('), "{bare}");
    }
    let from: AuditError = crate::ident::Ident::new("Bad").unwrap_err().into();
    assert_eq!(from.code(), "ZN-A577");
}

/// A page row: count, last (seq, at, hash), break (seq, at, kind), head (seq, hash), first, anchor
/// hash, and a null drop binding.
fn row(cells: [Option<Value>; 11]) -> Vec<Option<Value>> {
    let mut row = Vec::from(cells);
    row.push(None);
    row
}

#[expect(clippy::unnecessary_wraps, reason = "a page cell, null or not")]
fn int(n: i64) -> Option<Value> {
    Some(Value::Int(n))
}

#[expect(clippy::unnecessary_wraps, reason = "a page cell, null or not")]
fn txt(t: &str) -> Option<Value> {
    Some(Value::Text(t.to_owned()))
}

#[expect(clippy::unnecessary_wraps, reason = "a page cell, null or not")]
fn at(t: &str) -> Option<Value> {
    Some(Value::Timestamp(t.to_owned()))
}

const H1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

#[test]
fn a_page_decodes_its_records_break_head_and_anchor() {
    let page = ok(decode_page(&row([
        int(2),
        int(8),
        at("2026-01-01 00:00:00+00"),
        txt(H1),
        None,
        None,
        None,
        int(8),
        txt(H1),
        int(7),
        txt(H2),
    ])));
    assert_eq!(page.rows, 2);
    assert_eq!(
        page.last,
        Some((8, "2026-01-01 00:00:00+00".to_owned(), [0x11; 32]))
    );
    assert_eq!(page.broken, None);
    assert_eq!(
        page.head,
        Some(Head {
            seq: 8,
            hash: [0x11; 32]
        })
    );
    assert_eq!((page.first, page.anchor_hash), (Some(7), Some([0x22; 32])));

    let broken = ok(decode_page(&row([
        int(1),
        int(3),
        at("t"),
        txt(H1),
        int(3),
        at("t"),
        txt("body"),
        None,
        None,
        int(3),
        None,
    ])));
    assert_eq!(
        broken.broken,
        Some(Broken {
            seq: 3,
            at: Some("t".to_owned()),
            why: Break::Column
        })
    );
    assert_eq!(broken.head, None);
    for (kind, why) in [
        ("hash", Break::Hash),
        ("link", Break::Link),
        ("gap", Break::Gap),
        ("column", Break::Column),
        ("future", Break::Future),
    ] {
        let p = ok(decode_page(&row([
            int(1),
            None,
            None,
            None,
            int(1),
            None,
            txt(kind),
            None,
            None,
            None,
            None,
        ])));
        assert_eq!(p.broken.map(|b| b.why), Some(why));
    }
    let empty = ok(decode_page(&row([
        int(0),
        None,
        None,
        None,
        None,
        None,
        None,
        int(0),
        txt(&"0".repeat(64)),
        None,
        None,
    ])));
    assert_eq!(
        (empty.rows, empty.last.is_none(), empty.first),
        (0, true, None)
    );
}

#[test]
fn a_page_of_another_shape_is_a_read_error() {
    let wrong = [
        row([
            txt("2"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
        row([
            int(1),
            int(3),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
        row([
            int(1),
            int(3),
            at("t"),
            txt("zz"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
        row([
            int(1),
            None,
            None,
            None,
            int(3),
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
        row([
            int(1),
            None,
            None,
            None,
            int(3),
            None,
            txt("what"),
            None,
            None,
            None,
            None,
        ]),
        row([
            int(1),
            None,
            None,
            None,
            None,
            None,
            None,
            int(3),
            None,
            None,
            None,
        ]),
        row([
            int(1),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            txt("short"),
        ]),
    ];
    for r in wrong {
        let e = decode_page(&r).map(|_| ()).unwrap_err();
        assert_eq!(e.code(), "ZN-A576", "{r:?}");
    }
    assert_eq!(decode_page(&[]).map(|_| ()).unwrap_err().code(), "ZN-A576");
}

#[test]
fn a_page_statement_binds_its_keyset_and_the_link_before_it() {
    let first = page_statement(T, &Cursor::default(), 100, None);
    assert_eq!(first.tenant, T);
    assert_eq!(
        first.statement.params,
        vec![int(4), None, None, int(100), None, None, None]
    );
    let next = Cursor {
        after: Some(("2026-01-01 00:00:00+00".to_owned(), 9)),
        prev_hash: Some([0x11; 32]),
    };
    let later = page_statement(T, &next, 100, Some(5));
    assert_eq!(
        later.statement.params,
        vec![
            int(4),
            Some(Value::Timestamp("2026-01-01 00:00:00+00".to_owned())),
            int(9),
            int(100),
            txt(&format!("\\x{H1}")),
            int(9),
            int(5),
        ]
    );
    assert!(
        later
            .statement
            .sql
            .contains("FROM zn_audit AS a WHERE a.tenant_id = $1::int8")
    );
}

#[test]
fn an_anchor_line_round_trips_and_nothing_else_reads_as_one() {
    const AT: &str = "2026-03-04T05:06:07.000008Z";
    let anchor = Anchor {
        tenant: TenantId(7),
        seq: 42,
        hash: [0xab; 32],
        at: AT.to_owned(),
    };
    let line = anchor.line();
    assert_eq!(
        line,
        format!(
            "{{\"anchor\":\"zn-audit/1\",\"at\":\"{AT}\",\"hash\":\"{}\",\"seq\":42,\"tenant\":7}}",
            "ab".repeat(32)
        )
    );
    assert_eq!(ok(Anchor::parse(&format!("  {line}\n"))), anchor);
    assert_eq!(format!("{anchor:?}"), line);
    let h = "ab".repeat(32);
    let at = format!("\"at\":\"{AT}\"");
    for bad in [
        String::new(),
        "not json".to_owned(),
        format!("{{\"anchor\":\"zn-audit/2\",{at},\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"),
        format!("{{{at},\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"),
        format!("{{\"anchor\":\"zn-audit/1\",{at},\"hash\":\"{h}\",\"seq\":1,\"tenant\":0}}"),
        format!("{{\"anchor\":\"zn-audit/1\",{at},\"hash\":\"{h}\",\"seq\":-1,\"tenant\":7}}"),
        format!("{{\"anchor\":\"zn-audit/1\",{at},\"hash\":\"{h}\",\"seq\":\"1\",\"tenant\":7}}"),
        format!(
            "{{\"anchor\":\"zn-audit/1\",{at},\"hash\":\"{}\",\"seq\":1,\"tenant\":7}}",
            "ab".repeat(31)
        ),
        format!(
            "{{\"anchor\":\"zn-audit/1\",{at},\"hash\":\"{}\",\"seq\":1,\"tenant\":7}}",
            "zz".repeat(32)
        ),
        // The time is required and only in the one UTC form anchors are written in.
        format!("{{\"anchor\":\"zn-audit/1\",\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"),
        format!("{{\"anchor\":\"zn-audit/1\",\"at\":7,\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"),
        format!(
            "{{\"anchor\":\"zn-audit/1\",\"at\":\"2026-03-04T05:06:07Z\",\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"
        ),
        format!(
            "{{\"anchor\":\"zn-audit/1\",\"at\":\"2026-03-04 05:06:07.000008Z\",\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"
        ),
        format!(
            "{{\"anchor\":\"zn-audit/1\",\"at\":\"2026-03-04T05:06:07.000008+00\",\"hash\":\"{h}\",\"seq\":1,\"tenant\":7}}"
        ),
        format!(
            "{{\"anchor\":\"zn-audit/1\",\"pad\":\"{}\"}}",
            "x".repeat(1_100)
        ),
    ] {
        assert_eq!(
            Anchor::parse(&bad).map(|_| ()).unwrap_err().code(),
            "ZN-A575",
            "{bad}"
        );
    }
}

#[test]
fn an_anchor_passes_is_retired_or_breaks() {
    let head = Head {
        seq: 10,
        hash: [1; 32],
    };
    // Anchors made in 2026-02; the cutoff is the first instant of the oldest kept month.
    let cutoff = cutoff(ok(crate::partition::Month::new(2026, 3).ok_or("a month")));
    assert_eq!(cutoff, "2026-03-01T00:00:00.000000Z");
    let anchor = |seq: i64, hash: [u8; 32]| Anchor {
        tenant: T,
        seq,
        hash,
        at: "2026-02-28T23:59:59.999999Z".to_owned(),
    };
    let check = |a: &Anchor, first: Option<i64>, found: Option<[u8; 32]>| {
        check_anchor(a, &head, first, found, &cutoff)
    };
    assert_eq!(
        check(&anchor(5, [5; 32]), Some(1), Some([5; 32])),
        Ok(AnchorCheck::Passed)
    );
    assert_eq!(
        check(&anchor(0, [0; 32]), Some(1), None),
        Ok(AnchorCheck::Passed)
    );
    assert_eq!(
        check(&anchor(3, [3; 32]), Some(4), None),
        Ok(AnchorCheck::Retired)
    );
    assert_eq!(
        check(&anchor(3, [3; 32]), None, None),
        Ok(AnchorCheck::Retired)
    );
    let broken = |seq| {
        Err(Broken {
            seq,
            at: None,
            why: Break::Anchor,
        })
    };
    assert_eq!(
        check(&anchor(5, [5; 32]), Some(1), Some([6; 32])),
        broken(5)
    );
    assert_eq!(check(&anchor(5, [5; 32]), Some(1), None), broken(5));
    assert_eq!(check(&anchor(11, [5; 32]), Some(1), None), broken(11));
    assert_eq!(check(&anchor(0, [9; 32]), Some(1), None), broken(0));
    // An anchor whose records are gone but whose time is inside retention was removed, not retired.
    let recent = Anchor {
        at: "2026-03-01T00:00:00.000000Z".to_owned(),
        ..anchor(3, [3; 32])
    };
    assert_eq!(check(&recent, Some(4), None), broken(3));
    assert_eq!(check(&recent, None, None), broken(3));
    // A head's Debug shows its hash as hex, never bytes a log could mangle.
    assert_eq!(
        format!("{head:?}"),
        format!("Head {{ seq: 10, hash: \"{}\" }}", "01".repeat(32))
    );
}

#[test]
fn the_migration_makes_the_log_its_partitions_the_head_the_rights_and_the_writer_in_order() {
    let now = ok(crate::partition::Month::new(2026, 1).ok_or("a month"));
    let lists = ok(framework_migrations(
        &role("zn_app"),
        &role("zn_audit"),
        now,
    ));
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0].id, MIGRATION);
    assert_eq!(MIGRATION, "sql-0008-audit-log");
    let ops = &lists[0].ops;
    let kinds: Vec<&str> = ops.iter().map(op_kind).collect();
    assert_eq!(
        kinds,
        [
            "function",
            "create partitioned",
            "create partition",
            "create partition",
            "create partition",
            "read only",
            "create table",
            "read only",
            "grant",
            "grant",
            "function",
            "data",
        ]
    );
    let all: Vec<String> = ops.iter().flat_map(DdlOp::statements).collect();
    let has = |needle: &str| all.iter().any(|s| s.contains(needle));
    for month in [
        "\"zn_audit_p202512\"",
        "\"zn_audit_p202601\"",
        "\"zn_audit_p202602\"",
    ] {
        assert!(has(&format!("CREATE TABLE {month}")), "{month}");
    }
    assert!(has(
        "REVOKE INSERT, UPDATE, DELETE ON \"zn_audit\" FROM \"zn_app\""
    ));
    assert!(has(
        "REVOKE INSERT, UPDATE, DELETE ON \"zn_audit_head\" FROM \"zn_app\""
    ));
    assert!(has("GRANT INSERT ON \"zn_audit\" TO \"zn_audit\""));
    assert!(has(
        "GRANT SELECT, UPDATE ON \"zn_audit_head\" TO \"zn_audit\""
    ));
    assert!(has(
        "GRANT EXECUTE ON FUNCTION \"zn_audit_hash\"(int8, int8, timestamptz, bytea, bytea) TO PUBLIC"
    ));
    assert!(has(
        "GRANT EXECUTE ON FUNCTION \"zn_audit_append\"(bytea) TO \"zn_app\""
    ));
    assert!(has(
        "CONSTRAINT \"zn_audit__body__ck\" CHECK (octet_length(\"body\") BETWEEN 2 AND 1048576)"
    ));
    assert_eq!(all.last().map(String::as_str), Some(START));
    // Every op runs in the one transaction of the migration.
    assert!(ops.iter().all(DdlOp::in_transaction));
    // The writer is the entry W0 reserved for this migration.
    assert!(
        crate::ddl::WRITERS
            .iter()
            .any(|w| w.name == APPEND_FUNCTION && w.migration == MIGRATION)
    );
    // The first migration's writer is frozen: no owner check in its body.
    assert!(!all.iter().any(|s| s.contains("audit.drop")));
    // Then the writer again, its body keeping audit.drop to the owner, nothing else.
    assert_eq!(lists[1].id, DROP_OWNER_MIGRATION);
    assert_eq!(DROP_OWNER_MIGRATION, "sql-0009-audit-drop-owner");
    let kinds: Vec<&str> = lists[1].ops.iter().map(op_kind).collect();
    assert_eq!(kinds, ["function"]);
    let replaced: Vec<String> = lists[1].ops.iter().flat_map(DdlOp::statements).collect();
    let has = |needle: &str| replaced.iter().any(|s| s.contains(needle));
    assert!(has(
        "CREATE OR REPLACE FUNCTION \"zn_audit_append\"(\"body\" bytea)"
    ));
    assert!(has("IF doc ->> 'kind' = 'audit.drop' AND NOT EXISTS"));
    assert!(has(
        "GRANT EXECUTE ON FUNCTION \"zn_audit_append\"(bytea) TO \"zn_app\""
    ));
    // Apart from the owner check, the body is the frozen one.
    assert_eq!(
        APPEND_BODY_OWNER_DROP.len() - APPEND_BODY.len(),
        APPEND_BODY_OWNER_DROP
            .find("  GET DIAGNOSTICS")
            .zip(APPEND_BODY.find("  GET DIAGNOSTICS"))
            .map_or(0, |(new, old)| new - old)
    );
    assert!(
        APPEND_BODY_OWNER_DROP
            .starts_with(APPEND_BODY.split("  GET DIAGNOSTICS").next().unwrap_or(""))
    );
    assert!(
        APPEND_BODY_OWNER_DROP.ends_with(APPEND_BODY.split("  END IF;\n").last().unwrap_or("x"))
    );
}

#[test]
fn the_log_is_a_partitioned_table_keyed_by_tenant_first() {
    assert_eq!(TABLE.check(), Ok(()));
    assert!(crate::partition::TABLES.contains(&TABLE));
    assert_eq!(TABLE.key_columns.first(), Some(&"tenant_id"));
    assert!(INDEXES.iter().all(|i| i.columns.first() == Some(&"tenant_id") && i.columns.ends_with(&["at", "seq"])));
    assert_eq!(KEEP.default, 84);
    // The start copies the releases with the shape `Body::hold_release` writes, and makes the heads.
    for needle in [
        "\"kind\":\"tenant.hold_release\"",
        "zn_audit_head",
        "ON CONFLICT (tenant_id) DO NOTHING",
    ] {
        assert!(START.contains(needle), "{needle}");
    }
}

fn op_kind(op: &DdlOp) -> &'static str {
    match op {
        DdlOp::Function(_) => "function",
        DdlOp::CreatePartitioned(_) => "create partitioned",
        DdlOp::CreatePartition(_) => "create partition",
        DdlOp::ReadOnly { .. } => "read only",
        DdlOp::CreateTable(_) => "create table",
        DdlOp::Grant { .. } => "grant",
        DdlOp::Data(DataStep::AuditStart) => "data",
        _ => "other",
    }
}

// ── The admin writers' records | AUDIT-1 part 2 ──

fn doc(body: &Body) -> Json {
    ok(serde_json::from_slice(&body.bytes()))
}

fn refused<T>(r: Result<T, AuditError>) -> &'static str {
    match r {
        Ok(_) => panic!("accepted"),
        Err(e) => e.code(),
    }
}

#[test]
fn a_password_record_is_a_set_by_the_user_and_a_reset_by_anyone_else() {
    let own = ok(Body::password(
        Some(7),
        ok(Via::named("api")),
        "base:user",
        7,
        false,
    ));
    assert_eq!(own.kind(), Kind::PasswordSet);
    assert_eq!(
        text(&own.bytes()),
        r#"{"actor":7,"detail":{"created":false},"kind":"password.set","subject":"base:user/7","via":"api"}"#
    );
    let other = ok(Body::password(
        Some(2),
        ok(Via::named("api")),
        "base:user",
        7,
        true,
    ));
    assert_eq!(other.kind(), Kind::PasswordReset);
    assert_eq!(doc(&other)["detail"]["created"], true);
    let operator = ok(Body::password(
        None,
        ok(Via::cli("ada")),
        "base:user",
        7,
        false,
    ));
    assert_eq!(operator.kind(), Kind::PasswordReset);
    assert_eq!(doc(&operator)["actor"], Json::Null);
    assert_eq!(doc(&operator)["via"], "cli:ada");
    let longest = format!("{}:{}", "m".repeat(63), "n".repeat(63));
    let body = ok(Body::password(
        None,
        ok(Via::named("api")),
        &longest,
        i64::MAX,
        true,
    ));
    assert_eq!(doc(&body)["subject"], format!("{longest}/{}", i64::MAX));
    // Through the record API (`via` `api`, an actor) the largest record fits the smallest limit;
    // only an operator's name, `cli:<$USER on host>`, can make one larger.
    let largest = ok(Body::password(
        Some(i64::MAX),
        ok(Via::named("api")),
        &longest,
        i64::MAX,
        false,
    ));
    assert!(
        largest.bytes().len() <= BodyLimit::MIN as usize,
        "{}",
        largest.bytes().len()
    );
    for bad in [
        Body::password(None, ok(Via::named("api")), "base:user", 0, true),
        Body::password(None, ok(Via::named("api")), "", 1, true),
        Body::password(None, ok(Via::named("api")), "Base:user", 1, true),
        Body::password(None, ok(Via::named("api")), "base:user/1", 1, true),
        Body::password(None, ok(Via::named("api")), &format!("{longest}x"), 1, true),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
}

#[test]
fn a_secret_record_names_the_secret_and_its_bindings_never_a_value() {
    let set = ok(Body::secret_set(
        "ada@desk",
        "mail.relay",
        &["https://mail.example.org".to_owned()],
        &["mail:send".to_owned(), "mail:check".to_owned()],
    ));
    assert_eq!(set.kind(), Kind::SecretSet);
    assert_eq!(
        text(&set.bytes()),
        r#"{"actor":null,"detail":{"origins":["https://mail.example.org"],"uses":["mail:send","mail:check"]},"kind":"secret.set","subject":"mail.relay","via":"cli:ada@desk"}"#
    );
    let gone = ok(Body::secret_delete("ada@desk", "mail.relay"));
    assert_eq!(gone.kind(), Kind::SecretDelete);
    assert_eq!(
        text(&gone.bytes()),
        r#"{"actor":null,"detail":{},"kind":"secret.delete","subject":"mail.relay","via":"cli:ada@desk"}"#
    );
    // The longest name a secret may have (255 bytes) fits the subject.
    assert!(Body::secret_delete("ada", &"n".repeat(255)).is_ok());
    assert_eq!(refused(Body::secret_delete("ada", "")), "ZN-A562");
    assert_eq!(refused(Body::secret_delete(" ", "n")), "ZN-A562");
    assert_eq!(
        refused(Body::secret_delete("ada", &"n".repeat(257))),
        "ZN-A562"
    );
}

#[test]
fn a_module_record_holds_its_versions_and_digest_and_fits_the_smallest_limit() {
    let sha = "ab".repeat(32);
    let first = ok(Body::module_install(
        "sales",
        None,
        Some("1.0.0"),
        Some(&sha),
    ));
    assert_eq!(first.kind(), Kind::ModuleInstall);
    assert_eq!(
        text(&first.bytes()),
        format!(
            r#"{{"actor":null,"detail":{{"from":null,"manifest_sha256":"{sha}","to":"1.0.0"}},"kind":"module.install","subject":"sales","via":"install"}}"#
        )
    );
    let removed = ok(Body::module_install("sales", Some("1.0.0"), None, None));
    assert_eq!(doc(&removed)["detail"]["to"], Json::Null);
    let longest = "9".repeat(MODULE_VERSION_MAX);
    let largest = ok(Body::module_install(
        &"m".repeat(MODEL_CHARS_MAX),
        Some(&longest),
        Some(&longest),
        Some(&sha),
    ));
    assert!(
        largest.bytes().len() <= BodyLimit::MIN as usize,
        "{}",
        largest.bytes().len()
    );
    let over = "9".repeat(MODULE_VERSION_MAX + 1);
    for bad in [
        Body::module_install("sales", None, None, None),
        Body::module_install("sales", Some(&over), Some("1.0.0"), None),
        Body::module_install("sales", None, Some("1.0.0 "), None),
        Body::module_install("sales", None, Some(""), None),
        Body::module_install("Sales", None, Some("1.0.0"), None),
        Body::module_install("sales", None, Some("1.0.0"), Some(&sha.to_uppercase())),
        Body::module_install("sales", None, Some("1.0.0"), Some("ab")),
        Body::module_install(&"m".repeat(MODEL_CHARS_MAX + 1), None, Some("1.0.0"), None),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
    assert!(Body::module_install("sales", None, Some("1.0.0-rc.1+b7"), None).is_ok());
}

/// The first page says whether a drop record binds the first record read (decisions 7.7 "Drop
/// records"): true, false or null (a later page), and nothing else.
#[test]
fn a_page_decodes_its_drop_binding() {
    let base = || {
        row([
            int(1),
            int(4),
            at("t"),
            txt(H1),
            None,
            None,
            None,
            int(4),
            txt(H1),
            int(4),
            None,
        ])
    };
    assert!(!ok(decode_page(&base())).bound);
    for (cell, bound) in [
        (Some(Value::Bool(true)), true),
        (Some(Value::Bool(false)), false),
    ] {
        let mut r = base();
        r[11] = cell;
        assert_eq!(ok(decode_page(&r)).bound, bound);
    }
    let mut r = base();
    r[11] = txt("yes");
    assert!(decode_page(&r).is_err());
    r.truncate(11);
    assert!(decode_page(&r).is_err());
}

/// A drop record names the partition, the last dropped `seq` and hash and the first instant kept,
/// with no actor, through `maintain`; it refuses what it cannot be.
#[test]
fn a_drop_record_states_what_went() {
    let body = ok(Body::audit_drop(
        "zn_audit_p202601",
        41,
        &[0xab; 32],
        "2026-02-01T00:00:00Z",
    ));
    assert_eq!(body.kind(), Kind::AuditDrop);
    assert_eq!(
        text(&body.bytes()),
        format!(
            "{{\"actor\":null,\"detail\":{{\"before\":\"2026-02-01T00:00:00Z\",\
             \"through_hash\":\"{}\",\"through_seq\":41}},\"kind\":\"audit.drop\",\
             \"subject\":\"zn_audit_p202601\",\"via\":\"maintain\"}}",
            "ab".repeat(32)
        )
    );
    for (partition, seq, before) in [
        ("zn_audit_p202601", 0, "2026-02-01T00:00:00Z"),
        ("", 1, "2026-02-01T00:00:00Z"),
        ("zn audit", 1, "2026-02-01T00:00:00Z"),
        ("zn_audit_p202601", 1, "x\"y"),
        ("zn_audit_p202601", 1, &"9".repeat(65)),
    ] {
        let e = Body::audit_drop(partition, seq, &[0; 32], before).map(|_| ());
        assert_eq!(
            e.map_err(|e| e.code()),
            Err("ZN-A562"),
            "{partition} {seq} {before}"
        );
    }
}

#[test]
fn a_sequence_record_names_each_field_with_its_records_as_runs() {
    let api = || ok(Via::named("api"));
    let ids = [12, 10, 11, 14, 11, 20];
    let body = ok(Body::sequence_explicit(
        Some(3),
        api(),
        &[
            GivenNumbers {
                model: "sales:order",
                field: "number",
                ids: &ids,
                kept: 4,
            },
            GivenNumbers {
                model: "sales:line",
                field: "ref_no",
                ids: &[7],
                kept: 0,
            },
        ],
    ));
    assert_eq!(body.kind(), Kind::SequenceExplicit);
    assert_eq!(
        text(&body.bytes()),
        "{\"actor\":3,\"detail\":{\"fields\":[{\"field\":\"number\",\
         \"ids\":[[10,12],[14,14],[20,20]],\"kept\":4,\"model\":\"sales:order\"},\
         {\"field\":\"ref_no\",\"ids\":[[7,7]],\"kept\":0,\"model\":\"sales:line\"}]},\
         \"kind\":\"sequence.explicit\",\"subject\":\"sales:order\",\"via\":\"api\"}"
    );
    // The largest id stays one run, never overflowing.
    let top = ok(Body::sequence_explicit(
        None,
        api(),
        &[GivenNumbers {
            model: "sales:order",
            field: "number",
            ids: &[i64::MAX - 1, i64::MAX],
            kept: 2,
        }],
    ));
    assert!(text(&top.bytes()).contains(&format!("[[{},{}]]", i64::MAX - 1, i64::MAX)));
    // A thousand consecutive records stay two numbers long, far under the smallest limit.
    let many: Vec<i64> = (1..=1_000).collect();
    let run = ok(Body::sequence_explicit(
        Some(3),
        api(),
        &[GivenNumbers {
            model: "sales:order",
            field: "number",
            ids: &many,
            kept: 1_000,
        }],
    ));
    assert!(run.bytes().len() <= BodyLimit::MIN as usize);
    let bad: [(&str, &str, &[i64]); 5] = [
        ("Sales:order", "number", &[1]),
        ("sales:order", "num ber", &[1]),
        ("", "number", &[1]),
        ("sales:order", "number", &[]),
        ("sales:order", "number", &[0]),
    ];
    for (model, field, ids) in bad {
        let given = [GivenNumbers {
            model,
            field,
            ids,
            kept: 0,
        }];
        let e = Body::sequence_explicit(Some(3), api(), &given).map(|_| ());
        assert_eq!(e.map_err(|e| e.code()), Err("ZN-A562"), "{model} {field}");
    }
    let none = Body::sequence_explicit(Some(3), api(), &[]).map(|_| ());
    assert_eq!(none.map_err(|e| e.code()), Err("ZN-A562"));
}

// ── Writes of user records | docs/decisions.md 7.7 "As built (AUDIT-1, the user writers)" ──

#[test]
fn a_user_create_names_the_user_whether_it_signs_in_and_its_roles() {
    let body = ok(Body::user_create(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        (true, &[4, 2, 3, 3, 7]),
    ));
    assert_eq!(body.kind(), Kind::UserCreate);
    assert_eq!(
        text(&body.bytes()),
        r#"{"actor":3,"detail":{"active":true,"roles":[[2,4],[7,7]]},"kind":"user.create","subject":"base:user/9","via":"api"}"#
    );
    let bare = ok(Body::user_create(
        None,
        ok(Via::named("job")),
        "base:user",
        9,
        (false, &[]),
    ));
    assert_eq!(
        doc(&bare)["detail"],
        serde_json::json!({"active": false, "roles": []})
    );
    assert_eq!(doc(&bare)["actor"], Json::Null);
}

#[test]
fn a_user_roles_record_keeps_what_the_write_gave() {
    let set = ok(Body::user_roles(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        RolesChange::Set(&[5, 1, 2]),
    ));
    assert_eq!(set.kind(), Kind::UserRoles);
    assert_eq!(
        text(&set.bytes()),
        r#"{"actor":3,"detail":{"set":[[1,2],[5,5]]},"kind":"user.roles","subject":"base:user/9","via":"api"}"#
    );
    let delta = ok(Body::user_roles(
        Some(3),
        ok(Via::named("action")),
        "base:user",
        9,
        RolesChange::Delta {
            add: &[8],
            remove: &[],
        },
    ));
    assert_eq!(
        doc(&delta)["detail"],
        serde_json::json!({"add": [[8, 8]], "remove": []})
    );
    assert_eq!(doc(&delta)["via"], "action");
    // An emptied list is a change too.
    let emptied = ok(Body::user_roles(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        RolesChange::Set(&[]),
    ));
    assert_eq!(doc(&emptied)["detail"], serde_json::json!({"set": []}));
}

#[test]
fn a_user_disable_and_enable_name_only_the_user() {
    let off = ok(Body::user_active(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        false,
    ));
    assert_eq!(off.kind(), Kind::UserDisable);
    assert_eq!(
        text(&off.bytes()),
        r#"{"actor":3,"detail":{},"kind":"user.disable","subject":"base:user/9","via":"api"}"#
    );
    let on = ok(Body::user_active(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        true,
    ));
    assert_eq!(on.kind(), Kind::UserEnable);
    assert_eq!(doc(&on)["kind"], "user.enable");
    assert_eq!(Kind::UserEnable.as_str(), "user.enable");
    assert_eq!(KINDS.get(16), Some(&Kind::UserEnable));
}

#[test]
fn a_user_record_refuses_a_bad_model_user_or_role_and_its_largest_forms_fit_their_limits() {
    let api = || ok(Via::named("api"));
    for bad in [
        Body::user_active(Some(3), api(), "Base:user", 9, true),
        Body::user_active(Some(3), api(), "", 9, true),
        Body::user_active(Some(3), api(), "base:user", 0, true),
        Body::user_active(Some(0), api(), "base:user", 9, true),
        Body::user_create(Some(3), api(), "base:user", 9, (true, &[0])),
        Body::user_roles(Some(3), api(), "base:user", 9, RolesChange::Set(&[-1])),
        Body::user_roles(
            Some(3),
            api(),
            "base:user",
            9,
            RolesChange::Delta {
                add: &[1],
                remove: &[0],
            },
        ),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
    // A thousand roles (`MAX_IDS`, the most one list names) of consecutive ids stay two numbers
    // long, far under the smallest limit.
    let consecutive: Vec<i64> = (1_000_000..1_001_000).collect();
    let run = ok(Body::user_roles(
        Some(i64::MAX),
        api(),
        "base:user",
        i64::MAX,
        RolesChange::Set(&consecutive),
    ));
    assert!(run.bytes().len() <= BodyLimit::MIN as usize);
    // A thousand scattered ids below a million fit the default, and so does the largest delta
    // (#631, below).
    let scattered: Vec<i64> = (0..1_000).map(|i| 999_999 - 2 * i).collect();
    let fits = ok(Body::user_roles(
        Some(i64::MAX),
        api(),
        "base:user",
        i64::MAX,
        RolesChange::Set(&scattered),
    ));
    assert!(
        fits.bytes().len() <= BodyLimit::DEFAULT.get() as usize,
        "{}",
        fits.bytes().len()
    );
}

// ── The largest user.roles body fits the default limit | #631 ──

/// The largest delta a valid write makes: an add and a remove of `ROLE_IDS_MAX` ids each, every id
/// its own run at the largest ids, by the largest actor about the largest user of the longest model,
/// through the longest `via`, every character of it written as two escapes. It fits
/// `ROLES_BODY_MAX`, which stays close to it, and the default limit, so the write appends under the
/// default setting; one more id than the record API allows is never sent.
#[test]
fn the_largest_roles_delta_fits_the_default_limit() {
    let count = i64::from(ROLE_IDS_MAX);
    let add: Vec<i64> = (0..count).map(|i| i64::MAX - 2 * i).collect();
    let remove: Vec<i64> = (0..count).map(|i| i64::MAX - 1 - 2 * i).collect();
    let operator: String = std::iter::repeat_n('\u{1F600}', VIA_CHARS_MAX as usize - 4).collect();
    let model = format!("{}:{}", "m".repeat(63), "n".repeat(63));
    assert_eq!(model.len(), MODEL_CHARS_MAX);
    let largest = ok(Body::user_roles(
        Some(i64::MAX),
        ok(Via::cli(&operator)),
        &model,
        i64::MAX,
        RolesChange::Delta {
            add: &add,
            remove: &remove,
        },
    ));
    let size = largest.bytes().len();
    assert_eq!(size, 108_780);
    assert_eq!(ROLES_BODY_MAX, 109_344);
    assert!(
        ROLES_BODY_MAX as usize - size < 2_048,
        "{size}: the bound stays tight"
    );
    assert!(ROLES_BODY_MAX <= BodyLimit::DEFAULT.get());
    assert_eq!(BodyLimit::DEFAULT.get(), 131_072);
    assert!(append(TenantId(1), &largest, BodyLimit::DEFAULT).is_ok());
    // The same body under the old default would have refused the write.
    assert_eq!(
        refused(append(TenantId(1), &largest, ok(BodyLimit::new(16_384)))),
        "ZN-A563"
    );
}

// ── Sessions ended, and the records counted by kind | #618 ──

#[test]
fn a_session_revoke_names_the_user_and_whether_keys_went_too() {
    let api = || ok(Via::named("api"));
    let body = ok(Body::session_revoke(Some(3), api(), "base:user", 9, false));
    assert_eq!(body.kind(), Kind::SessionRevoke);
    assert_eq!(
        text(&body.bytes()),
        r#"{"actor":3,"detail":{"keys":false},"kind":"session.revoke","subject":"base:user/9","via":"api"}"#
    );
    let keys = ok(Body::session_revoke(None, api(), "base:user", 9, true));
    assert_eq!(doc(&keys)["detail"]["keys"], true);
    for bad in [
        Body::session_revoke(Some(3), api(), "Base:user", 9, false),
        Body::session_revoke(Some(3), api(), "base:user", 0, false),
        Body::session_revoke(Some(0), api(), "base:user", 9, false),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
}

#[test]
fn each_append_carries_its_kind_and_each_kind_its_place_in_kinds() {
    for (i, kind) in KINDS.iter().enumerate() {
        assert_eq!(kind.place(), i, "{kind}");
    }
    let body = ok(Body::session_revoke(
        Some(3),
        ok(Via::named("api")),
        "base:user",
        9,
        false,
    ));
    let fixed = match append(TenantId(1), &body, BodyLimit::DEFAULT) {
        Ok(f) => f,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(fixed.audit, Some(Kind::SessionRevoke));
    assert!(format!("{fixed:?}").contains("SessionRevoke"));
}

// ── Logins, deletes and companies of user records | #669 ──

#[test]
fn a_login_change_and_a_delete_name_the_user_and_the_credential_never_the_login() {
    let api = || ok(Via::named("api"));
    let login = ok(Body::user_login(Some(3), api(), "base:user", 9, true));
    assert_eq!(login.kind(), Kind::UserLogin);
    assert_eq!(
        text(&login.bytes()),
        r#"{"actor":3,"detail":{"credential":true},"kind":"user.login","subject":"base:user/9","via":"api"}"#
    );
    let gone = ok(Body::user_delete(
        None,
        ok(Via::cli("ops")),
        "base:user",
        9,
        false,
    ));
    assert_eq!(gone.kind(), Kind::UserDelete);
    assert_eq!(
        text(&gone.bytes()),
        r#"{"actor":null,"detail":{"credential":false},"kind":"user.delete","subject":"base:user/9","via":"cli:ops"}"#
    );
    for bad in [
        Body::user_login(Some(3), api(), "Base:user", 9, true),
        Body::user_login(Some(3), api(), "base:user", 0, true),
        Body::user_login(Some(0), api(), "base:user", 9, true),
        Body::user_delete(Some(3), api(), "", 9, true),
        Body::user_delete(Some(3), api(), "base:user", -1, true),
        Body::user_delete(Some(0), api(), "base:user", 9, true),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
}

#[test]
fn a_companies_change_keeps_what_the_write_gave_as_runs() {
    let api = || ok(Via::named("action"));
    let set = ok(Body::user_companies(
        Some(3),
        api(),
        "base:user",
        9,
        RolesChange::Set(&[4, 2, 3, 7]),
    ));
    assert_eq!(set.kind(), Kind::UserCompanies);
    assert_eq!(
        text(&set.bytes()),
        r#"{"actor":3,"detail":{"set":[[2,4],[7,7]]},"kind":"user.companies","subject":"base:user/9","via":"action"}"#
    );
    let delta = ok(Body::user_companies(
        Some(3),
        api(),
        "base:user",
        9,
        RolesChange::Delta {
            add: &[5],
            remove: &[],
        },
    ));
    assert_eq!(
        doc(&delta)["detail"],
        serde_json::json!({ "add": [[5, 5]], "remove": [] })
    );
    for bad in [
        Body::user_companies(Some(3), api(), "base:user", 9, RolesChange::Set(&[0])),
        Body::user_companies(
            Some(3),
            api(),
            "base:user",
            9,
            RolesChange::Delta {
                add: &[1],
                remove: &[-2],
            },
        ),
        Body::user_companies(Some(3), api(), "base user", 9, RolesChange::Set(&[1])),
    ] {
        assert_eq!(refused(bad), "ZN-A562");
    }
}

/// The largest companies delta (as [`the_largest_roles_delta_fits_the_default_limit`], a kind four
/// bytes longer) stays under `ROLES_BODY_MAX`, so the default limit holds every valid user write.
#[test]
fn the_largest_companies_delta_fits_under_the_roles_bound() {
    let count = i64::from(ROLE_IDS_MAX);
    let add: Vec<i64> = (0..count).map(|i| i64::MAX - 2 * i).collect();
    let remove: Vec<i64> = (0..count).map(|i| i64::MAX - 1 - 2 * i).collect();
    let operator: String = std::iter::repeat_n('\u{1F600}', VIA_CHARS_MAX as usize - 4).collect();
    let model = format!("{}:{}", "m".repeat(63), "n".repeat(63));
    let largest = ok(Body::user_companies(
        Some(i64::MAX),
        ok(Via::cli(&operator)),
        &model,
        i64::MAX,
        RolesChange::Delta {
            add: &add,
            remove: &remove,
        },
    ));
    let size = largest.bytes().len();
    assert_eq!(size, 108_784);
    assert!(size <= ROLES_BODY_MAX as usize);
    assert!(append(TenantId(1), &largest, BodyLimit::DEFAULT).is_ok());
}

#[test]
fn the_new_user_kinds_follow_user_enable_in_kinds() {
    assert_eq!(
        KINDS[17..20],
        [Kind::UserLogin, Kind::UserDelete, Kind::UserCompanies]
    );
    for (kind, name) in [
        (Kind::UserLogin, "user.login"),
        (Kind::UserDelete, "user.delete"),
        (Kind::UserCompanies, "user.companies"),
    ] {
        assert_eq!(kind.as_str(), name);
        assert_eq!(
            kind.place(),
            KINDS.iter().position(|k| *k == kind).unwrap_or(99)
        );
    }
}

// ── Dead jobs requeued | #660 ──

#[test]
fn a_requeue_record_names_the_kind_and_its_ids_only_and_its_largest_page_fits() {
    let body = ok(Body::job_requeue(
        None,
        ok(Via::cli("ops on host")),
        "sales:sync",
        &[4, 9],
        RequeuedBy::Kind,
    ));
    assert_eq!(body.kind(), Kind::JobRequeue);
    assert_eq!(
        text(&body.bytes()),
        r#"{"actor":null,"detail":{"ids":[4,9],"scope":"kind"},"kind":"job.requeue","subject":"sales:sync","via":"cli:ops on host"}"#
    );
    let one = ok(Body::job_requeue(
        Some(2),
        ok(Via::named("api")),
        "zn.sweep",
        &[7],
        RequeuedBy::Id,
    ));
    assert_eq!(doc(&one)["detail"]["scope"], "id");
    assert_eq!(Kind::JobRequeue.as_str(), "job.requeue");
    assert_eq!(KINDS.last(), Some(&Kind::JobRequeue));
    let long = "k".repeat(SUBJECT_CHARS_MAX as usize + 1);
    assert!(Body::job_requeue(None, ok(Via::named("api")), &long, &[1], RequeuedBy::Id).is_err());
    // The largest page (1,000 ids at the largest id), the longest via and kind: under the largest
    // body of all, so the default limit holds it.
    let via: String = std::iter::repeat_n('\u{1F600}', VIA_CHARS_MAX as usize - 4).collect();
    let largest = ok(Body::job_requeue(
        None,
        ok(Via::cli(&via)),
        &"k".repeat(SUBJECT_CHARS_MAX as usize),
        &[i64::MAX; 1_000],
        RequeuedBy::Kind,
    ));
    assert!(largest.bytes().len() < ROLES_BODY_MAX as usize);
}
