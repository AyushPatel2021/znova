//! Caller checks (docs/decisions.md 2.2 "Caller checks"): a model constraint of kind `caller`, whose
//! filter the write path judges under the caller's context. Its filter is type-checked by the rules'
//! compiler, as a record rule's is, and besides:
//!
//! - `ZN-E540`: it reads the written row only: no path through a reference or a system column, no
//!   `ref_many` or `children` field, no computed field, stored or not (system columns are read);
//! - `ZN-E541`: it names the caller, `$ctx user`, `company` or `companies`, in some comparison, and
//!   never `$ctx tenant`, which every statement filters by already and which is never a key;
//! - `ZN-E542`: its `field` is one the condition names and one a write sets: a declared field that is
//!   not readonly, computed or numbered, never a system column;
//! - `ZN-E543` (a warning): it names `$ctx user` or `$ctx company` on a model a schedule's role may
//!   create, or update when an update can run the check, and a role run has neither, so that write is
//!   refused unless another branch of the filter passes.

use super::filters::{check_ctx, compile};
use super::{Finding, code};
use crate::filter::{CtxKey, Filter, FilterValue};
use crate::manifest::{Constraint, FieldKind, UPDATE_SETS};
use crate::physical::SYSTEM_COLUMNS;
use crate::registry::{Model, Operation, Registry, Schedule};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    // Built at the first caller check: a load without one allocates nothing here (the views_merge
    // bench counts its heap blocks).
    let mut ctx = None;
    for model in reg.models() {
        let module = model.origin.module.as_str();
        for (k, constraint) in model.constraints.iter().enumerate() {
            let Constraint::Caller { filter, field, .. } = constraint else {
                continue;
            };
            let at = format!("{}/constraints/{k}", model.origin.pointer);
            let fat = format!("{at}/filter");
            let mut walk = Walk {
                model,
                module,
                findings: &mut *findings,
                caller: false,
                refused: Vec::new(),
            };
            walk.filter(filter, &fat);
            let refused = walk.refused;
            if !walk.caller {
                findings.push(
                    Finding::error(
                        code::CALLER_CONTEXT,
                        module,
                        fat.clone(),
                        "the caller check names neither $ctx user, $ctx company nor $ctx companies, so it \
                         judges the row alone",
                    )
                    .fix(
                        "compare the row with the caller in at least one branch (company in $ctx \
                         companies); a rule on the row alone is a where check, a message needing logic \
                         a logic check, and access an access rule",
                    ),
                );
            }
            if let Some(name) = field {
                field_named(
                    model,
                    constraint,
                    name,
                    module,
                    &format!("{at}/field"),
                    findings,
                );
            }
            // The compiler's own refusal of a path E540 refused already (a computed field that is not
            // stored, say) would report one mistake twice.
            let mut compiled = Vec::new();
            let ctx = ctx.get_or_insert_with(check_ctx);
            compile(reg, ctx, model, filter, module, &fat, &mut compiled);
            findings.extend(
                compiled
                    .into_iter()
                    .filter(|f| !refused.contains(&f.pointer)),
            );
        }
    }
    // The checks a role run cannot pass by the caller alone, gathered once for every schedule.
    let person: Vec<Person<'_>> = reg
        .models()
        .iter()
        .flat_map(|m| {
            m.constraints.iter().filter_map(move |c| match c {
                Constraint::Caller { name, filter, .. } => person_key(filter).map(|key| Person {
                    model: m,
                    name,
                    key,
                    on_update: on_update(c),
                }),
                _ => None,
            })
        })
        .collect();
    if person.is_empty() {
        return;
    }
    for s in reg.schedules() {
        role_run(reg, s, &person, findings);
    }
}

/// The conditions of one caller check's filter: what each reads (`ZN-E540`) and which `$ctx` keys it
/// names (`ZN-E541`).
struct Walk<'a, 'f> {
    model: &'a Model,
    module: &'a str,
    findings: &'f mut Vec<Finding>,
    /// Whether some comparison names `$ctx user`, `company` or `companies`.
    caller: bool,
    /// The pointers of the paths refused (`ZN-E540`).
    refused: Vec<String>,
}

impl Walk<'_, '_> {
    fn filter(&mut self, filter: &Filter, at: &str) {
        match filter {
            Filter::And(items) | Filter::Or(items) => {
                let key = if matches!(filter, Filter::And(_)) {
                    "and"
                } else {
                    "or"
                };
                for (i, item) in items.iter().enumerate() {
                    self.filter(item, &format!("{at}/{key}/{i}"));
                }
            }
            Filter::Not(inner) => self.filter(inner, &format!("{at}/not")),
            Filter::Cond(c) => {
                self.reads(&c.path, &format!("{at}/0"));
                self.value(&c.value, &format!("{at}/2"));
            }
            // A window reads its start and end; a caller check refuses it anyway (`ZN-F219`).
            Filter::Window(w) => {
                self.reads(&w.start, &format!("{at}/window/start"));
                if let Some(end) = &w.end {
                    self.reads(end, &format!("{at}/window/end"));
                }
            }
        }
    }

    /// `ZN-E540` for a path past the written row's own stored fields and system columns.
    fn reads(&mut self, path: &str, at: &str) {
        let (head, rest) = path
            .split_once('.')
            .map_or((path, None), |(h, r)| (h, Some(r)));
        let field = self.model.field(head);
        let why = if rest.is_some() {
            Some(format!("{path:?} reads another model through {head:?}"))
        } else {
            field.and_then(|f| match f.kind {
                FieldKind::RefMany { .. } | FieldKind::Children { .. } => Some(format!(
                    "{path:?} holds many records stored outside the written row"
                )),
                _ if f.compute.is_some() => Some(format!(
                    "{path:?} is computed, so its value is not known before the write lands"
                )),
                _ => None,
            })
        };
        if let Some(why) = why {
            self.refused.push(at.to_owned());
            self.findings.push(
                Finding::error(
                    code::CALLER_READ,
                    self.module,
                    at,
                    format!("{why}; a caller check reads the written row's own stored fields"),
                )
                .fix(
                    "compare a reference itself (company in $ctx companies), or judge related or \
                     computed values in a logic check",
                ),
            );
        }
    }

    /// The `$ctx` keys of a comparison's value, in a list too: `ZN-E541` for `$ctx tenant`.
    fn value(&mut self, value: &FilterValue, at: &str) {
        match value {
            FilterValue::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.value(item, &format!("{at}/{i}"));
                }
            }
            FilterValue::Ctx(CtxKey::Tenant) => self.findings.push(
                Finding::error(
                    code::CALLER_CONTEXT,
                    self.module,
                    at,
                    "the caller check names $ctx tenant; the tenant filters every statement already and \
                     is never a key",
                )
                .fix("compare with $ctx user, $ctx company or $ctx companies, and drop the tenant"),
            ),
            FilterValue::Ctx(CtxKey::User | CtxKey::Company | CtxKey::Companies) => {
                self.caller = true;
            }
            _ => {}
        }
    }
}

/// `ZN-E542`: `name` is a field the check's condition names and a write sets.
fn field_named(
    model: &Model,
    check: &Constraint,
    name: &str,
    module: &str,
    at: &str,
    findings: &mut Vec<Finding>,
) {
    let named = check.caller_depends();
    let why = if !named.contains(&name) {
        format!("field {name:?} is not one the condition names")
    } else if SYSTEM_COLUMNS.contains(&name) {
        format!("field {name:?} is a system column, which no user edits")
    } else {
        match model.field(name) {
            None => format!("{name:?} is not a field of {:?}", model.id),
            Some(f) if f.readonly => format!("field {name:?} is readonly"),
            Some(f) if f.compute.is_some() => format!("field {name:?} is computed"),
            Some(f) if f.sequence.is_some() => {
                format!("field {name:?} is numbered by the framework")
            }
            Some(_) => return,
        }
    };
    let editable: Vec<&str> = named
        .iter()
        .copied()
        .filter(|n| {
            model
                .field(n)
                .is_some_and(|f| !f.readonly && f.compute.is_none() && f.sequence.is_none())
        })
        .collect();
    findings.push(
        Finding::error(
            code::CALLER_FIELD,
            module,
            at,
            format!("{why}; a caller check points at a field the user can change"),
        )
        .fix(if editable.is_empty() {
            "leave field out: the condition names no field a user edits".to_owned()
        } else {
            format!("point at one of: {}", editable.join(", "))
        }),
    );
}

/// `ZN-E543`: each caller check naming `$ctx user` or `$ctx company` on a model the schedule's role may
/// create, or update when an update can run the check (`Person::on_update`). A role run has no user and
/// no current company (decisions 2.3 "Role runs"), so such a condition is refused unless another
/// branch passes. One warning per model and check.
fn role_run(reg: &Registry, s: &Schedule, person: &[Person<'_>], findings: &mut Vec<Finding>) {
    let role = reg.role_at(s.run_as).map_or("", |r| r.id.as_str());
    let roles = reg.role_set([role]);
    for &Person {
        model,
        name,
        key,
        on_update,
    } in person
    {
        if !(model.allows(&roles, Operation::Create)
            || on_update && model.allows(&roles, Operation::Update))
        {
            continue;
        }
        findings.push(
            Finding::warning(
                code::CALLER_ROLE_RUN,
                &s.origin.module,
                format!("{}/run_as", s.origin.pointer),
                format!(
                    "role {role:?} writes {:?}, whose caller check {name:?} names $ctx {key}; a \
                     schedule runs with no user and no current company, so its write is refused \
                     unless another branch of the check passes",
                    model.id
                ),
            )
            .fix(format!(
                "give the check a branch a run passes (the field empty, or company in $ctx \
                 companies), or run the schedule as a role that does not write {}",
                model.id
            )),
        );
    }
}

/// The first of `$ctx user` and `$ctx company` that `filter` names, a list included.
fn person_key(filter: &Filter) -> Option<&'static str> {
    fn key(value: &FilterValue) -> Option<&'static str> {
        match value {
            FilterValue::Ctx(CtxKey::User) => Some("user"),
            FilterValue::Ctx(CtxKey::Company) => Some("company"),
            FilterValue::List(items) => items.iter().find_map(key),
            _ => None,
        }
    }
    match filter {
        Filter::And(items) | Filter::Or(items) => items.iter().find_map(person_key),
        Filter::Not(inner) => person_key(inner),
        Filter::Cond(c) => key(&c.value),
        // Its bounds are plain strings: no person in them.
        Filter::Window(_) => None,
    }
}

/// A caller check a role run cannot pass by the caller alone: its model, its name, the `$ctx` key it
/// names (`user` or `company`) and whether an update can run it.
#[derive(Clone, Copy)]
struct Person<'r> {
    model: &'r Model,
    name: &'r str,
    key: &'static str,
    on_update: bool,
}

/// Whether some update can run the caller check `c`: its filter reads a field an op can name (any
/// but a system column) or one the write path sets on every update (`UPDATE_SETS`). A check that
/// reads only `created_by`, `created_at` or other system columns runs on a create alone.
fn on_update(c: &Constraint) -> bool {
    c.caller_depends()
        .iter()
        .any(|p| !SYSTEM_COLUMNS.contains(p) || UPDATE_SETS.contains(p))
}
