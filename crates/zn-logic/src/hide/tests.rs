//! The hiding terms name a model's `cascade` references only, and a relation's join column once.

use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;

use super::*;

fn registry() -> Registry {
    let texts = [
        include_str!("../../../../spec/examples/base/dist/manifest.json"),
        include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
        include_str!("../../../../spec/examples/sales/dist/manifest.json"),
    ];
    let manifests: Vec<Manifest> = texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn model<'r>(reg: &'r Registry, id: &str) -> &'r Model {
    reg.model(id).unwrap_or_else(|| panic!("no {id}"))
}

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
}

/// A `(table, column)` or `(column, table)` pair, as names.
type Pair = (String, String);

/// The term's own record and its named columns as `(column, table)`.
fn parts(c: &Cond) -> (Option<Pair>, Vec<Pair>) {
    let Cond::Cascade(term) = c else {
        panic!("not a job term: {c:?}");
    };
    let CascadeTerm::Without(w) = term.as_ref() else {
        panic!("not a hiding term: {term:?}");
    };
    assert_eq!(w.jobs, Jobs::Hiding);
    let row = w.row.as_ref().map(|(t, c)| {
        assert_eq!(c.alias.as_str(), "t0");
        (t.as_str().to_owned(), c.column.as_str().to_owned())
    });
    let refs = w
        .refs
        .iter()
        .map(|(c, t)| {
            assert_eq!(c.alias.as_str(), "t0");
            (c.column.as_str().to_owned(), t.as_str().to_owned())
        })
        .collect();
    (row, refs)
}

fn pair(a: &str, b: &str) -> Pair {
    (a.to_owned(), b.to_owned())
}

#[test]
fn a_rows_term_names_its_cascade_references_only() {
    let reg = registry();
    let t0 = id("t0");
    let line = model(&reg, "sales:order_line");
    let order = model(&reg, "sales:order");
    // A line goes with its order (cascade).
    let (row, refs) = parts(&hidden(&reg, line, &t0, None).unwrap());
    assert_eq!(row, Some(pair("sales_order_line", "id")));
    assert_eq!(refs, [pair("order", "sales_order")]);
    // An order's references (customer, currency, salesperson, company) do not cascade.
    let (row, refs) = parts(&hidden(&reg, order, &t0, None).unwrap());
    assert_eq!(row, Some(pair("sales_order", "id")));
    assert_eq!(refs, []);
    // A contact's set-null references do not either.
    let contact = model(&reg, "contacts:contact");
    assert_eq!(parts(&hidden(&reg, contact, &t0, None).unwrap()).1, []);
}

#[test]
fn the_join_column_of_a_relation_is_named_once() {
    let reg = registry();
    let t0 = id("t0");
    let line = model(&reg, "sales:order_line");
    let contact = model(&reg, "contacts:contact");
    // `lines` reaches a line by `order`, already a cascade reference: once.
    let order_col = id("order");
    let orders = id("sales_order");
    let (_, refs) = parts(&hidden(&reg, line, &t0, Some((&order_col, &orders))).unwrap());
    assert_eq!(refs, [pair("order", "sales_order")]);
    // `people` reaches a contact by its set-null `parent`: named, so a hidden parent has no
    // children either.
    let parent = id("parent");
    let contacts = id("contacts_contact");
    let (_, refs) = parts(&hidden(&reg, contact, &t0, Some((&parent, &contacts))).unwrap());
    assert_eq!(refs, [pair("parent", "contacts_contact")]);
}

#[test]
fn only_a_model_with_cascade_references_can_be_attached() {
    let reg = registry();
    let t0 = id("t0");
    assert_eq!(unattached(&reg, model(&reg, "sales:order"), &t0), None);
    let line = unattached(&reg, model(&reg, "sales:order_line"), &t0).unwrap();
    assert_eq!(parts(&line), (None, vec![pair("order", "sales_order")]));
}

#[test]
fn a_link_row_goes_with_either_end() {
    let reg = registry();
    let r = id("t0");
    let user = model(&reg, "base:user");
    let role = model(&reg, "base:role");
    let (row, refs) = parts(&link(user, role, &r).unwrap());
    assert_eq!(row, None);
    assert_eq!(
        refs,
        [
            pair(LINK_SOURCE, user.table.as_str()),
            pair(LINK_TARGET, role.table.as_str())
        ]
    );
}

// ── the widest model (rule 18) | #833 step 4 ──

/// The examples' registry with `sales:wide`, a model of `refs` `cascade` references to orders.
fn wide_registry(refs: u32) -> Registry {
    let mut sales: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../spec/examples/sales/dist/manifest.json"
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let mut fields = vec![serde_json::json!({
        "name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
        "type": {"kind": "string", "max": 40}, "pii": false
    })];
    for i in 1..=refs {
        fields.push(serde_json::json!({
            "name": format!("r{i}"), "stable_id": i + 1, "label": format!("R{i}"),
            "help": "An order it goes with",
            "type": {"kind": "ref", "target": "sales:order", "on_delete": "cascade"}
        }));
    }
    sales["models"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no models"))
        .push(serde_json::json!({
            "id": "sales:wide", "stable_id": 99, "label": "Wide",
            "help": "A row going with many orders", "fields": fields
        }));
    let texts = [
        include_str!("../../../../spec/examples/base/dist/manifest.json"),
        include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
    ];
    let mut manifests: Vec<Manifest> = texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    manifests.push(serde_json::from_value(sales).unwrap_or_else(|e| panic!("{e}")));
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

/// A model with 32 `cascade` references: its hiding term names each with its own id, one probe and
/// one bound model name apiece, so the statement carrying it stays far inside `MAX_PARAMS` and the
/// term inside `MAX_ARM_NODES` for any arms a read takes.
#[test]
fn the_widest_models_term_stays_within_its_bounds() {
    use zn_sql::query::{Select, TableRef, TenantId};
    let reg = wide_registry(32);
    let wide = model(&reg, "sales:wide");
    let t0 = id("t0");
    let term = hidden(&reg, wide, &t0, None).unwrap();
    let (row, refs) = parts(&term);
    assert_eq!(row, Some(pair("sales_wide", "id")));
    assert_eq!(refs.len(), 32);
    assert!(refs.iter().all(|(_, t)| t == "sales_order"), "{refs:?}");
    assert!(zn_sql::render::arms_fit(&term, 9), "the default arms");
    assert!(
        zn_sql::render::arms_fit(&term, zn_sql::render::MAX_ARM_NODES / 64),
        "128 arms"
    );
    let q = Select {
        tenant: TenantId(1),
        from: TableRef {
            table: wide.table.clone(),
            alias: t0.clone(),
        },
        columns: vec![Col {
            alias: t0,
            column: id("id"),
        }],
        filter: term,
        order: vec![],
        limit: None,
        offset: None,
    };
    let st = zn_sql::render::select_for_update(&q, zn_sql::query::RowLock::NoKeyUpdate).unwrap();
    assert_eq!(
        st.params.len(),
        1 + 33,
        "the tenant, then one model name per probe"
    );
    assert!(st.params.len() < zn_sql::render::MAX_PARAMS);
}
