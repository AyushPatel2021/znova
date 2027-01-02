//! Keys of the manifest this release reads and does not build yet (`ZN-E625`; docs/decisions.md 4.2 part
//! 11.3): the types read them so that a server of this release reads the state a newer one recorded, and
//! every module that uses one is refused here, by `zn check` and by the registry load at install and
//! start, so none is served with a rule of its own left out. The pull request that builds a key takes
//! it out of its list and gives it its type.

use std::fmt;

use super::{Finding, code};
use crate::manifest::{
    Action, Capabilities, Compute, Constraint, Field, FieldKind, Manifest, Model, ModelExtension,
    Param, Schedule, Unbuilt,
};

/// A key and its value: a key of an object is one entry of the object's list below.
type Key<'a> = (&'static str, &'a Unbuilt);

fn manifest(m: &Manifest) -> impl Iterator<Item = Key<'_>> {
    [
        ("field_access", &m.field_access),
        ("migrations", &m.migrations),
        ("apps", &m.apps),
        ("app_extensions", &m.app_extensions),
        ("setting_defaults", &m.setting_defaults),
    ]
    .into_iter()
}

fn model(m: &Model) -> impl Iterator<Item = Key<'_>> {
    [
        ("points", &m.points),
        ("guards", &m.guards),
        ("database_rules", &m.database_rules),
        ("archive", &m.archive),
        ("duplicate", &m.duplicate),
        ("tree", &m.tree),
        ("settings", &m.settings),
    ]
    .into_iter()
}

fn extension(e: &ModelExtension) -> impl Iterator<Item = Key<'_>> {
    [
        ("constraints", &e.constraints),
        ("overrides", &e.overrides),
        ("fills", &e.fills),
        ("guards", &e.guards),
        ("steps", &e.steps),
        ("fits", &e.fits),
        ("database_rules", &e.database_rules),
    ]
    .into_iter()
}

fn field(f: &Field) -> impl Iterator<Item = Key<'_>> {
    [
        ("fits", &f.fits),
        ("default_reads", &f.default_reads),
        ("duplicate", &f.duplicate),
        ("default_settings", &f.default_settings),
        ("by", &f.by),
    ]
    .into_iter()
}

fn capabilities(c: &Capabilities) -> impl Iterator<Item = Key<'_>> {
    [("company", &c.company)].into_iter()
}

fn param(p: &Param) -> impl Iterator<Item = Key<'_>> {
    [("fits", &p.fits)].into_iter()
}

fn compute(c: &Compute) -> impl Iterator<Item = Key<'_>> {
    [
        ("points", &c.points),
        ("zones", &c.zones),
        ("on_read", &c.on_read),
    ]
    .into_iter()
}

fn action(a: &Action) -> impl Iterator<Item = Key<'_>> {
    [
        ("points", &a.points),
        ("runs", &a.runs),
        ("batch", &a.batch),
        ("finds", &a.finds),
        ("then", &a.then),
        ("changes", &a.changes),
        ("splits", &a.splits),
        ("files", &a.files),
        ("form", &a.form),
        ("settings", &a.settings),
        ("settings_of", &a.settings_of),
    ]
    .into_iter()
}

fn schedule(s: &Schedule) -> impl Iterator<Item = Key<'_>> {
    [
        ("runs", &s.runs),
        ("finds", &s.finds),
        ("then", &s.then),
        ("changes", &s.changes),
        ("splits", &s.splits),
        ("files", &s.files),
        ("archived", &s.archived),
    ]
    .into_iter()
}

/// Whether the extension itself holds such a key: it is then not empty (`ZN-E153`).
pub(super) fn on_extension(e: &ModelExtension) -> bool {
    extension(e).any(|(_, value)| !value.is_absent())
}

/// One finding per key, at the key. Pointers are built only for a finding, so a load of modules without
/// such a key allocates nothing here.
pub(super) fn check(m: &Manifest, findings: &mut Vec<Finding>) {
    let mut c = Refusals {
        module: &m.module.name,
        findings,
    };
    c.refuse(manifest(m), format_args!(""));
    for (i, entry) in m.models.iter().enumerate() {
        c.refuse(model(entry), format_args!("/models/{i}"));
        c.refuse(
            capabilities(&entry.capabilities),
            format_args!("/models/{i}/capabilities"),
        );
        c.fields(&entry.fields, format_args!("/models/{i}"));
        for (k, constraint) in entry.constraints.iter().enumerate() {
            if let Constraint::Logic {
                finds,
                settings,
                settings_of,
                ..
            } = constraint
            {
                c.refuse(
                    [
                        ("finds", finds),
                        ("settings", settings),
                        ("settings_of", settings_of),
                    ]
                    .into_iter(),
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

struct Refusals<'a> {
    module: &'a str,
    findings: &'a mut Vec<Finding>,
}

impl Refusals<'_> {
    fn fields(&mut self, fields: &[Field], at: fmt::Arguments<'_>) {
        for (j, entry) in fields.iter().enumerate() {
            self.refuse(field(entry), format_args!("{at}/fields/{j}"));
            if let Some(entry) = &entry.compute {
                self.refuse(compute(entry), format_args!("{at}/fields/{j}/compute"));
            }
            if let FieldKind::File { encodings, .. } = &entry.kind {
                self.refuse(
                    [("encodings", encodings)].into_iter(),
                    format_args!("{at}/fields/{j}/type"),
                );
            }
        }
    }

    fn actions(&mut self, actions: &[Action], at: fmt::Arguments<'_>) {
        for (j, entry) in actions.iter().enumerate() {
            self.refuse(action(entry), format_args!("{at}/actions/{j}"));
            for (k, argument) in entry.params.iter().enumerate() {
                self.refuse(param(argument), format_args!("{at}/actions/{j}/params/{k}"));
            }
        }
    }

    /// Refuses each key the object at `at` holds.
    fn refuse<'k>(&mut self, keys: impl Iterator<Item = Key<'k>>, at: fmt::Arguments<'_>) {
        for (key, value) in keys {
            if !value.is_absent() {
                self.findings.push(
                    Finding::error(
                        code::UNBUILT_KEY,
                        self.module,
                        format!("{at}/{key}"),
                        format!("{key:?} is read, but not built yet"),
                    )
                    .fix(format!(
                        "remove {key:?}: this release reads it only to run beside a newer one; \
                         build the module for the release that builds it, or use the newer zn"
                    )),
                );
            }
        }
    }
}
