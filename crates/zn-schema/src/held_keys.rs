//! The foreign keys a held bridge keeps in the database (docs/decisions.md 5 "A held bridge",
//! #1083): no registry knows them while it waits, and a delete follows them all the same.

use zn_engine::manifest::{Field, FieldKind, OnDelete};
use zn_engine::physical::{Catalog, FieldKey, LINK_SOURCE, LINK_TARGET, ModelKey};
use zn_sql::{Ident, IdentError};

use crate::modules::{Held, Kept};

/// A foreign key between two model tables, or from a link table to one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldKey {
    /// The table that holds the key, and its column.
    pub table: Ident,
    pub column: Ident,
    /// The table it points at.
    pub target: Ident,
    pub on_delete: OnDelete,
    /// `table` is the link table of a `ref_many` field: its rows are no records.
    pub link: bool,
}

/// The keys of the bridges of `held` in the tables and columns `catalog` names: each reference's
/// one, and both of each link table. The models they join are found by stable id, so a rename made
/// meanwhile changes nothing. A reference from or to a model the catalog does not name has none.
///
/// # Errors
/// Never in practice: every name was made by an install.
pub fn held_keys<'a>(
    held: impl IntoIterator<Item = &'a Held>,
    catalog: &Catalog,
) -> Result<Vec<HeldKey>, IdentError> {
    let mut keys = Vec::new();
    for kept in held.into_iter().filter_map(|h| h.kept.as_ref()) {
        let module = &kept.manifest.module.name;
        let own = kept.manifest.models.iter().map(|m| (&m.id, &m.fields));
        let added = kept.manifest.extensions.iter();
        for (model, fields) in own.chain(added.map(|e| (&e.target, &e.fields))) {
            let Some(owner) = kept.key(model) else {
                continue;
            };
            let table = catalog.table(&owner, model)?;
            for field in fields {
                let key = FieldKey {
                    model: owner.clone(),
                    declared_by: module.clone(),
                    stable_id: field.stable_id,
                };
                add(&mut keys, kept, (&key, field), &table, catalog)?;
            }
        }
    }
    Ok(keys)
}

/// The keys of `field` on `table`.
fn add(
    keys: &mut Vec<HeldKey>,
    kept: &Kept,
    (key, field): (&FieldKey, &Field),
    table: &Ident,
    catalog: &Catalog,
) -> Result<(), IdentError> {
    let pointed = |target: &str| {
        kept.key(target)
            .map(|model| catalog.table(&model, target))
            .transpose()
    };
    match &field.kind {
        FieldKind::Ref { target, on_delete } => {
            if let Some(target) = pointed(target)? {
                keys.push(HeldKey {
                    table: table.clone(),
                    column: catalog.field_column(key, field)?,
                    target,
                    on_delete: *on_delete,
                    link: false,
                });
            }
        }
        FieldKind::RefMany { target } => {
            let link = catalog.link_table(key, table, &field.name)?;
            let ends = [
                (LINK_SOURCE, Some(table.clone())),
                (LINK_TARGET, pointed(target)?),
            ];
            for (column, end) in ends {
                if let Some(target) = end {
                    keys.push(HeldKey {
                        table: link.clone(),
                        column: Ident::new(column)?,
                        target,
                        on_delete: OnDelete::Cascade,
                        link: true,
                    });
                }
            }
        }
        _ => {}
    }
    Ok(())
}

impl Kept {
    /// The model called `id` in this bridge's definitions, its own or another module's.
    fn key(&self, id: &str) -> Option<ModelKey> {
        let own = self.manifest.models.iter().find(|m| m.id == id);
        own.map(|m| ModelKey {
            module: self.manifest.module.name.clone(),
            stable_id: m.stable_id,
        })
        .or_else(|| self.owners.get(id).cloned())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::modules::{Recorded, modules};

    fn ident(name: &str) -> Ident {
        Ident::new(name).expect("a name")
    }

    /// `joined` held: on `contacts:tag` a `restrict` to the contact and a link to it; of its own a
    /// model with a `cascade` to the tag and a `set_null` to itself. The tag has another name by
    /// now, and keeps its first table.
    #[test]
    fn the_keys_are_named_by_what_was_installed() {
        let model = |id: &str, stable_id: u32, fields: serde_json::Value| json!({"id": id, "stable_id": stable_id, "label": id, "help": "", "fields": fields});
        let field = |name: &str, stable_id: u32, kind: serde_json::Value| json!({"name": name, "stable_id": stable_id, "label": name, "help": "", "type": kind});
        let to = |target: &str, on_delete: &str| json!({"kind": "ref", "target": target, "on_delete": on_delete});
        let module = |name: &str, bridge: bool, depends: &[&str], rest: serde_json::Value| {
            let mut manifest = json!({"format": 1, "module": {"name": name, "version": "1.0.0",
                "framework": "^0.1", "label": name, "summary": name, "bridge": bridge,
                "depends": depends}});
            for (key, value) in rest.as_object().into_iter().flatten() {
                manifest[key] = value.clone();
            }
            serde_json::from_value::<zn_engine::manifest::Manifest>(manifest).expect("valid")
        };
        let contacts = module(
            "contacts",
            false,
            &[],
            json!({"models": [model("contacts:contact", 1, json!([])),
                              model("contacts:tag", 2, json!([]))]}),
        );
        let joined = module(
            "joined",
            true,
            &["sales"],
            json!({
                "models": [model("joined:link", 1, json!([
                    field("tag", 1, to("contacts:tag", "cascade")),
                    field("above", 2, to("joined:link", "set_null")),
                ]))],
                "extensions": [{"target": "contacts:tag", "fields": [
                    field("owner", 1, to("contacts:contact", "restrict")),
                    field("people", 2, json!({"kind": "ref_many", "target": "contacts:contact"})),
                    field("note", 3, json!({"kind": "text"})),
                ]}]
            }),
        );
        let recorded = [
            contacts.clone(),
            module("sales", false, &[], json!({})),
            joined.clone(),
        ];
        let judged = modules(
            &[contacts, joined],
            &Recorded {
                installed: &recorded,
                held: &[],
            },
        );
        let tag = ModelKey {
            module: "contacts".into(),
            stable_id: 2,
        };
        let mut catalog = Catalog::default();
        catalog.insert_table(tag.clone(), ident("contacts_label"));
        let owner = FieldKey {
            model: tag,
            declared_by: "joined".into(),
            stable_id: 1,
        };
        catalog.insert_column(owner, ident("keeper"));
        let shown: Vec<String> = held_keys(judged.held(), &catalog)
            .expect("named")
            .iter()
            .map(|k| {
                let link = if k.link { " (link)" } else { "" };
                let [table, column, target] =
                    [&k.table, &k.column, &k.target].map(|name| name.as_str());
                format!("{table}.{column} -> {target} {:?}{link}", k.on_delete)
            })
            .collect();
        assert_eq!(
            shown,
            [
                "joined_link.tag -> contacts_label Cascade",
                "joined_link.above -> joined_link SetNull",
                "contacts_label.keeper -> contacts_contact Restrict",
                "contacts_label__people.source -> contacts_label Cascade (link)",
                "contacts_label__people.target -> contacts_contact Cascade (link)",
            ]
        );
    }
}
