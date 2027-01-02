//! Every model and field of a set of manifests, keyed by stable ids, with where each was declared.

use std::collections::{BTreeMap, HashMap};

use zn_engine::check::Finding;
use zn_engine::manifest::{Field, Manifest, Model};
use zn_engine::physical::{FieldKey, ModelKey};

use crate::code;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelEntry<'a> {
    /// The owning module.
    pub module: &'a str,
    pub model: &'a Model,
    /// Index into the owning manifest's `models`.
    pub index: usize,
}

impl ModelEntry<'_> {
    pub fn pointer(&self) -> String {
        format!("/models/{}", self.index)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FieldEntry<'a> {
    pub field: &'a Field,
    /// JSON pointer into the declaring module's manifest.
    pub pointer: String,
}

#[derive(Debug, Default)]
pub(crate) struct Inventory<'a> {
    pub models: BTreeMap<ModelKey, ModelEntry<'a>>,
    pub fields: BTreeMap<FieldKey, FieldEntry<'a>>,
    by_id: HashMap<&'a str, ModelKey>,
}

impl<'a> Inventory<'a> {
    /// Indexes `manifests`; duplicate stable ids and extensions of unknown models become findings.
    pub fn build(manifests: &'a [Manifest]) -> (Self, Vec<Finding>) {
        let mut inv = Self::default();
        let mut findings = Vec::new();
        for manifest in manifests {
            let module = manifest.module.name.as_str();
            for (index, model) in manifest.models.iter().enumerate() {
                let key = ModelKey {
                    module: module.to_owned(),
                    stable_id: model.stable_id,
                };
                if inv.models.contains_key(&key) {
                    findings.push(code::error(
                        code::DUPLICATE_STABLE_ID,
                        module,
                        &format!("/models/{index}/stable_id"),
                        format!(
                            "model {} reuses stable id {} of another model in {module}",
                            model.id, model.stable_id
                        ),
                        Some("give each model its own id from schema.lock.json".into()),
                    ));
                    continue;
                }
                inv.by_id
                    .entry(model.id.as_str())
                    .or_insert_with(|| key.clone());
                inv.models.insert(
                    key,
                    ModelEntry {
                        module,
                        model,
                        index,
                    },
                );
            }
        }
        for manifest in manifests {
            let module = manifest.module.name.as_str();
            for (index, model) in manifest.models.iter().enumerate() {
                let key = ModelKey {
                    module: module.to_owned(),
                    stable_id: model.stable_id,
                };
                let base = format!("/models/{index}/fields");
                inv.add_fields(&key, module, &base, &model.fields, &mut findings);
            }
            for (index, extension) in manifest.extensions.iter().enumerate() {
                let Some(key) = inv.model_key(&extension.target).cloned() else {
                    findings.push(code::error(
                        code::UNKNOWN_TARGET,
                        module,
                        &format!("/extensions/{index}/target"),
                        format!("extension target {} is not installed", extension.target),
                        Some("extend a model of a module listed in depends".into()),
                    ));
                    continue;
                };
                let base = format!("/extensions/{index}/fields");
                inv.add_fields(&key, module, &base, &extension.fields, &mut findings);
            }
        }
        (inv, findings)
    }

    fn add_fields(
        &mut self,
        model: &ModelKey,
        declared_by: &str,
        base: &str,
        fields: &'a [Field],
        findings: &mut Vec<Finding>,
    ) {
        for (index, field) in fields.iter().enumerate() {
            let key = FieldKey {
                model: model.clone(),
                declared_by: declared_by.to_owned(),
                stable_id: field.stable_id,
            };
            let pointer = format!("{base}/{index}");
            if self.fields.contains_key(&key) {
                findings.push(code::error(
                    code::DUPLICATE_STABLE_ID,
                    declared_by,
                    &format!("{pointer}/stable_id"),
                    format!(
                        "field {} reuses stable id {} of another field {declared_by} declares on this model",
                        field.name, field.stable_id
                    ),
                    Some("give each field its own id from schema.lock.json".into()),
                ));
                continue;
            }
            self.fields.insert(key, FieldEntry { field, pointer });
        }
    }

    /// Without the models and fields other modules than `modules` declare.
    pub fn only(mut self, modules: &[Manifest]) -> Self {
        let named = |name: &str| modules.iter().any(|m| m.module.name == name);
        self.models.retain(|key, _| named(&key.module));
        self.fields.retain(|key, _| named(&key.declared_by));
        self
    }

    pub fn model_key(&self, model_id: &str) -> Option<&ModelKey> {
        self.by_id.get(model_id)
    }

    /// Fields of `model`, owner's and extensions', in key order.
    pub fn fields_of<'s>(
        &'s self,
        model: &'s ModelKey,
    ) -> impl Iterator<Item = (&'s FieldKey, &'s FieldEntry<'a>)> {
        self.fields
            .iter()
            .filter(move |(key, _)| &key.model == model)
    }

    /// The owner's own field called `name` on `model`.
    pub fn own_field<'s>(
        &'s self,
        model: &'s ModelKey,
        name: &'s str,
    ) -> Option<(&'s FieldKey, &'s FieldEntry<'a>)> {
        self.fields_of(model)
            .find(|(key, entry)| key.declared_by == model.module && entry.field.name == name)
    }
}
