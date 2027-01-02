//! View patches and the merged trees (docs/decisions.md 4.4 parts 2, 6 and 7), run after
//! `check::view_tree`:
//!
//! 1. each patch file on its own (`ZN-E535`): its ops (none, or more than `MAX_PATCH_OPS`), the keys
//!    each op takes, each value's bound (`target`, `to`, every `unset` key) before the target and
//!    `to` grammar, the per-file bounds counted as 4.4 part 2 says, the
//!    keys a `set` may not write, a wrap's one element; and its content through the element policy
//!    (`check::view_tree::content`);
//! 2. each view whose file is clean merged with every clean patch of it in module order
//!    (`views::merge`: `ZN-E533`, `ZN-E534`, `ZN-E536`-`ZN-E538`);
//! 3. the references of each merged tree (`ZN-E532`), each judged against the module that wrote it:
//!    the element's origin, or for a key a `set` wrote, its setter. A `field` names a field of the
//!    model in scope (the view's, or the target of a scoping `field` on a `children` or `ref_many`
//!    field) that the module sees; a `widget` fits the field's kind; an `action-button` names an
//!    action of the model in scope the module sees, and its `target` one that action declares
//!    (`ZN-E566`); a `role-only` names roles the module sees; a `part` names a view the module sees.
//!    A widget is judged with its field and a target with its action: when the two are not by one
//!    writer, the later one, whose `set` broke the pair, is blamed.
//!
//! A view without patches is merged too (it is itself), so its references are checked the same way.

use std::collections::{HashMap, HashSet};

use super::view_tree::{content, element, file as file_is_clean, too_deep};
use super::{Finding, code};
use crate::manifest::{
    FieldKind, MAX_PATCH_OPS, MAX_TARGET_STEPS, MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS,
    MAX_VIEW_NODES, Op, OpKind, Place, ViewPolicy, view_policy,
};
use crate::registry::{Action, Model, ModelRef, Registry, View, ViewPatch};
use crate::targets;
use crate::view_components::{Components, PropKind, Scope as ChildScope};
use crate::views::merge::{
    self, ANode, Base, Context, El, Kind, Merged, State, Written, node_count,
};
use crate::views::policy::{Policy, escape, hyphenate, is_reference, reference_code};

pub(super) fn check(reg: &Registry, clean_views: &HashSet<String>, findings: &mut Vec<Finding>) {
    let Ok(rules) = view_policy() else {
        // `check::view_tree` reported it on every view with a template.
        return;
    };
    let components = Components::framework_once();
    let policy = Policy {
        rules,
        components,
        bound: code::VIEW_PATCH,
    };
    let mut by_view: HashMap<&str, Vec<&ViewPatch>> = HashMap::new();
    for p in reg.view_patches() {
        if shape(&policy, rules, p, findings) {
            by_view.entry(p.declared.view.as_str()).or_default().push(p);
        }
    }
    for v in reg.views() {
        if !clean_views.contains(v.id()) {
            continue;
        }
        let patches = by_view.get(v.id()).map_or(&[][..], Vec::as_slice);
        let merged = merge_view(reg, policy, v, patches);
        let stopped = merged.stopped;
        findings.extend(merged.findings.iter().cloned());
        if !stopped {
            References {
                reg,
                components,
                merged: &merged,
                findings: &mut *findings,
            }
            .walk(merged.root(), Some(v.model));
        }
    }
}

/// The view `id` merged as [`check`] merges it (`Registry::merged`): `None` for no written view, a
/// view whose file `check::view_tree` refuses, or a view policy that does not read; each patch
/// [`shape`] refuses left out. The findings are those [`check`] reports, so they are not kept here.
pub(crate) fn merged(reg: &Registry, id: &str) -> Option<Merged> {
    let v = reg.view(id)?;
    let rules = view_policy().ok()?;
    let components = Components::framework_once();
    let mut reported = Vec::new();
    let file = Policy {
        rules,
        components,
        bound: code::VIEW,
    };
    if !file_is_clean(&file, v, &mut reported) {
        return None;
    }
    let policy = Policy {
        bound: code::VIEW_PATCH,
        ..file
    };
    let patches: Vec<&ViewPatch> = reg
        .view_patches()
        .iter()
        .filter(|p| p.declared.view == id && shape(&policy, rules, p, &mut reported))
        .collect();
    Some(merge_view(reg, policy, v, &patches))
}

/// `v` merged with `patches`, its clean patches in module order, under the element policy: the one
/// merge [`check`] and [`merged`] share.
fn merge_view(reg: &Registry, policy: Policy<'_>, v: &View, patches: &[&ViewPatch]) -> Merged {
    let patches: Vec<merge::Patch<'_>> = patches
        .iter()
        .map(|p| merge::Patch {
            module: &p.origin.module,
            pointer: &p.origin.pointer,
            declared: &p.declared,
        })
        .collect();
    let builds_on = |m: &str, other: &str| reg.builds_on(m, other);
    let ctx = Context {
        components: policy.components,
        builds_on: &builds_on,
        policy: Some(policy),
    };
    let base = Base {
        module: &v.origin.module,
        pointer: &v.origin.pointer,
        template: &v.declared.template,
    };
    merge::merge(base, &patches, &ctx)
}

/// A patch file on its own; whether it is clean.
fn shape(
    policy: &Policy<'_>,
    rules: &ViewPolicy,
    p: &ViewPatch,
    findings: &mut Vec<Finding>,
) -> bool {
    let module = p.origin.module.as_str();
    let base = p.origin.pointer.as_str();
    let ops = &p.declared.ops;
    let mut clean = true;
    if ops.is_empty() {
        return refuse(
            findings,
            module,
            format!("{base}/ops"),
            "the patch has no op".to_owned(),
            "write an op in the <patch>, or delete the file",
        );
    }
    if ops.len() > MAX_PATCH_OPS {
        return refuse(
            findings,
            module,
            format!("{base}/ops"),
            format!("the patch has {} ops, more than {MAX_PATCH_OPS}", ops.len()),
            "split the view, or patch fewer elements",
        );
    }
    // The file's nodes: `<patch>`, each op element, its content (a wrap's element included).
    let nodes = 1
        + ops.len()
        + ops
            .iter()
            .map(|o| {
                o.content.iter().flatten().map(node_count).sum::<usize>()
                    + usize::from(o.with.is_some())
            })
            .sum::<usize>();
    if nodes > MAX_VIEW_NODES {
        return refuse(
            findings,
            module,
            format!("{base}/ops"),
            format!("the patch file has {nodes} nodes with its root, more than {MAX_VIEW_NODES}"),
            "split the patch's content into a component",
        );
    }
    for (j, op) in ops.iter().enumerate() {
        if !op_shape(
            policy,
            rules,
            module,
            &format!("{base}/ops/{j}"),
            op,
            findings,
        ) {
            clean = false;
        }
    }
    clean
}

/// One op of a patch on its own; whether it is clean.
fn op_shape(
    policy: &Policy<'_>,
    rules: &ViewPolicy,
    module: &str,
    at: &str,
    op: &Op,
    findings: &mut Vec<Finding>,
) -> bool {
    // Every value of the op is bounded before any grammar or target resolution reads it (the build's
    // order, decisions 4.4 part 2), and an op with a value past its bound is judged no further.
    if !values_bounded(module, at, op, findings) {
        return false;
    }
    let mut clean = true;
    if let Some(content) = &op.content
        && let Some(deep) = too_deep(content, &format!("{at}/content"), 3)
    {
        return refuse(
            findings,
            module,
            deep,
            "the patch file is deeper than its bound with its root".to_owned(),
            "flatten the content, or move a part into a component",
        );
    }
    for (key, why) in misfits(op) {
        clean = refuse(
            findings,
            module,
            format!("{at}{key}"),
            why,
            "write only the keys this op takes",
        );
    }
    for (key, value) in [
        ("target", Some(op.target.as_str())),
        ("to", op.to.as_deref()),
    ] {
        if let Some(value) = value
            && let Some(why) = target_problem(rules, value)
        {
            clean = refuse(
                findings,
                module,
                format!("{at}/{key}"),
                why,
                "write step > step, each step id or tag:id, e.g. main > tab:details",
            );
        }
    }
    if op.op == OpKind::Set {
        for (key, why) in set_keys(rules, op) {
            clean = refuse(
                findings,
                module,
                format!("{at}{key}"),
                why,
                "write only keys a set may change: attributes, bindings, events, v-if, v-show",
            );
        }
    }
    if op.op == OpKind::Wrap
        && let Some(with) = &op.with
    {
        if !with.attributes.contains_key("id") || !with.children.is_empty() {
            clean = refuse(
                findings,
                module,
                format!("{at}/with"),
                "a wrap's element needs an explicit id and no children".to_owned(),
                "write <wrap target=\"...\"><group id=\"...\"/></wrap>",
            );
        } else if !element(policy, module, with, &format!("{at}/with"), findings) {
            clean = false;
        }
    }
    if let Some(nodes) = &op.content
        && !content(policy, module, nodes, &format!("{at}/content"), findings)
    {
        clean = false;
    }
    clean
}

/// The keys of `op` that do not fit it, and what it lacks, each as a pointer suffix and why.
fn misfits(op: &Op) -> Vec<(String, String)> {
    let name = match op.op {
        OpKind::Add => "an add",
        OpKind::Swap => "a swap",
        OpKind::Remove => "a remove",
        OpKind::Set => "a set",
        OpKind::Move => "a move",
        OpKind::Wrap => "a wrap",
    };
    let takes = |key: &str| match op.op {
        OpKind::Add => matches!(key, "place" | "index" | "content"),
        OpKind::Swap => key == "content",
        OpKind::Remove => false,
        OpKind::Set => matches!(key, "attributes" | "directives" | "unset"),
        OpKind::Move => matches!(key, "to" | "place" | "index"),
        OpKind::Wrap => key == "with",
    };
    let present = [
        ("to", op.to.is_some()),
        ("place", op.place.is_some()),
        ("index", op.index.is_some()),
        ("attributes", !op.attributes.is_empty()),
        ("directives", !op.directives.is_empty()),
        ("unset", !op.unset.is_empty()),
        ("content", op.content.is_some()),
        ("with", op.with.is_some()),
    ];
    let mut out: Vec<(String, String)> = present
        .iter()
        .filter(|&&(key, here)| here && !takes(key))
        .map(|&(key, _)| (format!("/{key}"), format!("{name} takes no {key}")))
        .collect();
    let indexed = op.place == Some(Place::Index);
    if takes("index") && op.index.is_some() && !indexed {
        out.push((
            "/index".to_owned(),
            "an index without the index place".to_owned(),
        ));
    }
    let lacks: Vec<&str> = match op.op {
        OpKind::Add => [
            ("place", op.place.is_none()),
            ("content", op.content.is_none()),
        ]
        .iter()
        .filter(|(_, l)| *l)
        .map(|(k, _)| *k)
        .collect(),
        OpKind::Swap if op.content.is_none() => vec!["content"],
        OpKind::Move => [("to", op.to.is_none()), ("place", op.place.is_none())]
            .iter()
            .filter(|(_, l)| *l)
            .map(|(k, _)| *k)
            .collect(),
        OpKind::Wrap if op.with.is_none() => vec!["with"],
        OpKind::Set
            if op.attributes.is_empty() && op.directives.is_empty() && op.unset.is_empty() =>
        {
            vec!["a key to write or unset"]
        }
        _ => Vec::new(),
    };
    if !lacks.is_empty() {
        out.push((
            String::new(),
            format!("{name} needs {}", lacks.join(" and ")),
        ));
    }
    if takes("index") && indexed && op.index.is_none() {
        out.push((String::new(), "the index place needs an index".to_owned()));
    }
    if takes("content") && op.content.as_ref().is_some_and(Vec::is_empty) {
        out.push(("/content".to_owned(), format!("{name} with nothing in it")));
    }
    out
}

/// Why `target` is not `step (" > " step)*` of at most `MAX_TARGET_STEPS`, a step `id`,
/// `id@<n>` or `tag:id`.
fn target_problem(rules: &ViewPolicy, target: &str) -> Option<String> {
    let steps: Vec<&str> = target.split(" > ").collect();
    if steps.len() > MAX_TARGET_STEPS {
        return Some(format!(
            "the target has {} steps, more than {MAX_TARGET_STEPS}",
            steps.len()
        ));
    }
    for step in steps {
        let (tag, id) = match step.split_once(':') {
            Some((tag, id)) => (Some(tag), id),
            None => (None, step),
        };
        if tag.is_some_and(|t| !rules.grammars.tag.matches(t)) {
            return Some(format!("the step {step:?} names no tag"));
        }
        let (name, n) = match id.split_once('@') {
            Some((name, n)) => (name, Some(n)),
            None => (id, None),
        };
        let numbered = n.is_none_or(|n| {
            !n.is_empty()
                && !n.starts_with('0')
                && n.chars().all(|c| c.is_ascii_digit())
                && n.len() <= 9
        });
        let named =
            rules.grammars.id.matches(name) || (n.is_some() && rules.grammars.tag.matches(name));
        if !named || !numbered {
            return Some(format!("the step {step:?} is not an id, id@<n> or tag:id"));
        }
    }
    None
}

/// The keys a `set` may not write: `id`, the policy's `set_refused`, a directive other than a
/// binding, a listener, `v-if` and `v-show`, a key not in its kebab-case form, and more keys than
/// `MAX_VIEW_ATTRS`.
fn set_keys(rules: &ViewPolicy, op: &Op) -> Vec<(String, String)> {
    let refused = |key: &str| key == "id" || rules.set_refused.iter().any(|r| r == key);
    let mut out = Vec::new();
    let n = op.attributes.len() + op.directives.len() + op.unset.len();
    if n > MAX_VIEW_ATTRS {
        out.push((
            String::new(),
            format!("the set writes {n} keys, more than {MAX_VIEW_ATTRS}"),
        ));
    }
    for name in op.attributes.keys() {
        let at = format!("/attributes/{}", escape(name));
        if refused(name) {
            out.push((at, format!("a set may not write {name}")));
        } else if hyphenate(name) != *name {
            out.push((at, format!("the key {name} is not in its kebab-case form")));
        }
    }
    for (k, d) in op.directives.iter().enumerate() {
        let at = format!("/directives/{k}");
        let argument = d.argument.as_deref().unwrap_or_default();
        match d.name.as_str() {
            "bind" | "on" if refused(argument) => {
                out.push((at, format!("a set may not write {argument}")));
            }
            "bind" | "on" if hyphenate(argument) != argument => {
                out.push((
                    at,
                    format!("the key {argument} is not in its kebab-case form"),
                ));
            }
            "bind" | "on" | "if" | "show" => {}
            other => out.push((at, format!("a set may not write v-{other}"))),
        }
    }
    for (u, key) in op.unset.iter().enumerate() {
        let at = format!("/unset/{u}");
        let bare = key.strip_prefix('@').unwrap_or(key);
        if refused(bare) {
            out.push((at, format!("a set may not unset {key}")));
        } else if hyphenate(bare) != bare || bare.is_empty() {
            out.push((at, format!("the key {key} is not in its kebab-case form")));
        }
    }
    out
}

/// The references of a merged tree (`ZN-E532`, a target's `ZN-E566`).
struct References<'a, 'f> {
    reg: &'a Registry,
    components: &'a Components,
    merged: &'a Merged,
    findings: &'f mut Vec<Finding>,
}

impl<'a> References<'a, '_> {
    /// The children of `ix`, read against `model` (`None` when a scoping field did not resolve: its
    /// children are not judged again).
    fn walk(&mut self, ix: usize, model: Option<ModelRef>) {
        for &c in self.merged.children(ix) {
            let Some(node) = self.merged.node(c) else {
                continue;
            };
            let Kind::Element(e) = &node.kind else {
                continue;
            };
            match e.state {
                State::Removed(_) => continue,
                State::Swapped(_) => {
                    self.walk(c, model);
                    continue;
                }
                State::Live => {}
            }
            let mut inner = model;
            if let (Some(component), Some(model)) = (self.components.get(&e.tag), model) {
                for prop in component.props.iter().filter(|p| is_reference(p.kind)) {
                    let Some(attribute) = written(e, &prop.name) else {
                        continue;
                    };
                    let beside = judged_with(prop.kind)
                        .and_then(|kind| component.props.iter().find(|p| p.kind == kind))
                        .and_then(|p| written(e, &p.name));
                    let module = self.writer(node, attribute);
                    let pair = beside.map(|b| (b.1.value.as_str(), self.writer(node, b)));
                    let value = &attribute.1.value;
                    if let Some((message, fix)) = self.judge(prop.kind, value, module, model, pair)
                    {
                        let blamed = match beside {
                            Some(b)
                                if (setter(b) > setter(attribute)
                                    && !crate::mutant("blame-target"))
                                    || crate::mutant("blame-action") =>
                            {
                                b
                            }
                            _ => attribute,
                        };
                        let pointer = match &blamed.1.by {
                            Some(by) => by.pointer.clone(),
                            None => format!("{}/attributes/{}", node.pointer, escape(blamed.0)),
                        };
                        let module = self.writer(node, blamed);
                        let code = reference_code(prop.kind);
                        self.findings
                            .push(Finding::error(code, module, pointer, message).fix(fix));
                    }
                }
                if component.scope == ChildScope::FieldTarget {
                    inner = e
                        .attributes
                        .get("name")
                        .and_then(|w| self.reg.get(model)?.field(&w.value))
                        .and_then(|f| match f.kind {
                            FieldKind::Children { .. } | FieldKind::RefMany { .. } => f.target,
                            _ => Some(model),
                        });
                }
            }
            self.walk(c, inner);
        }
    }

    /// The module that wrote an attribute of `node`: its setter, else the element's.
    fn writer(&self, node: &ANode, (_, written): Attribute<'_>) -> &'a str {
        let by = written.by.as_ref().map_or(node.origin, |by| by.module);
        self.merged.module(by)
    }

    /// Why `value` of a reference prop of `kind`, written by `module`, does not hold. `beside` is the
    /// value it is judged with ([`judged_with`]) and that one's writer.
    fn judge(
        &self,
        kind: PropKind,
        value: &str,
        module: &str,
        model: ModelRef,
        beside: Option<(&str, &str)>,
    ) -> Option<(String, String)> {
        let reg = self.reg;
        let m = reg.get(model)?;
        let sees = |owner: &str| reg.sees(module, owner);
        match kind {
            PropKind::Field => match m.field(value) {
                None => Some((
                    format!("{:?} has no field {value:?}", m.id),
                    format!(
                        "use a field of {} {module} sees: {}",
                        m.id,
                        visible_fields(reg, m, module)
                    ),
                )),
                Some(f) if !sees(&f.origin.module) => Some((
                    format!(
                        "{value:?} is a field of {:?}, which {module} does not see",
                        f.origin.module
                    ),
                    format!(
                        "add {:?} to {module}'s depends, or use a field it sees",
                        f.origin.module
                    ),
                )),
                Some(_) => None,
            },
            PropKind::Widget => self.widget(value, m, beside.map(|(field, _)| field)),
            PropKind::Action => match m.actions.iter().find(|a| a.name == value) {
                None => Some((
                    format!("{:?} has no action {value:?}", m.id),
                    format!(
                        "use one of: {}",
                        super::names::list(
                            m.actions
                                .iter()
                                .filter(|a| sees(&a.origin.module))
                                .map(|a| a.name.as_str())
                        )
                    ),
                )),
                Some(a) if !sees(&a.origin.module) => Some((
                    format!(
                        "the action {value:?} is {:?}'s, which {module} does not see",
                        a.origin.module
                    ),
                    format!("add {:?} to {module}'s depends", a.origin.module),
                )),
                Some(_) => None,
            },
            PropKind::Roles => self.roles(value, module),
            PropKind::View => match reg.view(value) {
                None => Some((
                    format!("no view {value:?}"),
                    "name a written view by <module>:<name>".to_owned(),
                )),
                Some(v) if !sees(&v.origin.module) => Some((
                    format!(
                        "the view {value:?} is {:?}'s, which {module} does not see",
                        v.origin.module
                    ),
                    format!("add {:?} to {module}'s depends", v.origin.module),
                )),
                Some(_) => None,
            },
            PropKind::Target => {
                let (action, by) = beside?;
                // An action unknown or unseen is its own finding.
                let action = m.action(action)?;
                if !reg.sees(by, &action.origin.module) && !crate::mutant("unseen-action") {
                    return None;
                }
                target(value, action)
            }
            PropKind::Text | PropKind::Flag | PropKind::Url => None,
        }
    }

    /// Why a widget does not hold: unknown, or not fitting the element's field.
    fn widget(&self, value: &str, m: &Model, field: Option<&str>) -> Option<(String, String)> {
        let Some(w) = self.components.widget(value) else {
            let names: Vec<&str> = self
                .components
                .widgets()
                .iter()
                .map(|w| w.name.as_str())
                .collect();
            return Some((
                format!("no widget {value:?}"),
                format!("use one of: {}", names.join(", ")),
            ));
        };
        let f = m.field(field?)?;
        (!w.fits(&f.kind)).then(|| {
            (
                format!(
                    "the widget {value:?} does not show a {} field",
                    crate::view_components::kind_name(&f.kind)
                ),
                format!(
                    "use one of: {}",
                    self.components.widgets_for(&f.kind).join(", ")
                ),
            )
        })
    }

    /// Why a list of roles does not hold for `module`: empty, a role unknown or not seen.
    fn roles(&self, value: &str, module: &str) -> Option<(String, String)> {
        let reg = self.reg;
        let sees = |owner: &str| reg.sees(module, owner);
        let mut any = false;
        for id in value.split_whitespace() {
            any = true;
            match reg.role(id).and_then(|r| reg.role_at(r)) {
                None => {
                    return Some((
                        format!("no role {id:?}"),
                        "name roles by <module>:<name>, separated by spaces".to_owned(),
                    ));
                }
                Some(r) if !sees(&r.origin.module) => {
                    return Some((
                        format!(
                            "the role {id:?} is {:?}'s, which {module} does not see",
                            r.origin.module
                        ),
                        format!("add {:?} to {module}'s depends", r.origin.module),
                    ));
                }
                Some(_) => {}
            }
        }
        (!any).then(|| {
            (
                "roles names no role".to_owned(),
                "name roles by <module>:<name>, separated by spaces".to_owned(),
            )
        })
    }
}

/// An element's attribute: its key as written, its value and who set it.
type Attribute<'a> = (&'a str, &'a Written<String>);

/// The attribute of `e` that writes the prop `name`, in either of a prop's two forms.
fn written<'a>(e: &'a El, name: &str) -> Option<Attribute<'a>> {
    let mut attributes = e.attributes.iter();
    let (key, value) = attributes.find(|(k, _)| hyphenate(k) == name)?;
    Some((key, value))
}

/// The place in the merge's module order of the `set` that wrote an attribute, `None` (before every
/// `set`) for one its element was written with.
fn setter((_, written): Attribute<'_>) -> Option<usize> {
    written.by.as_ref().map(|by| by.module)
}

/// The prop of the same element a reference is judged with: a widget fits a field, a target is one of
/// an action's.
fn judged_with(kind: PropKind) -> Option<PropKind> {
    match kind {
        PropKind::Widget => Some(PropKind::Field),
        PropKind::Target => Some(PropKind::Action),
        _ => None,
    }
}

/// Why `action` may not open its screen at `value`: no target, or one it does not declare.
fn target(value: &str, action: &Action) -> Option<(String, String)> {
    if action.targets.allows(value) || crate::mutant("target-any") {
        return None;
    }
    let declared = action.targets.iter().collect::<Vec<_>>().join(", ");
    let name = &action.name;
    Some(
        if targets::target(value).is_some() || crate::mutant("target-message") {
            (
                format!("the action {name:?} does not declare the target {value:?}"),
                format!(
                    "use one it declares ({declared}), or add {value:?} to the action's targets"
                ),
            )
        } else {
            (
                format!("{value:?} is not a target"),
                format!("use one the action {name:?} declares: {declared}"),
            )
        },
    )
}

fn visible_fields(reg: &Registry, m: &Model, module: &str) -> String {
    super::names::list(
        m.fields()
            .iter()
            .filter(|f| reg.sees(module, &f.origin.module))
            .map(|f| f.name.as_str()),
    )
}

/// A `ZN-E535` finding; always `false`, for "the patch is not clean".
fn refuse(
    findings: &mut Vec<Finding>,
    module: &str,
    at: String,
    message: String,
    fix: &str,
) -> bool {
    findings.push(Finding::error(code::VIEW_PATCH, module, at, message).fix(fix));
    false
}

/// Whether every value of an op is within `MAX_VIEW_ATTR_BYTES`: `target`, `to`, each `unset` key, and a
/// `set`'s attribute values and directive expressions; one `ZN-E535` finding per value past it.
fn values_bounded(module: &str, at: &str, op: &Op, findings: &mut Vec<Finding>) -> bool {
    /// Where a value stands in the op; its pointer is written only for a refusal, so a clean op
    /// allocates nothing here.
    enum Key<'o> {
        Target,
        To,
        Unset(usize),
        Attribute(&'o str),
        Directive(usize),
    }
    let values = [(Key::Target, op.target.as_str())]
        .into_iter()
        .chain(op.to.as_deref().map(|to| (Key::To, to)))
        .chain(
            op.unset
                .iter()
                .enumerate()
                .map(|(u, key)| (Key::Unset(u), key.as_str())),
        )
        .chain(
            op.attributes
                .iter()
                .map(|(name, value)| (Key::Attribute(name), value.as_str())),
        )
        .chain(
            op.directives
                .iter()
                .enumerate()
                .filter_map(|(k, d)| d.expression.as_deref().map(|e| (Key::Directive(k), e))),
        );
    let path = "target the element by its id, or through fewer ancestors";
    let script = "move the value into the view's script";
    let mut clean = true;
    for (key, value) in values {
        if value.len() <= MAX_VIEW_ATTR_BYTES {
            continue;
        }
        let (pointer, what, fix) = match key {
            Key::Target => (format!("{at}/target"), "target", path),
            Key::To => (format!("{at}/to"), "to", path),
            Key::Unset(u) => (
                format!("{at}/unset/{u}"),
                "an unset key",
                "unset the attribute by its name",
            ),
            Key::Attribute(name) => (format!("{at}/attributes/{}", escape(name)), name, script),
            Key::Directive(k) => (
                format!("{at}/directives/{k}"),
                "an expression",
                "move the expression into the view's script",
            ),
        };
        clean = refuse(
            findings,
            module,
            pointer,
            format!(
                "{what} holds {} bytes, more than {MAX_VIEW_ATTR_BYTES}",
                value.len()
            ),
            fix,
        );
    }
    clean
}
