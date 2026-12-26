//! Views (docs/decisions.md 4.2 part 11): each module's views stored with their model resolved, and
//! what each model offers, built once per load in time linear in the views (11.4). The view itself is
//! checked here (`ZN-E519`: the count, the ids and their order, the model and its visibility, a blank
//! label `ZN-E119`); its kind, kind keys and default grouping against the registry in
//! `check::views` (`ZN-E517`, `ZN-E518`) and the generated view names there too.

use std::cmp::Ordering;
use std::collections::HashMap;

use super::build::{Builder, origin};
use super::{ModelRef, Origin, Registry};
use crate::check::names::{is_blank, is_view_name};
use crate::check::{Finding, code};
use crate::manifest::{self, MAX_VIEWS, Manifest};
use crate::view_types::{Place, ViewTypes};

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

#[cfg(test)]
mod tests;
