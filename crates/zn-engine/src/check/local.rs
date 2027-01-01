//! Checks that need only one manifest: names, ids, field options, defaults and security entries.

use std::collections::HashSet;

use zn_sql::{IdentError, ident::MAX_IDENT_LEN};

use super::names::{is_blank, is_semver, is_snake, is_version_range, is_view_name, scoped};
use super::{Finding, code};
use crate::manifest::{DISABLED_FOLDERS, DISABLED_VIEWS, MANIFEST_FORMAT, Manifest};
use crate::physical;

pub(super) struct Local<'a> {
    pub(super) module: &'a str,
    pub(super) findings: &'a mut Vec<Finding>,
}

pub(super) fn check(m: &Manifest, findings: &mut Vec<Finding>) {
    let mut c = Local {
        module: &m.module.name,
        findings,
    };
    c.module(m);
    for (i, model) in m.models.iter().enumerate() {
        let at = format!("/models/{i}");
        c.model_id(&model.id, &at);
        c.text(&model.label, &format!("{at}/label"));
        c.text(&model.help, &format!("{at}/help"));
        for (j, field) in model.fields.iter().enumerate() {
            c.field(field, &format!("{at}/fields/{j}"));
            c.record_member(field, &format!("{at}/fields/{j}"));
        }
        let mut names = HashSet::new();
        for (k, constraint) in model.constraints.iter().enumerate() {
            let (crate::manifest::Constraint::Unique { name, message, .. }
            | crate::manifest::Constraint::Check { name, message, .. }
            | crate::manifest::Constraint::Logic { name, message, .. }
            | crate::manifest::Constraint::Caller { name, message, .. }) = constraint;
            let cat = format!("{at}/constraints/{k}");
            if !is_snake(name) {
                c.error(
                    code::CONSTRAINT_NAME,
                    format!("{cat}/name"),
                    format!("constraint name {name:?} is not snake_case"),
                    "use lowercase words joined by single underscores",
                );
            } else if !names.insert(name.as_str()) {
                c.error(
                    code::CONSTRAINT_NAME,
                    format!("{cat}/name"),
                    format!("constraint {name:?} is declared twice on this model"),
                    "give each constraint its own name",
                );
            }
            c.text(message, &format!("{cat}/message"));
        }
        c.sequence_unique(model, &at);
        for (k, action) in model.actions.iter().enumerate() {
            c.params(action, &format!("{at}/actions/{k}"));
        }
    }
    for (e, ext) in m.extensions.iter().enumerate() {
        let at = format!("/extensions/{e}");
        if ext
            .target
            .split_once(':')
            .is_some_and(|(owner, _)| owner == c.module)
        {
            c.error(
                code::EXTENSION_OWN_MODEL,
                format!("{at}/target"),
                format!("{:?} is this module's own model", ext.target),
                "declare these fields on the model itself, not in an extension",
            );
        }
        // An extension that only holds a key not built yet is refused for that key (`ZN-E625`).
        if ext.fields.is_empty()
            && ext.actions.is_empty()
            && ext.disable.is_empty()
            && !super::unbuilt::on_extension(ext)
        {
            c.error(
                code::EXTENSION_EMPTY,
                format!("{at}/fields"),
                "an extension adds no fields or actions and switches no check off",
                "add fields or actions, switch a check off, or remove the extension",
            );
        }
        for (j, field) in ext.fields.iter().enumerate() {
            c.field(field, &format!("{at}/fields/{j}"));
            c.record_member(field, &format!("{at}/fields/{j}"));
        }
        for (k, action) in ext.actions.iter().enumerate() {
            c.params(action, &format!("{at}/actions/{k}"));
        }
    }
    c.security(m);
    c.disabled(m);
}

impl Local<'_> {
    pub(super) fn error(
        &mut self,
        code: &'static str,
        at: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) {
        self.findings
            .push(Finding::error(code, self.module, at, message).fix(fix));
    }

    pub(super) fn text(&mut self, text: &str, at: &str) {
        if is_blank(text) {
            self.error(
                code::BLANK_TEXT,
                at,
                "text is blank",
                "write a short sentence for people and agents reading it",
            );
        }
    }

    fn module(&mut self, m: &Manifest) {
        if m.format != MANIFEST_FORMAT {
            self.error(
                code::FORMAT,
                "/format",
                format!("manifest format {} is not supported", m.format),
                format!("rebuild the module with this framework (format {MANIFEST_FORMAT})"),
            );
        }
        let name = &m.module.name;
        if !is_snake(name) {
            self.error(
                code::MODULE_NAME,
                "/module/name",
                format!("module name {name:?} is not snake_case"),
                "use lowercase words joined by single underscores, e.g. sales_invoicing",
            );
        } else if name.len() > MAX_IDENT_LEN {
            self.error(
                code::MODULE_NAME,
                "/module/name",
                format!("module name {name:?} is {} bytes long", name.len()),
                "choose a module name of a few words",
            );
        }
        if let Some(prefix) = physical::reserved_module(name) {
            let reserved = physical::RESERVED_PREFIXES.join(", ");
            self.error(
                code::RESERVED_MODULE,
                "/module/name",
                format!(
                    "module name {name:?} is reserved: its tables would start with {prefix:?}, \
                     and the prefixes {reserved} belong to the framework's and Postgres' own tables"
                ),
                "rename the module; zn, pg and every name starting with zn_ or pg_ are reserved",
            );
        }
        if !is_semver(&m.module.version) {
            self.error(
                code::VERSION,
                "/module/version",
                format!("{:?} is not a semver version", m.module.version),
                "write MAJOR.MINOR.PATCH, e.g. 0.1.0",
            );
        }
        if !is_version_range(&m.module.framework) {
            self.error(
                code::FRAMEWORK,
                "/module/framework",
                format!("{:?} is not a version range", m.module.framework),
                "write a range such as ^0.1 or >=0.1 <0.3",
            );
        }
        if m.module.bridge && m.module.depends.len() < 2 {
            self.error(
                code::BRIDGE_DEPENDS,
                "/module/bridge",
                "a bridge joins at least two modules",
                "list both modules it joins in depends, or set bridge to false",
            );
        }
        self.text(&m.module.label, "/module/label");
        self.text(&m.module.summary, "/module/summary");
    }

    fn model_id(&mut self, id: &str, at: &str) {
        let module = self.module;
        if id.contains("__") {
            self.error(
                code::MODEL_ID,
                format!("{at}/id"),
                format!("model id {id:?} contains __"),
                "use single underscores; __ separates the parts of physical names",
            );
            return;
        }
        let Some((owner, entity)) = scoped(id) else {
            self.error(
                code::MODEL_ID,
                format!("{at}/id"),
                format!("model id {id:?} is not <module>:<entity>"),
                format!("write it as {module}:<entity>, both parts snake_case"),
            );
            return;
        };
        if owner != module {
            self.error(
                code::MODEL_OWNER,
                format!("{at}/id"),
                format!("model {id:?} is declared by {module:?}"),
                format!("rename it to {module}:{entity}, or extend {id:?} with an extension"),
            );
            return;
        }
        if let Err(e) = physical::table(id) {
            let fix = match e {
                IdentError::TooLong(_) => format!(
                    "shorten the entity to at most {} characters",
                    MAX_IDENT_LEN.saturating_sub(module.len() + 1)
                ),
                _ => "choose another entity name".to_owned(),
            };
            self.error(
                code::TABLE_NAME,
                format!("{at}/id"),
                format!("model {id:?} gives an invalid table name: {e}"),
                fix,
            );
        }
    }

    fn security(&mut self, m: &Manifest) {
        let module = self.module;
        for (i, role) in m.roles.iter().enumerate() {
            let at = format!("/roles/{i}");
            if scoped(&role.id).is_none_or(|(owner, _)| owner != module) {
                self.error(
                    code::ROLE_ID,
                    format!("{at}/id"),
                    format!("role id {:?} is not {module}:<role>", role.id),
                    format!("write it as {module}:<role>, both parts snake_case"),
                );
            }
            self.text(&role.label, &format!("{at}/label"));
            self.text(&role.help, &format!("{at}/help"));
        }
        let mut pairs = HashSet::new();
        for (k, a) in m.access.iter().enumerate() {
            let at = format!("/access/{k}");
            if !(a.read || a.create || a.update || a.delete) {
                self.findings.push(
                    Finding::warning(
                        code::ACCESS_EMPTY,
                        module,
                        at.clone(),
                        "this access entry grants nothing",
                    )
                    .fix("set read, create, update or delete, or remove the entry"),
                );
            }
            if !pairs.insert((a.model.as_str(), a.role.as_str())) {
                self.error(
                    code::DUPLICATE_ACCESS,
                    at,
                    format!("{:?} already has an access entry for {:?}", a.role, a.model),
                    "merge the two entries into one",
                );
            }
        }
        for (k, r) in m.rules.iter().enumerate() {
            let at = format!("/rules/{k}");
            if !is_snake(&r.name) {
                self.error(
                    code::RULE_NAME,
                    format!("{at}/name"),
                    format!("rule name {:?} is not snake_case", r.name),
                    "use lowercase words joined by single underscores",
                );
            }
            if !(r.ops.read || r.ops.create || r.ops.update || r.ops.delete) {
                self.error(
                    code::RULE_OPS,
                    format!("{at}/ops"),
                    "the rule applies to no operation",
                    "set read, create, update or delete in ops",
                );
            }
        }
    }

    /// `module.disabled`: well-formed sorted entries naming files the build loads, none of which
    /// produced anything in the manifest; a dev build is reported as a warning.
    fn disabled(&mut self, m: &Manifest) {
        let disabled = &m.module.disabled;
        if disabled.is_empty() {
            return;
        }
        let rebuild = "rebuild the module: the build writes this list from module.ts, sorted";
        for (i, path) in disabled.iter().enumerate() {
            let at = format!("/module/disabled/{i}");
            let well_formed = path.split_once('/').is_some_and(|(folder, file)| {
                if folder == DISABLED_VIEWS {
                    file.strip_suffix(".vue").is_some_and(is_view_name)
                } else {
                    DISABLED_FOLDERS.contains(&folder)
                        && file.strip_suffix(".ts").is_some_and(is_snake)
                }
            });
            if !well_formed {
                let message = format!("disabled entry {path:?} is not a file the build loads");
                let fix = format!(
                    "name a file as <folder>/<snake_case>.ts, folder one of: {}, or a view as \
                     {DISABLED_VIEWS}/<snake_case>.vue (at most 63 bytes, or 70 for a generated \
                     view's name ending in _list, _form or _search)",
                    DISABLED_FOLDERS.join(", ")
                );
                self.error(code::DISABLED_ENTRY, at, message, fix);
            } else if i > 0 && disabled.get(i - 1).is_some_and(|prev| prev >= path) {
                let message = format!("disabled entry {path:?} is out of order or repeated");
                self.error(code::DISABLED_ENTRY, at, message, rebuild);
            }
        }
        let loaded = m
            .models
            .iter()
            .enumerate()
            .map(|(i, model)| (format!("/models/{i}"), model.id.as_str()))
            .chain(
                m.extensions
                    .iter()
                    .enumerate()
                    .map(|(e, ext)| (format!("/extensions/{e}"), ext.target.as_str())),
            );
        for (at, id) in loaded.collect::<Vec<_>>() {
            if m.disables_model(id) {
                let message = format!("{id} is in the manifest, but its file is disabled");
                self.error(code::DISABLED_ENTRY, at, message, rebuild);
            }
        }
        // A disabled view writes no entry (docs/decisions.md 4.2 part 11.3).
        for (i, view) in m.views.iter().enumerate() {
            let file = scoped(&view.id).map(|(_, name)| format!("{DISABLED_VIEWS}/{name}.vue"));
            if file.is_some_and(|f| disabled.contains(&f)) {
                let message = format!("{} is in the manifest, but its file is disabled", view.id);
                self.error(
                    code::DISABLED_ENTRY,
                    format!("/views/{i}"),
                    message,
                    rebuild,
                );
            }
        }
        // A disabled patch file writes no entry either (docs/decisions.md 4.4 part 1).
        for (i, patch) in m.view_patches.iter().enumerate() {
            let file = scoped(&patch.id).map(|(_, name)| format!("{DISABLED_VIEWS}/{name}.vue"));
            if file.is_some_and(|f| disabled.contains(&f)) {
                let message = format!("{} is in the manifest, but its file is disabled", patch.id);
                self.error(
                    code::DISABLED_ENTRY,
                    format!("/view_patches/{i}"),
                    message,
                    rebuild,
                );
            }
        }
        for (i, file) in m.logic.iter().flat_map(|l| l.files.iter()).enumerate() {
            if disabled.contains(&file.path) {
                let message = format!("{} is in the logic bundle, but it is disabled", file.path);
                self.error(
                    code::DISABLED_ENTRY,
                    format!("/logic/files/{i}/path"),
                    message,
                    rebuild,
                );
            }
        }
        self.findings.push(
            Finding::warning(
                code::DEV_BUILD,
                self.module,
                "/module/disabled",
                format!(
                    "{} is a dev build: {} switched off; it is never installed on a non-dev database",
                    self.module,
                    disabled.join(", ")
                ),
            )
            .fix("remove disabled from module.ts and rebuild before shipping the module"),
        );
    }
}
