//! Per-field checks of one manifest: names, text, kind options, defaults, computes and secrets (the
//! privacy flags in `privacy.rs`).

use std::collections::HashSet;

use serde_json::Value as Json;
use zn_sql::ident::MAX_IDENT_LEN;

use super::code;
use super::local::Local;
use super::names::{is_js_ident, is_snake, list};
use crate::compile::{is_decimal, is_timestamp, parse_date};
use crate::manifest::{Field, FieldKind, OnDelete};
use crate::physical::SYSTEM_COLUMNS;

/// Columns Postgres adds to every table; a field cannot shadow them.
const PG_SYSTEM_COLUMNS: [&str; 6] = ["xmin", "xmax", "cmin", "cmax", "ctid", "tableoid"];

/// Members every record and action draft has in logic besides its fields and system columns (the
/// draft's `set()` and the class `constructor`): a field of the same name would take the member's place.
/// Mirrors the SDK's `RECORD_MEMBERS` (`model.ts`), which refuses them at authoring with `ZN-M146`.
const RECORD_MEMBERS: [&str; 2] = ["set", "constructor"];

/// Kinds that can hold personal data, so they must declare `pii`.
pub(super) fn needs_pii(kind: &FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::String { .. }
            | FieldKind::Text
            | FieldKind::RichText
            | FieldKind::Email
            | FieldKind::Phone
            | FieldKind::Url
            | FieldKind::Json
            | FieldKind::File { .. }
            | FieldKind::Date
            | FieldKind::Datetime
    )
}

impl Local<'_> {
    pub(super) fn field(&mut self, f: &Field, at: &str) {
        self.name(f, at);
        self.text(&f.label, &format!("{at}/label"));
        self.text(&f.help, &format!("{at}/help"));
        if needs_pii(&f.kind) && f.pii.is_none() {
            self.error(
                code::PII_MISSING,
                format!("{at}/pii"),
                format!(
                    "{:?} can hold personal data and does not say whether it does",
                    f.name
                ),
                "set pii: true if it can hold personal data, otherwise pii: false",
            );
        }
        self.kind(f, at);
        self.default(f, at);
        self.privacy(f, at);
        self.sequence(f, at);
        if let Some(compute) = &f.compute
            && !is_js_ident(&compute.function)
            // Worked out on read it has no function, and is refused for that key (`ZN-E625`).
            && (compute.on_read.is_absent() || !compute.function.is_empty())
        {
            self.error(
                code::COMPUTE_FUNCTION,
                format!("{at}/compute/function"),
                format!("{:?} is not a function name", compute.function),
                "name an exported function of the logic bundle, e.g. computeTotal",
            );
        }
        if f.secret {
            if !matches!(
                f.kind,
                FieldKind::String { .. } | FieldKind::Text | FieldKind::Json
            ) {
                self.error(
                    code::SECRET_MISUSE,
                    format!("{at}/secret"),
                    "only string, text and json fields can be secret",
                    "store the secret in a string, text or json field",
                );
            } else if f.index || f.default.is_some() || f.default_function.is_some() {
                self.error(
                    code::SECRET_MISUSE,
                    format!("{at}/secret"),
                    "a secret field cannot be indexed or have a default",
                    "remove index, default and default_function from the secret field",
                );
            }
        }
    }

    fn kind(&mut self, f: &Field, at: &str) {
        let t = format!("{at}/type");
        match &f.kind {
            FieldKind::String { max: Some(0) } => {
                self.error(
                    code::STRING_MAX,
                    format!("{t}/max"),
                    "max is 0",
                    "remove max or set it to the longest allowed length",
                );
            }
            FieldKind::Decimal { precision, scale } if *precision == 0 || scale > precision => {
                self.error(
                    code::DECIMAL_OPTIONS,
                    t,
                    format!("precision {precision}, scale {scale} is not a valid decimal"),
                    "use precision >= 1 and scale <= precision, e.g. precision 16, scale 2",
                );
            }
            FieldKind::Enum { values } => self.enum_values(values, &t),
            FieldKind::Ref {
                on_delete: OnDelete::SetNull,
                ..
            } if f.required => {
                self.error(
                    code::SET_NULL_REQUIRED,
                    format!("{t}/on_delete"),
                    "a required reference cannot be set to null",
                    "use on_delete restrict or cascade, or make the field optional",
                );
            }
            FieldKind::File {
                max_bytes, mime, ..
            } => {
                if *max_bytes == Some(0) {
                    self.error(
                        code::FILE_OPTIONS,
                        format!("{t}/max_bytes"),
                        "max_bytes is 0",
                        "remove max_bytes or set the largest allowed size",
                    );
                }
                for (k, m) in mime.iter().enumerate() {
                    let ok = m.split_once('/').is_some_and(|(a, b)| {
                        !a.is_empty()
                            && !b.is_empty()
                            && !b.contains('/')
                            && m.chars().all(|c| {
                                c.is_ascii_lowercase() || c.is_ascii_digit() || "/.+-*".contains(c)
                            })
                    });
                    if !ok {
                        self.error(
                            code::FILE_OPTIONS,
                            format!("{t}/mime/{k}"),
                            format!("{m:?} is not a media type"),
                            "write type/subtype in lowercase, e.g. application/pdf or image/*",
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn enum_values(&mut self, values: &[crate::manifest::EnumValue], t: &str) {
        if values.is_empty() {
            self.error(
                code::ENUM_VALUES,
                format!("{t}/values"),
                "an enum needs at least one value",
                "list the allowed values with key and label",
            );
        }
        let mut keys = HashSet::new();
        for (k, v) in values.iter().enumerate() {
            let vat = format!("{t}/values/{k}");
            if !is_snake(&v.key) {
                self.error(
                    code::ENUM_VALUES,
                    format!("{vat}/key"),
                    format!("enum key {:?} is not snake_case", v.key),
                    "use lowercase words joined by single underscores",
                );
            } else if !keys.insert(v.key.as_str()) {
                self.error(
                    code::ENUM_VALUES,
                    format!("{vat}/key"),
                    format!("enum key {:?} is listed twice", v.key),
                    "give each value its own key",
                );
            }
            self.text(&v.label, &format!("{vat}/label"));
        }
    }

    fn default(&mut self, f: &Field, at: &str) {
        let Some(value) = &f.default else {
            return;
        };
        let at = format!("{at}/default");
        if f.compute.is_some()
            || matches!(
                f.kind,
                FieldKind::Ref { .. }
                    | FieldKind::RefMany { .. }
                    | FieldKind::Children { .. }
                    | FieldKind::File { .. }
            )
        {
            self.error(
                code::DEFAULT_NOT_ALLOWED,
                at,
                "this field cannot have a default",
                "remove the default; set references and files when the record is created",
            );
            return;
        }
        if let Some(expected) = default_problem(&f.kind, value) {
            self.error(
                code::DEFAULT_MISMATCH,
                at,
                format!("default {value} does not match the field type"),
                expected,
            );
        }
    }

    /// The name rules: `snake_case` without `__`, not a column every table has, at most 63 bytes, no
    /// `_id`/`_ids` suffix. Reserved SQL words are fine: every identifier is quoted.
    fn name(&mut self, f: &Field, at: &str) {
        let name = &f.name;
        let at = format!("{at}/name");
        if name.contains("__") {
            self.error(
                code::FIELD_NAME,
                at.clone(),
                format!("field name {name:?} contains __"),
                "use single underscores; __ separates the parts of physical names",
            );
        } else if !is_snake(name) {
            self.error(
                code::FIELD_NAME,
                at.clone(),
                format!("field name {name:?} is not snake_case"),
                "use lowercase words joined by single underscores",
            );
        } else if SYSTEM_COLUMNS.contains(&name.as_str()) {
            self.error(
                code::SYSTEM_COLUMN,
                at.clone(),
                format!("{name:?} is a column every model already has"),
                format!("choose a name other than: {}", list(SYSTEM_COLUMNS)),
            );
        } else if PG_SYSTEM_COLUMNS.contains(&name.as_str()) {
            self.error(
                code::SYSTEM_COLUMN,
                at.clone(),
                format!("{name:?} is a hidden column Postgres adds to every table"),
                format!(
                    "choose a name other than the database's own columns: {}",
                    list(PG_SYSTEM_COLUMNS)
                ),
            );
        } else if name.len() > MAX_IDENT_LEN {
            self.error(
                code::FIELD_NAME,
                at.clone(),
                format!("field name {name:?} is {} bytes long", name.len()),
                format!("shorten the name to at most {MAX_IDENT_LEN} characters"),
            );
        }
        if let Some(stem) = name
            .strip_suffix("_ids")
            .or_else(|| name.strip_suffix("_id"))
        {
            let suggestion = match &f.kind {
                FieldKind::Ref { target, .. }
                | FieldKind::RefMany { target }
                | FieldKind::Children { target, .. } => {
                    let entity = target.split_once(':').map_or(target.as_str(), |(_, e)| e);
                    if matches!(f.kind, FieldKind::Ref { .. }) {
                        entity.to_owned()
                    } else {
                        format!("{entity}s")
                    }
                }
                _ => stem.to_owned(),
            };
            self.error(
                code::REF_ID_SUFFIX,
                at,
                format!("field {name:?} ends in _id or _ids"),
                format!("name it by what it holds, e.g. {suggestion}"),
            );
        }
    }
}

/// What a default of `kind` must look like, when `value` is not that.
pub(super) fn default_problem(kind: &FieldKind, value: &Json) -> Option<String> {
    let ok = match (kind, value) {
        (FieldKind::String { max }, Json::String(s)) => {
            max.is_none_or(|m| s.chars().count() <= m as usize)
        }
        (
            FieldKind::Text
            | FieldKind::RichText
            | FieldKind::Email
            | FieldKind::Phone
            | FieldKind::Url,
            Json::String(_),
        )
        | (FieldKind::Bool, Json::Bool(_))
        | (FieldKind::Json, _) => !value.is_null(),
        (FieldKind::Int, Json::Number(n)) => n.is_i64(),
        (FieldKind::Decimal { .. } | FieldKind::Money { .. }, Json::Number(n)) => {
            is_decimal(&n.to_string())
        }
        (FieldKind::Decimal { .. } | FieldKind::Money { .. }, Json::String(s)) => is_decimal(s),
        (FieldKind::Date, Json::String(s)) => parse_date(s).is_some(),
        (FieldKind::Datetime, Json::String(s)) => is_timestamp(s),
        (FieldKind::Enum { values }, Json::String(s)) => {
            if values.iter().any(|v| &v.key == s) {
                return None;
            }
            return Some(format!(
                "use one of the enum keys: {}",
                list(values.iter().map(|v| v.key.as_str()))
            ));
        }
        _ => false,
    };
    (!ok).then(|| match kind {
        FieldKind::String { max: Some(m) } => format!("use a string of at most {m} characters"),
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url => "use a string".to_owned(),
        FieldKind::Bool => "use true or false".to_owned(),
        FieldKind::Int => "use a whole number".to_owned(),
        FieldKind::Decimal { .. } | FieldKind::Money { .. } => {
            "use a decimal string such as \"12.50\"".to_owned()
        }
        FieldKind::Date => "use a date \"YYYY-MM-DD\"".to_owned(),
        FieldKind::Datetime => {
            "use an RFC 3339 instant such as \"2026-01-31T09:00:00Z\"".to_owned()
        }
        _ => "remove the default; null is not a default".to_owned(),
    })
}

impl Local<'_> {
    /// A field of a model or an extension may not take the name of a record member (`RECORD_MEMBERS`);
    /// an action argument may, since no record carries it.
    pub(super) fn record_member(&mut self, f: &Field, at: &str) {
        if RECORD_MEMBERS.contains(&f.name.as_str()) {
            self.error(
                code::SYSTEM_COLUMN,
                format!("{at}/name"),
                format!(
                    "{:?} is the name of a member every record and action draft has in logic",
                    f.name
                ),
                format!("choose a name other than: {}", list(RECORD_MEMBERS)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_IDENT_LEN, PG_SYSTEM_COLUMNS, RECORD_MEMBERS};
    use crate::physical::SYSTEM_COLUMNS;

    /// The SDK's model definitions, which refuse the same names at authoring.
    const SDK_MODEL: &str = include_str!("../../../../packages/sdk/src/model.ts");

    /// The SDK's one table of system columns; `SYSTEM_COLUMNS` of `model.ts` is `tenant_id` and its keys.
    const SDK_FIELDS: &str = include_str!("../../../../packages/sdk/src/fields.ts");

    /// The quoted names of the SDK's `export const <name>: readonly string[] = [...]`.
    fn sdk_list(name: &str) -> Vec<String> {
        let head = format!("export const {name}: readonly string[] = [");
        let mut lines = SDK_MODEL.lines().filter(|l| l.starts_with(&head));
        let line = lines
            .next()
            .unwrap_or_else(|| panic!("model.ts declares {name} on one line"));
        assert!(lines.next().is_none(), "model.ts declares {name} once");
        let body = line[head.len()..].split(']').next().unwrap_or_default();
        body.split(',')
            .map(|s| s.trim().trim_matches('"').to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// `tenant_id`, then the keys of `SYSTEM_COLUMN_CLASSES`, in order.
    fn sdk_system_columns() -> Vec<String> {
        let (_, table) = SDK_FIELDS
            .split_once("export const SYSTEM_COLUMN_CLASSES = Object.freeze({\n")
            .expect("fields.ts declares SYSTEM_COLUMN_CLASSES");
        let (body, _) = table
            .split_once("} as const);")
            .expect("SYSTEM_COLUMN_CLASSES ends with `as const`");
        let keys = body
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('/'))
            .filter_map(|l| l.split_once(':'))
            .map(|(name, _)| name.to_owned());
        std::iter::once("tenant_id".to_owned())
            .chain(keys)
            .collect()
    }

    #[test]
    fn reserved_names_match_the_sdk() {
        assert_eq!(sdk_list("RECORD_MEMBERS"), RECORD_MEMBERS);
        assert_eq!(sdk_system_columns(), SYSTEM_COLUMNS);
        assert_eq!(sdk_list("PG_SYSTEM_COLUMNS"), PG_SYSTEM_COLUMNS);
        let head = "export const MAX_FIELD_NAME_BYTES = ";
        let bytes = SDK_MODEL
            .lines()
            .find_map(|l| l.strip_prefix(head))
            .and_then(|rest| rest.strip_suffix(';'))
            .expect("model.ts declares MAX_FIELD_NAME_BYTES on one line");
        assert_eq!(bytes, MAX_IDENT_LEN.to_string());
    }
}
