//! What a delete of each demo model relies on (`tests/fixtures/demo.json`): `demo:note` refers to
//! `demo:item` by a `cascade` reference, `demo:item` to `demo:unit` (restrict) and `demo:group`
//! (set null) and to `demo:tag` through its `tags` link table, and `demo:price` to `demo:unit`.

use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;

use super::*;

fn registry() -> Registry {
    let manifests: Vec<Manifest> =
        serde_json::from_str(include_str!("../../../tests/fixtures/demo.json"))
            .unwrap_or_else(|e| panic!("{e}"));
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn of(reg: &Registry, id: &str) -> Relied {
    let plan = Plan::new(reg);
    let model = reg.model(id).unwrap_or_else(|| panic!("no {id}"));
    relied(reg, &plan, model.handle()).unwrap_or_else(|| panic!("{id}"))
}

fn table(reg: &Registry, id: &str) -> String {
    reg.model(id)
        .map_or_else(|| panic!("no {id}"), |m| m.table.as_str().to_owned())
}

#[test]
fn a_root_with_a_cascade_reaches_its_children_and_its_link_table() {
    let reg = registry();
    let (item, note) = (table(&reg, "demo:item"), table(&reg, "demo:note"));
    let link = format!("{item}__tags");
    let got = of(&reg, "demo:item");
    let mut tables = vec![item.clone(), note.clone(), link.clone()];
    tables.sort();
    assert_eq!(got.tables, tables);
    assert_eq!(
        got.expected,
        [
            format!("{link}__source__fk:c"),
            format!("{note}__item__fk:c")
        ]
    );
    assert_eq!(
        got.walk
            .iter()
            .map(|e| format!(
                "{} {} {}",
                e.from.as_str(),
                e.table.as_str(),
                e.column.as_str()
            ))
            .collect::<Vec<_>>(),
        [format!("{item} {note} item")]
    );
    assert_eq!(got.root.as_str(), item);
}

#[test]
fn restrict_and_set_null_keys_are_relied_on_but_never_walked() {
    let reg = registry();
    let (item, price) = (table(&reg, "demo:item"), table(&reg, "demo:price"));
    let unit = of(&reg, "demo:unit");
    assert_eq!(unit.tables, [table(&reg, "demo:unit")]);
    assert_eq!(
        unit.expected,
        [
            format!("{item}__unit__fk:r"),
            format!("{price}__unit__fk:r")
        ]
    );
    assert_eq!(unit.walk.len(), 0);
    let group = of(&reg, "demo:group");
    assert_eq!(group.expected, [format!("{item}__group__fk:n")]);
    assert_eq!(group.walk.len(), 0);
}

#[test]
fn a_link_target_relies_on_the_link_tables_target_key() {
    let reg = registry();
    let link = format!("{}__tags", table(&reg, "demo:item"));
    let tag = of(&reg, "demo:tag");
    let mut tables = vec![table(&reg, "demo:tag"), link.clone()];
    tables.sort();
    assert_eq!(tag.tables, tables);
    assert_eq!(tag.expected, [format!("{link}__target__fk:c")]);
}

#[test]
fn the_digest_follows_the_walk_and_the_keys_and_nothing_else() {
    let reg = registry();
    let item = of(&reg, "demo:item");
    assert_eq!(
        item.digest,
        of(&reg, "demo:item").digest,
        "the same every build"
    );
    let mut other = item.clone();
    other.expected.pop();
    assert_ne!(
        digest(&other.walk, &other.expected),
        item.digest,
        "a key less"
    );
    let mut moved = item.clone();
    moved.walk.clear();
    assert_ne!(
        digest(&moved.walk, &moved.expected),
        item.digest,
        "an edge less"
    );
    // A key moved across the lists' border reads apart.
    assert_ne!(
        digest(&[], &["a".to_owned(), "b".to_owned()]),
        digest(&[], &["ab".to_owned()])
    );
    assert_ne!(of(&reg, "demo:unit").digest, of(&reg, "demo:price").digest);
}

#[test]
fn a_model_by_its_table_and_none_for_a_table_no_model_holds() {
    let reg = registry();
    let plan = Plan::new(&reg);
    let item = table(&reg, "demo:item");
    assert_eq!(
        relied_by_table(&reg, &plan, &item),
        Some(of(&reg, "demo:item"))
    );
    assert_eq!(relied_by_table(&reg, &plan, "zt_gone"), None);
}

#[test]
fn the_reach_and_the_edges_as_the_statements_take_them() {
    let reg = registry();
    let item = of(&reg, "demo:item");
    let reach = item.reach("public");
    assert_eq!(reach.schema, "public");
    assert_eq!(reach.tables, item.tables.as_slice());
    assert_eq!(reach.expected, item.expected.as_slice());
    let edges = item.edges();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges.first().map(|e| e.column.as_str()), Some("item"));
}
