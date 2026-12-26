//! Views (docs/decisions.md 4.2 part 11): each module's views stored with their model resolved, and
//! what each model offers, built once per load in time linear in the views (11.4). The view itself is
//! checked here (`ZN-E519`: the count, the ids and their order, the model and its visibility, a blank
//! label `ZN-E119`); its kind, kind keys and default grouping against the registry in
//! `check::views` (`ZN-E517`, `ZN-E518`) and the generated view names there too.

use std::cmp::Ordering;
use std::collections::HashMap;

use super::build::{Builder, origin};
use super::{ModelRef, Origin, Registry};
use crate::check::names::{is_blank, is_snake, is_view_name};
use crate::check::{Finding, code};
use crate::manifest::{self, MAX_VIEW_ATTR_BYTES, MAX_VIEW_PATCHES, MAX_VIEWS, Manifest};
use crate::view_components::Components;
use crate::view_types::{Place, ViewTypes};
use crate::views::merge::{self, Merged};

/// A view of the module set, its model resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub model: ModelRef,
    /// The root's declaration as the manifest holds it: id, kind, label, default grouping, kind keys.
    pub declared: manifest::View,
    pub origin: Origin,
}

/// One view a model offers: written by a module, or generated because nothing fills its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// `<module>:<name>`; a generated view's `<owner module>:<entity>_list`, `_form` or `_search`.
    pub id: String,
    pub kind: String,
    pub generated: bool,
}

/// What a model offers (11.4): its records views in the kind switcher's order and by name within a
/// kind, and its record and search views by name, two views of one name following their module's
/// name. A place no view fills gets the generated view: a form, a search view, and a list only when
/// the model has no records view at all.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Offered {
    pub records: Vec<Offer>,
    pub record: Vec<Offer>,
    pub search: Vec<Offer>,
}

impl View {
    /// `<module>:<name>`.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.declared.id
    }

    /// The view's name, after its module.
    #[must_use]
    pub fn name(&self) -> &str {
        self.declared
            .id
            .split_once(':')
            .map_or(self.declared.id.as_str(), |(_, name)| name)
    }
}

impl Registry {
    /// Every view of the module set, in install order of the declaring modules, then by id.
    #[must_use]
    pub fn views(&self) -> &[View] {
        &self.views
    }

    /// The view `<module>:<name>`.
    #[must_use]
    pub fn view(&self, id: &str) -> Option<&View> {
        self.view_index.get(id).and_then(|&i| self.views.get(i))
    }

    /// Every kind of view the registry knows.
    #[must_use]
    pub fn view_types(&self) -> &ViewTypes {
        &self.view_types
    }

    /// What `model` offers: every view of the module set for it, plus the generated ones.
    #[must_use]
    pub fn offered(&self, model: ModelRef) -> Option<&Offered> {
        self.offered.get(model.0)
    }

    /// Builds [`Registry::offered`] for every model: one pass over the views, one sort per model's
    /// lists.
    pub(super) fn offer(&mut self) {
        let types = &self.view_types;
        let mut offered: Vec<Offered> = vec![Offered::default(); self.models.len()];
        // Each offer with its sort key: the kind's rank, the view's name, its module.
        let mut keyed: HashMap<(usize, Place), Vec<(usize, &View)>> = HashMap::new();
        for v in &self.views {
            // A view of a kind that is not built is refused (`ZN-E517`) and never offered.
            let Some(kind) = types.get(&v.declared.kind).filter(|k| k.is_built()) else {
                continue;
            };
            let rank = types.rank(&kind.name).unwrap_or(usize::MAX);
            keyed
                .entry((v.model.0, kind.place))
                .or_default()
                .push((rank, v));
        }
        for ((model, place), mut views) in keyed {
            views.sort_by(|(ra, a), (rb, b)| by_rank_name_module(*ra, a, *rb, b));
            let Some(slot) = offered.get_mut(model) else {
                continue;
            };
            let list = match place {
                Place::Records => &mut slot.records,
                Place::Record => &mut slot.record,
                Place::Search => &mut slot.search,
                Place::Part => continue,
            };
            list.extend(views.into_iter().map(|(_, v)| Offer {
                id: v.declared.id.clone(),
                kind: v.declared.kind.clone(),
                generated: false,
            }));
        }
        for (m, slot) in self.models.iter().zip(offered.iter_mut()) {
            for (list, suffix) in [
                (&mut slot.records, "list"),
                (&mut slot.record, "form"),
                (&mut slot.search, "search"),
            ] {
                if list.is_empty() {
                    list.push(Offer {
                        id: format!("{}_{suffix}", m.id),
                        kind: suffix.to_owned(),
                        generated: true,
                    });
                }
            }
        }
        self.offered = offered;
    }
}

/// The kind switcher's order: the kind's rank, then the view's name, then its module's name.
fn by_rank_name_module(ra: usize, a: &View, rb: usize, b: &View) -> Ordering {
    (ra, a.name(), &a.origin.module).cmp(&(rb, b.name(), &b.origin.module))
}

impl Builder<'_> {
    /// The views of `m`: at most [`MAX_VIEWS`], ids `<module>:<view name>` sorted and unique, a label
    /// that is not blank, the model known and visible to the module (`ZN-E519`, `ZN-E119`).
    pub(super) fn views(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        if m.views.len() > MAX_VIEWS {
            self.findings.push(
                Finding::error(
                    code::VIEW,
                    module,
                    "/views",
                    format!(
                        "{module} has {} views, more than {MAX_VIEWS}",
                        m.views.len()
                    ),
                )
                .fix(format!(
                    "keep at most {MAX_VIEWS} views in one module: split the module in two"
                )),
            );
        }
        let mut previous: Option<&str> = None;
        for (i, v) in m.views.iter().take(MAX_VIEWS).enumerate() {
            let at = format!("/views/{i}");
            let mut ok = self.view_id(module, &v.id, &at, previous);
            previous = Some(&v.id);
            if v.label.as_deref().is_some_and(is_blank) {
                ok = false;
                self.findings.push(
                    Finding::error(
                        code::BLANK_TEXT,
                        module,
                        format!("{at}/label"),
                        "text is blank",
                    )
                    .fix("write the name the kind switcher shows, or leave label out"),
                );
            }
            let model = self.view_model(module, &v.model, &format!("{at}/model"));
            if let (true, Some(model)) = (ok, model) {
                self.reg
                    .view_index
                    .insert(v.id.clone(), self.reg.views.len());
                self.reg.views.push(View {
                    model,
                    declared: v.clone(),
                    origin: origin(module, &at),
                });
            }
        }
        // A patch names a view of its own module or of one it depends on: stored by now.
        self.view_patches(m);
    }

    /// `<module>:<name>` of the declaring module, the name a view's file name, after `previous` in
    /// the id order the build writes.
    fn view_id(&mut self, module: &str, id: &str, at: &str, previous: Option<&str>) -> bool {
        let name = id
            .strip_prefix(module)
            .and_then(|rest| rest.strip_prefix(':'));
        let refused = match name {
            None => Some((
                format!("view id {id:?} is not named {module}:<name>"),
                "rebuild the module: the build names a view after its module and its file",
            )),
            Some(name) if !is_view_name(name) => Some((
                format!(
                    "view name {name:?} is not snake_case of at most 63 bytes (70 for a generated view's name)"
                ),
                "rename views/<name>.vue: snake_case, at most 63 bytes, or a generated view's name",
            )),
            Some(_) if previous.is_some_and(|p| p >= id) => Some((
                format!("view {id:?} is out of order or repeated"),
                "rebuild the module: the build writes the views sorted by id, one per file",
            )),
            Some(_) => None,
        };
        let Some((message, fix)) = refused else {
            return true;
        };
        self.findings
            .push(Finding::error(code::VIEW, module, format!("{at}/id"), message).fix(fix));
        false
    }

    /// The view's model: known, and the module's own or one of a module it lists in `depends`. The
    /// model of a disabled file does not exist (11.5).
    fn view_model(&mut self, module: &str, id: &str, at: &str) -> Option<ModelRef> {
        let found = self.reg.model_index.get(id).copied();
        let owner = found.and_then(|r| self.reg.models.get(r.0).map(|m| m.key.module.clone()));
        let (message, fix) = match (found, owner) {
            (Some(r), Some(owner)) if self.visible(module, &owner) => return Some(r),
            (Some(_), Some(owner)) => (
                format!("model {id:?} belongs to {owner:?}, which is not in depends"),
                format!("add {owner:?} to /module/depends"),
            ),
            _ if self.reg.is_broken_model(id) => return None,
            _ => (
                format!("unknown model {id:?}"),
                format!("use one of: {}", self.visible_models(module)),
            ),
        };
        self.findings
            .push(Finding::error(code::VIEW, module, at, message).fix(fix));
        None
    }
}

// ── View patches (docs/decisions.md 4.4 part 6) ──

/// A view patch of the module set, its view a written view the patching module sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPatch {
    pub declared: manifest::ViewPatch,
    pub origin: Origin,
}

impl Registry {
    /// Every view patch, in install order of the declaring modules, then by id: the order the merge
    /// applies them in (`views::merge`).
    #[must_use]
    pub fn view_patches(&self) -> &[ViewPatch] {
        &self.view_patches
    }

    /// Whether module `m` builds on `other` (4.4 part 6): `m` itself, or a module it depends on,
    /// directly or through others.
    #[must_use]
    pub fn builds_on(&self, m: &str, other: &str) -> bool {
        if m == other {
            return true;
        }
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::from([m]);
        let mut todo: Vec<&str> = vec![m];
        while let Some(at) = todo.pop() {
            let depends = self.module(at).map_or(&[][..], |x| x.depends.as_slice());
            for d in depends {
                if d == other {
                    return true;
                }
                if seen.insert(d) {
                    todo.push(d);
                }
            }
        }
        false
    }

    /// The view `id` with every patch of the module set applied in module order, as `zn check`
    /// merges it (4.4 part 6): `None` for no written view `id`.
    #[must_use]
    pub fn merged(&self, id: &str) -> Option<Merged> {
        let v = self.view(id)?;
        let patches: Vec<merge::Patch<'_>> = self
            .view_patches
            .iter()
            .filter(|p| p.declared.view == id)
            .map(|p| merge::Patch {
                module: &p.origin.module,
                pointer: &p.origin.pointer,
                declared: &p.declared,
            })
            .collect();
        let builds_on = |m: &str, other: &str| self.builds_on(m, other);
        let ctx = merge::Context {
            components: Components::framework_once(),
            builds_on: &builds_on,
            policy: None,
        };
        let base = merge::Base {
            module: &v.origin.module,
            pointer: &v.origin.pointer,
            template: &v.declared.template,
        };
        Some(merge::merge(base, &patches, &ctx))
    }
}

impl Builder<'_> {
    /// The view patches of `m`: at most [`MAX_VIEW_PATCHES`], ids `<module>:<file name>` sorted and
    /// unique and no view's, one per view, the view's name at most `MAX_VIEW_ATTR_BYTES` (`ZN-E535`);
    /// the view a written view of the module or of
    /// one it depends on (`ZN-E536`).
    fn view_patches(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        if m.view_patches.len() > MAX_VIEW_PATCHES {
            self.findings.push(
                Finding::error(
                    code::VIEW_PATCH,
                    module,
                    "/view_patches",
                    format!(
                        "{module} has {} view patches, more than {MAX_VIEW_PATCHES}",
                        m.view_patches.len()
                    ),
                )
                .fix(format!(
                    "keep at most {MAX_VIEW_PATCHES} view patches in one module: one patch holds every op on its view"
                )),
            );
        }
        let mut previous: Option<&str> = None;
        let mut patched: Vec<&str> = Vec::new();
        for (i, p) in m.view_patches.iter().take(MAX_VIEW_PATCHES).enumerate() {
            let at = format!("/view_patches/{i}");
            let mut ok = self.patch_id(m, &p.id, &at, previous);
            previous = Some(&p.id);
            if p.view.len() > MAX_VIEW_ATTR_BYTES {
                self.findings.push(
                    Finding::error(
                        code::VIEW_PATCH,
                        module,
                        format!("{at}/view"),
                        format!(
                            "the patched view's name holds {} bytes, more than {MAX_VIEW_ATTR_BYTES}",
                            p.view.len()
                        ),
                    )
                    .fix("patch a written view by <module>:<name>"),
                );
                continue;
            }
            if patched.contains(&p.view.as_str()) {
                ok = false;
                self.findings.push(
                    Finding::error(
                        code::VIEW_PATCH,
                        module,
                        format!("{at}/view"),
                        format!("{module} patches {:?} in two files", p.view),
                    )
                    .fix("write every op on one view in one patch file"),
                );
            }
            patched.push(&p.view);
            if ok && self.patched_view(module, &p.view, &format!("{at}/view")) {
                self.reg.view_patches.push(ViewPatch {
                    declared: p.clone(),
                    origin: origin(module, &at),
                });
            }
        }
    }

    /// `<module>:<name>` of the declaring module, the name a patch file's, after `previous` in the
    /// id order the build writes, and no view's: both are files of `views/`.
    fn patch_id(&mut self, m: &Manifest, id: &str, at: &str, previous: Option<&str>) -> bool {
        let module = m.module.name.as_str();
        let name = id
            .strip_prefix(module)
            .and_then(|rest| rest.strip_prefix(':'));
        let refused = match name {
            None => Some(format!("view patch id {id:?} is not named {module}:<name>")),
            Some(name) if !is_snake(name) || name.len() > 63 => Some(format!(
                "view patch name {name:?} is not snake_case of at most 63 bytes"
            )),
            Some(_) if previous.is_some_and(|p| p >= id) => {
                Some(format!("view patch {id:?} is out of order or repeated"))
            }
            Some(_) if m.views.iter().any(|v| v.id == id) => {
                Some(format!("{id:?} is both a view and a view patch"))
            }
            Some(_) => None,
        };
        let Some(message) = refused else {
            return true;
        };
        self.findings.push(
            Finding::error(code::VIEW_PATCH, module, format!("{at}/id"), message)
                .fix("rebuild the module: the build names a patch after its module and its file, sorted by id"),
        );
        false
    }

    /// Whether `view` is a written view `module` sees (`ZN-E536` otherwise): of the module itself or
    /// of one it lists in `depends`, not switched off, not generated.
    fn patched_view(&mut self, module: &str, view: &str, at: &str) -> bool {
        let owner = view.split_once(':').map(|(owner, _)| owner);
        let name = view.split_once(':').map_or("", |(_, name)| name);
        let (message, fix) = match owner {
            Some(owner) if !self.visible(module, owner) => (
                format!("{view:?} is a view of {owner:?}, which is not in depends"),
                format!("add {owner:?} to /module/depends"),
            ),
            Some(_) if self.reg.view_index.contains_key(view) => return true,
            Some(owner)
                if self.reg.module(owner).is_some_and(|o| {
                    o.disabled.iter().any(|f| *f == format!("views/{name}.vue"))
                }) =>
            {
                (
                    format!("{view:?} is switched off: {owner} disables views/{name}.vue"),
                    format!(
                        "take views/{name}.vue off disabled in {owner}'s module.ts, or keep this patch off too"
                    ),
                )
            }
            Some(owner)
                if ["_list", "_form", "_search"].iter().any(|s| {
                    name.strip_suffix(s)
                        .is_some_and(|e| self.reg.model_index.contains_key(&format!("{owner}:{e}")))
                }) =>
            {
                (
                    format!("{view:?} is a generated view, which has no tree to patch"),
                    format!("write views/{name}.vue in {owner}, then patch it"),
                )
            }
            _ => (
                format!("no written view {view:?}"),
                "patch a written view of this module or of one in depends, by <module>:<name>"
                    .to_owned(),
            ),
        };
        self.findings
            .push(Finding::error(code::PATCH_TARGET, module, at, message).fix(fix));
        false
    }
}

#[cfg(test)]
mod tests;
