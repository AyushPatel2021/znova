//! The options of each view kind (docs/decisions.md 4.2 part 12), read from the SDK's
//! `packages/sdk/src/view-options.json`: the device classes and, per kind, each option's type,
//! default, whether it may differ per device class, who may change it and, when it is retired, what
//! replaces it. The SDK reads the file; Rust reads the same bytes at compile time into these typed
//! tables at first use, so neither side holds a copy. Under the SDK's `src/` the file is in the
//! build cache's SDK hash, so a change rebuilds every module.
//!
//! The view types registry hands each kind its options ([`crate::view_types::ViewKind::options`]);
//! the values a view writes are checked in `check::view_options` (`ZN-E571`-`ZN-E574`).

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Deserializer};

use crate::check::names::is_snake;
use crate::manifest::{
    ALL, MAX_VIEW_OPTION_TEXT, MAX_VIEW_PAGE, OptionScalar, OptionValue, distinct,
};
use crate::view_types::{ViewKey, ViewTypes};

/// The file's text, as the SDK ships it.
pub const VIEW_OPTIONS_JSON: &str = include_str!("../../../packages/sdk/src/view-options.json");

/// Device classes the file may declare: a value per class is written by hand on a view's root.
pub const MAX_DEVICE_CLASSES: usize = 8;

/// The attributes every view's root may have beside its kind keys (docs/decisions.md 4.2 part 11.2;
/// the SDK's `ROOT_KEYS` in `view-files.ts`): no option takes one's name.
const ROOT_ATTRIBUTES: [&str; 3] = ["model", "name", "label"];

/// One kind's options by manifest name (`sticky_columns`, written `sticky-columns` on the root).
pub type KindOptions = BTreeMap<String, ViewOption>;

/// The file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewOptions {
    /// Narrowest first; the last one has no width.
    pub devices: Vec<DeviceClass>,
    /// A kind or an option written twice is refused, never the last one taken.
    #[serde(deserialize_with = "kinds")]
    pub kinds: BTreeMap<String, KindOptions>,
}

/// A device class: screens up to `max_width` CSS pixels wide and past the class before.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceClass {
    pub name: String,
    #[serde(default)]
    pub max_width: Option<u32>,
}

/// One option of a view kind.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewOption {
    #[serde(rename = "type")]
    pub value: OptionType,
    /// The value when nothing sets one; per device class only with a general value.
    pub default: OptionValue,
    /// Whether a view may give a value per device class.
    pub devices: bool,
    pub prefer: Prefer,
    /// The option of the same kind that replaces this one, still accepted with a warning.
    #[serde(default)]
    pub retired: Option<String>,
}

/// What an option's value is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OptionType {
    /// A whole number from `min` to `max`.
    Int { min: i64, max: i64 },
    /// How many records or groups one page of a read holds: 1 to [`MAX_VIEW_PAGE`], the renderer's
    /// bound, held here once for every size.
    Size {},
    /// Braces, so serde refuses an unknown key beside `kind` here too.
    Bool {},
    /// One of `values`.
    Enum { values: Vec<String> },
    /// A name (`[a-z][a-z0-9_]*`) of at most `max` characters, its meaning the client's (a chart type).
    Name { max: usize },
}

/// Where a user's own value of an option is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    /// Nowhere: only the view sets it.
    None,
    Session,
    /// The user's layout.
    Layout,
    /// The user's layout, per device.
    Device,
}

impl OptionType {
    /// Whether an option of this type takes `value`.
    #[must_use]
    pub fn accepts(&self, value: &OptionScalar) -> bool {
        match (self, value) {
            (Self::Int { min, max }, OptionScalar::Int(n)) => (min..=max).contains(&n),
            (Self::Size {}, OptionScalar::Int(n)) => (1..=i64::from(MAX_VIEW_PAGE)
                + i64::from(crate::mutant("size-one-more")))
                .contains(n),
            (Self::Bool {}, OptionScalar::Bool(_)) => true,
            (Self::Enum { values }, OptionScalar::Text(text)) => values.contains(text),
            (Self::Name { max }, OptionScalar::Text(text)) => {
                // A name is ASCII, so its bytes are its characters.
                text.len() <= *max && is_name(text)
            }
            _ => false,
        }
    }

    /// What it takes, for a message: `a whole number from 0 to 8`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Int { min, max } => format!("a whole number from {min} to {max}"),
            Self::Size {} => format!("a whole number from 1 to {MAX_VIEW_PAGE}"),
            Self::Bool {} => "true or false".to_owned(),
            Self::Enum { values } => format!("one of {}", values.join(", ")),
            Self::Name { max } => format!(
                "a name of at most {max} characters (lowercase letters, digits and _, a letter first)"
            ),
        }
    }
}

/// The table, read once.
///
/// # Errors
/// The file is malformed (a bug of this repository, caught by this module's tests).
pub fn view_options() -> Result<&'static ViewOptions, &'static str> {
    static OPTIONS: OnceLock<Result<ViewOptions, String>> = OnceLock::new();
    OPTIONS
        .get_or_init(|| read(VIEW_OPTIONS_JSON))
        .as_ref()
        .map_err(String::as_str)
}

/// A table from `text`, every rule of the file held.
fn read(text: &str) -> Result<ViewOptions, String> {
    serde_json::from_str(text)
        .map_err(|e| e.to_string())
        .and_then(|table: ViewOptions| {
            devices(&table.devices)?;
            let kinds = ViewTypes::without_options();
            for (kind, options) in &table.kinds {
                if !kinds.iter().any(|k| k.name == *kind) {
                    return Err(format!("no view kind {kind:?}"));
                }
                for (name, option) in options {
                    judge(name, option, options, &table.devices)
                        .map_err(|why| format!("{kind} {name:?}: {why}"))?;
                }
            }
            Ok(table)
        })
        .map_err(|why| format!("packages/sdk/src/view-options.json: {why}"))
}

/// One to [`MAX_DEVICE_CLASSES`] classes, each named once and never [`ALL`], their widths rising and
/// only the last without one, so every width falls in exactly one class.
fn devices(classes: &[DeviceClass]) -> Result<(), String> {
    let Some((last, narrower)) = classes.split_last() else {
        return Err("no device class".to_owned());
    };
    if classes.len() > MAX_DEVICE_CLASSES {
        return Err(format!(
            "{} device classes, more than {MAX_DEVICE_CLASSES}",
            classes.len()
        ));
    }
    let mut seen = HashSet::new();
    for class in classes {
        if !is_snake(&class.name) || class.name == ALL {
            return Err(format!("{:?} cannot name a device class", class.name));
        }
        if !seen.insert(&class.name) {
            return Err(format!("the device class {:?} is there twice", class.name));
        }
    }
    let mut before = 0;
    for class in narrower {
        match class.max_width {
            Some(width) if width > before => before = width,
            Some(width) => {
                return Err(format!(
                    "the device class {:?} ends at {width}, not past {before}",
                    class.name
                ));
            }
            None => {
                return Err(format!(
                    "the device class {:?} has no max_width and is not the last",
                    class.name
                ));
            }
        }
    }
    if last.max_width.is_some() {
        return Err(format!(
            "the last device class, {:?}, has a max_width",
            last.name
        ));
    }
    Ok(())
}

/// The rules of the option `name` among its kind's `options`.
fn judge(
    name: &str,
    option: &ViewOption,
    options: &KindOptions,
    classes: &[DeviceClass],
) -> Result<(), String> {
    if !is_snake(name) {
        return Err("not a snake_case name".to_owned());
    }
    // On the root both would be one attribute. A size is an option already, so its key is no clash;
    // the registry finds it by that name and its type.
    let key = ViewKey::ALL.into_iter().find(|k| k.name() == name);
    if ROOT_ATTRIBUTES.contains(&name) || key.is_some_and(|k| !k.is_size()) {
        return Err("the name of an attribute every root or a kind key has".to_owned());
    }
    if key.is_some()
        && option.value != (OptionType::Size {})
        && !crate::mutant("judge-no-size-type")
    {
        return Err("the name of a size, so its type is size".to_owned());
    }
    match &option.value {
        // The author writes a whole number without a sign.
        OptionType::Int { min, .. } if *min < 0 && !crate::mutant("judge-negative") => {
            return Err(format!(
                "min {min} is below 0, which no attribute can write"
            ));
        }
        OptionType::Int { min, max } if min > max => {
            return Err(format!("min {min} is above max {max}"));
        }
        OptionType::Enum { values } => {
            let distinct: HashSet<&String> = values.iter().collect();
            if values.is_empty() || distinct.len() != values.len() {
                return Err("an enum lists each of its values once, at least one".to_owned());
            }
            if let Some(value) = values.iter().find(|v| !is_name(v)) {
                return Err(format!(
                    "the value {value:?} is not of the form [a-z][a-z0-9_]*"
                ));
            }
            // A name is ASCII, so its bytes are its characters.
            if values.iter().any(|v| v.len() > MAX_VIEW_OPTION_TEXT) {
                return Err(too_long());
            }
        }
        OptionType::Name { max } if *max > MAX_VIEW_OPTION_TEXT => return Err(too_long()),
        _ => {}
    }
    let defaults: Vec<&OptionScalar> = match &option.default {
        OptionValue::General(value) => vec![value],
        OptionValue::Devices(by_class) => {
            if !option.devices {
                return Err("a default per device class on an option that takes none".to_owned());
            }
            if !by_class.contains_key(ALL) {
                return Err("a default per device class without a general one".to_owned());
            }
            if let Some(class) = by_class
                .keys()
                .find(|c| *c != ALL && !classes.iter().any(|d| d.name == **c))
            {
                return Err(format!("a default for {class:?}, which is no device class"));
            }
            by_class.values().collect()
        }
    };
    if let Some(value) = defaults.into_iter().find(|v| !option.value.accepts(v)) {
        return Err(format!(
            "the default {value} is not {}",
            option.value.describe()
        ));
    }
    if let Some(by) = &option.retired
        && options.get(by).is_none_or(|o| o.retired.is_some())
    {
        return Err(format!(
            "retired for {by:?}, which is no option in use of the kind"
        ));
    }
    Ok(())
}

/// Why a type that takes a longer text than a manifest may hold is refused.
fn too_long() -> String {
    format!("it takes a text of more than {MAX_VIEW_OPTION_TEXT} characters")
}

/// The identifier form `[a-z][a-z0-9_]*`.
fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The file's `kinds`, each kind once and each of its options once.
fn kinds<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, KindOptions>, D::Error> {
    #[derive(Deserialize)]
    struct Options(#[serde(deserialize_with = "options")] KindOptions);
    fn options<'de, D: Deserializer<'de>>(deserializer: D) -> Result<KindOptions, D::Error> {
        distinct(deserializer, "option")
    }
    let kinds: BTreeMap<String, Options> = distinct(deserializer, "view kind")?;
    Ok(kinds.into_iter().map(|(kind, o)| (kind, o.0)).collect())
}

#[cfg(test)]
mod tests;
