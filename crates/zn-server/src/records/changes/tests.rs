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
        assert_eq!(c.links[0].1, Links::Set(vec![2, 3]));
        let tags = c.refs.iter().find(|r| r.field.name == "tags");
        assert_eq!(tags.map(|r| r.positions.clone()), Some(vec![0, 1]));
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
            "ZN-H402",
            "/values/notes/0",
        ),
        (
            json!({"title": "A", "notes": {}}),
            "ZN-H402",
            "/values/notes",
        ),
        (
            json!({"title": "A", "attachment": "x"}),
            "ZN-H409",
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
    // Children are created with their parent only; an update writes them through their own model.
    assert_eq!(
        refusal_of(&json!({"notes": [{}]}), false),
        Some(("ZN-H408", Some("/values/notes".to_owned())))
    );
    with_item(|m| {
        let c = read(
            m,
            Some(&json!({"title": "A", "notes": [{}, {"x": 1}]})),
            true,
        );
        let nested = c.map(|c| {
            c.children
                .iter()
                .map(|(f, rows)| (f.name.clone(), rows.len()))
                .collect::<Vec<_>>()
        });
        assert_eq!(nested.ok(), Some(vec![("notes".to_owned(), 2)]));
        let many = json!({"title": "A", "notes": vec![json!({}); MAX_IDS + 1]});
        assert_eq!(
            read(m, Some(&many), true)
                .err()
                .map(|e| (e.code, e.pointer)),
            Some(("ZN-H412", Some("/values/notes".to_owned())))
        );
    });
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
        // A transaction lost to another falls through to every channel's answer (#762).
        assert_eq!(pair(&query("40001", None), false).1, code::LOCKED);
        assert_eq!(pair(&query("40P01", None), false).1, code::LOCKED);
        assert_eq!(pair(&query("42P01", None), false).1, code::INTERNAL);
        assert_eq!(
            pair(&DbError::Connect("x".into()), false).1,
            code::UNAVAILABLE
        );
    });
}

#[test]
fn a_link_change_adds_and_removes_and_keeps_the_rest() {
    with_item(|m| {
        let values = json!({"tags": {"add": [5, 6, 5], "remove": [2]}});
        let Ok(c) = read(m, Some(&values), false) else {
            panic!("a valid delta");
        };
        assert_eq!(
            c.links[0].1,
            Links::Delta {
                add: vec![5, 6],
                remove: vec![2]
            }
        );
        // Both lists are checked readable, each at its own pointer.
        let refs: Vec<(&str, Vec<i64>, Vec<usize>)> = c
            .refs
            .iter()
            .map(|r| (r.pointer.as_str(), r.ids.clone(), r.positions.clone()))
            .collect();
        assert_eq!(
            refs,
            [
                ("/values/tags/add", vec![5, 6], vec![0, 1]),
                ("/values/tags/remove", vec![2], vec![0])
            ]
        );
        let only =
            read(m, Some(&json!({"tags": {"remove": [2]}})), false).map(|c| c.links[0].1.clone());
        assert_eq!(
            only.ok(),
            Some(Links::Delta {
                add: vec![],
                remove: vec![2]
            })
        );
        // On a create, `add` is the new record's whole set.
        let created = read(m, Some(&json!({"title": "A", "tags": {"add": [3]}})), true)
            .map(|c| c.links[0].1.clone());
        assert_eq!(created.ok(), Some(Links::Set(vec![3])));
        assert_eq!(Links::Set(vec![3]).targets(), [3]);
    });
}

#[test]
fn a_malformed_link_change_is_refused_where_it_is_wrong() {
    let shape = code::BAD_SHAPE;
    for (values, creating, code, pointer) in [
        (json!({"tags": {}}), false, shape, "/values/tags"),
        (json!({"tags": {"add": []}}), false, shape, "/values/tags"),
        (
            json!({"tags": {"put": [1]}}),
            false,
            shape,
            "/values/tags/put",
        ),
        (
            json!({"tags": {"add": [1, 2], "remove": [3, 2]}}),
            false,
            shape,
            "/values/tags/remove/1",
        ),
        (
            json!({"title": "A", "tags": {"remove": [1]}}),
            true,
            shape,
            "/values/tags/remove",
        ),
        (
            json!({"tags": {"add": "1"}}),
            false,
            code::BAD_VALUE,
            "/values/tags/add",
        ),
        (
            json!({"tags": {"remove": [0]}}),
            false,
            code::BAD_VALUE,
            "/values/tags/remove/0",
        ),
    ] {
        assert_eq!(
            refusal_of(&values, creating),
            Some((code, Some(pointer.to_owned()))),
            "{values}"
        );
    }
    // Each list holds at most MAX_IDS ids (at the limit and one above), so a delta of any size
    // goes in several requests.
    let most = i64::try_from(MAX_IDS).unwrap_or(1000);
    let ids: Vec<i64> = (1..=most).collect();
    assert!(refusal_of(&json!({"tags": {"add": ids}}), false).is_none());
    let over: Vec<i64> = (1..=most + 1).collect();
    assert_eq!(
        refusal_of(&json!({"tags": {"remove": over}}), false),
        Some((code::LIST_TOO_LONG, Some("/values/tags/remove".to_owned())))
    );
}

#[test]
fn only_a_unique_rules_own_index_is_a_rule_conflict() {
    with_item(|m| {
        let hit = unique_rule(&query("23505", Some("demo_item__email__uq")), m);
        assert_eq!(
            hit.map(|(fields, message)| (fields.to_vec(), message)),
            Some((vec!["email".to_owned()], "Email already used"))
        );
        for e in [
            // Another index (a primary key, a link table), no constraint name, another error.
            query("23505", Some("demo_item__pk")),
            query("23505", None),
            query("23514", Some("demo_item__email__uq")),
            DbError::Connect("x".into()),
        ] {
            assert_eq!(unique_rule(&e, m), None, "{e:?}");
        }
    });
}

// ── File ids go to the attach guard | filestore step 3b ──

#[test]
fn a_file_id_is_written_and_listed_for_the_attach_guard_and_null_clears() {
    with_item(|m| {
        let c = read(m, Some(&json!({"title": "A", "attachment": 5})), true);
        let Ok(c) = c else {
            panic!("refused");
        };
        let listed: Vec<(&str, &str, i64)> = c
            .files
            .iter()
            .map(|a| (a.field.name.as_str(), a.pointer.as_str(), a.id))
            .collect();
        assert_eq!(listed, [("attachment", "/values/attachment", 5)]);
        assert!(c.fields.iter().any(|f| f.name == "attachment"));
        let cleared = read(m, Some(&json!({"attachment": null})), false);
        assert!(cleared.is_ok_and(|c| c.files.is_empty() && c.values == [None]));
    });
}

#[test]
fn a_file_field_still_on_its_old_handle_takes_no_write() {
    with_item(|m| {
        let Some(file) = m.field("attachment") else {
            panic!("no attachment");
        };
        assert_eq!(refusal(file), None, "a reference column is writable");
        let mut old = file.clone();
        old.storage = Storage::Column(Ident::new("attachment").unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(
            refusal(&old),
            Some("is a file whose storage this release has not moved yet")
        );
    });
}
