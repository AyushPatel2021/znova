//! Keys of the manifest this release reads and does not build yet (`ZN-E625`; docs/decisions.md 4.2 part
//! 11.3): the types read them so that a server of this release reads the state a newer one recorded, and
//! every module that uses one is refused here, by `zn check` and by the registry load at install and
//! start, so none is served with a rule of its own left out. The pull request that builds a key takes
//! it out of its list and gives it its type.

use std::fmt;

use super::{Finding, code};
use crate::manifest::{
    Action, Compute, Constraint, Field, Manifest, Model, ModelExtension, Schedule,
};

/// The keys of one object, each with whether the manifest holds it.
type Keys<const N: usize> = [(&'static str, bool); N];

const fn model(m: &Model) -> Keys<2> {
    [
        ("points", m.points.is_some()),
        ("guards", m.guards.is_some()),
    ]
}

const fn extension(e: &ModelExtension) -> Keys<5> {
    [
        ("constraints", e.constraints.is_some()),
        ("overrides", e.overrides.is_some()),
        ("fills", e.fills.is_some()),
        ("guards", e.guards.is_some()),
        ("steps", e.steps.is_some()),
    ]
}

const fn compute(c: &Compute) -> Keys<1> {
    [("points", c.points.is_some())]
}

const fn action(a: &Action) -> Keys<6> {
    [
        ("points", a.points.is_some()),
        ("runs", a.runs.is_some()),
        ("batch", a.batch.is_some()),
        ("finds", a.finds.is_some()),
        ("then", a.then.is_some()),
        ("changes", a.changes.is_some()),
    ]
}

const fn schedule(s: &Schedule) -> Keys<4> {
    [
        ("runs", s.runs.is_some()),
        ("finds", s.finds.is_some()),
        ("then", s.then.is_some()),
        ("changes", s.changes.is_some()),
    ]
}

/// Whether the extension itself holds such a key: it is then not empty (`ZN-E153`).
pub(super) fn on_extension(e: &ModelExtension) -> bool {
    extension(e).iter().any(|(_, held)| *held)
}

/// One finding per key, at the key. Pointers are built only for a finding, so a load of modules without
/// such a key allocates nothing here.
pub(super) fn check(m: &Manifest, findings: &mut Vec<Finding>) {
    let mut c = Unbuilt {
        module: &m.module.name,
        findings,
    };
    for (i, entry) in m.models.iter().enumerate() {
        c.refuse(model(entry), format_args!("/models/{i}"));
        c.fields(&entry.fields, format_args!("/models/{i}"));
        for (k, constraint) in entry.constraints.iter().enumerate() {
            if let Constraint::Logic { finds, .. } = constraint {
                c.refuse(
                    [("finds", finds.is_some())],
                    format_args!("/models/{i}/constraints/{k}"),
                );
            }
        }
        c.actions(&entry.actions, format_args!("/models/{i}"));
    }
    for (e, entry) in m.extensions.iter().enumerate() {
        c.refuse(extension(entry), format_args!("/extensions/{e}"));
        c.fields(&entry.fields, format_args!("/extensions/{e}"));
        c.actions(&entry.actions, format_args!("/extensions/{e}"));
    }
    for (i, entry) in m.schedules.iter().enumerate() {
        c.refuse(schedule(entry), format_args!("/schedules/{i}"));
    }
}

struct Unbuilt<'a> {
    module: &'a str,
    findings: &'a mut Vec<Finding>,
}

impl Unbuilt<'_> {
    fn fields(&mut self, fields: &[Field], at: fmt::Arguments<'_>) {
        for (j, field) in fields.iter().enumerate() {
            if let Some(entry) = &field.compute {
                self.refuse(compute(entry), format_args!("{at}/fields/{j}/compute"));
            }
        }
    }

    fn actions(&mut self, actions: &[Action], at: fmt::Arguments<'_>) {
        for (j, entry) in actions.iter().enumerate() {
            self.refuse(action(entry), format_args!("{at}/actions/{j}"));
        }
    }

    /// Refuses each key the object at `at` holds.
    fn refuse<const N: usize>(&mut self, keys: Keys<N>, at: fmt::Arguments<'_>) {
        for (key, held) in keys {
            if held {
                self.findings.push(
                    Finding::error(
                        code::UNBUILT_KEY,
                        self.module,
                        format!("{at}/{key}"),
                        format!("{key:?} is read, but not built yet"),
                    )
                    .fix(format!(
                        "remove {key:?}: this release reads it only to run beside a newer one; \
                         build the module for the release that builds it"
                    )),
                );
            }
        }
    }
}
