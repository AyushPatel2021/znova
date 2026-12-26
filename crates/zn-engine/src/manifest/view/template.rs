//! A view's template tree in the manifest (docs/decisions.md 4.4 part 1): the root's children as
//! nodes, each an element, a text or an interpolation, with the line it starts on, so a finding
//! points at its file line from the node itself (`locate.rs`), never by scanning text.
//!
//! The build reads a view's `<template>` through Vue's own parser and writes what it decided:
//! static attributes, directives with their parts, and text as the template compile sees it
//! (`packages/sdk/src/view-tree.ts`). Rust never reads the template syntax itself. The keys are
//! written in this file's field order and only when they apply; an optional list or map is left
//! out when empty and refused when written empty, so a manifest has one form and round trips byte
//! for byte. Unknown keys are refused, as everywhere in the manifest. What a tree may hold (the
//! element policy, the bounds, the ids) is `zn check`'s, never this reader's.

use std::collections::BTreeMap;

use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};

/// One node of a template tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// `<field name="total"/>`, written `{"tag": "field", "line": 4, "attributes": {...}}`.
    Element(Element),
    /// Text, written `{"text": "Total", "line": 7}`: entities decoded and white space condensed as
    /// Vue's template compile does by default.
    Text { text: String, line: u32 },
    /// `{{ record.total }}`, written `{"interpolation": "record.total", "line": 7}`.
    Interpolation { interpolation: String, line: u32 },
}

/// An element: an HTML element, a component or a `<template>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// The tag as written: lowercase HTML, kebab-case components (the element policy refuses the
    /// rest, `ZN-E530`).
    pub tag: String,
    pub line: u32,
    /// Static attributes, sorted; a bare attribute is `""`.
    pub attributes: BTreeMap<String, String>,
    /// Directives in written order (`:x` is `bind`, `@x` is `on`, `#x` is `slot`).
    pub directives: Vec<Directive>,
    pub children: Vec<Node>,
}

/// A directive as Vue's parser decided its parts. A same-name shorthand (`:label` with no value) is
/// written with the expression Vue compiles for it (the camelized argument), so no binding lacks
/// its expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directive {
    /// The name without `v-`: `if`, `bind`, `on`, `slot`.
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub argument: Option<String>,
    /// Modifiers in written order.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "non_empty_list"
    )]
    pub modifiers: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub expression: Option<String>,
    pub line: u32,
}

impl Node {
    /// The line the node starts on.
    #[must_use]
    pub fn line(&self) -> u32 {
        match self {
            Self::Element(e) => e.line,
            Self::Text { line, .. } | Self::Interpolation { line, .. } => *line,
        }
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Element(element) => element.serialize(serializer),
            Self::Text { text, line } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("text", text)?;
                map.serialize_entry("line", line)?;
                map.end()
            }
            Self::Interpolation {
                interpolation,
                line,
            } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("interpolation", interpolation)?;
                map.serialize_entry("line", line)?;
                map.end()
            }
        }
    }
}

impl Serialize for Element {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("tag", &self.tag)?;
        map.serialize_entry("line", &self.line)?;
        if !self.attributes.is_empty() {
            map.serialize_entry("attributes", &self.attributes)?;
        }
        if !self.directives.is_empty() {
            map.serialize_entry("directives", &self.directives)?;
        }
        if !self.children.is_empty() {
            map.serialize_entry("children", &self.children)?;
        }
        map.end()
    }
}

/// A node as written: every key any form takes, so one reader refuses unknown keys and mixed forms.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNode {
    #[serde(default, deserialize_with = "present")]
    tag: Option<String>,
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
    #[serde(default, deserialize_with = "present")]
    interpolation: Option<String>,
    line: u32,
    #[serde(default, deserialize_with = "present")]
    attributes: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "present")]
    directives: Option<Vec<Directive>>,
    #[serde(default, deserialize_with = "present")]
    children: Option<Vec<Node>>,
}

impl RawNode {
    /// The one form the keys name, or why they name none.
    fn into_node(self) -> Result<Node, &'static str> {
        let element_keys =
            self.attributes.is_some() || self.directives.is_some() || self.children.is_some();
        match (self.tag, self.text, self.interpolation) {
            (Some(tag), None, None) => Ok(Node::Element(Element {
                tag,
                line: self.line,
                attributes: non_empty(
                    self.attributes,
                    "empty attributes are left out of the node",
                )?,
                directives: non_empty(
                    self.directives,
                    "empty directives are left out of the node",
                )?,
                children: non_empty(self.children, "empty children are left out of the node")?,
            })),
            (None, Some(text), None) if !element_keys => Ok(Node::Text {
                text,
                line: self.line,
            }),
            (None, None, Some(interpolation)) if !element_keys => Ok(Node::Interpolation {
                interpolation,
                line: self.line,
            }),
            (None, Some(_), None) | (None, None, Some(_)) => {
                Err("a text or an interpolation takes only its line beside it")
            }
            _ => Err("a node is exactly one of an element (tag), a text or an interpolation"),
        }
    }
}

/// The value of an optional list or map, refused with `refusal` when written empty (it is left
/// out instead).
fn non_empty<T: Default + IsEmpty>(
    value: Option<T>,
    refusal: &'static str,
) -> Result<T, &'static str> {
    match value {
        None => Ok(T::default()),
        Some(v) if v.is_empty() => Err(refusal),
        Some(v) => Ok(v),
    }
}

/// Collections an optional key may hold.
trait IsEmpty {
    fn is_empty(&self) -> bool;
}

impl<T> IsEmpty for Vec<T> {
    fn is_empty(&self) -> bool {
        Vec::is_empty(self)
    }
}

impl<K, V> IsEmpty for BTreeMap<K, V> {
    fn is_empty(&self) -> bool {
        BTreeMap::is_empty(self)
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        RawNode::deserialize(deserializer)?
            .into_node()
            .map_err(de::Error::custom)
    }
}

impl<'de> Deserialize<'de> for Element {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Node::deserialize(deserializer)? {
            Node::Element(element) => Ok(element),
            Node::Text { .. } | Node::Interpolation { .. } => {
                Err(de::Error::custom("an element (tag) is expected here"))
            }
        }
    }
}

/// An optional list, refused when written empty: the writer leaves an empty list out, so a
/// manifest has one form (the precedent of a view's `group_by`).
///
/// # Errors
/// The list's own errors; an empty list.
pub fn non_empty_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let list = Vec::<T>::deserialize(deserializer)?;
    if list.is_empty() {
        return Err(de::Error::custom("an empty list is left out"));
    }
    Ok(list)
}

/// An optional map, refused when written empty, as [`non_empty_list`].
///
/// # Errors
/// The map's own errors; an empty map.
pub fn non_empty_map<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let map = BTreeMap::<String, String>::deserialize(deserializer)?;
    if map.is_empty() {
        return Err(de::Error::custom("an empty map is left out"));
    }
    Ok(map)
}

/// An optional key's value, refused when written `null`: an absent key is the one form of "none",
/// so `null` would be a second (and `"tag": null` beside a text would read as a text).
///
/// # Errors
/// `null`, or the value's own errors.
pub fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests;
