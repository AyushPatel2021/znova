//! The privacy declarations of the manifest (docs/decisions.md 7.11 part 1): what an erasure does to a
//! record that refers to a person (`Field::subject`), a model's retention policy (`Model::retention`)
//! and the field kinds each flag allows. The flags themselves (`sensitive`, `lookup`, `erase`, `ai`,
//! `person`) live on `Field` and `Model`; `zn check` enforces the rules (`ZN-E260`-`ZN-E269`). The AI
//! contract's `untrusted` flag reads the kinds that hold text here too (`ZN-E251`, decisions 7.19 part 6).

use serde::{Deserialize, Serialize};

use super::FieldKind;

/// What an erasure of a person does to a record whose `ref` points at the person, or at a record
/// already reached from one: `"anonymise"`, `"delete"`, or `{"retain": "<reason>"}` (kept unchanged,
/// the reason named in the erasure's report).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    /// The referring record's personal fields are set to their erase values.
    Anonymise,
    /// The referring record is deleted; under an anonymising request it is anonymised instead.
    Delete,
    /// The referring record is kept unchanged, for the reason given (a law that keeps invoices).
    Retain(String),
}

/// A model's retention policy: records whose `field` is older than `after` days are deleted or
/// anonymised by `zn maintain` (decisions 7.11 part 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    /// A stored, non-sensitive `date` or `datetime` field of the model: the record's end.
    pub field: String,
    /// The period, in days, after `field` when a record goes.
    pub after: u32,
    pub action: RetentionAction,
    /// The least period, in days, a tenant may set; `after` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u32>,
}

/// What a retention run does to a record past its period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionAction {
    Delete,
    Anonymise,
}

impl Retention {
    /// The least period a tenant may set: `min`, or `after` when the module gives none.
    #[must_use]
    pub fn least(&self) -> u32 {
        self.min.unwrap_or(self.after)
    }
}

/// The longest retention period and minimum, in days (`ZN-E267`): about 2,700 years, well inside what
/// Postgres can count back from today (`now() - <days>` reaches its earliest timestamp, 4713 BC, near
/// 2,460,000 days), so a retention run's cut-off always computes.
pub const MAX_RETENTION_DAYS: u32 = 1_000_000;

/// The longest placeholder an anonymisation writes into a `string` field, `erased-<id>` with a 19-digit
/// id: a `string` whose `max` is shorter has no placeholder, so a required one needs an `erase` value.
pub const PLACEHOLDER_MAX_CHARS: u32 = 26;

impl FieldKind {
    /// Whether a value of this kind can be sealed (`sensitive`): never a file (the filestore encrypts
    /// its bytes), a link, or `children`.
    #[must_use]
    pub fn can_be_sensitive(&self) -> bool {
        !matches!(
            self,
            Self::Ref { .. } | Self::RefMany { .. } | Self::Children { .. } | Self::File { .. }
        )
    }

    /// Whether a sensitive field of this kind may have an equality hash (`lookup`): only kinds whose
    /// values are rarely shared and hard to guess.
    #[must_use]
    pub fn can_lookup(&self) -> bool {
        matches!(
            self,
            Self::String { .. } | Self::Email | Self::Phone | Self::Url
        )
    }

    /// Whether an anonymisation has a placeholder for a required field of this kind with no `erase`
    /// value: `erased-<id>` for string and text, a paragraph of it for rich text, and
    /// `erased-<id>@erased.invalid` for email.
    #[must_use]
    pub fn has_placeholder(&self) -> bool {
        match self {
            Self::String { max } => max.is_none_or(|m| m >= PLACEHOLDER_MAX_CHARS),
            Self::Text | Self::RichText | Self::Email => true,
            _ => false,
        }
    }

    /// Whether an `erase` literal can be written to a field of this kind: not to a file or a link,
    /// which an anonymisation sets to null.
    #[must_use]
    pub fn takes_erase_value(&self) -> bool {
        !matches!(
            self,
            Self::Ref { .. } | Self::RefMany { .. } | Self::Children { .. } | Self::File { .. }
        )
    }

    /// Whether a value of this kind holds text that can carry instructions, so the field may be flagged
    /// `untrusted` (decisions 7.19 part 6): the string-like kinds, json, and a file, whose name and media
    /// type come from outside and reach a model as metadata.
    #[must_use]
    pub fn holds_text(&self) -> bool {
        matches!(
            self,
            Self::String { .. }
                | Self::Text
                | Self::RichText
                | Self::Email
                | Self::Phone
                | Self::Url
                | Self::Json
                | Self::File { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subject_reads_and_writes_each_form() {
        for (text, subject) in [
            (json!("anonymise"), Subject::Anonymise),
            (json!("delete"), Subject::Delete),
            (
                json!({"retain": "Kept by bookkeeping law"}),
                Subject::Retain("Kept by bookkeeping law".to_owned()),
            ),
        ] {
            let read: Subject = serde_json::from_value(text.clone()).expect("valid subject");
            assert_eq!(read, subject);
            assert_eq!(serde_json::to_value(&read).expect("serializes"), text);
        }
        for bad in [
            json!("retain"),
            json!("keep"),
            json!({"delete": "x"}),
            json!(1),
        ] {
            assert!(
                serde_json::from_value::<Subject>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn retention_defaults_its_minimum_to_the_period() {
        let r: Retention = serde_json::from_value(
            json!({"field": "closed_on", "after": 365, "action": "anonymise"}),
        )
        .expect("valid retention");
        assert_eq!(r.least(), 365);
        assert_eq!(r.action, RetentionAction::Anonymise);
        assert_eq!(
            serde_json::to_value(&r).expect("serializes"),
            json!({"field": "closed_on", "after": 365, "action": "anonymise"})
        );
        let r = Retention { min: Some(30), ..r };
        assert_eq!(r.least(), 30);
        assert!(
            serde_json::from_value::<Retention>(
                json!({"field": "f", "after": 1, "action": "delete", "keep": 1})
            )
            .is_err()
        );
    }

    #[test]
    fn kinds_say_what_each_flag_allows() {
        let kind =
            |v: serde_json::Value| -> FieldKind { serde_json::from_value(v).expect("valid kind") };
        let file = kind(json!({"kind": "file"}));
        let link = kind(json!({"kind": "ref", "target": "a:b"}));
        let many = kind(json!({"kind": "ref_many", "target": "a:b"}));
        let kids = kind(json!({"kind": "children", "target": "a:b", "inverse": "c"}));
        for k in [&file, &link, &many, &kids] {
            assert!(!k.can_be_sensitive() && !k.can_lookup() && !k.has_placeholder());
            assert!(!k.takes_erase_value());
        }
        let email = kind(json!({"kind": "email"}));
        assert!(email.can_be_sensitive() && email.can_lookup() && email.has_placeholder());
        let date = kind(json!({"kind": "date"}));
        assert!(date.can_be_sensitive() && !date.can_lookup() && !date.has_placeholder());
        assert!(date.takes_erase_value());
        let text = kind(json!({"kind": "text"}));
        assert!(text.has_placeholder() && !text.can_lookup());
        assert!(kind(json!({"kind": "string"})).has_placeholder());
        assert!(kind(json!({"kind": "string", "max": PLACEHOLDER_MAX_CHARS})).has_placeholder());
        assert!(
            !kind(json!({"kind": "string", "max": PLACEHOLDER_MAX_CHARS - 1})).has_placeholder()
        );
    }

    #[test]
    fn kinds_that_hold_text_may_be_untrusted() {
        let kind =
            |v: serde_json::Value| -> FieldKind { serde_json::from_value(v).expect("valid kind") };
        for v in [
            json!({"kind": "string"}),
            json!({"kind": "string", "max": 8}),
            json!({"kind": "text"}),
            json!({"kind": "rich_text"}),
            json!({"kind": "email"}),
            json!({"kind": "phone"}),
            json!({"kind": "url"}),
            json!({"kind": "json"}),
            json!({"kind": "file"}),
        ] {
            assert!(kind(v.clone()).holds_text(), "{v}");
        }
        for v in [
            json!({"kind": "bool"}),
            json!({"kind": "int"}),
            json!({"kind": "decimal", "precision": 9, "scale": 2}),
            json!({"kind": "money", "currency": "currency"}),
            json!({"kind": "date"}),
            json!({"kind": "datetime"}),
            json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]}),
            json!({"kind": "ref", "target": "a:b"}),
            json!({"kind": "ref_many", "target": "a:b"}),
            json!({"kind": "children", "target": "a:b", "inverse": "c"}),
        ] {
            assert!(!kind(v.clone()).holds_text(), "{v}");
        }
    }
}
