//! The `records` part of a group request: its shape, its pointers and its refusals.

use serde_json::json;
use zn_sql::query::{CmpOp, Value};

use super::*;
use crate::records::demo;

fn refused(r: Result<Records<'_>, ApiError>) -> Option<(&'static str, Option<String>)> {
    r.err().map(|e| (e.code, e.pointer))
}

#[test]
fn records_ask_fields_an_order_and_a_limit_of_at_least_one() {
    let body = json!({"fields": ["name"], "order": [{"field": "name", "desc": true}], "limit": 20});
    let Ok(r) = parse(&body, 4, 1000) else {
        panic!("a whole records part parses");
    };
    assert_eq!(r.fields, ["name"]);
    assert_eq!(r.order.len(), 1);
    assert!(r.order.first().is_some_and(|o| o.field == "name" && o.desc));
    assert_eq!(r.cap, 20);
    // Above ZN_RELATED_PAGE_MAX: that many, never refused.
    let big = json!({"fields": [], "limit": 5000});
    assert_eq!(parse(&big, 4, 1000).ok().map(|r| r.cap), Some(1000));
    // No order: the model's.
    assert!(parse(&big, 4, 1000).is_ok_and(|r| r.order.is_empty()));
}

#[test]
fn a_records_part_is_refused_at_its_own_pointer() {
    let h402 = |at: &str| Some(("ZN-H402", Some(at.to_owned())));
    assert_eq!(refused(parse(&json!([]), 4, 10)), h402("/records"));
    assert_eq!(
        refused(parse(&json!({"fields": [], "limit": 1, "x": 1}), 4, 10)),
        h402("/records/x")
    );
    assert_eq!(
        refused(parse(&json!({"limit": 1}), 4, 10)),
        h402("/records/fields")
    );
    assert_eq!(
        refused(parse(&json!({"fields": [3], "limit": 1}), 4, 10)),
        h402("/records/fields/0")
    );
    for limit in [json!(0), json!(null), json!(-1), json!("2")] {
        let body = json!({"fields": [], "limit": limit});
        assert_eq!(
            refused(parse(&body, 4, 10)),
            h402("/records/limit"),
            "{limit}"
        );
    }
    assert_eq!(
        refused(parse(&json!({"fields": []}), 4, 10)),
        h402("/records/limit")
    );
    assert_eq!(
        refused(parse(
            &json!({"fields": [], "limit": 1, "order": [{"field": 1}]}),
            4,
            10
        )),
        h402("/records/order/0/field")
    );
    let order: Vec<_> = (0..3).map(|_| json!({"field": "name"})).collect();
    assert_eq!(
        refused(parse(
            &json!({"fields": [], "limit": 1, "order": order}),
            2,
            10
        )),
        Some(("ZN-H412", Some("/records/order".to_owned())))
    );
}

#[test]
fn a_related_list_is_refused_at_its_field() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let fields = ["title", "tags"];
    let Ok(sel) = select(&reg.rights(item, &roles), Some(&fields), Defaults::Columns) else {
        panic!("selection");
    };
    let e = no_related(&sel, &fields).err();
    assert_eq!(
        e.map(|e| (e.status, e.code, e.pointer)),
        Some((
            StatusCode::BAD_REQUEST,
            "ZN-H407",
            Some("/records/fields/1".to_owned())
        ))
    );
    let Ok(plain) = select(
        &reg.rights(item, &roles),
        Some(&fields[..1]),
        Defaults::Columns,
    ) else {
        panic!("selection");
    };
    assert!(no_related(&plain, &fields[..1]).is_ok());
}

#[test]
fn a_pointer_is_placed_under_records() {
    assert_eq!(
        under(ApiError::shape("/limit", "x")).pointer.as_deref(),
        Some("/records/limit")
    );
    assert_eq!(
        under(ApiError::internal("x")).pointer.as_deref(),
        Some("/records")
    );
}

#[test]
fn the_page_keyset_joins_the_filter_only_after_a_cursor() {
    let (Ok(t0), Ok(state), Ok(id)) = (ident("t0"), ident("state"), ident("id")) else {
        panic!("names");
    };
    let c = Col {
        alias: t0,
        column: state,
    };
    let filter = Cond::Cmp {
        col: Col {
            alias: c.alias.clone(),
            column: id,
        },
        op: CmpOp::Gt,
        value: Value::Int(0),
    };
    let order = [OrderBy {
        col: c,
        dir: Dir::Asc,
        nulls_first: false,
    }];
    assert_eq!(past(&filter, &order, None, &[true]), filter);
    let after = [Some(Value::Text("open".into()))];
    let Cond::And(parts) = past(&filter, &order, Some(&after), &[false]) else {
        panic!("a keyset joins the filter");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(parts.first(), Some(&filter));
    assert_eq!(parts.get(1), Some(&keyset(&order, &after, &[false])));
}

// ── The key path of the records (#841) ──

#[test]
fn the_records_take_a_lateral_per_group_only_where_an_index_leads_with_the_keys() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("demo:item");
    };
    let cols = |names: &[&str]| -> Vec<Col> {
        names
            .iter()
            .map(|n| {
                let (Ok(alias), Ok(column)) = (ident("t0"), ident(n)) else {
                    panic!("names");
                };
                Col { alias, column }
            })
            .collect()
    };
    // `state` (only a negated rule names it: no index), and with it a ref: split by count, at the
    // operator's setting.
    let scan = KeyPath::Scan {
        rows: 37,
        walk: zn_sql::query::Walk::Laterals,
    };
    assert_eq!(key_path(item, &cols(&["state"]), &[], 37), scan);
    assert_eq!(key_path(item, &cols(&["state", "group"]), &[], 37), scan);
    assert_eq!(key_path(item, &cols(&["weight"]), &[], 37), scan);
    assert_eq!(
        key_path(item, &cols(&["state"]), &[], 0),
        KeyPath::Scan {
            rows: 0,
            walk: zn_sql::query::Walk::Laterals,
        }
    );
    // A ref's index, the order's index (`title`), a unique constraint (`email`), the creator's
    // rule path (`created_by`): a range per group. No grouping: one group, read like a list.
    for indexed in [&["group"][..], &["title"], &["email"], &["created_by"], &[]] {
        assert_eq!(
            key_path(item, &cols(indexed), &[], 37),
            KeyPath::Index,
            "{indexed:?}"
        );
    }
}

// ── The walk's choice (#881) ──

#[test]
fn large_groups_are_walked_only_along_an_order_an_index_holds_whole() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("demo:item");
    };
    let term = |name: &str, dir: Dir| {
        let (Ok(alias), Ok(column)) = (ident("t0"), ident(name)) else {
            panic!("names");
        };
        OrderBy {
            col: Col { alias, column },
            dir,
            nulls_first: false,
        }
    };
    let state = {
        let (Ok(alias), Ok(column)) = (ident("t0"), ident("state")) else {
            panic!("names");
        };
        vec![Col { alias, column }]
    };
    // The model's order, `title` then `id`: the planner's order index holds it whole.
    let titled = [term("title", Dir::Asc), term("id", Dir::Asc)];
    assert_eq!(item.held(&titled), 2);
    assert_eq!(
        key_path(item, &state, &titled, 37),
        KeyPath::Scan {
            rows: 37,
            walk: Walk::Order {
                seek: Seek::Extreme
            },
        }
    );
    // A caller's order no index holds (`weight`), or holds only in part: the laterals.
    for order in [
        vec![term("weight", Dir::Asc), term("id", Dir::Asc)],
        vec![
            term("title", Dir::Asc),
            term("weight", Dir::Asc),
            term("id", Dir::Asc),
        ],
    ] {
        assert!(item.held(&order) < order.len());
        assert_eq!(
            key_path(item, &state, &order, 37),
            KeyPath::Scan {
                rows: 37,
                walk: Walk::Laterals,
            },
            "{order:?}"
        );
    }
    // An indexed key still reads a range per group, whatever the order.
    let (Ok(alias), Ok(column)) = (ident("t0"), ident("group")) else {
        panic!("names");
    };
    assert_eq!(
        key_path(item, &[Col { alias, column }], &titled, 37),
        KeyPath::Index
    );
}

#[test]
fn the_seek_is_named_for_every_field_kind() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("demo:item");
    };
    // Each field by its own column (a file's is not its name); `id` is no field.
    let at = |name: &str| {
        let column = if let Some(c) = item.field(name).and_then(|f| f.column()) {
            c.clone()
        } else {
            let Ok(c) = ident(name) else {
                panic!("{name}");
            };
            c
        };
        seek(item, &column)
    };
    assert_eq!(at("enabled"), Seek::Bool);
    for name in [
        "title", "body", "email", "weight", "ratio", "unit", "due", "seen_at", "state", "id",
    ] {
        assert_eq!(at(name), Seek::Extreme, "{name}");
    }
    for name in ["data", "attachment"] {
        assert_eq!(at(name), Seek::None, "{name}");
    }
}
