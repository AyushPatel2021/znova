//! Field selection and record building on the demo fixture.

use zn_sql::query::Value;

use super::*;
use crate::records::demo;

fn names(sel: &Selection<'_>) -> (Vec<String>, Vec<String>) {
    (
        sel.names.iter().map(|n| (*n).to_owned()).collect(),
        sel.related.iter().map(|r| r.field.name.clone()).collect(),
    )
}

#[test]
fn the_default_selection_is_every_readable_stored_field() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let sel = select(&reg.rights(item, &roles), None, Defaults::WithLinks).map_err(|e| e.message);
    let (columns, related) = sel.as_ref().map_or_else(|_| Default::default(), names);
    assert_eq!(&columns[..6], SYSTEM.as_slice());
    for hidden in ["token", "score", "notes", "tags"] {
        assert!(
            !columns.iter().any(|c| c == hidden),
            "{hidden} in {columns:?}"
        );
    }
    for shown in ["title", "total", "attachment", "code", "group"] {
        assert!(columns.iter().any(|c| c == shown), "{shown} missing");
    }
    assert_eq!(related, ["tags"]);
    assert_eq!(sel.map(|s| s.columns.len()), Ok(columns.len()));
}

#[test]
fn requested_fields_are_checked_with_pointers() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let sel = select(
        &reg.rights(item, &roles),
        Some(&["title", "id", "notes", "title", "tags", "notes"]),
        Defaults::Columns,
    );
    let (columns, related) = sel.as_ref().map_or_else(|_| Default::default(), names);
    assert_eq!(columns.len(), 7, "{columns:?}");
    assert_eq!(columns.last().map(String::as_str), Some("title"));
    // The selection follows the model's field order, not the request.
    assert_eq!(related, ["tags", "notes"]);
    for (fields, pointer) in [
        (vec!["title", "token"], "/fields/1"),
        (vec!["nope"], "/fields/0"),
        (vec!["score"], "/fields/0"),
    ] {
        let e = select(&reg.rights(item, &roles), Some(&fields), Defaults::Columns).err();
        assert_eq!(
            e.map(|e| (e.code, e.pointer)),
            Some(("ZN-H407", Some(pointer.to_owned()))),
            "{fields:?}"
        );
    }
}

#[test]
fn ref_columns_are_marked_with_their_targets() {
    let reg = demo();
    let (Some(item), Some(unit), Some(group)) = (
        reg.model("demo:item"),
        reg.model("demo:unit").map(Model::handle),
        reg.model("demo:group").map(Model::handle),
    ) else {
        panic!("fixture models");
    };
    let roles = reg.role_set(["demo:user"]);
    let Ok(sel) = select(
        &reg.rights(item, &roles),
        Some(&["title", "group", "tags"]),
        Defaults::Columns,
    ) else {
        panic!("selection");
    };
    assert_eq!(sel.refs, [(7, group)]);
    let Ok(all) = select(&reg.rights(item, &roles), None, Defaults::WithLinks) else {
        panic!("selection");
    };
    let named: Vec<(&str, ModelRef)> = all.refs.iter().map(|&(i, t)| (all.names[i], t)).collect();
    assert_eq!(named, [("unit", unit), ("group", group)]);
}

#[test]
fn children_sub_fields_select_the_child_rows() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let Ok(sel) = select(
        &reg.rights(item, &roles),
        Some(&["title", "notes.text", "notes.item", "notes.id"]),
        Defaults::Columns,
    ) else {
        panic!("selection");
    };
    let (_, related) = names(&sel);
    assert_eq!(related, ["notes"]);
    let rows = sel.related[0].rows.as_ref().map(|r| r.names.clone());
    let mut want: Vec<&str> = SYSTEM.to_vec();
    want.extend(["item", "text"]);
    assert_eq!(rows, Some(want));
    // The child's `ref` column is marked like a root one.
    let refs = sel.related[0].rows.as_ref().map(|r| r.refs.len());
    assert_eq!(refs, Some(1));
    // Without sub-fields the field reads as ids.
    let Ok(ids) = select(
        &reg.rights(item, &roles),
        Some(&["notes"]),
        Defaults::Columns,
    ) else {
        panic!("selection");
    };
    assert!(ids.related[0].rows.is_none());
    for (fields, pointer) in [
        (vec!["title.x"], "/fields/0"),
        (vec!["tags.name"], "/fields/0"),
        (vec!["notes", "notes.nope"], "/fields/1"),
        (vec!["nope.text"], "/fields/0"),
    ] {
        let e = select(&reg.rights(item, &roles), Some(&fields), Defaults::Columns).err();
        assert_eq!(
            e.map(|e| (e.code, e.pointer)),
            Some(("ZN-H407", Some(pointer.to_owned()))),
            "{fields:?}"
        );
    }
    assert_eq!(row_id(&vec![Some(Value::Text("x".into()))]), None);
    assert_eq!(row_id(&vec![Some(Value::Int(4))]), Some(4));
}

#[test]
fn a_read_of_many_leaves_ref_many_out_of_its_default() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let (Ok(many), Ok(one)) = (
        select(&reg.rights(item, &roles), None, Defaults::Columns),
        select(&reg.rights(item, &roles), None, Defaults::WithLinks),
    ) else {
        panic!("selection");
    };
    let ((many_columns, many_related), (one_columns, one_related)) = (names(&many), names(&one));
    assert!(many_related.is_empty(), "{many_related:?}");
    assert_eq!(one_related, ["tags"]);
    // The stored columns are the same either way; only the links differ.
    assert_eq!(many_columns, one_columns);
    // Asked for by name, a read of many returns it.
    let Ok(named) = select(
        &reg.rights(item, &roles),
        Some(&["tags"]),
        Defaults::Columns,
    ) else {
        panic!("selection");
    };
    assert_eq!(names(&named).1, ["tags"]);
}

/// audit2 B1: every order of one set of fields is one selection, in the model's field order, so it
/// renders one SQL text (one prepared statement).
#[test]
fn every_order_of_one_set_of_fields_is_one_selection() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    let roles = reg.role_set(["demo:user"]);
    let pick = |fields: &[&str]| {
        select(&reg.rights(item, &roles), Some(fields), Defaults::Columns)
            .map(|s| (names(&s), s.columns.clone()))
            .map_err(|e| e.message)
    };
    let a = pick(&["title", "code", "tags", "notes"]);
    let b = pick(&["notes", "code", "tags", "title"]);
    assert!(a.is_ok(), "{a:?}");
    assert_eq!(a, b);
    // The field order is the model's.
    let order: Vec<&str> = item
        .fields()
        .iter()
        .map(|f| f.name.as_str())
        .filter(|n| ["title", "code"].contains(n))
        .collect();
    let columns = a.map_or_default(|((c, _), _)| c[6..].to_vec());
    assert_eq!(columns, order);
}

/// A `ref_many` or `children` field into a model the caller may not read is left out of the default
/// and, named, answers byte for byte like a name that does not exist, with a sub-field too.
#[test]
fn a_list_into_an_unreadable_model_is_like_an_unknown_field() {
    let reg = demo();
    let Some(item) = reg.model("demo:item") else {
        panic!("no item");
    };
    // No role: every model of the fixture is unreadable, the item's own fields are not.
    let nobody = zn_engine::registry::RoleSet::default();
    let rights = reg.rights(item, &nobody);
    let Ok(all) = select(&rights, None, Defaults::WithLinks) else {
        panic!("selection");
    };
    let (columns, related) = names(&all);
    assert!(related.is_empty(), "{related:?}");
    // The id of a `ref` is the item's own value.
    assert!(columns.iter().any(|c| c == "group"), "{columns:?}");
    let refusal = |name: &str| {
        let e = select(&rights, Some(&["title", name]), Defaults::Columns).err();
        e.map(|e| {
            (
                e.status,
                e.code,
                e.pointer,
                e.message.replace(name, "<name>"),
                e.fix,
            )
        })
    };
    let missing = refusal("nope");
    assert!(missing.is_some());
    for name in ["tags", "notes", "token"] {
        assert_eq!(refusal(name), missing, "{name}");
    }
    // A sub-field is named by its head, as under a name that does not exist.
    let under = |head: &str| {
        let asked = format!("{head}.text");
        let e = select(&rights, Some(&[asked.as_str()]), Defaults::Columns).err();
        e.map(|e| (e.code, e.pointer, e.message.replace(head, "<name>"), e.fix))
    };
    let missing = under("nope");
    assert!(missing.is_some());
    for name in ["tags", "notes", "token"] {
        assert_eq!(under(name), missing, "{name}");
    }
}
