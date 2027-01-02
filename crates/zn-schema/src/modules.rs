//! Which modules are active, and what the database keeps of the ones that wait: asked once per run
//! and once per server start, and everyone gets this one answer (docs/decisions.md 4 "Visibility",
//! 5 "A held bridge").
//!
//! A bridge is active when every module it lists is installed and active itself; else it waits. One
//! that was active before is **held**: its tables, columns, values and foreign keys stay, its
//! definitions as last active are kept beside the release ([`Kept`]), and nothing plans or loads
//! them until it returns. One that never was active holds nothing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zn_engine::check::Finding;
use zn_engine::manifest::{FieldKind, Manifest};
use zn_engine::physical::{Catalog, ModelKey};
use zn_engine::registry::{Registry, active};

/// The modules of an installation: the active ones and the bridges that wait.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Modules {
    active: Vec<Manifest>,
    held: Vec<Held>,
    before: Vec<Manifest>,
    kept: Vec<Manifest>,
    returning: BTreeMap<String, Vec<String>>,
    /// The entries of the waiting bridges in the record of the installation.
    headers: Vec<Manifest>,
}

/// A bridge that waits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub name: String,
    /// The version on the module path now.
    pub version: String,
    /// The modules it waits for; never empty.
    pub missing: Vec<String>,
    /// What the database keeps of it. `None`: it never was active and holds nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Kept>,
}

/// A held bridge as it was last active.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub manifest: Manifest,
    /// The models of other modules it names (the ones it extends and its reference targets), by the
    /// id it names them with. The stable id follows a rename made while it waits.
    pub owners: BTreeMap<String, ModelKey>,
}

/// What the newest settled release recorded of the modules.
#[derive(Debug, Clone, Copy, Default)]
pub struct Recorded<'a> {
    /// The manifests recorded as installed. A held bridge's entry is its header alone, which
    /// nothing reads from here.
    pub installed: &'a [Manifest],
    /// The bridges it recorded as waiting. Empty for a release of a framework that did not know of
    /// them: each bridge that waits now is then taken as held, with its entry in `installed` as what
    /// it keeps.
    pub held: &'a [Held],
}

impl Recorded<'_> {
    fn held_entry(&self, name: &str) -> Option<&Held> {
        self.held.iter().find(|h| h.name == name)
    }

    /// The recorded manifest of the module `name`, when it was active.
    fn was_active(&self, name: &str) -> Option<&Manifest> {
        if self.held_entry(name).is_some() {
            return None;
        }
        self.installed.iter().find(|m| m.module.name == name)
    }
}

/// Judges `target`, every module on the module path, against what the database holds.
#[must_use]
pub fn modules(target: &[Manifest], recorded: &Recorded<'_>) -> Modules {
    let now = active(target);
    let held: Vec<Held> = now
        .waiting
        .iter()
        .map(|w| {
            let name = &w.manifest.module.name;
            let kept = match recorded.held_entry(name) {
                // Still held: as last active, whatever its manifest or another module says now.
                Some(before) => before.kept.clone(),
                None => recorded
                    .was_active(name)
                    .map(|manifest| Kept::new(manifest, recorded.installed)),
            };
            Held {
                name: name.clone(),
                version: w.manifest.module.version.clone(),
                missing: w.missing.iter().map(|&m| m.to_owned()).collect(),
                kept,
            }
        })
        .collect();
    let headers = now.waiting.iter().map(|w| w.manifest.header()).collect();
    let mut before: Vec<Manifest> = recorded
        .installed
        .iter()
        .filter(|m| recorded.was_active(&m.module.name).is_some())
        .filter(|m| !held.iter().any(|h| h.name == m.module.name))
        .cloned()
        .collect();
    // One that returns, and one taken off the module path: compared from what it kept.
    let (back, gone): (Vec<&Held>, Vec<&Held>) = recorded
        .held
        .iter()
        .filter(|h| !held.iter().any(|w| w.name == h.name))
        .partition(|h| now.modules.iter().any(|m| m.module.name == h.name));
    let compared: Vec<&Kept> = back
        .iter()
        .chain(&gone)
        .filter_map(|h| h.kept.as_ref())
        .collect();
    let waits: Vec<&Kept> = held.iter().filter_map(|h| h.kept.as_ref()).collect();
    let ids = current_ids(
        before
            .iter()
            .chain(compared.iter().chain(&waits).map(|k| &k.manifest)),
    );
    before.extend(compared.iter().map(|k| k.renamed(&ids)));
    let kept = waits.iter().map(|k| k.renamed(&ids)).collect();
    Modules {
        active: now.modules.into_iter().cloned().collect(),
        before,
        kept,
        returning: back
            .iter()
            .map(|h| (h.name.clone(), h.missing.clone()))
            .collect(),
        headers,
        held,
    }
}

impl Modules {
    /// The active modules in install order: what is planned, loaded, checked and recomputed.
    #[must_use]
    pub fn active(&self) -> &[Manifest] {
        &self.active
    }

    /// The bridges that wait, by name.
    #[must_use]
    pub fn held(&self) -> &[Held] {
        &self.held
    }

    /// What a plan compares [`Modules::active`] with: the modules active at the recorded release
    /// that do not wait now, and, from what they kept, the held ones that return or are gone.
    #[must_use]
    pub fn before(&self) -> &[Manifest] {
        &self.before
    }

    /// What the database keeps of the held ones: each as last active, naming the models of other
    /// modules as [`Modules::before`] has them. An extension whose model is gone is left out.
    #[must_use]
    pub fn kept(&self) -> &[Manifest] {
        &self.kept
    }

    /// What the bridge `name` waited for at the recorded release, when it waited then and is active
    /// now.
    #[must_use]
    pub fn returning(&self, name: &str) -> Option<&[String]> {
        self.returning.get(name).map(Vec::as_slice)
    }

    /// What a release records as installed once its plan has run: [`crate::installed_after`] of the
    /// active modules, and for each bridge that waits its header with the version on the module
    /// path now. So its version is compared like any other's, and nothing else of it is.
    #[must_use]
    pub fn installed_after(&self) -> Vec<Manifest> {
        let mut installed = crate::installed_after(&self.before, &self.active);
        installed.extend_from_slice(&self.headers);
        installed
    }

    /// Every module of both lists as if it were active ([`Declared::as_listed`]).
    pub(crate) fn as_listed(target: &[Manifest], installed: &[Manifest]) -> Self {
        Self {
            active: target.to_vec(),
            before: installed.to_vec(),
            ..Self::default()
        }
    }
}

/// The model ids of `manifests` by stable id.
fn current_ids<'a>(manifests: impl Iterator<Item = &'a Manifest>) -> BTreeMap<ModelKey, String> {
    manifests
        .flat_map(|m| {
            m.models.iter().map(|x| {
                let key = ModelKey {
                    module: m.module.name.clone(),
                    stable_id: x.stable_id,
                };
                (key, x.id.clone())
            })
        })
        .collect()
}

impl Kept {
    /// `manifest` as last active among `installed`.
    fn new(manifest: &Manifest, installed: &[Manifest]) -> Self {
        let keys: BTreeMap<String, ModelKey> = current_ids(installed.iter())
            .into_iter()
            .map(|(key, id)| (id, key))
            .collect();
        let owners = named(manifest)
            .filter_map(|id| keys.get(id).map(|key| (id.to_owned(), key.clone())))
            .filter(|(_, key)| key.module != manifest.module.name)
            .collect();
        Self {
            manifest: manifest.clone(),
            owners,
        }
    }

    /// The manifest naming the models of other modules as `ids` has them now. An extension whose
    /// model is gone from the installation is left out.
    fn renamed(&self, ids: &BTreeMap<ModelKey, String>) -> Manifest {
        let now = |id: &str| self.owners.get(id).map(|key| ids.get(key));
        let follow = |id: &mut String| {
            if let Some(Some(current)) = now(id) {
                id.clone_from(current);
            }
        };
        let mut manifest = self.manifest.clone();
        manifest
            .extensions
            .retain(|e| !matches!(now(&e.target), None | Some(None)));
        for extension in &mut manifest.extensions {
            follow(&mut extension.target);
        }
        let fields = manifest
            .models
            .iter_mut()
            .flat_map(|m| &mut m.fields)
            .chain(manifest.extensions.iter_mut().flat_map(|e| &mut e.fields));
        for field in fields {
            if let Some(target) = target_mut(&mut field.kind) {
                follow(target);
            }
        }
        manifest
    }
}

/// The model ids `manifest` names outside its own models: what it extends, and every reference.
fn named(manifest: &Manifest) -> impl Iterator<Item = &str> {
    let own = manifest.models.iter().flat_map(|m| &m.fields);
    let added = manifest.extensions.iter().flat_map(|e| &e.fields);
    manifest
        .extensions
        .iter()
        .map(|e| e.target.as_str())
        .chain(own.chain(added).filter_map(|f| target(&f.kind)))
}

fn target(kind: &FieldKind) -> Option<&str> {
    match kind {
        FieldKind::Ref { target, .. }
        | FieldKind::RefMany { target }
        | FieldKind::Children { target, .. } => Some(target),
        _ => None,
    }
}

fn target_mut(kind: &mut FieldKind) -> Option<&mut String> {
    match kind {
        FieldKind::Ref { target, .. }
        | FieldKind::RefMany { target }
        | FieldKind::Children { target, .. } => Some(target),
        _ => None,
    }
}

// ── The manifests a release was given ──

/// Every module on the module path of a release, active or waiting, as the release recorded them:
/// what is compared with the module path of a run or a start. It is no list to plan, load or check
/// from: those ask [`modules`] through [`Declared::modules`], so no reader can take a bridge that
/// waits for an active module.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Declared(Vec<Manifest>);

impl From<Vec<Manifest>> for Declared {
    fn from(manifests: Vec<Manifest>) -> Self {
        Self(manifests)
    }
}

impl PartialEq<&[Manifest]> for Declared {
    fn eq(&self, other: &&[Manifest]) -> bool {
        self.0 == *other
    }
}

impl PartialEq<Vec<Manifest>> for Declared {
    fn eq(&self, other: &Vec<Manifest>) -> bool {
        self.0 == *other
    }
}

impl<const N: usize> PartialEq<[Manifest; N]> for Declared {
    fn eq(&self, other: &[Manifest; N]) -> bool {
        self.0 == *other
    }
}

impl Declared {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The name and version of each module.
    pub fn versions(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|m| (m.module.name.as_str(), m.module.version.as_str()))
    }

    /// The one called `name`, to compare it with another.
    #[must_use]
    pub fn module(&self, name: &str) -> Option<&Manifest> {
        self.0.iter().find(|m| m.module.name == name)
    }

    /// The names of the dev builds among them, sorted.
    #[must_use]
    pub fn dev_builds(&self) -> Vec<String> {
        dev_builds(&self.0)
    }

    /// Who of them is active, against `recorded`.
    #[must_use]
    pub fn modules(&self, recorded: &Recorded<'_>) -> Modules {
        modules(&self.0, recorded)
    }

    /// The registry of the active ones, which it finds with the same [`active`].
    ///
    /// # Errors
    /// The findings that refuse them.
    pub fn registry(&self, catalog: &Catalog) -> Result<Registry, Vec<Finding>> {
        Registry::load(&self.0, catalog)
    }

    /// Every one, waiting bridges as if they were active: only to plan a release recorded without
    /// its steps again, by a framework that did not know of held bridges, so it hashes to the plan
    /// it recorded.
    #[must_use]
    pub fn as_listed(&self) -> &[Manifest] {
        &self.0
    }
}

/// The names of the dev builds among `manifests`, sorted ([`crate::Plan::disabled`]).
#[must_use]
pub fn dev_builds(manifests: &[Manifest]) -> Vec<String> {
    let mut names: Vec<String> = manifests
        .iter()
        .filter(|m| m.is_dev_build())
        .map(|m| m.module.name.clone())
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests;
