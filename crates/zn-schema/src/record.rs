//! The installed record after a plan is applied: what the next plan compares against.
//!
//! Normally that is the target manifests themselves. A dev build (files switched off in `module.ts`)
//! leaves out models and extension fields whose tables, columns and data stay in the database, so the
//! record keeps their previous definitions: when the file is switched back on, the next plan sees an
//! existing model (and plans only what the file changed meanwhile), never a new one whose table exists.
//!
//! A kept extension is matched to its owner's model by the owner's stable key, not by the model id it
//! was written against: when the owner renames the model in the same plan, the kept extension is
//! rewritten to the model's current id, so the next plan still finds its target.

use zn_engine::manifest::Manifest;

/// The manifests to record as installed once a plan from `installed` to `target` has run: `target`,
/// with each model and extension whose file a target module disables carried over from `installed`, and
/// `disabled` cleared (the record says what the database holds, not what was loaded). A planner input
/// only: kept models come without their access entries and rules, so the server never loads it.
#[must_use]
pub fn installed_after(installed: &[Manifest], target: &[Manifest]) -> Vec<Manifest> {
    target
        .iter()
        .map(|manifest| {
            let mut record = manifest.clone();
            if !manifest.is_dev_build() {
                return record;
            }
            let name = &manifest.module.name;
            if let Some(before) = installed.iter().find(|m| &m.module.name == name) {
                let kept_models = before
                    .models
                    .iter()
                    .filter(|m| manifest.disables_model(&m.id))
                    .filter(|m| !manifest.models.iter().any(|r| r.stable_id == m.stable_id));
                record.models.extend(kept_models.cloned());
                for extension in &before.extensions {
                    let current = current_id(installed, target, &extension.target);
                    let off = manifest.disables_model(&current)
                        || manifest.disables_model(&extension.target);
                    let loaded = manifest.extensions.iter().any(|r| r.target == current);
                    if off && !loaded {
                        let mut kept = extension.clone();
                        kept.target = current;
                        record.extensions.push(kept);
                    }
                }
            }
            record.module.disabled.clear();
            record
        })
        .collect()
}

/// The id `model_id` (an installed model) has among `target`: found through its owner's stable id, so
/// a rename in the same plan is followed; `model_id` itself when the owner or the model is gone.
#[must_use]
pub fn current_id<'a>(
    installed: impl IntoIterator<Item = &'a Manifest>,
    target: &[Manifest],
    model_id: &str,
) -> String {
    let Some((owner, _)) = model_id.split_once(':') else {
        return model_id.to_owned();
    };
    let stable = installed
        .into_iter()
        .filter(|m| m.module.name == owner)
        .flat_map(|m| &m.models)
        .find(|m| m.id == model_id)
        .map(|m| m.stable_id);
    stable
        .and_then(|stable| {
            target
                .iter()
                .filter(|m| m.module.name == owner)
                .flat_map(|m| &m.models)
                .find(|m| m.stable_id == stable)
        })
        .map_or_else(|| model_id.to_owned(), |m| m.id.clone())
}
