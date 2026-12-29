//! Per-manifest checks of the module logic contract (docs/decisions.md section 2.2): the `logic`
//! entry, every function the manifest names is one the bundle exports, function defaults, logic
//! constraint and action names and texts. Field paths and roles are checked against the registry.

use std::collections::{BTreeSet, HashSet};

use super::names::{is_blank, is_js_ident, is_snake, list};
use super::{Finding, code};
use crate::manifest::{Action, Constraint, Field, FieldKind, LOGIC_FILE, Logic, Manifest};

struct Bundle<'a> {
    module: &'a str,
    /// The bundle's exports; `None` when the module has no logic.
    exports: Option<BTreeSet<&'a str>>,
    findings: &'a mut Vec<Finding>,
    /// Logic files switched off in module.ts: a function they held is missing from the bundle.
    disabled_logic: Vec<&'a str>,
}

pub(super) fn check(m: &Manifest, findings: &mut Vec<Finding>) {
    let mut b = Bundle {
        module: &m.module.name,
        exports: m
            .logic
            .as_ref()
            .map(|l| l.exports.iter().map(String::as_str).collect()),
        findings,
        disabled_logic: m
            .module
            .disabled
            .iter()
            .map(String::as_str)
            .filter(|p| p.starts_with("logic/"))
            .collect(),
    };
    if let Some(logic) = &m.logic {
        b.entry(logic);
    }
    for (i, model) in m.models.iter().enumerate() {
        let at = format!("/models/{i}");
        for (j, field) in model.fields.iter().enumerate() {
            b.field(field, &format!("{at}/fields/{j}"));
        }
        for (k, constraint) in model.constraints.iter().enumerate() {
            if let Constraint::Logic { function, .. } = constraint {
                b.function(function, &format!("{at}/constraints/{k}/function"), true);
            }
        }
        b.actions(&model.actions, &at);
    }
    for (e, ext) in m.extensions.iter().enumerate() {
        for (j, field) in ext.fields.iter().enumerate() {
            b.field(field, &format!("/extensions/{e}/fields/{j}"));
        }
        if !ext.actions.is_empty() {
            // Only an extension that adds actions builds a pointer: a load allocates nothing more
            // for the extensions that add fields alone (the views_merge bench's heap blocks).
            b.actions(&ext.actions, &format!("/extensions/{e}"));
        }
    }
    for (i, schedule) in m.schedules.iter().enumerate() {
        b.function(
            &schedule.function,
            &format!("/schedules/{i}/function"),
            true,
        );
    }
    for (i, mail) in m.mails.iter().enumerate() {
        if let Some(data) = &mail.data {
            b.function(data, &format!("/mails/{i}/data"), true);
        }
    }
    for (i, mailbox) in m.mailboxes.iter().enumerate() {
        b.function(&mailbox.create, &format!("/mailboxes/{i}/create"), true);
        if let Some(reply) = &mailbox.reply {
            b.function(reply, &format!("/mailboxes/{i}/reply"), true);
        }
    }
    for (i, report) in m.reports.iter().enumerate() {
        if let Some(data) = &report.data {
            b.function(data, &format!("/reports/{i}/data"), true);
        }
    }
}

/// `logic/<snake_case>.ts`, `models/<snake_case>.ts`, `lib/<snake_case>.ts` or `lib/<snake_case>.server.ts`
/// (model files written with `model()` / `extend()` and their helpers, server-only ones too, decisions 4
/// "Module authoring"), or `@znova/sdk/<snake_case>`: an SDK library the build inlined, or the generated
/// glue (`@znova/sdk/glue`).
fn is_logic_path(path: &str) -> bool {
    let server = path
        .strip_prefix("lib/")
        .and_then(|p| p.strip_suffix(".server.ts"));
    path.strip_prefix("logic/")
        .or_else(|| path.strip_prefix("models/"))
        .or_else(|| path.strip_prefix("lib/"))
        .and_then(|p| p.strip_suffix(".ts"))
        .filter(|p| !p.ends_with(".server"))
        .or(server)
        .or_else(|| path.strip_prefix("@znova/sdk/"))
        .is_some_and(is_snake)
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Bundle<'_> {
    fn error(&mut self, code: &'static str, at: String, message: String, fix: impl Into<String>) {
        self.findings
            .push(Finding::error(code, self.module, at, message).fix(fix));
    }

    fn entry(&mut self, logic: &Logic) {
        let rebuild =
            "rebuild the module with zn-build; the logic entry is generated, never edited";
        if logic.file != LOGIC_FILE {
            let message = format!("logic.file is {:?}, not {LOGIC_FILE:?}", logic.file);
            self.error(
                code::LOGIC_ENTRY,
                "/logic/file".to_owned(),
                message,
                rebuild,
            );
        }
        if !is_sha256(&logic.sha256) {
            let message = "logic.sha256 is not 64 lowercase hex digits".to_owned();
            self.error(
                code::LOGIC_ENTRY,
                "/logic/sha256".to_owned(),
                message,
                rebuild,
            );
        }
        for (i, name) in logic.exports.iter().enumerate() {
            let at = format!("/logic/exports/{i}");
            if !is_js_ident(name) {
                let message = format!("export {name:?} is not a function name");
                self.error(code::LOGIC_ENTRY, at, message, rebuild);
            } else if i > 0 && logic.exports.get(i - 1).is_some_and(|prev| prev >= name) {
                let message = format!("export {name:?} is out of order or repeated");
                self.error(code::LOGIC_ENTRY, at, message, rebuild);
            }
        }
        if logic.files.is_empty() {
            let message = "logic lists no source files".to_owned();
            self.error(
                code::LOGIC_ENTRY,
                "/logic/files".to_owned(),
                message,
                rebuild,
            );
        }
        let mut paths = HashSet::new();
        for (i, file) in logic.files.iter().enumerate() {
            let at = format!("/logic/files/{i}");
            if !is_logic_path(&file.path) || !paths.insert(file.path.as_str()) {
                let message = format!(
                    "{:?} is not a logic/, models/ or lib/<name>.ts or @znova/sdk/<library> path listed once",
                    file.path
                );
                self.error(code::LOGIC_ENTRY, format!("{at}/path"), message, rebuild);
            }
            let ordered = match i.checked_sub(1).and_then(|p| logic.files.get(p)) {
                None => file.line == 1,
                Some(prev) => file.line > prev.line,
            };
            if !ordered {
                let message = format!(
                    "{:?} starts on bundle line {}; the first file starts on line 1 and every next one later",
                    file.path, file.line
                );
                self.error(code::LOGIC_ENTRY, format!("{at}/line"), message, rebuild);
            }
        }
    }

    /// A function the manifest names. `syntax`: also report a name that is not an identifier (the
    /// compute function's syntax is checked with the field).
    fn function(&mut self, name: &str, at: &str, syntax: bool) {
        if !is_js_ident(name) {
            if syntax {
                let message = format!("{name:?} is not a function name");
                let fix = "name an exported function of the module's logic, e.g. confirmOrders";
                self.error(code::COMPUTE_FUNCTION, at.to_owned(), message, fix);
            }
            return;
        }
        let (message, mut fix) = match &self.exports {
            Some(exports) if exports.contains(name) => return,
            Some(exports) => (
                format!("{name:?} is not exported by the module's logic"),
                format!(
                    "export function {name} from a file in logic/ and rebuild; exported now: {}",
                    list(exports.iter())
                ),
            ),
            None => (
                format!("{name:?} is named here, but the module has no logic"),
                format!("export function {name} from a file in logic/ and rebuild the module"),
            ),
        };
        if !self.disabled_logic.is_empty() {
            fix = format!(
                "{fix}, or take its file off module.ts disabled (now: {})",
                self.disabled_logic.join(", ")
            );
        }
        self.error(code::NOT_EXPORTED, at.to_owned(), message, fix);
    }

    fn field(&mut self, f: &Field, at: &str) {
        let unreturnable = matches!(
            f.kind,
            FieldKind::RefMany { .. } | FieldKind::Children { .. } | FieldKind::File { .. }
        );
        if let Some(compute) = &f.compute {
            self.function(&compute.function, &format!("{at}/compute/function"), false);
            if unreturnable {
                let message = format!("{:?} is computed, but logic cannot return its kind", f.name);
                let fix = "compute a scalar field (text, number, date, enum, bool, ref or json)";
                self.error(code::LOGIC_TARGET, format!("{at}/compute"), message, fix);
            }
        }
        let Some(function) = &f.default_function else {
            return;
        };
        let dat = format!("{at}/default_function");
        self.function(function, &dat, true);
        let problem = if f.default.is_some() {
            Some("has both default and default_function")
        } else if f.compute.is_some() {
            Some("is computed, so it takes no default")
        } else if unreturnable {
            Some("is of a kind logic cannot return (ref_many, children, file)")
        } else {
            None
        };
        if let Some(problem) = problem {
            let message = format!("{:?} {problem}", f.name);
            let fix =
                "keep one source of the value: a literal default, a function default or a compute";
            self.error(code::LOGIC_TARGET, dat, message, fix);
        }
    }

    /// The actions of a model or of an extension, declared at `at`.
    fn actions(&mut self, actions: &[Action], at: &str) {
        let mut names = HashSet::new();
        for (k, action) in actions.iter().enumerate() {
            let aat = format!("{at}/actions/{k}");
            if !is_snake(&action.name) {
                let message = format!("action name {:?} is not snake_case", action.name);
                let fix = "use lowercase words joined by single underscores, e.g. confirm";
                self.error(code::ACTION_NAME, format!("{aat}/name"), message, fix);
            } else if !names.insert(action.name.as_str()) {
                let message = format!("action {:?} is declared twice on this model", action.name);
                self.error(
                    code::ACTION_NAME,
                    format!("{aat}/name"),
                    message,
                    "give each action its own name",
                );
            }
            for (key, text) in [("label", &action.label), ("help", &action.help)] {
                if is_blank(text) {
                    let message = "text is blank".to_owned();
                    let fix = "write a short sentence for people and agents reading it";
                    self.error(code::BLANK_TEXT, format!("{aat}/{key}"), message, fix);
                }
            }
            self.function(&action.function, &format!("{aat}/function"), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_logic_path;

    #[test]
    fn logic_paths() {
        for ok in [
            "logic/order.ts",
            "models/order_line.ts",
            "lib/tax.ts",
            "lib/rates.server.ts",
            "@znova/sdk/decimal",
            "@znova/sdk/glue",
        ] {
            assert!(is_logic_path(ok), "{ok}");
        }
        for bad in [
            "logic/rates.server.ts",
            "models/order.server.ts",
            "lib/a.server.server.ts",
            "lib/Tax.ts",
            "lib/.server.ts",
            "views/order.ts",
            "@znova/sdk/Glue",
        ] {
            assert!(!is_logic_path(bad), "{bad}");
        }
    }
}
