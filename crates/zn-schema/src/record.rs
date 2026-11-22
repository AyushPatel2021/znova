//! The installed record after a plan is applied: what the next plan compares against.
//!
//! Normally that is the target manifests themselves. A dev build (files switched off in `module.ts`)
//! leaves out models and extension fields whose tables, columns and data stay in the database, so the
//! record keeps their previous definitions: when the file is switched back on, the next plan sees an
//! existing model (and plans only what the file changed meanwhile), never a new one whose table exists.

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
                let kept_extensions = before
                    .extensions
                    .iter()
                    .filter(|e| manifest.disables_model(&e.target))
                    .filter(|e| !manifest.extensions.iter().any(|r| r.target == e.target));
                record.extensions.extend(kept_extensions.cloned());
            }
            record.module.disabled.clear();
            record
        })
        .collect()
}
