//! Each view file's tree on its own (docs/decisions.md 4.4 parts 2, 4, 5 and 7), what the build
//! checks too, run again here because the manifest is untrusted (4.2 part 11.5): the per-file bounds
//! (`ZN-E519`, an interpolation's expression past `MAX_VIEW_ATTR_BYTES` too), the element policy of every element (`views::policy`: `ZN-E519` forms, `ZN-E530`,
//! `ZN-E531`, `ZN-E532` for a bound reference, `ZN-E533` an explicit id), the ids of the file with
//! their clashes (`ZN-E533`, the later element blamed), the children a component takes (`ZN-E531`),
//! and the sibling rules a file keeps (`ZN-E530`): a `v-else` or `v-else-if` follows a `v-if` or
//! `v-else-if`, a `v-slot` `<template>` sits directly in a component.
//!
//! Run after `check::views`; the views whose file is clean go on to the merge (`check::view_patches`),
//! which checks the references of the merged tree (`ZN-E532`) against the module that wrote each.

use std::collections::{HashMap, HashSet};

use super::{Finding, code};
use crate::manifest::{
    Element, MAX_VIEW_ATTR_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES, Node, view_policy,
};
use crate::registry::{Registry, View};
use crate::view_components::{Children, Components};
use crate::views::ids::{IdKind, file_ids};
use crate::views::merge::node_count;
use crate::views::policy::{Policy, Scope};

/// Check every view's tree; the ids of the views whose file is clean.
pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) -> HashSet<String> {
    let mut clean = HashSet::new();
    let components = Components::framework_once();
    let rules = match view_policy() {
        Ok(rules) => rules,
        Err(why) => {
            for v in reg
                .views()
                .iter()
                .filter(|v| !v.declared.template.is_empty())
            {
                findings.push(
                    Finding::error(
                        code::VIEW_POLICY,
                        &v.origin.module,
                        format!("{}/template", v.origin.pointer),
                        format!("the view policy does not read: {why}"),
                    )
                    .fix("rebuild zn with a view-policy.json its reader takes"),
                );
            }
            return clean;
        }
    };
    let policy = Policy {
        rules,
        components,
        bound: code::VIEW,
    };
    for v in reg.views() {
        if file(&policy, v, findings) {
            clean.insert(v.id().to_owned());
        }
    }
    clean
}

/// One view's file; whether it is clean.
pub(super) fn file(policy: &Policy<'_>, v: &View, findings: &mut Vec<Finding>) -> bool {
    let template = &v.declared.template;
    if template.is_empty() {
        return true;
    }
    let module = v.origin.module.as_str();
    let base = format!("{}/template", v.origin.pointer);
    let nodes = 1 + template.iter().map(node_count).sum::<usize>();
    if nodes > MAX_VIEW_NODES {
        findings.push(
            Finding::error(
                code::VIEW,
                module,
                base,
                format!(
                    "the view's tree has {nodes} nodes with its root, more than {MAX_VIEW_NODES}"
                ),
            )
            .fix("split the view, or move repeated markup into a component"),
        );
        return false;
    }
    if let Some(at) = too_deep(template, &base, 2) {
        findings.push(
            Finding::error(
                code::VIEW,
                module,
                at,
                format!("the view's tree is deeper than {MAX_VIEW_DEPTH} levels with its root"),
            )
            .fix("flatten the nesting, or move a part into a component"),
        );
        return false;
    }
    let ids = file_ids(template, policy.components);
    let mut walk = Walk {
        policy,
        module,
        findings,
        ids: Some(ids.into_iter()),
        seen: HashMap::new(),
        clean: true,
        top: true,
    };
    walk.children(template, &base, None);
    walk.clean
}

/// Content a patch adds (an add's or a swap's `content`, a wrap's `with`) on its own: the element
/// policy, the children a component takes and the sibling rules below its top level, whose
/// siblings only the merge knows. Its ids are the merge's. Whether it is clean.
pub(super) fn content(
    policy: &Policy<'_>,
    module: &str,
    nodes: &[Node],
    pointer: &str,
    findings: &mut Vec<Finding>,
) -> bool {
    let mut walk = Walk {
        policy,
        module,
        findings,
        ids: None::<std::vec::IntoIter<crate::views::ids::ElementId>>,
        seen: HashMap::new(),
        clean: true,
        top: false,
    };
    walk.children(nodes, pointer, None);
    walk.clean
}

/// The pointer of the first node deeper than [`MAX_VIEW_DEPTH`], `depth` being the level of `nodes`.
#[must_use]
pub(crate) fn too_deep(nodes: &[Node], pointer: &str, depth: usize) -> Option<String> {
    // The indices down to the node, written as a pointer only when one is too deep.
    fn first(nodes: &[Node], depth: usize, path: &mut Vec<usize>) -> bool {
        for (k, node) in nodes.iter().enumerate() {
            path.push(k);
            if depth > MAX_VIEW_DEPTH {
                return true;
            }
            if let Node::Element(e) = node
                && first(&e.children, depth + 1, path)
            {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    if !first(nodes, depth, &mut path) {
        return None;
    }
    let mut at = pointer.to_owned();
    for (i, k) in path.iter().enumerate() {
        if i > 0 {
            at.push_str("/children");
        }
        at.push('/');
        at.push_str(&k.to_string());
    }
    Some(at)
}

/// One element a patch adds on its own at `pointer` (a wrap's `with`), as [`content`] checks each.
pub(super) fn element(
    policy: &Policy<'_>,
    module: &str,
    e: &Element,
    pointer: &str,
    findings: &mut Vec<Finding>,
) -> bool {
    let mut walk = Walk {
        policy,
        module,
        findings,
        ids: None::<std::vec::IntoIter<crate::views::ids::ElementId>>,
        seen: HashMap::new(),
        clean: true,
        top: false,
    };
    walk.element(e, pointer);
    walk.clean
}

struct Walk<'a, 'f, I> {
    policy: &'a Policy<'a>,
    module: &'a str,
    findings: &'f mut Vec<Finding>,
    /// The file's ids in document order; `None` for a patch's content.
    ids: Option<I>,
    seen: HashMap<String, String>,
    clean: bool,
    /// Whether the sibling rules apply at the level being walked (not at a patch content's top).
    top: bool,
}

impl<I: Iterator<Item = crate::views::ids::ElementId>> Walk<'_, '_, I> {
    fn error(&mut self, code: &'static str, at: String, message: String, fix: impl Into<String>) {
        self.clean = false;
        self.findings
            .push(Finding::error(code, self.module, at, message).fix(fix));
    }

    /// `nodes`, the children of an element of `parent`'s tag (`None` the view's root), at `pointer`
    /// (the list's pointer, without an index).
    fn children(&mut self, nodes: &[Node], pointer: &str, parent: Option<&Element>) {
        let component = parent.and_then(|p| self.policy.components.get(&p.tag));
        for (k, node) in nodes.iter().enumerate() {
            let at = format!("{pointer}/{k}");
            if let Some(c) = component {
                let fits = match node {
                    Node::Element(e) => c.children != Children::None && fits(c, e),
                    Node::Text { .. } | Node::Interpolation { .. } => c.children == Children::Any,
                };
                if !fits {
                    let what = match node {
                        Node::Element(e) => format!("<{}>", e.tag),
                        _ => "text".to_owned(),
                    };
                    let message = format!("<{}> takes no {what} inside it", c.name);
                    let fix = match &c.children {
                        Children::Only(tags) => format!("put only {} inside it", tags.join(", ")),
                        _ => format!("<{}> takes no children: write it empty", c.name),
                    };
                    self.error(code::VIEW_COMPONENT, at.clone(), message, fix);
                }
            }
            match node {
                Node::Element(e) => {
                    if self.top {
                        self.siblings(nodes, k, e, &at, parent);
                    }
                    self.element(e, &at);
                }
                Node::Interpolation { interpolation, .. }
                    if interpolation.len() > MAX_VIEW_ATTR_BYTES =>
                {
                    let message = format!(
                        "the interpolation holds an expression of {} bytes, more than {MAX_VIEW_ATTR_BYTES}",
                        interpolation.len()
                    );
                    let fix = "move the expression into a computed value of the view";
                    self.error(self.policy.bound, at, message, fix);
                }
                Node::Text { .. } | Node::Interpolation { .. } => {}
            }
        }
    }

    fn element(&mut self, e: &Element, at: &str) {
        let problems = self.policy.element(e, Scope::Element);
        let id_problem = problems.iter().any(|p| p.at == "/attributes/id");
        for p in problems {
            self.error(p.code, format!("{at}{}", p.at), p.message, p.fix);
        }
        if let Some(id) = self.ids.as_mut().and_then(Iterator::next)
            && !id_problem
        {
            match self.seen.get(&id.id) {
                Some(first) => {
                    let first = first.clone();
                    let pointer = if id.kind == IdKind::Explicit {
                        format!("{at}/attributes/id")
                    } else {
                        at.to_owned()
                    };
                    let message = format!("the id {:?} is already the id of {first}", id.id);
                    self.error(
                        code::VIEW_ID,
                        pointer,
                        message,
                        "give one of the two elements its own id=\"...\"",
                    );
                }
                None => {
                    self.seen.insert(id.id, at.to_owned());
                }
            }
        }
        let top = std::mem::replace(&mut self.top, true);
        self.children(&e.children, &format!("{at}/children"), Some(e));
        self.top = top;
    }

    /// A `v-else` or `v-else-if` follows a sibling with `v-if` or `v-else-if`; a `v-slot`
    /// `<template>` sits directly in a component (the view's root is one).
    fn siblings(
        &mut self,
        nodes: &[Node],
        k: usize,
        e: &Element,
        at: &str,
        parent: Option<&Element>,
    ) {
        if let Some(d) = e
            .directives
            .iter()
            .position(|d| matches!(d.name.as_str(), "else" | "else-if"))
        {
            let follows = k
                .checked_sub(1)
                .and_then(|j| nodes.get(j))
                .is_some_and(|before| match before {
                    Node::Element(b) => b
                        .directives
                        .iter()
                        .any(|d| matches!(d.name.as_str(), "if" | "else-if")),
                    Node::Text { .. } | Node::Interpolation { .. } => false,
                });
            if !follows {
                self.error(
                    code::VIEW_POLICY,
                    format!("{at}/directives/{d}"),
                    "a v-else or v-else-if that does not follow a v-if or v-else-if".to_owned(),
                    "write it right after the element with v-if or v-else-if",
                );
            }
        }
        if e.tag == "template"
            && let Some(d) = e.directives.iter().position(|d| d.name == "slot")
            && parent.is_some_and(|p| self.policy.components.get(&p.tag).is_none())
        {
            self.error(
                code::VIEW_POLICY,
                format!("{at}/directives/{d}"),
                "a v-slot <template> that does not sit directly in a component".to_owned(),
                "put the <template> directly inside the component whose slot it fills",
            );
        }
    }
}

/// Whether `e` may sit directly in `c` (a `<template>` holding allowed elements counts as them).
fn fits(c: &crate::view_components::Component, e: &Element) -> bool {
    if e.tag == "template" {
        return e.children.iter().all(|child| match child {
            Node::Element(inner) => fits(c, inner),
            Node::Text { .. } | Node::Interpolation { .. } => c.children == Children::Any,
        });
    }
    c.takes_child(&e.tag)
}
