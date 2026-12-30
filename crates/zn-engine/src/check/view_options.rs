//! A view's options against the options its kind declares (docs/decisions.md 4.2 part 12): an option
//! the kind does not declare (`ZN-E571`), a value it does not take, a device class that does not
//! exist or a size the view also sets at its top level (`ZN-E572`), a value per device class where
//! one value serves every device (`ZN-E573`), and a retired option (`ZN-E574`, a warning: it is still
//! accepted). Run from [`super::views`] for a view of a built kind, so an unknown or reserved kind
//! keeps its one finding, and in the registry load, so the install and the start refuse the same.

use super::names::list;
use super::{Finding, code};
use crate::manifest::{ALL, OptionScalar, OptionValue, View};
use crate::registry::Origin;
use crate::view_options::{DeviceClass, ViewOption, ViewOptions};
use crate::view_types::{ViewKey, ViewKind};
use crate::views::policy::escape;

/// Check the options of `view`, a view of `kind` written at `origin`; the device classes are `table`'s.
pub(super) fn check(
    table: Result<&ViewOptions, &str>,
    kind: &ViewKind,
    view: &View,
    origin: &Origin,
    findings: &mut Vec<Finding>,
) {
    let at = format!("{}/options", origin.pointer);
    let module = origin.module.as_str();
    let table = match table {
        Ok(table) => table,
        Err(why) => {
            let message = format!("the view options table does not read: {why}");
            findings.push(
                Finding::error(code::VIEW_OPTION, module, at, message)
                    .fix("rebuild zn with a view-options.json its reader takes"),
            );
            return;
        }
    };
    for (name, value) in &view.options {
        let mut c = Check {
            module,
            at: format!("{at}/{}", escape(name)),
            written: name.replace('_', "-"),
            findings: &mut *findings,
        };
        let Some(option) = kind.options.get(name) else {
            c.undeclared(kind);
            continue;
        };
        c.retired(option);
        c.twice(kind, view, name);
        c.value(option, value, &table.devices);
    }
}

/// One option of one view.
struct Check<'a, 'f> {
    module: &'a str,
    /// The option's pointer.
    at: String,
    /// The root attribute as the author writes it (`sticky-columns`).
    written: String,
    findings: &'f mut Vec<Finding>,
}

impl Check<'_, '_> {
    fn error(&mut self, code: &'static str, at: String, message: String, fix: String) {
        self.findings
            .push(Finding::error(code, self.module, at, message).fix(fix));
    }

    fn undeclared(&mut self, kind: &ViewKind) {
        let message = format!("a {} view has no option {:?}", kind.name, self.written);
        let fix = if kind.options.is_empty() {
            format!("remove it; a {} view has no options", kind.name)
        } else {
            let in_use = kind.options.iter().filter(|(_, o)| o.retired.is_none());
            format!(
                "remove it, or use one of: {}",
                list(in_use.map(|(name, _)| name.replace('_', "-")))
            )
        };
        self.error(code::VIEW_OPTION, self.at.clone(), message, fix);
    }

    fn retired(&mut self, option: &ViewOption) {
        let Some(by) = &option.retired else {
            return;
        };
        let by = by.replace('_', "-");
        self.findings.push(
            Finding::warning(
                code::VIEW_OPTION_RETIRED,
                self.module,
                self.at.clone(),
                format!("{} is retired: {by} replaces it", self.written),
            )
            .fix(format!("set {by} instead")),
        );
    }

    /// A size the view also sets at its top level. A kind that does not take the top-level key
    /// refused it already (`ZN-E517`): one cause, one code.
    fn twice(&mut self, kind: &ViewKind, view: &View, name: &str) {
        let key = ViewKey::ALL
            .into_iter()
            .find(|k| k.is_size() && k.name() == name);
        if key.is_some_and(|k| kind.takes(k) && k.is_set(view)) {
            let message = format!(
                "{} is set twice: on the view and in its options",
                self.written
            );
            let fix = "keep one of the two".to_owned();
            self.error(code::VIEW_OPTION_VALUE, self.at.clone(), message, fix);
        }
    }

    fn value(&mut self, option: &ViewOption, value: &OptionValue, classes: &[DeviceClass]) {
        let by_class = match value {
            OptionValue::General(scalar) => {
                self.scalar(option, scalar, None);
                return;
            }
            OptionValue::Devices(by_class) => by_class,
        };
        if !option.devices {
            let message = format!("{} has one value for every device", self.written);
            let fix = format!(
                "write one value, without a device class: {}",
                option.value.describe()
            );
            self.error(code::VIEW_OPTION_DEVICES, self.at.clone(), message, fix);
            return;
        }
        for (class, scalar) in by_class {
            if class == ALL || classes.iter().any(|d| d.name == *class) {
                self.scalar(option, scalar, Some(class));
                continue;
            }
            let message = format!(
                "{} has a value for {class:?}, which is no device class",
                self.written
            );
            let names: Vec<&str> = classes.iter().map(|d| d.name.as_str()).collect();
            let fix = format!("use one of: {}", names.join(", "));
            let at = format!("{}/{}", self.at, escape(class));
            self.error(code::VIEW_OPTION_VALUE, at, message, fix);
        }
    }

    /// One value, the general one or `class`'s, against the option's type.
    fn scalar(&mut self, option: &ViewOption, value: &OptionScalar, class: Option<&str>) {
        if option.value.accepts(value) {
            return;
        }
        let takes = option.value.describe();
        let (at, device) = match class {
            None => (self.at.clone(), String::new()),
            Some(class) => (
                format!("{}/{}", self.at, escape(class)),
                format!(" for {class}"),
            ),
        };
        let message = format!("{}{device} is {value}, not {takes}", self.written);
        let fix = format!("set {}{device} to {takes}", self.written);
        self.error(code::VIEW_OPTION_VALUE, at, message, fix);
    }
}

#[cfg(test)]
mod tests;
