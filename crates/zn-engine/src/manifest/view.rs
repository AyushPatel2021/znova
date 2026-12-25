//! Views in the manifest (docs/decisions.md 4.2 part 11, VK1): each view's root declaration from
//! `views/<name>.vue`, its id, kind, model, label, default grouping and kind keys. The template tree (the
//! root's children) is not in the manifest yet. The build reads the files (the SDK's `view-files.ts`);
//! `zn check` checks the kinds, the fields and the visibility (`check::views`, the Rust half of VK1).
//! `packages/sdk/src/manifest.ts` mirrors these types and `packages/sdk/src/view-limits.ts` copies the
//! constants, compared by an SDK test.

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Views in one module (11.1): every view of the module set is held in the registry and walked at
/// each load, so the count stays bounded; four views for each of 128 models.
pub const MAX_VIEWS: usize = 512;
/// Bytes of one view file, the template language's bound on a template file (7.24).
pub const MAX_VIEW_BYTES: usize = zn_template::limits::MAX_TEMPLATE_BYTES;
/// Nodes of one view's template tree, the template language's bound.
pub const MAX_VIEW_NODES: usize = zn_template::limits::MAX_TEMPLATE_NODES;
/// Depth of one view's template tree, the template language's bound.
pub const MAX_VIEW_DEPTH: usize = zn_template::limits::MAX_TEMPLATE_DEPTH;
/// Terms of a view's default grouping, rows and columns together: the default of `ZN_GROUP_TERMS`
/// (a zn-server test keeps the two equal).
pub const MAX_GROUP_DEFAULT_TERMS: usize = 8;
/// The largest size a view may set (`page`, `columns`, `lanes`, `lane_page`, `rows`): the renderer's
/// bound, which zn-server's `PAGE_MAX` is also defined as. A size above the live page settings is
/// fitted by the read with its continuation, never refused.
pub const MAX_VIEW_PAGE: u32 = zn_sql::render::MAX_LIMIT;

/// A view's root declaration (`views/<name>.vue`). Optional keys are written only when the author
/// wrote them: the manifest holds what differs from the kind's defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    /// `<module>:<file name>`.
    pub id: String,
    /// The kind the root's tag names (`board`, a module's `mail:timeline`): a string, so an unknown
    /// kind reaches `zn check` (`ZN-E517`) instead of failing to parse.
    pub kind: String,
    /// The model whose records the view shows, `<module>:<entity>`.
    pub model: String,
    /// What the kind switcher shows when a model offers several views of one kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The default grouping, as the query model's `group_by` takes it; never written empty.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "group_terms"
    )]
    pub group_by: Vec<GroupTerm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u32>,
    /// The field dating a calendar's or a timeline's records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// The field ending them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
}

/// A term of a view's default grouping: a field name for a plain term, else the object with its
/// bucket or its axis. One form per term, so a manifest round trips byte for byte: an object with
/// neither a bucket nor an axis is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupTerm {
    /// `"state"`.
    Field(String),
    /// `{"field": "quoted_on", "bucket": "month"}`, `{"field": "region", "axis": "columns"}`.
    Term {
        field: String,
        bucket: Option<Bucket>,
        axis: Option<Axis>,
    },
}

/// A date bucket of a group term (4.1 part 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

/// The axis of a pivot's term; rows when absent, so only `columns` is ever written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Columns,
}

/// The object form of a [`GroupTerm`], as written.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TermObject {
    field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bucket: Option<Bucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    axis: Option<Axis>,
}

impl Serialize for GroupTerm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // A term with neither a bucket nor an axis is a plain term: written as its name, the one
            // form the reader takes for it.
            Self::Field(name)
            | Self::Term {
                field: name,
                bucket: None,
                axis: None,
            } => serializer.serialize_str(name),
            Self::Term {
                field,
                bucket,
                axis,
            } => TermObject {
                field: field.clone(),
                bucket: *bucket,
                axis: *axis,
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for GroupTerm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TermVisitor)
    }
}

struct TermVisitor;

impl<'de> Visitor<'de> for TermVisitor {
    type Value = GroupTerm;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a field name or an object with a field and a bucket or an axis")
    }

    fn visit_str<E: de::Error>(self, name: &str) -> Result<GroupTerm, E> {
        Ok(GroupTerm::Field(name.to_owned()))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<GroupTerm, A::Error> {
        let term = TermObject::deserialize(de::value::MapAccessDeserializer::new(map))?;
        if term.bucket.is_none() && term.axis.is_none() {
            return Err(de::Error::custom(
                "a group term without a bucket or an axis is written as its field name",
            ));
        }
        Ok(GroupTerm::Term {
            field: term.field,
            bucket: term.bucket,
            axis: term.axis,
        })
    }
}

/// A view's `group_by`, refused when written empty (the build leaves an empty grouping out).
fn group_terms<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<GroupTerm>, D::Error> {
    let terms = Vec::<GroupTerm>::deserialize(deserializer)?;
    if terms.is_empty() {
        return Err(de::Error::custom(
            "an empty group_by is left out of the view",
        ));
    }
    Ok(terms)
}

#[cfg(test)]
mod tests;
