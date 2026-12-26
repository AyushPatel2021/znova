//! A module's view patches in the manifest (docs/decisions.md 4.4 parts 1 and 6): a patch file
//! `views/<name>.vue` whose root is `<patch view="<module>:<name>">`, its ops in file order. The
//! build writes them (`packages/sdk/src/view-patch.ts`); zn-engine applies them in module order and
//! checks them (`views::merge`, `ZN-E535`-`ZN-E538`).
//!
//! An op is one flat set of keys in a fixed order, written only when they apply: which keys fit
//! which op (`index` only with the `index` place, `content` only on an add or a swap, `with` only
//! on a wrap) is `zn check`'s (`ZN-E535`, with a pointer), not this reader's, so a hand-edited
//! manifest gets the code and the place. Unknown keys are refused.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::template::{Directive, Element, Node, non_empty_list, non_empty_map, present};

/// A patch file of a module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewPatch {
    /// `<module>:<file name>`.
    pub id: String,
    /// The view it patches, `<module>:<name>`: a written view of its own module or of a module it
    /// depends on.
    pub view: String,
    pub line: u32,
    /// In file order; always written (an empty patch is `ZN-E535`).
    pub ops: Vec<Op>,
}

/// One op of a patch, in our own words (4 "Views": add, swap, remove, set, move, wrap).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Op {
    pub op: OpKind,
    /// `step (" > " step)*`, a step `id` or `tag:id` (4.4 part 4).
    pub target: String,
    /// A move's destination, an id.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub to: Option<String>,
    /// An add's or a move's place.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub place: Option<Place>,
    /// With the `index` place: 0-based, counted in the patching module's perspective (4.4 part 6).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub index: Option<u32>,
    /// A set's static keys, sorted.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "non_empty_map"
    )]
    pub attributes: BTreeMap<String, String>,
    /// A set's directive keys, in written order.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "non_empty_list"
    )]
    pub directives: Vec<Directive>,
    /// The keys a set drops, in written order.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "non_empty_list"
    )]
    pub unset: Vec<String>,
    /// What an add puts in or a swap puts in place; always written on those ops.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub content: Option<Vec<Node>>,
    /// A wrap's one element, with an explicit id and no children.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub with: Option<Element>,
    pub line: u32,
}

/// The six ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Add,
    Swap,
    Remove,
    Set,
    Move,
    Wrap,
}

/// Where an add or a move puts its content: next to the target (`above`, `below`) or inside it
/// (`start`, `end`, `index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Above,
    Below,
    Start,
    End,
    Index,
}

#[cfg(test)]
mod tests;
