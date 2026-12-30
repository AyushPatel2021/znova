use serde_json::{Value, json};
use zn_engine::manifest::{Field, FieldKind};
use zn_engine::physical::SYSTEM_COLUMNS;
use zn_sql::Ident;
use zn_sql::ddl::{ColumnType, DefaultExpr, Generated, Literal, TableColumn};

use super::{Storage, decimal_range, default_literal, storage, system_columns};

fn field(kind: &Value, extra: &Value) -> Field {
    let mut value = json!({"name": "f", "stable_id": 1, "label": "F", "help": "h", "type": kind});
    if let (Some(target), Some(more)) = (value.as_object_mut(), extra.as_object()) {
        target.extend(more.clone());
    }
    serde_json::from_value(value).expect("valid field")
}

fn with_default(kind: &Value, default: &Value) -> Result<Option<Literal>, String> {
    default_literal(&field(kind, &json!({"default": default})))
}

#[test]
fn storage_of_every_kind() {
    let cases = [
        (
            json!({"kind": "string", "max": 3}),
            Storage::Column(ColumnType::Text),
        ),
        (json!({"kind": "text"}), Storage::Column(ColumnType::Text)),
        (
            json!({"kind": "rich_text"}),
            Storage::Column(ColumnType::Text),
        ),
        (json!({"kind": "email"}), Storage::Column(ColumnType::Text)),
        (json!({"kind": "phone"}), Storage::Column(ColumnType::Text)),
        (json!({"kind": "url"}), Storage::Column(ColumnType::Text)),
        (
            json!({"kind": "enum", "values": []}),
            Storage::Column(ColumnType::Text),
        ),
        (
            json!({"kind": "bool"}),
            Storage::Column(ColumnType::Boolean),
        ),
        (json!({"kind": "int"}), Storage::Column(ColumnType::Bigint)),
        (
            json!({"kind": "ref", "target": "a:b"}),
            Storage::Column(ColumnType::Bigint),
        ),
        (
            json!({"kind": "decimal", "precision": 9, "scale": 2}),
            Storage::Column(ColumnType::Numeric(Some((9, 2)))),
        ),
        (
            json!({"kind": "money", "currency": "c"}),
            Storage::Column(ColumnType::Numeric(None)),
        ),
        (json!({"kind": "date"}), Storage::Column(ColumnType::Date)),
        (
            json!({"kind": "datetime"}),
            Storage::Column(ColumnType::Timestamptz),
        ),
        (json!({"kind": "json"}), Storage::Column(ColumnType::Jsonb)),
        (json!({"kind": "file"}), Storage::Column(ColumnType::Bigint)),
        (
            json!({"kind": "children", "target": "a:b", "inverse": "c"}),
            Storage::None,
        ),
    ];
    for (kind, expected) in cases {
        assert_eq!(storage(&field(&kind, &json!({}))), expected, "{kind}");
    }
    let many = field(&json!({"kind": "ref_many", "target": "a:b"}), &json!({}));
    assert_eq!(storage(&many), Storage::Link { target: "a:b" });
    let live = json!({"compute": {"function": "f", "depends": []}});
    assert_eq!(
        storage(&field(&json!({"kind": "int"}), &live)),
        Storage::None
    );
    let stored = json!({"compute": {"function": "f", "depends": [], "store": true}});
    assert_eq!(
        storage(&field(&json!({"kind": "int"}), &stored)),
        Storage::Column(ColumnType::Bigint)
    );
}

#[test]
fn decimal_ranges() {
    let kind = |p: u8, s: u8| FieldKind::Decimal {
        precision: p,
        scale: s,
    };
    assert!(decimal_range(&kind(5, 2)).is_ok());
    assert!(decimal_range(&kind(5, 5)).is_ok());
    assert!(decimal_range(&kind(0, 0)).is_err());
    assert!(decimal_range(&kind(2, 3)).is_err());
    assert!(decimal_range(&FieldKind::Int).is_ok());
}

#[test]
fn valid_defaults() {
    let text = |s: &str| Some(Literal::Text(zn_sql::ddl::SqlText::new(s).expect("no NUL")));
    let decimal = |s: &str| {
        Some(Literal::Decimal(
            zn_sql::ddl::Decimal::new(s).expect("decimal"),
        ))
    };
    assert_eq!(
        with_default(&json!({"kind": "string", "max": 2}), &json!("ab")),
        Ok(text("ab"))
    );
    assert_eq!(
        with_default(&json!({"kind": "string"}), &json!("abc")),
        Ok(text("abc"))
    );
    for kind in ["text", "rich_text", "email", "phone", "url"] {
        assert_eq!(
            with_default(&json!({"kind": kind}), &json!("x")),
            Ok(text("x")),
            "{kind}"
        );
    }
    let values = json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]});
    assert_eq!(with_default(&values, &json!("a")), Ok(text("a")));
    assert_eq!(
        with_default(&json!({"kind": "date"}), &json!("2026-02-28")),
        Ok(text("2026-02-28"))
    );
    for instant in ["2026-02-28T10:00:00Z", "2026-02-28 10:00:00+01:00"] {
        assert_eq!(
            with_default(&json!({"kind": "datetime"}), &json!(instant)),
            Ok(text(instant))
        );
    }
    assert_eq!(
        with_default(&json!({"kind": "bool"}), &json!(true)),
        Ok(Some(Literal::Bool(true)))
    );
    assert_eq!(
        with_default(&json!({"kind": "int"}), &json!(-7)),
        Ok(Some(Literal::Int(-7)))
    );
    let dec = json!({"kind": "decimal", "precision": 5, "scale": 2});
    assert_eq!(with_default(&dec, &json!("123.45")), Ok(decimal("123.45")));
    assert_eq!(with_default(&dec, &json!(1.5)), Ok(decimal("1.5")));
    assert_eq!(
        with_default(
            &json!({"kind": "money", "currency": "c"}),
            &json!("99999999.99")
        ),
        Ok(decimal("99999999.99"))
    );
    let json_default = with_default(&json!({"kind": "json"}), &json!({"a": 1})).expect("valid");
    assert!(matches!(json_default, Some(Literal::Json(_))));
    assert_eq!(
        with_default(&json!({"kind": "int"}), &Value::Null),
        Ok(None)
    );
    assert_eq!(
        default_literal(&field(&json!({"kind": "int"}), &json!({}))),
        Ok(None)
    );
}

#[test]
fn invalid_defaults_say_why() {
    let cases = [
        (
            json!({"kind": "string", "max": 2}),
            json!("abc"),
            "longer than max 2",
        ),
        (json!({"kind": "text"}), json!(1), "must be a string"),
        (json!({"kind": "text"}), json!("a\u{0}"), "NUL"),
        (
            json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]}),
            json!("b"),
            "is not one of a",
        ),
        (json!({"kind": "date"}), json!("2026-13-01"), "YYYY-MM-DD"),
        (json!({"kind": "date"}), json!("2026-01-32"), "YYYY-MM-DD"),
        (json!({"kind": "date"}), json!("26-01-01"), "YYYY-MM-DD"),
        (json!({"kind": "date"}), json!("2026/01/01"), "YYYY-MM-DD"),
        (json!({"kind": "date"}), json!("2026-0a-01"), "YYYY-MM-DD"),
        (json!({"kind": "datetime"}), json!("2026-01-01"), "RFC 3339"),
        (
            json!({"kind": "datetime"}),
            json!("2026-01-01T10:00:00"),
            "with an offset",
        ),
        (
            json!({"kind": "date"}),
            json!("2026-02-29"),
            "calendar date",
        ),
        (
            json!({"kind": "datetime"}),
            json!("2026-01-01X10:00"),
            "RFC 3339",
        ),
        (
            json!({"kind": "datetime"}),
            json!("2026-01-01T"),
            "RFC 3339",
        ),
        (json!({"kind": "bool"}), json!("yes"), "true or false"),
        (json!({"kind": "int"}), json!(1.5), "64-bit integer"),
        (
            json!({"kind": "decimal", "precision": 5, "scale": 2}),
            json!("1234.5"),
            "does not fit",
        ),
        (
            json!({"kind": "decimal", "precision": 5, "scale": 2}),
            json!("1.234"),
            "does not fit",
        ),
        (
            json!({"kind": "decimal", "precision": 5, "scale": 2}),
            json!("1e3"),
            "plain decimal",
        ),
        (
            json!({"kind": "money", "currency": "c"}),
            json!(true),
            "decimal string",
        ),
        (json!({"kind": "json"}), json!(["\u{0}"]), "NUL"),
        (
            json!({"kind": "ref", "target": "a:b"}),
            json!(1),
            "cannot have a default",
        ),
        (
            json!({"kind": "ref_many", "target": "a:b"}),
            json!([]),
            "cannot have a default",
        ),
        (
            json!({"kind": "children", "target": "a:b", "inverse": "c"}),
            json!([]),
            "cannot have a default",
        ),
        (json!({"kind": "file"}), json!({}), "cannot have a default"),
    ];
    for (kind, default, reason) in cases {
        let err = with_default(&kind, &default).expect_err("invalid default");
        assert!(err.contains(reason), "{kind} {default}: {err}");
    }
}

#[test]
fn system_columns_follow_the_contract() {
    let sequence = Ident::new("crm_tag__id__seq").expect("valid");
    let columns = system_columns(sequence.clone(), Generated::Always)
        .expect("every system column is defined");
    let names: Vec<&str> = columns
        .iter()
        .map(|c| match c {
            TableColumn::Plain(column) => column.name.as_str(),
            TableColumn::Identity(identity) => identity.column.as_str(),
        })
        .collect();
    assert_eq!(names, SYSTEM_COLUMNS);
    let TableColumn::Identity(id) = &columns[1] else {
        panic!("id is the identity column");
    };
    assert_eq!((&id.sequence, id.start), (&sequence, 1));
    assert_eq!(id.generated, Generated::Always, "as asked (#754)");
    let older = system_columns(sequence.clone(), Generated::ByDefault)
        .expect("every system column is defined");
    assert!(
        matches!(&older[1], TableColumn::Identity(i) if i.generated == Generated::ByDefault),
        "an older plan's table, as asked"
    );
    let plain = |i: usize| match &columns[i] {
        TableColumn::Plain(column) => column.clone(),
        TableColumn::Identity(_) => panic!("column {i} is plain"),
    };
    assert!(
        plain(0).not_null && plain(0).default.is_none(),
        "tenant_id has no default"
    );
    assert_eq!(plain(2).default, Some(DefaultExpr::Value(Literal::Int(1))));
    assert_eq!(plain(3).default, Some(DefaultExpr::Now));
    assert!(!plain(5).not_null, "created_by is optional");
}

#[test]
fn the_sort_nullability_of_system_columns_is_what_the_table_declares() {
    // `zn_engine::registry::never_null` must say never null exactly for the system columns created
    // NOT NULL (the identity column is), or a keyset would leave out a null row or an order would
    // sort it `NULLS FIRST` (docs/decisions.md section 3 "Tie-break and nulls of a descending order").
    use zn_engine::registry::{SortColumn, never_null};
    let sequence = Ident::new("crm_tag__id__seq").expect("valid");
    for c in system_columns(sequence, Generated::Always).expect("every system column is defined") {
        let (name, not_null) = match &c {
            TableColumn::Plain(column) => (column.name.as_str(), column.not_null),
            TableColumn::Identity(identity) => (identity.column.as_str(), true),
        };
        if name == "tenant_id" {
            continue;
        }
        assert_eq!(never_null(SortColumn::System(name)), not_null, "{name}");
    }
}
