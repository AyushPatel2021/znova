//! Cursors on the demo fixture: round trips per key kind, the base64url codec, and every refusal.

use zn_sql::Ident;
use zn_sql::query::{Col, Dir, OrderBy, Value};

use super::*;
use crate::records::demo;

fn col(alias: &str, column: &str) -> Col {
    Col {
        alias: Ident::new(alias).unwrap_or_else(|e| panic!("{e}")),
        column: Ident::new(column).unwrap_or_else(|e| panic!("{e}")),
    }
}

fn by(column: &str, dir: Dir) -> OrderBy {
    OrderBy {
        col: col("t0", column),
        dir,
        nulls_first: false,
    }
}

/// `demo:item` ordered by `title` descending, then `id`, with only `id` selected.
fn item_keys() -> (Keys, Vec<Col>) {
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let mut columns = vec![col("t0", "id")];
    let keys = Keys::of(
        model,
        None,
        &mut columns,
        &[by("title", Dir::Desc), by("id", Dir::Asc)],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    (keys, columns)
}

#[test]
fn sort_keys_not_selected_are_appended_and_found_again() {
    let (keys, columns) = item_keys();
    assert_eq!(columns, vec![col("t0", "id"), col("t0", "title")]);
    assert_eq!(keys.at, vec![1, 0]);
    assert_eq!(keys.spec.order, vec!["-title".to_owned(), "id".to_owned()]);
}

#[test]
fn a_cursor_gives_back_the_keys_it_was_made_from() {
    let (keys, _) = item_keys();
    let row = vec![
        Some(Value::Int(42)),
        Some(Value::Text("Zebra \"x\"".into())),
    ];
    let text = keys.after(&row).unwrap_or_else(|e| panic!("{}", e.message));
    assert!(
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_eq!(
        keys.spec.decode(&text, CURSOR_MAX_BYTES).ok(),
        Some(Some(vec![
            Some(Value::Text("Zebra \"x\"".into())),
            Some(Value::Int(42))
        ]))
    );
    // A null key comes back null; a start cursor holds no keys.
    let text = keys
        .after(&[Some(Value::Int(7)), None])
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        keys.spec.decode(&text, CURSOR_MAX_BYTES).ok(),
        Some(Some(vec![None, Some(Value::Int(7))]))
    );
    assert_eq!(
        keys.spec
            .decode(&keys.spec.encode(None), CURSOR_MAX_BYTES)
            .ok(),
        Some(None)
    );
}

#[test]
fn system_columns_and_links_have_kinds() {
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let mut columns = Vec::new();
    let keys = Keys::of(
        model,
        None,
        &mut columns,
        &[by("created_at", Dir::Asc), by("id", Dir::Asc)],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    let at = Value::Timestamp("2026-12-05T10:00:00.123456Z".into());
    let text = keys
        .after(&[Some(at.clone()), Some(Value::Int(3))])
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        keys.spec.decode(&text, CURSOR_MAX_BYTES).ok(),
        Some(Some(vec![Some(at), Some(Value::Int(3))]))
    );
    let mut columns = Vec::new();
    let links = Keys::links(model, "tags", &mut columns, &col("n1", "target"));
    assert_eq!((links.at.clone(), columns.len()), (vec![0], 1));
    let text = links
        .after(&[Some(Value::Int(9))])
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        links.spec.decode(&text, CURSOR_MAX_BYTES).ok(),
        Some(Some(vec![Some(Value::Int(9))]))
    );
    let unknown = Keys::of(model, None, &mut Vec::new(), &[by("nothing", Dir::Asc)]);
    assert_eq!(unknown.err().map(|e| e.code), Some("ZN-H499"));
}

fn refused(spec: &Spec, text: &str) -> Option<(&'static str, Option<String>)> {
    spec.decode(text, CURSOR_MAX_BYTES)
        .err()
        .map(|e| (e.code, e.pointer))
}

#[test]
fn a_cursor_of_another_read_or_a_broken_one_is_refused() {
    let (keys, _) = item_keys();
    let good = keys
        .after(&[Some(Value::Int(1)), Some(Value::Text("a".into()))])
        .unwrap_or_else(|e| panic!("{}", e.message));
    let want = Some(("ZN-H457", Some("/after".to_owned())));
    // Another order, field or model.
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let other = Keys::of(model, None, &mut Vec::new(), &[by("id", Dir::Asc)])
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(refused(&other.spec, &good), want);
    let related = Keys::of(
        model,
        Some("notes"),
        &mut Vec::new(),
        &[by("title", Dir::Desc), by("id", Dir::Asc)],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(refused(&related.spec, &good), want);
    // Not base64url, not JSON, a short key list, a key of the wrong kind, an extra member.
    let encode = |j: Json| base64url(j.to_string().as_bytes());
    let base = |k: Json| json!({"m": "demo:item", "f": null, "o": ["-title", "id"], "k": k});
    for text in [
        "not a cursor!".to_owned(),
        "A".to_owned(),
        base64url(b"[1, 2]"),
        encode(base(json!(["a"]))),
        encode(base(json!(["a", "not an id"]))),
        encode(base(json!([7, 1]))),
        encode(json!({"m": "demo:item", "f": null, "o": ["-title", "id"], "k": null, "x": 1})),
    ] {
        assert_eq!(refused(&keys.spec, &text), want, "{text}");
    }
    assert_eq!(
        keys.spec
            .decode(&encode(base(json!(["a", 5]))), CURSOR_MAX_BYTES)
            .ok(),
        Some(Some(vec![
            Some(Value::Text("a".into())),
            Some(Value::Int(5))
        ]))
    );
}

#[test]
fn base64url_round_trips_every_length_and_refuses_odd_text() {
    for len in 0..=7usize {
        let bytes: Vec<u8> = (0..len)
            .map(|i| u8::try_from(i * 37 % 256).unwrap_or(0))
            .collect();
        let text = base64url(&bytes);
        assert_eq!(text.len(), (len * 4).div_ceil(3));
        assert_eq!(unbase64url(&text), Some(bytes), "{len}");
    }
    assert_eq!(base64url(b"\xfb\xff"), "-_8");
    // Leftover bits not zero, a character outside the alphabet, padding, a lone last character.
    for bad in ["-_9", "ab+c", "QQ==", "QUJDR"] {
        assert_eq!(unbase64url(bad), None, "{bad}");
    }
}

#[test]
fn a_cursor_is_refused_above_its_byte_limit_before_decoding() {
    let (keys, _) = item_keys();
    // A real cursor of exactly the limit (`ZN_CURSOR_MAX_BYTES`) is decoded; one byte under its
    // length the limit refuses it for its length, before reading it.
    let text = keys.spec.encode(Some(&[
        Some(Value::Text("x".repeat(40))),
        Some(Value::Int(3)),
    ]));
    let len = text.len();
    assert!(matches!(keys.spec.decode(&text, len), Ok(Some(_))));
    let refused = |t: &str, max: usize| keys.spec.decode(t, max).err().map(|e| (e.code, e.message));
    let long = |max: usize| {
        Some((
            "ZN-H457",
            format!("after holds more than {max} bytes; no cursor is that long"),
        ))
    };
    assert_eq!(refused(&text, len - 1), long(len - 1));
    // The default: text of exactly the limit is decoded (and refused for what it holds); one byte
    // more is refused for its length.
    let at = "A".repeat(CURSOR_MAX_BYTES);
    let above = "A".repeat(CURSOR_MAX_BYTES + 1);
    assert_eq!(
        refused(&at, CURSOR_MAX_BYTES),
        Some(("ZN-H457", "after is not a cursor".to_owned()))
    );
    assert_eq!(refused(&above, CURSOR_MAX_BYTES), long(CURSOR_MAX_BYTES));
}

#[test]
fn keys_parse_by_storage_type_never_by_write_checks() {
    // A value written before an enum key was retired or a `max` was lowered still pages.
    let enum_kind = FieldKind::Enum { values: Vec::new() };
    let short = FieldKind::String { max: Some(1) };
    assert_eq!(
        stored(&enum_kind, &json!("retired")),
        Some(Value::Text("retired".into()))
    );
    assert_eq!(
        stored(&short, &json!("longer than one")),
        Some(Value::Text("longer than one".into()))
    );
    let money = FieldKind::Money {
        currency: "c".into(),
    };
    let decimal = FieldKind::Decimal {
        precision: 3,
        scale: 1,
    };
    for kind in [&money, &decimal] {
        assert_eq!(
            stored(kind, &json!("12345.678")),
            Some(Value::Decimal("12345.678".into()))
        );
        assert_eq!(stored(kind, &json!("1e3")), None);
        assert_eq!(stored(kind, &json!(12)), None);
    }
    assert_eq!(
        stored(&FieldKind::Datetime, &json!("2026-12-05T10:00:00.000001Z")),
        Some(Value::Timestamp("2026-12-05T10:00:00.000001Z".into()))
    );
    assert_eq!(stored(&FieldKind::Datetime, &json!("2026-12-05")), None);
    assert_eq!(
        stored(&FieldKind::Date, &json!("2026-02-28")),
        Some(Value::Date("2026-02-28".into()))
    );
    assert_eq!(stored(&FieldKind::Date, &json!("2026-02-30")), None);
    assert_eq!(
        stored(&FieldKind::Bool, &json!(true)),
        Some(Value::Bool(true))
    );
    assert_eq!(stored(&FieldKind::Bool, &json!(1)), None);
    assert_eq!(stored(&FieldKind::Int, &json!("1")), None);
    assert_eq!(stored(&FieldKind::Text, &json!("a\0b")), None);
    assert_eq!(stored(&FieldKind::Json, &json!("x")), None);
    // A null key is read by `decode` before the storage type is asked.
    assert_eq!(stored(&FieldKind::Int, &Json::Null), None);
}

#[test]
fn keys_know_which_columns_hold_nulls() {
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let keys = Keys::of(
        model,
        None,
        &mut Vec::new(),
        &[
            by("title", Dir::Asc),
            by("ratio", Dir::Desc),
            by("created_by", Dir::Asc),
            by("created_at", Dir::Asc),
            by("id", Dir::Asc),
        ],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    // `title` is required (created NOT NULL) but fails closed, since a run of the next release
    // may relax it while this process serves; `ratio` and `created_by` may be null.
    assert_eq!(keys.nullable, vec![true, true, true, false, false]);
    assert_eq!(keys.table.as_str(), model.table.as_str());
    let relaxable: Vec<Option<&str>> = keys
        .relaxable
        .iter()
        .map(|c| c.as_ref().map(Ident::as_str))
        .collect();
    assert_eq!(relaxable, [Some("title"), None, None, None, None]);
}

#[test]
fn a_row_without_its_keys_is_an_internal_error() {
    let (keys, _) = item_keys();
    let e = keys.after(&[Some(Value::Int(1))]).err();
    assert_eq!(e.map(|e| e.code), Some("ZN-H499"));
}

#[test]
fn a_field_sorted_nulls_first_is_named_so_and_a_system_column_never() {
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let first = |column: &str| OrderBy {
        nulls_first: true,
        ..by(column, Dir::Desc)
    };
    let spec = |order: &[OrderBy]| {
        Keys::of(model, None, &mut Vec::new(), order)
            .unwrap_or_else(|e| panic!("{}", e.message))
            .spec
    };
    let marked = spec(&[first("title"), first("id")]);
    assert_eq!(marked.order, ["-title nulls first", "-id"]);
    assert_eq!(spec(&[first("id")]).order, ["-id"]);
    assert_eq!(
        spec(&[first("created_at"), first("id")]).order,
        ["-created_at", "-id"]
    );
    // The same order read with `title` nulls last (an instance that reads it as optional): the
    // two refuse each other's cursors.
    let plain = spec(&[by("title", Dir::Desc), by("id", Dir::Desc)]);
    assert_eq!(plain.order, ["-title", "-id"]);
    let theirs = plain.encode(Some(&[Some(Value::Text("t".into())), Some(Value::Int(3))]));
    assert_eq!(
        refused(&marked, &theirs).map(|(code, _)| code),
        Some("ZN-H457")
    );
    let ours = marked.encode(Some(&[Some(Value::Text("t".into())), Some(Value::Int(3))]));
    assert_eq!(
        refused(&plain, &ours).map(|(code, _)| code),
        Some("ZN-H457")
    );
}

#[test]
fn a_fresh_view_trusts_a_required_key_only_while_no_run_recorded_its_column() {
    let reg = demo();
    let model = reg
        .model("demo:item")
        .unwrap_or_else(|| panic!("demo:item"));
    let keys = Keys::of(
        model,
        None,
        &mut Vec::new(),
        &[
            by("title", Dir::Asc),
            by("ratio", Dir::Desc),
            by("id", Dir::Asc),
        ],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    let table = model.table.as_str().to_owned();
    let column = |table: &str, column: &str| zn_sql::control::RelaxedColumn {
        table: table.to_owned(),
        column: column.to_owned(),
    };
    let view = |columns: Vec<zn_sql::control::RelaxedColumn>| {
        crate::relaxed::Relaxed::read(
            columns,
            std::time::Instant::now(),
            Some(("infinity".to_owned(), 30_000)),
        )
    };
    // Nothing recorded: `title` never holds a null while the view is trusted; `ratio` still may.
    assert_eq!(keys.trusting(&view(vec![])), Some(vec![false, true, false]));
    // The same column of another table, or another column of this one, changes nothing.
    assert_eq!(
        keys.trusting(&view(vec![
            column("other", "title"),
            column(&table, "code")
        ])),
        Some(vec![false, true, false])
    );
    // A run recorded `title` as relaxed: trusting changes nothing, the read stays closed.
    assert_eq!(keys.trusting(&view(vec![column(&table, "title")])), None);
    // Keys without a required field have nothing to trust.
    let plain = Keys::of(
        model,
        None,
        &mut Vec::new(),
        &[by("ratio", Dir::Asc), by("id", Dir::Asc)],
    )
    .unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(plain.trusting(&view(vec![])), None);
    let mut columns = Vec::new();
    let links = Keys::links(model, "tags", &mut columns, &col("n1", "target"));
    assert_eq!(links.trusting(&view(vec![])), None);
}
