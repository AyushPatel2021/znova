//! Write values and write errors on the demo fixture.

use serde_json::json;

use super::*;
use crate::records::demo;

fn with_item<T>(f: impl FnOnce(&Model) -> T) -> T {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    f(item)
}

fn refusal_of(values: &Json, creating: bool) -> Option<(&'static str, Option<String>)> {
    with_item(|m| {
        read(m, Some(values), creating)
            .err()
            .map(|e| (e.code, e.pointer))
    })
}

#[test]
fn values_split_into_columns_links_and_references() {
    with_item(|m| {
        let values =
            json!({"title": "A", "unit": 4, "group": null, "tags": [2, 3, 2], "token": "t"});
        let Ok(c) = read(m, Some(&values), true) else {
            panic!("valid values");
        };
        let columns: Vec<&str> = c.columns.iter().map(Ident::as_str).collect();
        assert_eq!(
            columns,
            ["group", "title", "token", "unit"],
            "JSON object keys are sorted"
        );
        assert_eq!(c.values[0], None);
        assert_eq!(c.links.len(), 1);
        assert_eq!(c.links[0].1, [2, 3]);
        let refs: Vec<(&str, &str, Vec<i64>)> = c
            .refs
            .iter()
            .map(|r| (r.field.name.as_str(), r.pointer.as_str(), r.ids.clone()))
            .collect();
        assert_eq!(
            refs,
            [
                ("tags", "/values/tags", vec![2, 3]),
                ("unit", "/values/unit", vec![4])
            ]
        );
        assert!(!c.is_empty());
        let none = read(m, Some(&json!({})), false).map(|c| c.is_empty());
        assert_eq!(none.ok(), Some(true));
    });
}

#[test]
fn unwritable_unknown_and_missing_fields_are_refused() {
    let cases = [
        (
            json!({"title": "A", "version": 2}),
            "ZN-H408",
            "/values/version",
        ),
        (
            json!({"title": "A", "score": 1}),
            "ZN-H408",
            "/values/score",
        ),
        (
            json!({"title": "A", "code": "x"}),
            "ZN-H408",
            "/values/code",
        ),
        (
            json!({"title": "A", "notes": [1]}),
            "ZN-H408",
            "/values/notes",
        ),
        (
            json!({"title": "A", "attachment": null}),
            "ZN-H408",
            "/values/attachment",
        ),
        (json!({"title": "A", "a/b": 1}), "ZN-H407", "/values/a~1b"),
        (json!({"title": null}), "ZN-H410", "/values/title"),
        (json!({"weight": 1}), "ZN-H410", "/values/title"),
        (
            json!({"title": "A", "tags": "x"}),
            "ZN-H409",
            "/values/tags",
        ),
    ];
    for (values, code, pointer) in cases {
        assert_eq!(
            refusal_of(&values, true),
            Some((code, Some(pointer.to_owned()))),
            "{values}"
        );
    }
    // An update need not repeat required fields.
    assert_eq!(refusal_of(&json!({"weight": 1}), false), None);
    assert_eq!(
        refusal_of(&json!([1]), false),
        Some(("ZN-H402", Some("/values".to_owned())))
    );
    with_item(|m| {
        let e = read(m, None, false).err();
        assert_eq!(e.map(|e| e.code), Some("ZN-H402"));
    });
}

fn query(sqlstate: &str, constraint: Option<&str>) -> DbError {
    DbError::Query {
        sqlstate: Some(sqlstate.to_owned()),
        constraint: constraint.map(str::to_owned),
        message: "m".to_owned(),
    }
}

#[test]
fn database_errors_map_to_the_values_that_caused_them() {
    with_item(|m| {
        let pair = |e: &DbError, deleting| {
            let a = db_error(e, m, deleting);
            (a.status, a.code, a.pointer, a.message)
        };
        assert_eq!(
            pair(&query("23505", Some("demo_item__email__uq")), false),
            (
                StatusCode::CONFLICT,
                code::UNIQUE,
                Some("/values/email".to_owned()),
                "Email already used".to_owned()
            )
        );
        let other = pair(&query("23505", Some("elsewhere")), false);
        assert_eq!((other.1, other.2), (code::UNIQUE, None));
        assert_eq!(pair(&query("23503", None), true).1, code::REFERENCED);
        assert_eq!(pair(&query("23001", None), true).1, code::REFERENCED);
        assert_eq!(pair(&query("23503", None), false).1, code::NO_REFERENCE);
        assert_eq!(pair(&query("23502", None), false).1, code::REQUIRED);
        assert_eq!(pair(&query("23514", None), false).1, code::BAD_VALUE);
        assert_eq!(pair(&query("22003", None), false).1, code::BAD_VALUE);
        assert_eq!(pair(&query("40001", None), false).1, code::INTERNAL);
        assert_eq!(
            pair(&DbError::Connect("x".into()), false).1,
            code::UNAVAILABLE
        );
    });
}
