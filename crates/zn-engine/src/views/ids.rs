//! Element ids (docs/decisions.md 4.4 part 4): every element of a view file gets one id when its
//! file is read, in this order: its explicit `id` attribute; else, for a component whose registry
//! entry names one, that value (`field` by `name`, `part` by its view's name after the module), a
//! value shared by several elements of the file giving each `<value>@<n>` in document order; else
//! `<tag>@<n>`, its rank among the file's elements of that tag with neither. An element a patch adds
//! gets its explicit id or its naming value, never a positional id.
//!
//! Computed here only: the build never computes automatic ids, so the clash of an explicit id with a
//! naming value is `zn check`'s alone.

use std::collections::HashMap;

use crate::manifest::{Element, Node};
use crate::view_components::{Components, NamesBy};

/// How an element got its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    /// Its `id` attribute.
    Explicit,
    /// Its naming value, unique in its file.
    Named,
    /// Its naming value shared in its file: `<value>@<n>`.
    Repeated,
    /// `<tag>@<n>`.
    Positional,
}

/// An element's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementId {
    pub id: String,
    pub kind: IdKind,
}

impl IdKind {
    /// Whether a target naming an element of this kind is warned (`ZN-E534`): its id moves when the
    /// file around it changes.
    #[must_use]
    pub fn is_fragile(self) -> bool {
        matches!(self, Self::Repeated | Self::Positional)
    }
}

/// The value a component's registry entry names `element` by, when it has one: `field` by its
/// `name`, `part` by its `view`'s name after the module. An empty value names nothing.
#[must_use]
pub fn naming_value(element: &Element, components: &Components) -> Option<String> {
    let component = components.get(&element.tag)?;
    let value = match &component.names_by {
        NamesBy::Position => return None,
        NamesBy::Attribute(a) => element.attributes.get(a)?.as_str(),
        NamesBy::ViewName(a) => {
            let view = element.attributes.get(a)?.as_str();
            view.split_once(':').map_or(view, |(_, name)| name)
        }
    };
    (!value.is_empty()).then(|| value.to_owned())
}

/// The id of an element a patch adds: its explicit id, else its naming value; `None` when it has
/// neither (it is not addressable, `ZN-E534`).
#[must_use]
pub fn added_id(element: &Element, components: &Components) -> Option<ElementId> {
    if let Some(id) = element.attributes.get("id") {
        return Some(ElementId {
            id: id.clone(),
            kind: IdKind::Explicit,
        });
    }
    naming_value(element, components).map(|id| ElementId {
        id,
        kind: IdKind::Named,
    })
}

/// The ids of every element of a file's tree, in document order (an element before its children).
#[must_use]
pub fn file_ids(nodes: &[Node], components: &Components) -> Vec<ElementId> {
    let mut elements: Vec<&Element> = Vec::new();
    collect(nodes, &mut elements);
    // First pass: explicit ids and naming values, counting how often each value and each
    // positional tag occurs.
    let mut first: Vec<(Option<ElementId>, Option<String>)> = Vec::with_capacity(elements.len());
    let mut shared: HashMap<String, u32> = HashMap::new();
    for e in &elements {
        if let Some(id) = e.attributes.get("id") {
            first.push((
                Some(ElementId {
                    id: id.clone(),
                    kind: IdKind::Explicit,
                }),
                None,
            ));
        } else if let Some(value) = naming_value(e, components) {
            *shared.entry(value.clone()).or_insert(0) += 1;
            first.push((None, Some(value)));
        } else {
            first.push((None, None));
        }
    }
    let mut seen_value: HashMap<String, u32> = HashMap::new();
    let mut seen_tag: HashMap<&str, u32> = HashMap::new();
    elements
        .iter()
        .zip(first)
        .map(|(e, (explicit, value))| {
            if let Some(id) = explicit {
                return id;
            }
            if let Some(value) = value {
                if shared.get(&value).copied().unwrap_or(0) > 1 {
                    let n = seen_value.entry(value.clone()).or_insert(0);
                    *n += 1;
                    return ElementId {
                        id: format!("{value}@{n}"),
                        kind: IdKind::Repeated,
                    };
                }
                return ElementId {
                    id: value,
                    kind: IdKind::Named,
                };
            }
            let n = seen_tag.entry(e.tag.as_str()).or_insert(0);
            *n += 1;
            ElementId {
                id: format!("{}@{n}", e.tag),
                kind: IdKind::Positional,
            }
        })
        .collect()
}

/// The elements of `nodes` in document order.
fn collect<'a>(nodes: &'a [Node], into: &mut Vec<&'a Element>) {
    for node in nodes {
        if let Node::Element(e) = node {
            into.push(e);
            collect(&e.children, into);
        }
    }
}

#[cfg(test)]
mod tests;
