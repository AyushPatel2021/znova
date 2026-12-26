//! The merge of a view with every patch of the module set (docs/decisions.md 4.4 part 6): patches in
//! the registry's module order, ops in file order, over one arena per view.
//!
//! The arena keeps a live id map and a gone map (an id to the op that made it go, for messages);
//! each element carries its origin (the module whose file wrote it) and its marks (who set which
//! key, moved it, wrapped it). A removed or swapped element becomes a stand-in that keeps its id and
//! place, and every element below it leaves the live map for the gone map; a moved element leaves a
//! slot at its old place. Paths, `index` places and the anchor of an `above` or `below` are judged in
//! the perspective of the patching module M: an element moved by a module M does not build on is, for
//! M, at its slot, and a wrapper added by one is seen through. An op of M that would undo, hide or
//! overwrite the work of a module M does not build on is a conflict (`ZN-E537`); its mirror order is
//! refused at the target (`ZN-E536`), so a pair of such modules is accepted in both orders or refused
//! in both.
//!
//! The work is linear: an op is one id look-up plus the size of what it adds, removes or walks (a
//! removal walks its subtree once; a perspective look-up walks a move log and the ancestors, at most
//! the merged depth). An op past `MAX_MERGED_VIEW_NODES` or `MAX_MERGED_VIEW_DEPTH` is refused
//! (`ZN-E538`), and the rest of that patch and every later patch of the view are not applied.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ids::{IdKind, added_id, file_ids};
use super::policy::{Policy, Scope, directive_key, escape, hyphenate};
use crate::check::{Finding, code};
use crate::manifest::{
    Directive, Element, MAX_MERGED_VIEW_DEPTH, MAX_MERGED_VIEW_NODES, Node, Op, OpKind, Place,
    ViewPatch,
};
use crate::view_components::{Children, Components};

/// The view a merge starts from.
#[derive(Debug, Clone, Copy)]
pub struct Base<'a> {
    pub module: &'a str,
    /// `/views/<i>` in the module's manifest.
    pub pointer: &'a str,
    pub template: &'a [Node],
}

/// One patch of the view, in module order.
#[derive(Debug, Clone, Copy)]
pub struct Patch<'a> {
    pub module: &'a str,
    /// `/view_patches/<i>` in the module's manifest.
    pub pointer: &'a str,
    pub declared: &'a ViewPatch,
}

/// What a merge needs besides the files: the components (leaves, the children they take, ids) and
/// whether a module builds on another (itself, or a module it depends on, directly or not).
pub struct Context<'a> {
    pub components: &'a Components,
    pub builds_on: &'a dyn Fn(&str, &str) -> bool,
    /// The element policy the keys a `set` writes are judged by against their target's tag; `None`
    /// judges no key.
    pub policy: Option<Policy<'a>>,
}

/// An op of a patch: its index among the merge's patches and in the patch's ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpRef {
    pub patch: usize,
    pub op: usize,
}

/// Who wrote a key a `set` changed: the setter module and the pointer into its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetBy {
    pub module: usize,
    pub pointer: String,
}

/// A value and, when a `set` wrote it, its setter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written<T> {
    pub value: T,
    pub by: Option<SetBy>,
}

/// An element's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Live,
    /// A stand-in that renders nothing.
    Removed(OpRef),
    /// A stand-in that renders the swap's content, its children.
    Swapped(OpRef),
}

/// An element of the arena.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct El {
    pub tag: String,
    pub id: Option<String>,
    pub id_kind: Option<IdKind>,
    pub attributes: BTreeMap<String, Written<String>>,
    pub directives: Vec<Written<Directive>>,
    pub state: State,
    /// Every write of each key, in order: a later write of the same module or one building on
    /// the writer never hides an earlier writer from a module that sees neither.
    keys: HashMap<String, Vec<KeyMark>>,
    moves: Vec<Move>,
    wrap: Option<OpRef>,
    /// Every swap of it, kept when a later remove of the same module replaces the state.
    swaps: Vec<OpRef>,
    /// The children a remove or swap took out, kept for the conflict rule: work another module
    /// did there counts in either order.
    dropped: Vec<usize>,
}

/// What a node is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The view's root.
    Root,
    Element(Box<El>),
    Text(String),
    Interpolation(String),
    /// Where a moved element was: renders nothing.
    Slot {
        of: usize,
        op: OpRef,
    },
}

/// A node of the arena.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ANode {
    parent: Option<usize>,
    children: Vec<usize>,
    pub kind: Kind,
    /// The module whose file wrote it (index into [`Merged::module`]).
    pub origin: usize,
    /// Where it is written in its origin's manifest.
    pub pointer: String,
    /// The op that added it, when a patch did.
    pub op: Option<OpRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyValue {
    Static(String),
    Directive {
        name: String,
        argument: Option<String>,
        modifiers: Vec<String>,
        expression: Option<String>,
    },
    Unset,
}

/// A key a `set` writes: its key, its pointer, its value, the directive or the attribute name.
type SetKey = (String, String, KeyValue, Option<Directive>, Option<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyMark {
    op: OpRef,
    value: KeyValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Move {
    op: OpRef,
    slot: usize,
}

/// Why an id is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Gone {
    /// The remove or swap that made it go.
    op: OpRef,
    /// The id of the element that op removed or swapped.
    holder: String,
    /// When the gone element was itself a removed stand-in: who removed it.
    removed_by: Option<OpRef>,
    /// The gone element's node, its subtree as it was when it went.
    node: usize,
}

/// One step of a target: `id` or `tag:id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step<'t> {
    tag: Option<&'t str>,
    id: &'t str,
}

/// A merged view: the arena, the findings of every patch, and whether the merge stopped at a bound.
#[derive(Debug, Clone)]
pub struct Merged {
    nodes: Vec<ANode>,
    modules: Vec<String>,
    patch_pointers: Vec<String>,
    patch_files: Vec<(String, u32)>,
    live: HashMap<String, usize>,
    pub findings: Vec<Finding>,
    /// An op crossed a merged bound (`ZN-E538`): the view is checked no further.
    pub stopped: bool,
}

/// Whether an op went on, was refused, or stopped the merge.
enum Flow {
    Go,
    Stop,
}

/// Merge `base` with `patches`, in the order given (the registry's module order).
#[must_use]
pub fn merge(base: Base<'_>, patches: &[Patch<'_>], ctx: &Context<'_>) -> Merged {
    let mut modules = vec![base.module.to_owned()];
    modules.extend(patches.iter().map(|p| p.module.to_owned()));
    let seen: Vec<Vec<bool>> = modules
        .iter()
        .map(|m| {
            modules
                .iter()
                .map(|o| m == o || (ctx.builds_on)(m, o))
                .collect()
        })
        .collect();
    let mut m = Merger {
        out: Merged {
            nodes: Vec::new(),
            modules,
            patch_pointers: patches.iter().map(|p| p.pointer.to_owned()).collect(),
            patch_files: patches
                .iter()
                .map(|p| (patch_file(&p.declared.id), p.declared.line))
                .collect(),
            live: HashMap::new(),
            findings: Vec::new(),
            stopped: false,
        },
        ctx,
        patches,
        seen,
        gone: HashMap::new(),
        broken: HashSet::new(),
        count: 1,
    };
    m.out.nodes.push(ANode {
        parent: None,
        children: Vec::new(),
        kind: Kind::Root,
        origin: 0,
        pointer: base.pointer.to_owned(),
        op: None,
    });
    let ids = file_ids(base.template, ctx.components);
    let mut ids = ids.into_iter();
    let pointer = format!("{}/template", base.pointer);
    for (j, node) in base.template.iter().enumerate() {
        m.insert_base(node, 0, &format!("{pointer}/{j}"), &mut ids);
    }
    'patches: for p in 0..patches.len() {
        let Some(patch) = patches.get(p) else {
            continue;
        };
        for o in 0..patch.declared.ops.len() {
            if let Flow::Stop = m.apply(OpRef { patch: p, op: o }) {
                m.out.stopped = true;
                break 'patches;
            }
        }
    }
    if !m.out.stopped {
        m.merged_rules();
    }
    m.out
}

struct Merger<'a, 'c> {
    out: Merged,
    ctx: &'a Context<'c>,
    patches: &'a [Patch<'a>],
    /// `seen[m][o]`: module m builds on module o.
    seen: Vec<Vec<bool>>,
    gone: HashMap<String, Gone>,
    /// Ids an op that was refused would have added: a later target among them is not reported again.
    broken: HashSet<String>,
    /// The merged tree's nodes: the root, every live node, every stand-in and slot.
    count: usize,
}

impl Merged {
    /// The root's index.
    #[must_use]
    pub fn root(&self) -> usize {
        0
    }

    #[must_use]
    pub fn node(&self, ix: usize) -> Option<&ANode> {
        self.nodes.get(ix)
    }

    /// The children a node renders: none for a removed stand-in.
    #[must_use]
    pub fn children(&self, ix: usize) -> &[usize] {
        self.nodes.get(ix).map_or(&[], |n| n.children.as_slice())
    }

    /// The name of the module at `ix` (0 is the view's).
    #[must_use]
    pub fn module(&self, ix: usize) -> &str {
        self.modules.get(ix).map_or("", String::as_str)
    }

    /// The element whose id is `id`, live or a stand-in.
    #[must_use]
    pub fn live(&self, id: &str) -> Option<usize> {
        self.live.get(id).copied()
    }

    /// The merged tree's node count: the root, every live node, one per stand-in and slot.
    #[must_use]
    pub fn count(&self) -> usize {
        let mut n = 0;
        let mut todo = vec![0];
        while let Some(ix) = todo.pop() {
            n += 1;
            todo.extend(self.children(ix).iter().copied());
        }
        n
    }

    /// A compact text of the merged tree, for tests and messages: each element by its id (else its
    /// tag), its children in brackets; a removed stand-in `id!`, a swapped one `id!(content)`, a
    /// slot `^id`, a text `"..."`, an interpolation `{{...}}`; keys a `set` wrote after `=`.
    #[must_use]
    pub fn outline(&self) -> String {
        let mut out = String::new();
        self.outline_into(0, &mut out);
        out
    }

    fn outline_into(&self, ix: usize, out: &mut String) {
        let Some(n) = self.nodes.get(ix) else {
            return;
        };
        match &n.kind {
            Kind::Root => {}
            Kind::Text(t) => {
                let _ = write!(out, "{t:?}");
            }
            Kind::Interpolation(i) => {
                let _ = write!(out, "{{{{{i}}}}}");
            }
            Kind::Slot { of, .. } => {
                let id = self.el(*of).and_then(|e| e.id.as_deref()).unwrap_or("?");
                let _ = write!(out, "^{id}");
                return;
            }
            Kind::Element(e) => {
                out.push_str(e.id.as_deref().unwrap_or(&e.tag));
                let set: Vec<String> = e
                    .attributes
                    .iter()
                    .filter(|(_, w)| w.by.is_some())
                    .map(|(k, w)| format!("{k}={}", w.value))
                    .collect();
                if !set.is_empty() {
                    let _ = write!(out, "={}", set.join(","));
                }
                if e.state != State::Live {
                    out.push('!');
                }
            }
        }
        if n.children.is_empty() {
            return;
        }
        let open = if matches!(n.kind, Kind::Root) {
            ""
        } else {
            "("
        };
        out.push_str(open);
        for (i, &c) in n.children.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            self.outline_into(c, out);
        }
        if !open.is_empty() {
            out.push(')');
        }
    }

    fn el(&self, ix: usize) -> Option<&El> {
        match &self.nodes.get(ix)?.kind {
            Kind::Element(e) => Some(e),
            _ => None,
        }
    }
}

impl Merger<'_, '_> {
    // ── building ──

    fn insert_base(
        &mut self,
        node: &Node,
        parent: usize,
        pointer: &str,
        ids: &mut impl Iterator<Item = super::ids::ElementId>,
    ) {
        let ix = self.push(node, parent, 0, pointer.to_owned(), None);
        if let Node::Element(e) = node {
            if let (Some(id), Some(el)) = (ids.next(), self.el_mut(ix)) {
                el.id = Some(id.id.clone());
                el.id_kind = Some(id.kind);
                self.out.live.entry(id.id).or_insert(ix);
            }
            for (k, child) in e.children.iter().enumerate() {
                self.insert_base(child, ix, &format!("{pointer}/children/{k}"), ids);
            }
        }
        self.count += 1;
    }

    /// Push one node (not its children) under `parent` at the end.
    fn push(
        &mut self,
        node: &Node,
        parent: usize,
        origin: usize,
        pointer: String,
        op: Option<OpRef>,
    ) -> usize {
        let kind = match node {
            Node::Element(e) => Kind::Element(Box::new(el_of(e))),
            Node::Text { text, .. } => Kind::Text(text.clone()),
            Node::Interpolation { interpolation, .. } => Kind::Interpolation(interpolation.clone()),
        };
        let ix = self.out.nodes.len();
        self.out.nodes.push(ANode {
            parent: Some(parent),
            children: Vec::new(),
            kind,
            origin,
            pointer,
            op,
        });
        if let Some(p) = self.out.nodes.get_mut(parent) {
            p.children.push(ix);
        }
        ix
    }

    /// Insert added content (with its children) under `parent` at `at`, ids registered as live.
    fn insert_added(
        &mut self,
        content: &[Node],
        parent: usize,
        at: usize,
        pointer: &str,
        op: OpRef,
    ) {
        let origin = op.patch + 1;
        let mut placed = Vec::with_capacity(content.len());
        for (k, node) in content.iter().enumerate() {
            let ix = self.insert_tree(node, parent, origin, &format!("{pointer}/{k}"), op);
            placed.push(ix);
        }
        if let Some(p) = self.out.nodes.get_mut(parent) {
            // `insert_tree` pushed them at the end: move them to `at`.
            let n = placed.len();
            let end = p.children.len().saturating_sub(n);
            let moved: Vec<usize> = p.children.drain(end..).collect();
            let at = at.min(p.children.len());
            p.children.splice(at..at, moved);
        }
    }

    fn insert_tree(
        &mut self,
        node: &Node,
        parent: usize,
        origin: usize,
        pointer: &str,
        op: OpRef,
    ) -> usize {
        let ix = self.push(node, parent, origin, pointer.to_owned(), Some(op));
        self.count += 1;
        if let Node::Element(e) = node {
            if let Some(id) = added_id(e, self.ctx.components) {
                if let Some(el) = self.el_mut(ix) {
                    el.id = Some(id.id.clone());
                    el.id_kind = Some(id.kind);
                }
                self.out.live.insert(id.id, ix);
            }
            for (k, child) in e.children.iter().enumerate() {
                self.insert_tree(child, ix, origin, &format!("{pointer}/children/{k}"), op);
            }
        }
        ix
    }

    // ── the ops ──

    fn apply(&mut self, at: OpRef) -> Flow {
        let patches = self.patches;
        let Some(op) = patches
            .get(at.patch)
            .and_then(|p| p.declared.ops.get(at.op))
        else {
            return Flow::Go;
        };
        let m = at.patch + 1;
        let Some(target) = self.resolve(at, m, op, &op.target, "target") else {
            return Flow::Go;
        };
        match op.op {
            OpKind::Remove => self.remove(at, m, target),
            OpKind::Swap => self.swap(at, m, op, target),
            OpKind::Add => self.add(at, m, op, target),
            OpKind::Set => {
                self.set(at, m, op, target);
                Flow::Go
            }
            OpKind::Move => self.move_op(at, m, op, target),
            OpKind::Wrap => self.wrap(at, m, op, target),
        }
    }

    /// The element a target names, when the op may go on with it. Refusals are `ZN-E536` at `key`;
    /// `None` also when nothing is left to do (a remove of what is already gone).
    fn resolve(&mut self, at: OpRef, m: usize, op: &Op, target: &str, key: &str) -> Option<usize> {
        let steps = steps(target);
        let last = *steps.last()?;
        let pointer = format!("{}/{key}", self.op_pointer(at));
        let module = self.module_name(m);
        if self.broken.contains(last.id) {
            self.mark_broken(op);
            return None;
        }
        let Some(&ix) = self
            .out
            .live
            .get(last.id)
            .or_else(|| self.beside_gone(m, op, last.id, key))
        else {
            self.missing(at, m, op, last.id, key);
            return None;
        };
        if !self.fits(at, m, op, ix, last, key) {
            return None;
        }
        if steps.len() > 1 && !self.path_holds(m, ix, &steps) {
            let message =
                format!("the path {target:?} does not hold in the tree {module} builds on");
            self.refuse(
                code::PATCH_TARGET,
                &module,
                pointer,
                message,
                "write the element's ancestors in order, outermost first, or target its id alone",
            );
            self.mark_broken(op);
            return None;
        }
        if steps.iter().any(|s| {
            self.out
                .live
                .get(s.id)
                .and_then(|&i| self.el(i))
                .and_then(|e| e.id_kind)
                .is_some_and(IdKind::is_fragile)
        }) {
            let message = format!(
                "{target:?} reaches an element by a repeated name or a position, which moves when the file changes"
            );
            self.out.findings.push(
                Finding::warning(code::VIEW_FRAGILE, &module, pointer, message)
                    .fix("give the element an explicit id in its view file, and target that"),
            );
        }
        Some(ix)
    }

    /// A target no live element has: gone (nothing to do for a remove) or unknown, `ZN-E536`.
    fn missing(&mut self, at: OpRef, m: usize, op: &Op, id: &str, key: &str) {
        let pointer = format!("{}/{key}", self.op_pointer(at));
        let module = self.module_name(m);
        let removing = op.op == OpKind::Remove && key == "target";
        if let Some(g) = self.gone.get(id) {
            if removing {
                // Nothing to do, unless the gone element holds another module's work, which this
                // remove would refuse in the other order (its target still there).
                let node = g.node;
                if let Some(why) = self.conflict(m, node) {
                    self.conflict_finding(at, m, node, &why);
                }
                return;
            }
            let message = format!(
                "{:?} went when {} {} {:?} ({})",
                id,
                self.module_name(g.op.patch + 1),
                self.verb(g.op),
                g.holder,
                self.op_place(g.op)
            );
            let fix = if self.sees(m, g.op.patch + 1) {
                "drop this op: the module it builds on took the element out"
            } else {
                "target an element that stays, or depend on that module and drop this op"
            };
            self.refuse(code::PATCH_TARGET, &module, pointer, message, fix);
        } else {
            let message = format!("no element has the id {id:?} in this view");
            self.refuse(
                code::PATCH_TARGET,
                &module,
                pointer,
                message,
                "target an element's id, name or tag:id as the view's file writes it",
            );
        }
        self.mark_broken(op);
    }

    /// Whether the live element `ix` a target found may take the op: its tag as the step says, of a
    /// module M builds on, not a stand-in (unless the op is a remove or an add next to it).
    fn fits(&mut self, at: OpRef, m: usize, op: &Op, ix: usize, last: Step<'_>, key: &str) -> bool {
        let pointer = format!("{}/{key}", self.op_pointer(at));
        let module = self.module_name(m);
        let removing = op.op == OpKind::Remove && key == "target";
        let (tag, origin, state) = {
            let Some(n) = self.out.nodes.get(ix) else {
                return false;
            };
            let Kind::Element(e) = &n.kind else {
                return false;
            };
            (e.tag.clone(), n.origin, e.state)
        };
        if let Some(t) = last.tag
            && t != tag
        {
            let message = format!("{:?} is a <{tag}>, not a <{t}>", last.id);
            self.refuse(
                code::PATCH_TARGET,
                &module,
                pointer,
                message,
                "write the element's own tag before its id",
            );
            self.mark_broken(op);
            return false;
        }
        if !self.sees(m, origin) {
            let message = format!(
                "{:?} was added by {}, which {module} does not build on",
                last.id,
                self.module_name(origin)
            );
            let fix = format!(
                "add {} to {module}'s depends, or target an element of a module it builds on",
                self.module_name(origin)
            );
            self.refuse(code::PATCH_TARGET, &module, pointer, message, &fix);
            self.mark_broken(op);
            return false;
        }
        // Content or a moved element lands beside a stand-in (it renders nothing): the same in
        // either order, since a remove or swap never looks beside its target.
        let next_to = matches!(op.place, Some(Place::Above | Place::Below))
            && matches!((op.op, key), (OpKind::Add, "target") | (OpKind::Move, "to"));
        match state {
            State::Live => {}
            State::Removed(_) if removing => {
                // Both want it gone, unless another module's work on the stand-in (a key it set
                // before its own remove) would be dropped in one order and refused in the other.
                if let Some(why) = self.conflict(m, ix) {
                    self.conflict_finding(at, m, ix, &why);
                }
                return false;
            }
            State::Swapped(by) if removing => {
                if !self.sees(m, by.patch + 1) {
                    let message = format!(
                        "removes {:?}, which {} swapped ({}): its content would go",
                        last.id,
                        self.module_name(by.patch + 1),
                        self.op_place(by)
                    );
                    let fix = format!(
                        "depend on {} to remove what it put there, or leave the element",
                        self.module_name(by.patch + 1)
                    );
                    self.refuse(
                        code::PATCH_CONFLICT,
                        &module,
                        self.op_pointer(at),
                        message,
                        &fix,
                    );
                    return false;
                }
            }
            State::Removed(_) | State::Swapped(_) if next_to => {}
            State::Removed(by) | State::Swapped(by) => {
                let message = format!(
                    "{:?} was {} by {}'s patch {}",
                    last.id,
                    if matches!(state, State::Removed(_)) {
                        "removed"
                    } else {
                        "swapped"
                    },
                    self.module_name(by.patch + 1),
                    self.op_place(by)
                );
                let fix = if key == "to" {
                    "move it next to an element that stays"
                } else {
                    "drop this op, or add next to the element instead"
                };
                self.refuse(code::PATCH_TARGET, &module, pointer, message, fix);
                self.mark_broken(op);
                return false;
            }
        }
        true
    }

    fn remove(&mut self, at: OpRef, m: usize, t: usize) -> Flow {
        if let Some(why) = self.conflict(m, t) {
            self.conflict_finding(at, m, t, &why);
            return Flow::Go;
        }
        self.go(t, at);
        if let Some(el) = self.el_mut(t) {
            el.state = State::Removed(at);
        }
        Flow::Go
    }

    fn swap(&mut self, at: OpRef, m: usize, op: &Op, t: usize) -> Flow {
        let Some(content) = op.content.as_deref() else {
            return Flow::Go;
        };
        if let Some(why) = self.conflict(m, t) {
            self.conflict_finding(at, m, t, &why);
            self.mark_broken(op);
            return Flow::Go;
        }
        // Ids below the target go with the swap, so its content may reuse them; the target's own
        // id stays with its stand-in.
        let below: HashMap<String, usize> = self
            .descendants(t)
            .into_iter()
            .filter_map(|d| self.el(d).and_then(|e| e.id.clone()).map(|id| (id, d)))
            .collect();
        let pointer = format!("{}/content", self.op_pointer(at));
        if !self.content_ids(m, content, &pointer, &below)
            || self.grows_past(at, m, t, content, true)
        {
            self.mark_broken(op);
            return if self.out.stopped_flag() {
                Flow::Stop
            } else {
                Flow::Go
            };
        }
        self.go(t, at);
        if let Some(el) = self.el_mut(t) {
            el.state = State::Swapped(at);
            el.swaps.push(at);
        }
        self.insert_added(content, t, 0, &pointer, at);
        Flow::Go
    }

    fn add(&mut self, at: OpRef, m: usize, op: &Op, t: usize) -> Flow {
        let Some(content) = op.content.as_deref() else {
            return Flow::Go;
        };
        let Some(place) = op.place else {
            return Flow::Go;
        };
        let Some((parent, index)) = self.place(at, m, op, t, place, "target") else {
            self.mark_broken(op);
            return Flow::Go;
        };
        let pointer = format!("{}/content", self.op_pointer(at));
        if !self.children_fit(m, parent, content, &pointer)
            || !self.content_ids(m, content, &pointer, &HashMap::new())
            || self.grows_past(at, m, parent, content, false)
        {
            self.mark_broken(op);
            return if self.out.stopped_flag() {
                Flow::Stop
            } else {
                Flow::Go
            };
        }
        self.insert_added(content, parent, index, &pointer, at);
        Flow::Go
    }

    fn set(&mut self, at: OpRef, m: usize, op: &Op, t: usize) {
        let base = self.op_pointer(at);
        if !self.keys_fit(m, op, t, &base) {
            return;
        }
        let mut keys: Vec<SetKey> = Vec::new();
        for (name, value) in &op.attributes {
            keys.push((
                hyphenate(name),
                format!("{base}/attributes/{}", escape(name)),
                KeyValue::Static(value.clone()),
                None,
                Some(name.clone()),
            ));
        }
        for (k, d) in op.directives.iter().enumerate() {
            keys.push((
                directive_key(d),
                format!("{base}/directives/{k}"),
                KeyValue::Directive {
                    name: d.name.clone(),
                    argument: d.argument.clone(),
                    modifiers: d.modifiers.clone(),
                    expression: d.expression.clone(),
                },
                Some(d.clone()),
                None,
            ));
        }
        for (u, key) in op.unset.iter().enumerate() {
            keys.push((
                unset_key(key),
                format!("{base}/unset/{u}"),
                KeyValue::Unset,
                None,
                None,
            ));
        }
        let module = self.module_name(m);
        for (key, pointer, value, directive, name) in keys {
            let earlier = self
                .el(t)
                .and_then(|e| e.keys.get(&key))
                .and_then(|marks| {
                    marks
                        .iter()
                        .find(|mark| !self.sees(m, mark.op.patch + 1) && mark.value != value)
                })
                .map(|mark| mark.op);
            if let Some(by) = earlier {
                let message = format!(
                    "{module} writes {key} on {:?}, which {} already wrote to another value ({})",
                    self.el(t).and_then(|e| e.id.clone()).unwrap_or_default(),
                    self.module_name(by.patch + 1),
                    self.op_place(by)
                );
                let fix = format!(
                    "depend on {} and write over it, write the same value, or leave the key",
                    self.module_name(by.patch + 1)
                );
                self.refuse(code::PATCH_CONFLICT, &module, pointer, message, &fix);
                continue;
            }
            let by = SetBy { module: m, pointer };
            let Some(el) = self.el_mut(t) else {
                return;
            };
            el.attributes.retain(|k, _| hyphenate(k) != key);
            el.directives.retain(|d| directive_key(&d.value) != key);
            match (&value, directive, name) {
                (KeyValue::Static(v), _, Some(name)) => {
                    el.attributes.insert(
                        name,
                        Written {
                            value: v.clone(),
                            by: Some(by),
                        },
                    );
                }
                (KeyValue::Directive { .. }, Some(d), _) => {
                    el.directives.push(Written {
                        value: d,
                        by: Some(by),
                    });
                }
                _ => {}
            }
            el.keys
                .entry(key)
                .or_default()
                .push(KeyMark { op: at, value });
        }
    }

    fn move_op(&mut self, at: OpRef, m: usize, op: &Op, e: usize) -> Flow {
        let (Some(to), Some(place)) = (op.to.as_deref(), op.place) else {
            return Flow::Go;
        };
        let Some(dest) = self.resolve(at, m, op, to, "to") else {
            return Flow::Go;
        };
        let module = self.module_name(m);
        let id = self.el(e).and_then(|x| x.id.clone()).unwrap_or_default();
        // Inside itself as M sees it, or where M means it inside itself in the tree as built: the
        // other order would make a cycle of the same two moves.
        let below = self.descendants(e);
        if dest == e || self.ancestors(m, dest).contains(&e) || below.contains(&self.pos(m, dest)) {
            self.refuse_into_itself(at, &module, &id);
            return Flow::Go;
        }
        if let Some(by) = self.moved_or_wrapped_by_unseen(m, e) {
            let message = format!(
                "moves {id:?}, which {} already moved or wrapped ({})",
                self.module_name(by.patch + 1),
                self.op_place(by)
            );
            let fix = format!(
                "depend on {} to move it after it, or leave it",
                self.module_name(by.patch + 1)
            );
            self.refuse(
                code::PATCH_CONFLICT,
                &module,
                self.op_pointer(at),
                message,
                &fix,
            );
            return Flow::Go;
        }
        // The new place, judged with the element still where it is, in M's perspective: an anchor
        // another module moved is at its slot, so the place, not `to`'s live position, decides
        // whether the element would land inside itself.
        let Some((parent, index)) = self.place(at, m, op, dest, place, "to") else {
            return Flow::Go;
        };
        if parent == e || below.contains(&parent) {
            self.refuse_into_itself(at, &module, &id);
            return Flow::Go;
        }
        if !self.child_fits(parent, e) {
            let message = format!(
                "<{}> takes no <{}> inside it",
                self.tag(parent),
                self.tag(e)
            );
            self.refuse(
                code::VIEW_COMPONENT,
                &module,
                self.op_pointer(at),
                message,
                "move it into an element that takes it",
            );
            return Flow::Go;
        }
        let height = self.height(e);
        if self.child_depth(parent) + height - 1 > MAX_MERGED_VIEW_DEPTH
            || self.count + 1 > MAX_MERGED_VIEW_NODES
        {
            self.past_bound(at, m);
            return Flow::Stop;
        }
        // A slot takes the element's place; the element goes to the new one.
        let Some(old_parent) = self.out.nodes.get(e).and_then(|n| n.parent) else {
            return Flow::Go;
        };
        let slot = self.out.nodes.len();
        self.out.nodes.push(ANode {
            parent: Some(old_parent),
            children: Vec::new(),
            kind: Kind::Slot { of: e, op: at },
            origin: m,
            pointer: self.op_pointer(at),
            op: Some(at),
        });
        self.count += 1;
        if let Some(p) = self.out.nodes.get_mut(old_parent)
            && let Some(i) = p.children.iter().position(|&c| c == e)
            && let Some(c) = p.children.get_mut(i)
        {
            *c = slot;
        }
        if let Some(n) = self.out.nodes.get_mut(e) {
            n.parent = Some(parent);
        }
        if let Some(p) = self.out.nodes.get_mut(parent) {
            let i = index.min(p.children.len());
            p.children.insert(i, e);
        }
        if let Some(el) = self.el_mut(e) {
            el.moves.push(Move { op: at, slot });
        }
        Flow::Go
    }

    fn wrap(&mut self, at: OpRef, m: usize, op: &Op, e: usize) -> Flow {
        let Some(with) = op.with.as_ref() else {
            return Flow::Go;
        };
        let module = self.module_name(m);
        let id = self.el(e).and_then(|x| x.id.clone()).unwrap_or_default();
        if let Some(by) = self.moved_or_wrapped_by_unseen(m, e) {
            let message = format!(
                "wraps {id:?}, which {} already moved or wrapped ({})",
                self.module_name(by.patch + 1),
                self.op_place(by)
            );
            let fix = format!(
                "depend on {} to wrap it after it, or leave it",
                self.module_name(by.patch + 1)
            );
            self.refuse(
                code::PATCH_CONFLICT,
                &module,
                self.op_pointer(at),
                message,
                &fix,
            );
            self.mark_broken(op);
            return Flow::Go;
        }
        let pointer = format!("{}/with", self.op_pointer(at));
        let wrapper = Node::Element(with.clone());
        if !self.content_ids(m, std::slice::from_ref(&wrapper), &pointer, &HashMap::new()) {
            self.mark_broken(op);
            return Flow::Go;
        }
        if let Some(c) = self.ctx.components.get(&with.tag) {
            if !c.takes_children() {
                let message = format!("<{}> takes no children, so it cannot wrap {id:?}", with.tag);
                self.refuse(
                    code::PATCH_TARGET,
                    &module,
                    pointer,
                    message,
                    "wrap with an element that takes children",
                );
                self.mark_broken(op);
                return Flow::Go;
            }
            if !c.takes_child(&self.tag(e)) {
                let message = format!("<{}> takes no <{}> inside it", with.tag, self.tag(e));
                self.refuse(
                    code::VIEW_COMPONENT,
                    &module,
                    pointer,
                    message,
                    "wrap with an element that takes it",
                );
                self.mark_broken(op);
                return Flow::Go;
            }
        }
        let Some(parent) = self.out.nodes.get(e).and_then(|n| n.parent) else {
            return Flow::Go;
        };
        if !self.tag_fits(parent, &with.tag) {
            let message = format!("<{}> takes no <{}> inside it", self.tag(parent), with.tag);
            self.refuse(
                code::VIEW_COMPONENT,
                &module,
                pointer,
                message,
                "wrap with an element its parent takes",
            );
            self.mark_broken(op);
            return Flow::Go;
        }
        if self.depth(e) + self.height(e) > MAX_MERGED_VIEW_DEPTH
            || self.count + 1 > MAX_MERGED_VIEW_NODES
        {
            self.past_bound(at, m);
            return Flow::Stop;
        }
        let i = self
            .children_of(parent)
            .iter()
            .position(|&c| c == e)
            .unwrap_or(0);
        let w = self.insert_tree(&wrapper, parent, m, &pointer, at);
        if let Some(p) = self.out.nodes.get_mut(parent) {
            p.children.pop();
            if let Some(c) = p.children.get_mut(i) {
                *c = w;
            }
        }
        if let Some(n) = self.out.nodes.get_mut(w) {
            n.children.push(e);
        }
        if let Some(n) = self.out.nodes.get_mut(e) {
            n.parent = Some(w);
        }
        if let Some(el) = self.el_mut(e) {
            el.wrap = Some(at);
        }
        Flow::Go
    }

    /// Where content placed by `op` in or next to `t` goes, as its parent and the index among the
    /// parent's children: next to `t` where M sees it (`above`, `below`), or inside it (`start`,
    /// `end`, `index` counted as M sees `t`'s children, with a `ZN-E534` warning). `None` when
    /// refused: a leaf (`ZN-E536` at `key`), an index past the count.
    fn place(
        &mut self,
        at: OpRef,
        m: usize,
        op: &Op,
        t: usize,
        place: Place,
        key: &str,
    ) -> Option<(usize, usize)> {
        let module = self.module_name(m);
        Some(match place {
            Place::Above | Place::Below => {
                let anchor = self.anchor(m, t);
                if let Some(holder) = self.detached(anchor) {
                    self.hidden_anchor(at, m, t, holder, key);
                    return None;
                }
                let parent = self.out.nodes.get(anchor).and_then(|n| n.parent)?;
                let i = self
                    .children_of(parent)
                    .iter()
                    .position(|&c| c == anchor)
                    .unwrap_or(0);
                (parent, if place == Place::Above { i } else { i + 1 })
            }
            Place::Start | Place::End | Place::Index => {
                if self.refuse_leaf(at, m, t, key) {
                    return None;
                }
                let i = match place {
                    Place::Start => 0,
                    Place::End => self.children_of(t).len(),
                    _ => {
                        let want = op.index.unwrap_or(0) as usize;
                        let units = self.units(m, t);
                        let pointer = format!("{}/index", self.op_pointer(at));
                        if want > units.len() {
                            let message = format!(
                                "index {want} is past the {} children {module} sees in {:?}",
                                units.len(),
                                self.el(t).and_then(|e| e.id.clone()).unwrap_or_default()
                            );
                            self.refuse(
                                code::PATCH_TARGET,
                                &module,
                                pointer,
                                message,
                                "place next to a named child instead (above or below)",
                            );
                            return None;
                        }
                        self.out.findings.push(
                            Finding::warning(
                                code::VIEW_FRAGILE,
                                &module,
                                pointer,
                                "an index place counts children, which moves when the view changes",
                            )
                            .fix("place next to a named child instead (above or below)"),
                        );
                        match (units.get(want), units.last()) {
                            (Some(&u), _) => u,
                            (None, Some(&u)) => u + 1,
                            (None, None) => 0,
                        }
                    }
                };
                (t, i)
            }
        })
    }

    // ── checks the ops share ──

    /// The first work of a module M does not build on in `t`'s subtree (`t` included): a node it
    /// added, a key it set, a move or wrap it did, a slot it left. A stand-in another module left by
    /// a remove is no such work: either way it stays gone.
    fn conflict(&self, m: usize, t: usize) -> Option<(usize, String, OpRef)> {
        let mut todo = vec![t];
        while let Some(ix) = todo.pop() {
            let Some(n) = self.out.nodes.get(ix) else {
                continue;
            };
            let unseen = |op: OpRef| !self.sees(m, op.patch + 1);
            match &n.kind {
                Kind::Root => {}
                Kind::Text(_) | Kind::Interpolation(_) => {
                    if let Some(op) = n.op.filter(|&op| unseen(op)) {
                        return Some((op.patch + 1, "added text inside it".to_owned(), op));
                    }
                }
                Kind::Slot { of, op } => {
                    if unseen(*op) {
                        let id = self.el(*of).and_then(|e| e.id.clone()).unwrap_or_default();
                        return Some((op.patch + 1, format!("moved {id:?} out of it"), *op));
                    }
                }
                Kind::Element(e) => {
                    let id = e.id.clone().unwrap_or_else(|| e.tag.clone());
                    if let Some(op) = n.op.filter(|&op| unseen(op)) {
                        return Some((op.patch + 1, format!("added {id:?}"), op));
                    }
                    let mut keys: Vec<(&String, &KeyMark)> = e
                        .keys
                        .iter()
                        .flat_map(|(key, marks)| marks.iter().map(move |mark| (key, mark)))
                        .filter(|(_, k)| unseen(k.op))
                        .collect();
                    keys.sort_by_key(|(k, _)| k.as_str());
                    if let Some((key, mark)) = keys.first() {
                        return Some((
                            mark.op.patch + 1,
                            format!("changed {id:?} ({key})"),
                            mark.op,
                        ));
                    }
                    if let Some(mv) = e.moves.iter().find(|mv| unseen(mv.op)) {
                        return Some((mv.op.patch + 1, format!("moved {id:?}"), mv.op));
                    }
                    if let Some(op) = e.wrap.filter(|&op| unseen(op)) {
                        return Some((op.patch + 1, format!("wrapped {id:?}"), op));
                    }
                    if let Some(&op) = e.swaps.iter().find(|&&op| unseen(op)) {
                        return Some((op.patch + 1, format!("swapped {id:?}"), op));
                    }
                    todo.extend(e.dropped.iter().rev().copied());
                }
            }
            todo.extend(n.children.iter().rev().copied());
        }
        None
    }

    fn conflict_finding(&mut self, at: OpRef, m: usize, t: usize, why: &(usize, String, OpRef)) {
        let (other, what, by) = why;
        let module = self.module_name(m);
        let other = self.module_name(*other);
        let message = format!(
            "{} {:?}, where {other} {what} ({})",
            self.verb(at),
            self.el(t).and_then(|e| e.id.clone()).unwrap_or_default(),
            self.op_place(*by)
        );
        let fix = format!("depend on {other} to change what it did, or leave the element");
        self.refuse(
            code::PATCH_CONFLICT,
            &module,
            self.op_pointer(at),
            message,
            &fix,
        );
    }

    /// The ids of added `content`: an id live in the merged tree is `ZN-E533`, unless it goes with a
    /// swap (`below`); an id a module M does not build on removed is that module's work (`ZN-E537`).
    /// An element the op adds at the top of its content with no id is not addressable (`ZN-E534`, a
    /// warning); its descendants come and go with it, so they are not named again. Whether the op
    /// may go on.
    fn content_ids(
        &mut self,
        m: usize,
        content: &[Node],
        pointer: &str,
        below: &HashMap<String, usize>,
    ) -> bool {
        let module = self.module_name(m);
        let mut fresh: HashSet<String> = HashSet::new();
        let mut todo: Vec<(&Node, String, bool)> = content
            .iter()
            .enumerate()
            .map(|(k, n)| (n, format!("{pointer}/{k}"), true))
            .collect();
        if pointer.ends_with("/with") {
            todo = content
                .iter()
                .map(|n| (n, pointer.to_owned(), true))
                .collect();
        }
        let mut ok = true;
        while let Some((node, at_ptr, top)) = todo.pop() {
            let Node::Element(e) = node else {
                continue;
            };
            todo.extend(
                e.children
                    .iter()
                    .enumerate()
                    .map(|(k, c)| (c, format!("{at_ptr}/children/{k}"), false)),
            );
            let Some(id) = added_id(e, self.ctx.components) else {
                if !top {
                    continue;
                }
                self.out.findings.push(
                    Finding::warning(
                        code::VIEW_FRAGILE,
                        &module,
                        at_ptr,
                        format!("the added <{}> has no id, so no patch can reach it", e.tag),
                    )
                    .fix("give it an id=\"...\""),
                );
                continue;
            };
            let id_ptr = if id.kind == IdKind::Explicit {
                format!("{at_ptr}/attributes/id")
            } else {
                at_ptr.clone()
            };
            let reused = below.get(&id.id).copied();
            let removed_by_unseen = reused
                .and_then(|ix| self.el(ix))
                .and_then(|x| match x.state {
                    State::Removed(op) => Some(op),
                    _ => None,
                })
                .or_else(|| self.gone.get(&id.id).and_then(|g| g.removed_by))
                .filter(|op| !self.sees(m, op.patch + 1));
            if let Some(by) = removed_by_unseen {
                let message = format!(
                    "the content reuses {:?}, which {} removed ({})",
                    id.id,
                    self.module_name(by.patch + 1),
                    self.op_place(by)
                );
                let fix = format!(
                    "give the content another id, or depend on {}",
                    self.module_name(by.patch + 1)
                );
                self.refuse(code::PATCH_CONFLICT, &module, id_ptr, message, &fix);
                ok = false;
            } else if (self.out.live.contains_key(&id.id) && reused.is_none())
                || !fresh.insert(id.id.clone())
            {
                let message = format!("the id {:?} is already an element's in this view", id.id);
                self.refuse(
                    code::VIEW_ID,
                    &module,
                    id_ptr,
                    message,
                    "give the added element its own id",
                );
                ok = false;
            }
        }
        ok
    }

    /// Whether `content` fits as children of `parent`: a component that takes only some tags.
    fn children_fit(&mut self, m: usize, parent: usize, content: &[Node], pointer: &str) -> bool {
        let module = self.module_name(m);
        let mut ok = true;
        for (k, node) in content.iter().enumerate() {
            let fits = match node {
                Node::Element(e) => self.tag_fits(parent, &e.tag),
                Node::Text { .. } | Node::Interpolation { .. } => self.tag_fits(parent, ""),
            };
            if !fits {
                let what = match node {
                    Node::Element(e) => format!("<{}>", e.tag),
                    _ => "text".to_owned(),
                };
                let message = format!("<{}> takes no {what} inside it", self.tag(parent));
                self.refuse(
                    code::VIEW_COMPONENT,
                    &module,
                    format!("{pointer}/{k}"),
                    message,
                    "add it where it is taken",
                );
                ok = false;
            }
        }
        ok
    }

    /// `ZN-E536` when `t` is a component that takes no children.
    fn refuse_leaf(&mut self, at: OpRef, m: usize, t: usize, key: &str) -> bool {
        let tag = self.tag(t);
        let leaf = self
            .ctx
            .components
            .get(&tag)
            .is_some_and(|c| !c.takes_children());
        if leaf {
            let module = self.module_name(m);
            let message = format!("<{tag}> takes no children");
            self.refuse(
                code::PATCH_TARGET,
                &module,
                format!("{}/{key}", self.op_pointer(at)),
                message,
                "place next to it (above or below) instead",
            );
        }
        leaf
    }

    /// Whether adding `content` under `parent` (or as a swap's content in place of `parent`'s
    /// subtree) crosses a merged bound; `ZN-E538` and the merge stops when it does.
    fn grows_past(
        &mut self,
        at: OpRef,
        m: usize,
        parent: usize,
        content: &[Node],
        swap: bool,
    ) -> bool {
        let nodes: usize = content.iter().map(node_count).sum();
        let height = content.iter().map(node_height).max().unwrap_or(0);
        let going = if swap {
            self.descendants(parent).len()
        } else {
            0
        };
        let depth = if swap {
            self.depth(parent)
        } else {
            self.child_depth(parent)
        };
        let past = self.count + nodes - going > MAX_MERGED_VIEW_NODES
            || (height > 0 && depth + height - 1 > MAX_MERGED_VIEW_DEPTH);
        if past {
            self.past_bound(at, m);
            self.out.stopped = true;
        }
        past
    }

    fn past_bound(&mut self, at: OpRef, m: usize) {
        let module = self.module_name(m);
        let message = format!(
            "the view grows past {MAX_MERGED_VIEW_NODES} nodes or {MAX_MERGED_VIEW_DEPTH} levels with every patch applied; this op and the patches after it are not applied"
        );
        self.refuse(
            code::MERGED_VIEW,
            &module,
            self.op_pointer(at),
            message,
            "make the patch smaller, or split the view",
        );
    }

    // ── the perspective of M ──

    fn sees(&self, m: usize, other: usize) -> bool {
        self.seen
            .get(m)
            .and_then(|row| row.get(other))
            .copied()
            .unwrap_or(false)
    }

    /// Where `e` is for M: at the slot of the first move M does not build on, else where it is.
    fn pos(&self, m: usize, e: usize) -> usize {
        self.el(e)
            .and_then(|x| x.moves.iter().find(|mv| !self.sees(m, mv.op.patch + 1)))
            .map_or(e, |mv| mv.slot)
    }

    /// `t`'s ancestors as M sees them, nearest first: wrappers of modules M does not build on seen
    /// through, moved ancestors at their slots.
    fn ancestors(&self, m: usize, t: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = self.pos(m, t);
        while let Some(p) = self.out.nodes.get(cur).and_then(|n| n.parent) {
            let Some(n) = self.out.nodes.get(p) else {
                break;
            };
            if matches!(n.kind, Kind::Root) {
                break;
            }
            if self.sees(m, n.origin) {
                out.push(p);
            }
            // A wrapper M does not see is seen through, at its slot when another module moved it.
            cur = self.pos(m, p);
        }
        out
    }

    /// Whether each earlier step of `steps` is an ancestor of the next, in order, for M.
    fn path_holds(&self, m: usize, t: usize, steps: &[Step<'_>]) -> bool {
        let mut want = steps.len().saturating_sub(1);
        for a in self.ancestors(m, t) {
            if want == 0 {
                break;
            }
            let (Some(step), Some(e)) = (steps.get(want - 1), self.el(a)) else {
                return false;
            };
            if e.id.as_deref() == Some(step.id) {
                if step.tag.is_some_and(|tag| tag != e.tag) {
                    return false;
                }
                want -= 1;
            }
        }
        want == 0
    }

    /// The node next to which M's `above` or `below` lands: `t` where M sees it, a wrapper of a
    /// module M does not build on seen through.
    fn anchor(&self, m: usize, t: usize) -> usize {
        let mut a = self.pos(m, t);
        while let Some(p) = self.out.nodes.get(a).and_then(|n| n.parent) {
            match self.out.nodes.get(p) {
                Some(n) if matches!(n.kind, Kind::Element(_)) && !self.sees(m, n.origin) => {
                    a = self.pos(m, p);
                }
                _ => break,
            }
        }
        a
    }

    /// The children of `t` an `index` counts for M, each as the index in `t`'s children of the child
    /// holding it: elements whose origin M builds on and that M sees there, every stand-in, and each
    /// slot of an element M sees at it; an element of a module M does not build on is seen through.
    fn units(&self, m: usize, t: usize) -> Vec<usize> {
        let mut out = Vec::new();
        for (i, &c) in self.children_of(t).iter().enumerate() {
            let mut todo = vec![c];
            while let Some(ix) = todo.pop() {
                let Some(n) = self.out.nodes.get(ix) else {
                    continue;
                };
                match &n.kind {
                    Kind::Slot { of, .. } => {
                        if self.pos(m, *of) != ix {
                        } else if self
                            .out
                            .nodes
                            .get(*of)
                            .is_some_and(|w| !self.sees(m, w.origin))
                        {
                            // A wrapper M does not see, moved away: what it holds counts here.
                            todo.extend(self.children_of(*of).iter().rev().copied());
                        } else {
                            out.push(i);
                        }
                    }
                    Kind::Element(e) => {
                        let here = self.pos(m, ix) == ix;
                        if e.state != State::Live || (self.sees(m, n.origin) && here) {
                            out.push(i);
                        } else if !self.sees(m, n.origin) && here {
                            todo.extend(n.children.iter().rev().copied());
                        }
                    }
                    Kind::Root | Kind::Text(_) | Kind::Interpolation(_) => {}
                }
            }
        }
        out
    }

    fn moved_or_wrapped_by_unseen(&self, m: usize, e: usize) -> Option<OpRef> {
        let x = self.el(e)?;
        x.moves
            .iter()
            .map(|mv| mv.op)
            .chain(x.wrap)
            .find(|op| !self.sees(m, op.patch + 1))
    }

    // ── the tree ──

    /// Every node below `t`, in document order.
    fn descendants(&self, t: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut todo: Vec<usize> = self.children_of(t).iter().rev().copied().collect();
        while let Some(ix) = todo.pop() {
            out.push(ix);
            todo.extend(self.children_of(ix).iter().rev().copied());
        }
        out
    }

    /// Everything below `t` goes: live ids to the gone map, the nodes out of the count.
    fn go(&mut self, t: usize, at: OpRef) {
        let holder = self.el(t).and_then(|e| e.id.clone()).unwrap_or_default();
        let below = self.descendants(t);
        for &d in &below {
            let Some((id, removed_by)) = self.el(d).and_then(|e| {
                let removed = match e.state {
                    State::Removed(op) => Some(op),
                    _ => None,
                };
                e.id.clone().map(|id| (id, removed))
            }) else {
                continue;
            };
            if self.out.live.get(&id) == Some(&d) {
                self.out.live.remove(&id);
                self.gone.insert(
                    id,
                    Gone {
                        op: at,
                        holder: holder.clone(),
                        removed_by,
                        node: d,
                    },
                );
            }
        }
        self.count -= below.len();
        let dropped = self
            .out
            .nodes
            .get_mut(t)
            .map_or_else(Vec::new, |n| std::mem::take(&mut n.children));
        if let Some(el) = self.el_mut(t) {
            el.dropped.extend(dropped);
        }
    }

    fn children_of(&self, ix: usize) -> &[usize] {
        self.out.children(ix)
    }

    fn el(&self, ix: usize) -> Option<&El> {
        self.out.el(ix)
    }

    fn el_mut(&mut self, ix: usize) -> Option<&mut El> {
        match &mut self.out.nodes.get_mut(ix)?.kind {
            Kind::Element(e) => Some(e),
            _ => None,
        }
    }

    fn tag(&self, ix: usize) -> String {
        self.el(ix).map_or_else(String::new, |e| e.tag.clone())
    }

    /// Whether an element of `tag` (`""` for text) may sit directly in `parent`.
    fn tag_fits(&self, parent: usize, tag: &str) -> bool {
        let Some(c) = self
            .el(parent)
            .and_then(|e| self.ctx.components.get(&e.tag))
        else {
            return true;
        };
        match &c.children {
            Children::None => false,
            Children::Any => true,
            Children::Only(tags) => tag == "template" || tags.iter().any(|t| t == tag),
        }
    }

    /// Whether the element `e` may sit directly in `parent`.
    fn child_fits(&self, parent: usize, e: usize) -> bool {
        self.tag_fits(parent, &self.tag(e))
    }

    /// A node's level in the merged tree, the root at 1; a swap's content takes its stand-in's.
    fn depth(&self, ix: usize) -> usize {
        let mut d = 1;
        let mut cur = ix;
        while let Some(p) = self.out.nodes.get(cur).and_then(|n| n.parent) {
            if !self.swapped(p) {
                d += 1;
            }
            cur = p;
        }
        d
    }

    /// The level of a node placed directly in `parent`.
    fn child_depth(&self, parent: usize) -> usize {
        self.depth(parent) + usize::from(!self.swapped(parent))
    }

    fn swapped(&self, ix: usize) -> bool {
        self.el(ix)
            .is_some_and(|e| matches!(e.state, State::Swapped(_)))
    }

    /// The levels of `ix`'s subtree, itself included.
    fn height(&self, ix: usize) -> usize {
        let below = self
            .children_of(ix)
            .iter()
            .map(|&c| self.height(c))
            .max()
            .unwrap_or(0);
        if self.swapped(ix) {
            below.max(1)
        } else {
            below + 1
        }
    }

    // ── after every patch: the rules of a single file, on the result ──

    fn merged_rules(&mut self) {
        let mut todo = vec![0];
        let mut found: Vec<(usize, &'static str)> = Vec::new();
        while let Some(ix) = todo.pop() {
            todo.extend(self.children_of(ix).iter().rev().copied());
            let Some(e) = self.el(ix) else {
                continue;
            };
            if e.state != State::Live {
                continue;
            }
            let names: Vec<&str> = e.directives.iter().map(|d| d.value.name.as_str()).collect();
            if names.iter().any(|n| matches!(*n, "else" | "else-if")) && !self.follows_if(ix) {
                found.push((ix, "else"));
            }
            if e.tag == "template" && names.contains(&"slot") && !self.in_component(ix) {
                found.push((ix, "slot"));
            }
        }
        for (ix, rule) in found {
            let (module, pointer) = self.blame(ix, rule);
            let message = if rule == "else" {
                "with every patch applied, a v-else or v-else-if no longer follows a v-if or v-else-if"
            } else {
                "with every patch applied, a v-slot <template> no longer sits directly in a component"
            };
            self.refuse(
                code::MERGED_VIEW,
                &module,
                pointer,
                message.to_owned(),
                "keep the chain together, or the <template> directly in its component",
            );
        }
    }

    /// Whether the element before `ix` (slots and stand-ins without `v-if` skipped) has `v-if` or
    /// `v-else-if`.
    fn follows_if(&self, ix: usize) -> bool {
        let Some(parent) = self.out.nodes.get(ix).and_then(|n| n.parent) else {
            return false;
        };
        let siblings = self.children_of(parent);
        let Some(i) = siblings.iter().position(|&c| c == ix) else {
            return false;
        };
        for &s in siblings[..i].iter().rev() {
            match self.out.nodes.get(s).map(|n| &n.kind) {
                Some(Kind::Slot { .. }) => {}
                Some(Kind::Element(e)) => {
                    let chains = e
                        .directives
                        .iter()
                        .any(|d| matches!(d.value.name.as_str(), "if" | "else-if"));
                    if chains {
                        return true;
                    }
                    if e.state == State::Live {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        false
    }

    /// Whether `ix`'s rendered parent is a component (a swap's content renders in its stand-in's
    /// place).
    fn in_component(&self, ix: usize) -> bool {
        let mut p = self.out.nodes.get(ix).and_then(|n| n.parent);
        while let Some(at) = p {
            if !self.swapped(at) {
                break;
            }
            p = self.out.nodes.get(at).and_then(|n| n.parent);
        }
        // The view's root is a component (its kind's), as each file's own check counts it.
        p.is_some_and(|at| {
            matches!(self.out.nodes.get(at).map(|n| &n.kind), Some(Kind::Root))
                || self
                    .el(at)
                    .is_some_and(|e| self.ctx.components.get(&e.tag).is_some())
        })
    }

    /// The op that broke a single file's rule at `ix`, else the element itself.
    fn blame(&self, ix: usize, rule: &str) -> (String, String) {
        let op_of = |n: usize| {
            self.out.nodes.get(n).and_then(|x| match x.kind {
                Kind::Slot { op, .. } => Some(op),
                _ => x.op,
            })
        };
        let mut culprit = None;
        if rule == "else"
            && let Some(parent) = self.out.nodes.get(ix).and_then(|n| n.parent)
        {
            let siblings = self.children_of(parent);
            let i = siblings.iter().position(|&c| c == ix).unwrap_or(0);
            culprit = siblings[..i].iter().rev().find_map(|&s| op_of(s));
        } else if let Some(parent) = self.out.nodes.get(ix).and_then(|n| n.parent) {
            culprit = op_of(parent);
        }
        let culprit = culprit
            .or_else(|| self.el(ix).and_then(|e| e.moves.last().map(|mv| mv.op)))
            .or_else(|| op_of(ix));
        if let Some(op) = culprit {
            return (self.module_name(op.patch + 1), self.op_pointer(op));
        }
        let n = self.out.nodes.get(ix);
        (
            self.module_name(n.map_or(0, |n| n.origin)),
            n.map_or_else(String::new, |n| n.pointer.clone()),
        )
    }

    // ── findings ──

    fn refuse(
        &mut self,
        code: &'static str,
        module: &str,
        pointer: String,
        message: String,
        fix: &str,
    ) {
        self.out
            .findings
            .push(Finding::error(code, module, pointer, message).fix(fix));
    }

    fn mark_broken(&mut self, op: &Op) {
        let mut todo: Vec<&Node> = op.content.iter().flatten().collect();
        if let Some(w) = &op.with
            && let Some(id) = w.attributes.get("id")
        {
            self.broken.insert(id.clone());
        }
        while let Some(n) = todo.pop() {
            if let Node::Element(e) = n {
                if let Some(id) = added_id(e, self.ctx.components) {
                    self.broken.insert(id.id);
                }
                todo.extend(e.children.iter());
            }
        }
    }

    fn module_name(&self, m: usize) -> String {
        self.out.module(m).to_owned()
    }

    fn op_pointer(&self, at: OpRef) -> String {
        let base = self
            .out
            .patch_pointers
            .get(at.patch)
            .map_or("", String::as_str);
        format!("{base}/ops/{}", at.op)
    }

    /// `views/<name>.vue line <n>` of an op.
    fn op_place(&self, at: OpRef) -> String {
        let file = self
            .out
            .patch_files
            .get(at.patch)
            .map_or("", |(f, _)| f.as_str());
        let line = self
            .patches
            .get(at.patch)
            .and_then(|p| p.declared.ops.get(at.op))
            .map_or(0, |o| o.line);
        format!("{file} line {line}")
    }

    fn verb(&self, at: OpRef) -> &'static str {
        match self
            .patches
            .get(at.patch)
            .and_then(|p| p.declared.ops.get(at.op))
            .map(|o| o.op)
        {
            Some(OpKind::Swap) => "swapped",
            Some(OpKind::Remove) => "removed",
            Some(OpKind::Add) => "added",
            Some(OpKind::Set) => "set",
            Some(OpKind::Move) => "moved",
            Some(OpKind::Wrap) | None => "wrapped",
        }
    }
}

impl Merger<'_, '_> {
    /// Whether the keys of a `set` fit its target: the element policy of the target's tag, and no
    /// naming attribute of its component (that is a `swap`, `ZN-E535`).
    fn keys_fit(&mut self, m: usize, op: &Op, t: usize, base: &str) -> bool {
        let Some(policy) = self.ctx.policy else {
            return true;
        };
        let tag = self.tag(t);
        let module = self.module_name(m);
        let mut ok = true;
        if let Some(naming) = self
            .ctx
            .components
            .get(&tag)
            .and_then(|c| c.naming_attribute())
        {
            let written = op
                .attributes
                .keys()
                .map(|k| (hyphenate(k), format!("{base}/attributes/{}", escape(k))))
                .chain(
                    op.directives
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.name == "bind")
                        .map(|(k, d)| {
                            (
                                hyphenate(d.argument.as_deref().unwrap_or_default()),
                                format!("{base}/directives/{k}"),
                            )
                        }),
                )
                .chain(
                    op.unset
                        .iter()
                        .enumerate()
                        .map(|(u, k)| (hyphenate(k), format!("{base}/unset/{u}"))),
                );
            for (key, pointer) in written {
                if key == naming {
                    let message = format!("a set of {naming}, which names the <{tag}>");
                    self.refuse(
                        code::VIEW_PATCH,
                        &module,
                        pointer,
                        message,
                        "swap the element for one with the other value instead",
                    );
                    ok = false;
                }
            }
        }
        let keys = Element {
            tag,
            line: op.line,
            attributes: op.attributes.clone(),
            directives: op.directives.clone(),
            children: Vec::new(),
        };
        for p in policy.element(&keys, Scope::Keys) {
            let pointer = format!("{base}{}", p.at);
            if self.out.findings.iter().any(|f| f.pointer == pointer) {
                continue;
            }
            self.refuse(p.code, &module, pointer, p.message, &p.fix);
            ok = false;
        }
        ok
    }

    /// When `ix` no longer renders because a stand-in above it dropped its subtree (a slot left in
    /// an element another module removed or swapped since): that stand-in.
    fn detached(&self, ix: usize) -> Option<usize> {
        let mut cur = ix;
        while let Some(p) = self.out.nodes.get(cur).and_then(|n| n.parent) {
            if !self.children_of(p).contains(&cur) {
                let mut holder = p;
                while self.el(holder).is_some_and(|e| e.state == State::Live) {
                    match self.out.nodes.get(holder).and_then(|n| n.parent) {
                        Some(up) => holder = up,
                        None => break,
                    }
                }
                return Some(holder);
            }
            cur = p;
        }
        None
    }

    /// An `above` or `below` whose anchor, where M sees it, is inside what another module removed
    /// or swapped (`ZN-E536`): the content would be hidden.
    fn hidden_anchor(&mut self, at: OpRef, m: usize, t: usize, holder: usize, key: &str) {
        let module = self.module_name(m);
        let id = self.el(t).and_then(|e| e.id.clone()).unwrap_or_default();
        let (holder_id, by) = match self.el(holder) {
            Some(e) => {
                let by = match e.state {
                    State::Removed(op) | State::Swapped(op) => Some(op),
                    State::Live => None,
                };
                (e.id.clone().unwrap_or_default(), by)
            }
            None => (String::new(), None),
        };
        let what = by.map_or_else(String::new, |op| {
            format!(
                ", which {} {} ({})",
                self.module_name(op.patch + 1),
                self.verb(op),
                self.op_place(op)
            )
        });
        let message = format!(
            "for {module}, {id:?} is still where another module moved it from, inside {holder_id:?}{what}"
        );
        self.refuse(
            code::PATCH_TARGET,
            &module,
            format!("{}/{key}", self.op_pointer(at)),
            message,
            "place next to an element that stays, or depend on the module that moved it",
        );
    }

    /// A gone element an `above` or `below` may still be placed next to: one that went inside a
    /// wrapper of a module M does not build on, which M sees through (4.4 part 6), so for M it is
    /// where the wrapper's stand-in is.
    fn beside_gone(&self, m: usize, op: &Op, id: &str, key: &str) -> Option<&usize> {
        let next_to = matches!(op.place, Some(Place::Above | Place::Below))
            && matches!((op.op, key), (OpKind::Add, "target") | (OpKind::Move, "to"));
        if !next_to {
            return None;
        }
        let g = self.gone.get(id)?;
        let anchor = self.anchor(m, g.node);
        (anchor != g.node && self.detached(anchor).is_none()).then_some(&g.node)
    }

    /// A move whose element would land inside itself (`ZN-E536`).
    fn refuse_into_itself(&mut self, at: OpRef, module: &str, id: &str) {
        let message = format!("moves {id:?} into itself");
        self.refuse(
            code::PATCH_TARGET,
            module,
            self.op_pointer(at),
            message,
            "move it to an element outside it",
        );
    }
}

impl Merged {
    fn stopped_flag(&self) -> bool {
        self.stopped
    }
}

/// The steps of a target (its grammar is checked before the merge).
fn steps(target: &str) -> Vec<Step<'_>> {
    target
        .split(" > ")
        .map(|s| match s.split_once(':') {
            Some((tag, id)) => Step { tag: Some(tag), id },
            None => Step { tag: None, id: s },
        })
        .collect()
}

/// The key an `unset` names, in [`directive_key`]'s terms: `if` and `show` their directives,
/// `@click` a listener, any other a prop.
fn unset_key(key: &str) -> String {
    match key {
        "if" | "show" => format!("v-{key}"),
        _ => match key.strip_prefix('@') {
            Some(event) => format!("@{}", hyphenate(event)),
            None => hyphenate(key),
        },
    }
}

/// `views/<name>.vue` of a patch id.
fn patch_file(id: &str) -> String {
    let name = id.split_once(':').map_or(id, |(_, n)| n);
    format!("views/{name}.vue")
}

fn el_of(e: &Element) -> El {
    El {
        tag: e.tag.clone(),
        id: None,
        id_kind: None,
        attributes: e
            .attributes
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    Written {
                        value: v.clone(),
                        by: None,
                    },
                )
            })
            .collect(),
        directives: e
            .directives
            .iter()
            .map(|d| Written {
                value: d.clone(),
                by: None,
            })
            .collect(),
        state: State::Live,
        keys: HashMap::new(),
        moves: Vec::new(),
        wrap: None,
        swaps: Vec::new(),
        dropped: Vec::new(),
    }
}

/// The nodes of a tree: itself and every node below.
#[must_use]
pub fn node_count(node: &Node) -> usize {
    match node {
        Node::Element(e) => 1 + e.children.iter().map(node_count).sum::<usize>(),
        Node::Text { .. } | Node::Interpolation { .. } => 1,
    }
}

/// The levels of a tree, itself included.
#[must_use]
pub fn node_height(node: &Node) -> usize {
    match node {
        Node::Element(e) => 1 + e.children.iter().map(node_height).max().unwrap_or(0),
        Node::Text { .. } | Node::Interpolation { .. } => 1,
    }
}

#[cfg(test)]
mod tests;
