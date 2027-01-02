//! Views against the registry (docs/decisions.md 4.2 part 11.5): the kind and its keys (`ZN-E517`),
//! the default grouping (`ZN-E518`), a generated view's name (`ZN-E519`) and, in
//! [`super::view_options`], the options (`ZN-E571`-`ZN-E574`, part 12). Run last in
//! [`super::run`], so the registry load at install and at the server's start refuses the same
//! (`ZN-H432` at start). The count, the ids and the model are checked when the views are stored
//! (`registry::views`).
//!
//! A view with an unknown, reserved or module kind gets no other finding, and a group-by on a kind
//! that takes none is `ZN-E517` alone: the grouping rules (`ZN-E518`) run only for kinds that take
//! it. Groupable is the group route's own rule ([`crate::compile::group::term`]); here the field
//! must also be visible to the view's module (its owner's fields and the extensions of that module
//! or of its direct dependencies). Buckets and the axis wait for the group route: VK2 (#601) and
//! VK6 (#605) each lift their refusal.

use super::names::list;
use super::{Finding, code, view_options};
use crate::compile::group::{Ungroupable, term};
use crate::manifest::{Bucket, FieldKind, GroupTerm, MAX_GROUP_DEFAULT_TERMS, MAX_VIEW_PAGE};
use crate::registry::{Field, Model, Registry, View};
use crate::view_types::{KindState, ViewKey, ViewKind};

/// The longest view name that is not a generated view's (11.1).
pub(crate) const NAME_MAX: usize = 63;

/// The generated views' name suffixes and their kinds (11.4).
const GENERATED: [(&str, &str); 3] = [("_list", "list"), ("_form", "form"), ("_search", "search")];

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for v in reg.views() {
        let Some(model) = reg.get(v.model) else {
            continue;
        };
        let mut c = Check {
            reg,
            view: v,
            model,
            findings: &mut *findings,
        };
        let Some(kind) = c.kind() else {
            continue;
        };
        c.name();
        c.keys(kind);
        c.window(kind);
        // A kind that takes no grouping already refused it (`ZN-E517`): one cause, one code (11.7).
        if kind.takes(ViewKey::GroupBy) {
            c.grouping();
        }
        if !v.declared.options.is_empty() {
            let table = crate::view_options::view_options();
            view_options::check(table, kind, &v.declared, &v.origin, findings);
        }
    }
}

struct Check<'a, 'f> {
    reg: &'a Registry,
    view: &'a View,
    model: &'a Model,
    findings: &'f mut Vec<Finding>,
}

impl<'a> Check<'a, '_> {
    fn error(&mut self, code: &'static str, at: String, message: String, fix: String) {
        let module = self.view.origin.module.as_str();
        self.findings
            .push(Finding::error(code, module, at, message).fix(fix));
    }

    fn at(&self, key: &str) -> String {
        format!("{}/{key}", self.view.origin.pointer)
    }

    /// Whether the view's module sees a field (4 "Visibility").
    fn sees(&self, f: &Field) -> bool {
        self.reg.sees(&self.view.origin.module, &f.origin.module)
    }

    /// A view named like a generated view of a model of its own module is that model's view of that
    /// kind, so a generated view and a written one never share an id; a name longer than 63 bytes is
    /// only ever a generated view's (11.1, 11.4).
    fn name(&mut self) {
        let view = self.view;
        let name = view.name();
        let module = view.origin.module.as_str();
        let generated = GENERATED.iter().find_map(|&(suffix, kind)| {
            let entity = name.strip_suffix(suffix)?;
            // A model id names its owner (`ZN-E111`), so this is a model of the view's module.
            let model = self.reg.model(&format!("{module}:{entity}"))?;
            Some((model, kind))
        });
        match generated {
            Some((model, kind)) if model.handle() != view.model || view.declared.kind != kind => {
                let message = format!(
                    "{:?} is the name of {:?}'s generated {kind} view, so it must be a {kind} view of {:?}",
                    view.id(),
                    model.id,
                    model.id
                );
                let fix = format!(
                    "rename views/{name}.vue, or make it <{kind}-view model=\"{}\">",
                    model.id
                );
                self.error(code::VIEW, view.origin.pointer.clone(), message, fix);
            }
            None if name.len() > NAME_MAX => {
                let message = format!(
                    "view name {name:?} has {} bytes; only a generated view's name (a model of {module} and _list, _form or _search) may pass {NAME_MAX}",
                    name.len()
                );
                let fix = format!("rename views/{name}.vue to at most {NAME_MAX} bytes");
                self.error(code::VIEW, self.at("id"), message, fix);
            }
            _ => {}
        }
    }

    /// The view's kind, when it is a built kind of the registry (`ZN-E517` otherwise).
    fn kind(&mut self) -> Option<&'a ViewKind> {
        let types = self.reg.view_types();
        let name = self.view.declared.kind.as_str();
        let built = || types.built().join(", ");
        let (message, fix) = match types.get(name) {
            Some(kind) if kind.is_built() => return Some(kind),
            Some(ViewKind {
                state: KindState::Reserved(step),
                ..
            }) => (
                format!("view kind {name:?} is reserved: {step} builds it"),
                format!("use a built kind until then: {}", built()),
            ),
            Some(_) | None if name.contains(':') => (
                format!(
                    "view kind {name:?} is a module's kind; modules declare kinds from 4.1 build step 3"
                ),
                format!("use a framework kind: {}", built()),
            ),
            Some(_) | None => (
                format!("no view kind {name:?}"),
                format!("use one of: {}", built()),
            ),
        };
        self.error(code::VIEW_KIND, self.at("kind"), message, fix);
        None
    }

    /// Keys the kind does not take, keys it needs, and the sizes (1 to `MAX_VIEW_PAGE`).
    fn keys(&mut self, kind: &ViewKind) {
        let declared = &self.view.declared;
        let takes = || {
            let taken = ViewKey::ALL.into_iter().filter(|&k| {
                if crate::mutant("fix-no-sizes") {
                    kind.takes.contains(&k)
                } else {
                    kind.takes(k)
                }
            });
            let keys: Vec<&str> = taken.map(ViewKey::written).collect();
            if keys.is_empty() {
                "nothing but label".to_owned()
            } else {
                keys.join(", ")
            }
        };
        for key in ViewKey::ALL {
            let set = key.is_set(declared);
            if set && !kind.takes(key) {
                let message = format!("a {} view takes no {}", kind.name, key.written());
                let fix = format!(
                    "remove {}; a {} view takes {}",
                    key.written(),
                    kind.name,
                    takes()
                );
                self.error(code::VIEW_KIND, self.at(key.name()), message, fix);
            } else if !set && kind.needs(key) {
                let message = format!("a {} view needs {}", kind.name, key.written());
                let fix = format!("set {}=\"...\" on the root", key.written());
                self.error(code::VIEW_KIND, self.at("kind"), message, fix);
            } else if let Some(size) = key.size_of(declared)
                && !(1..=MAX_VIEW_PAGE).contains(&size)
            {
                let message = format!("{} is {size}, outside 1 to {MAX_VIEW_PAGE}", key.written());
                let fix = format!(
                    "set {} from 1 to {MAX_VIEW_PAGE}; a larger page setting is fitted by the read",
                    key.written()
                );
                self.error(code::VIEW_KIND, self.at(key.name()), message, fix);
            }
        }
    }

    /// `start` and `end`: stored `date` or `datetime` fields of the model the module sees, neither
    /// secret nor sensitive, `end` of `start`'s kind and another field.
    fn window(&mut self, kind: &ViewKind) {
        let declared = &self.view.declared;
        let start = declared
            .start
            .as_deref()
            .filter(|_| kind.takes(ViewKey::Start))
            .and_then(|name| self.dated(ViewKey::Start, name));
        let Some(end_name) = declared.end.as_deref().filter(|_| kind.takes(ViewKey::End)) else {
            return;
        };
        let Some(end) = self.dated(ViewKey::End, end_name) else {
            return;
        };
        let Some(start) = start else {
            return;
        };
        let problem = if end.name == start.name {
            Some(format!("end is start's field {:?}", end.name))
        } else if end.kind != start.kind {
            Some(format!(
                "end {:?} is a {}, start {:?} a {}",
                end.name,
                dated_kind(&end.kind),
                start.name,
                dated_kind(&start.kind)
            ))
        } else {
            None
        };
        if let Some(message) = problem {
            let fix = format!(
                "set end to another {} field than start, or leave it out",
                dated_kind(&start.kind)
            );
            self.error(code::VIEW_KIND, self.at("end"), message, fix);
        }
    }

    /// The field `name` of the model when it may date the view's records (`ZN-E517` otherwise).
    fn dated(&mut self, key: ViewKey, name: &str) -> Option<&'a Field> {
        let model = self.model;
        let problem = match model.field(name) {
            None => format!("{:?} has no field {name:?}", model.id),
            Some(f) if !self.sees(f) => format!(
                "{name:?} is a field of {:?}, which this module does not see",
                f.origin.module
            ),
            Some(f) if f.column().is_none() => format!("{name:?} is not stored"),
            Some(f) if !matches!(f.kind, FieldKind::Date | FieldKind::Datetime) => {
                format!("{name:?} is not a date or datetime field")
            }
            Some(f) if f.secret || f.sensitive => {
                format!("{name:?} is secret or sensitive, so no view may date records by it")
            }
            Some(f) => return Some(f),
        };
        let fix = format!(
            "use one of: {}",
            list(
                model
                    .fields()
                    .iter()
                    .filter(|f| self.dates_records(f))
                    .map(|f| f.name.as_str())
            )
        );
        self.error(code::VIEW_KIND, self.at(key.name()), problem, fix);
        None
    }

    fn dates_records(&self, f: &Field) -> bool {
        self.sees(f)
            && f.column().is_some()
            && matches!(f.kind, FieldKind::Date | FieldKind::Datetime)
            && !f.secret
            && !f.sensitive
    }

    /// The default grouping: at most `MAX_GROUP_DEFAULT_TERMS` terms, none twice, each on a field the
    /// group route may group and the module sees, with no bucket or axis yet (`ZN-E518`).
    fn grouping(&mut self) {
        let terms = &self.view.declared.group_by;
        if terms.len() > MAX_GROUP_DEFAULT_TERMS {
            let message = format!(
                "the default grouping has {} terms, more than {MAX_GROUP_DEFAULT_TERMS}",
                terms.len()
            );
            let fix = format!("group by at most {MAX_GROUP_DEFAULT_TERMS} terms");
            self.error(code::VIEW_GROUP, self.at("group_by"), message, fix);
        }
        // At most `MAX_GROUP_DEFAULT_TERMS` terms, so a list is the cheapest set.
        let mut seen: Vec<(&str, Option<Bucket>)> = Vec::new();
        for (j, t) in terms.iter().take(MAX_GROUP_DEFAULT_TERMS).enumerate() {
            let (field, bucket, axis) = match t {
                GroupTerm::Field(name) => (name.as_str(), None, None),
                GroupTerm::Term {
                    field,
                    bucket,
                    axis,
                } => (field.as_str(), *bucket, *axis),
            };
            let at = self.at(&format!("group_by/{j}"));
            let repeated = seen.contains(&(field, bucket));
            seen.push((field, bucket));
            let problem = if repeated {
                Some(format!("the term {field:?} appears twice"))
            } else if let Some(why) = self.ungroupable(field) {
                Some(why)
            } else if bucket.is_some() {
                Some(format!(
                    "{field:?} has a date bucket: not yet, the group route takes buckets from VK2 (#601)"
                ))
            } else if axis.is_some() {
                Some(format!(
                    "{field:?} has an axis: not yet, the group route takes pivot columns from VK6 (#605)"
                ))
            } else {
                None
            };
            if let Some(message) = problem {
                let fix = format!(
                    "group by plain fields, each once: {}",
                    list(
                        self.model
                            .fields()
                            .iter()
                            .filter(|f| self.ungroupable(&f.name).is_none())
                            .map(|f| f.name.as_str())
                    )
                );
                self.error(code::VIEW_GROUP, at, message, fix);
            }
        }
    }

    /// Why `name` cannot be grouped by this view, or `None` when it can.
    fn ungroupable(&self, name: &str) -> Option<String> {
        let model = self.model;
        match term(model, name) {
            Ok(f) if self.sees(f) => None,
            Ok(f) => Some(format!(
                "{name:?} is a field of {:?}, which this module does not see",
                f.origin.module
            )),
            Err(Ungroupable::Sensitive(_)) => Some(format!(
                "{name:?} is sensitive: a sealed value has no groups"
            )),
            Err(Ungroupable::Kind(_)) => Some(format!("{name:?} is a json or file field")),
            Err(Ungroupable::Unreadable) => Some(match model.field(name) {
                None => format!("{:?} has no field {name:?}", model.id),
                Some(f) if f.secret => format!("{name:?} is secret"),
                Some(_) => format!(
                    "{name:?} has no column (children, ref_many and computed fields without storage)"
                ),
            }),
        }
    }
}

fn dated_kind(kind: &FieldKind) -> &'static str {
    match kind {
        FieldKind::Date => "date",
        _ => "datetime",
    }
}
