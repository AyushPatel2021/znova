//! Patches of templates by block name (docs/decisions.md 7.24 part 3, "Patches"): a module's
//! `patches/<name>.html` holds one `<z-patch template="<id>">` whose children are operations on named
//! blocks, in our own words (rule 1): `<z-add block place="above|below|start|end">` (next to the
//! block, or inside it at its start or end), `<z-swap block>` (in its place) and `<z-remove block/>`.
//! They apply over the module set in dependency order; an operation whose block an earlier one
//! removed, or that the template never had, is refused (`ZN-E498`), and so is one that grows the
//! merged tree past [`MAX_MERGED_DEPTH`] or [`MAX_MERGED_NODES`].

use crate::expr;
use crate::limits::{MAX_MERGED_DEPTH, MAX_MERGED_NODES};
use crate::markup::{self, Element};
use crate::problem::{Code, Pos, Problem};
use crate::tree::{self, Item, Node, is_model_id};

/// A read patch file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    /// The id of the template it changes.
    pub template: String,
    pub template_pos: Pos,
    pub ops: Vec<Op>,
}

/// One operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub kind: OpKind,
    pub block: String,
    pub pos: Pos,
    /// The content it adds (empty for `remove`).
    pub items: Vec<Item>,
}

/// What an operation does with its block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// `<z-add place>`: the content goes where `place` says.
    Add(Place),
    /// `<z-swap>`: the content takes the block's place.
    Swap,
    /// `<z-remove/>`: the block goes.
    Remove,
}

/// Where `<z-add>` puts its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Before the block.
    Above,
    /// After the block.
    Below,
    /// Inside the block, before its first child.
    Start,
    /// Inside the block, after its last child.
    End,
}

const OPS: &str = "z-add, z-swap and z-remove";
const PLACES: &str = "write place=\"above\", \"below\", \"start\" or \"end\"";

/// Read a patch file.
///
/// # Errors
/// `ZN-E495`-`ZN-E498` for its markup, its content and its operations.
pub fn parse(src: &str) -> Result<Patch, Vec<Problem>> {
    let nodes = markup::parse(src).map_err(|p| vec![p])?;
    let fix = "write a patch as one <z-patch template=\"<module>:<name>\"> holding z-add, z-swap or z-remove elements, each with block=\"<name>\"";
    let mut roots = nodes.iter().filter(|n| !n.is_blank());
    let (Some(markup::Node::Element(root)), None) = (roots.next(), roots.next()) else {
        return Err(vec![
            Problem::new(
                Code::Block,
                Pos::START,
                "a patch is not one <z-patch> element",
            )
            .fix(fix),
        ]);
    };
    if root.name != "z-patch" {
        return Err(vec![
            Problem::new(
                Code::Block,
                root.pos,
                format!("a patch's root is <{}>, not <z-patch>", root.name),
            )
            .fix(fix),
        ]);
    }
    let mut problems = Vec::new();
    let mut template = None;
    for a in &root.attrs {
        if a.name == "template" && is_model_id(&a.value) {
            template = Some((a.value.clone(), a.value_pos));
        } else if a.name == "template" {
            problems.push(
                Problem::new(
                    Code::Block,
                    a.value_pos,
                    format!("template={:?} is not <module>:<name>", a.value),
                )
                .fix(fix),
            );
        } else {
            problems.push(
                Problem::new(
                    Code::Markup,
                    a.pos,
                    format!("<z-patch> takes no attribute {}", a.name),
                )
                .fix("<z-patch> takes template"),
            );
        }
    }
    let mut ops = Vec::new();
    for child in &root.children {
        match child {
            markup::Node::Element(el) => {
                if let Some(op) = op(el, &mut problems) {
                    ops.push(op);
                }
            }
            markup::Node::Text { pos, .. } if !child.is_blank() => {
                problems.push(
                    Problem::new(
                        Code::Block,
                        *pos,
                        "a patch holds text outside its operations",
                    )
                    .fix(format!("put content inside one of {OPS}")),
                );
            }
            markup::Node::Text { .. } => {}
        }
    }
    let Some((template, template_pos)) = template else {
        if problems.is_empty() {
            problems
                .push(Problem::new(Code::Block, root.pos, "<z-patch> names no template").fix(fix));
        }
        return Err(problems);
    };
    if ops.is_empty() && problems.is_empty() {
        problems.push(
            Problem::new(Code::Block, root.pos, "the patch changes nothing")
                .fix(format!("add one of {OPS}, or remove the file")),
        );
    }
    if problems.is_empty() {
        Ok(Patch {
            template,
            template_pos,
            ops,
        })
    } else {
        Err(problems)
    }
}

fn op(el: &Element, problems: &mut Vec<Problem>) -> Option<Op> {
    let mut kind = match el.name.as_str() {
        "z-add" => None,
        "z-swap" => Some(OpKind::Swap),
        "z-remove" => Some(OpKind::Remove),
        other => {
            problems.push(
                Problem::new(
                    Code::Block,
                    el.pos,
                    format!("<{other}> is not a patch operation"),
                )
                .fix(format!("use one of {OPS}")),
            );
            return None;
        }
    };
    let add = kind.is_none();
    let mut block = None;
    let mut bad_place = false;
    for a in &el.attrs {
        match a.name.as_str() {
            "block" if expr::is_snake(&a.value) => block = Some(a.value.clone()),
            "block" => problems.push(
                Problem::new(
                    Code::Block,
                    a.value_pos,
                    format!("block={:?} is not a block name", a.value),
                )
                .fix("name the block in snake_case"),
            ),
            "place" if add => {
                let place = match a.value.as_str() {
                    "above" => Some(Place::Above),
                    "below" => Some(Place::Below),
                    "start" => Some(Place::Start),
                    "end" => Some(Place::End),
                    _ => None,
                };
                if let Some(place) = place {
                    kind = Some(OpKind::Add(place));
                } else {
                    bad_place = true;
                    problems.push(
                        Problem::new(
                            Code::Markup,
                            a.value_pos,
                            format!("place={:?} is not above, below, start or end", a.value),
                        )
                        .fix(PLACES),
                    );
                }
            }
            _ => problems.push(
                Problem::new(
                    Code::Markup,
                    a.pos,
                    format!("<{}> takes no attribute {}", el.name, a.name),
                )
                .fix("an operation takes block, and z-add also place"),
            ),
        }
    }
    let Some(block) = block else {
        if !el.attrs.iter().any(|a| a.name == "block") {
            problems.push(
                Problem::new(Code::Block, el.pos, format!("<{}> names no block", el.name))
                    .fix("write block=\"<name>\""),
            );
        }
        return None;
    };
    let Some(kind) = kind else {
        if !bad_place {
            problems.push(Problem::new(Code::Markup, el.pos, "<z-add> names no place").fix(PLACES));
        }
        return None;
    };
    let has_content = el.children.iter().any(|c| !c.is_blank());
    if kind == OpKind::Remove && has_content {
        problems.push(
            Problem::new(Code::Markup, el.pos, "<z-remove> holds content")
                .fix("self-close it: <z-remove block=\"...\"/>"),
        );
        return None;
    }
    if kind != OpKind::Remove && !has_content {
        problems.push(
            Problem::new(Code::Block, el.pos, format!("<{}> adds nothing", el.name))
                .fix("put the content inside it, or use <z-remove> to remove the block"),
        );
        return None;
    }
    let items = tree::content(&el.children, problems);
    Some(Op {
        kind,
        block,
        pos: el.pos,
        items,
    })
}

/// What applying a patch did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    /// A `ZN-E498` problem per operation whose block is missing, and one at the operation that grew
    /// the tree past a bound.
    pub problems: Vec<Problem>,
    /// The tree grew past [`MAX_MERGED_DEPTH`] or [`MAX_MERGED_NODES`]: the rest of the patch is not
    /// applied, and the caller applies nothing more to the tree and checks it no further.
    pub over: bool,
}

/// How large a tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    /// The levels of nodes nested inside each other, a top-level node at 1 and a text inside it at 2.
    pub depth: usize,
    /// Every node: elements, template elements and text runs.
    pub nodes: usize,
}

/// Apply `patch` to `items`, marking what it adds as from `origin`. The operations apply in order;
/// each whose block is missing is refused at the operation (`ZN-E498`) and the rest still apply, and
/// the first that grows the tree past [`MAX_MERGED_DEPTH`] or [`MAX_MERGED_NODES`] is refused there
/// and ends the patch (`ZN-E498`, [`Applied::over`]): that operation is applied, so the tree is at
/// most one operation past the bound, and the caller then drops the tree from the check. `items` must
/// already fit both bounds (a template of one file always does): then no walk here recurses deeper
/// than the bound and one operation.
#[must_use]
pub fn apply(items: &mut Vec<Item>, patch: &Patch, origin: usize) -> Applied {
    let mut out = Applied::default();
    // The running maximum of the depth never drops on a removal, and needs not: it is over the bound
    // only when what an operation added reaches past it, which is a real depth of the tree.
    let mut now = size(items);
    for op in &patch.ops {
        let mut added = op.items.clone();
        mark(&mut added, origin);
        let grown = size(&added);
        let Some(change) = apply_op(items, op, &mut added, 1) else {
            out.problems.push(
                Problem::new(
                    Code::Block,
                    op.pos,
                    format!(
                        "{} has no block {:?} (left out, or removed by an earlier patch)",
                        patch.template, op.block
                    ),
                )
                .fix(format!(
                    "name one of its blocks: {}",
                    block_names(items).join(", ")
                )),
            );
            continue;
        };
        now.nodes = (now.nodes + grown.nodes).saturating_sub(change.removed);
        let inside = matches!(op.kind, OpKind::Add(Place::Start | Place::End));
        let reach = if inside {
            change.depth + grown.depth
        } else {
            change.depth - 1 + grown.depth
        };
        now.depth = now.depth.max(reach);
        if now.depth > MAX_MERGED_DEPTH || now.nodes > MAX_MERGED_NODES {
            out.problems.push(
                Problem::new(
                    Code::Block,
                    op.pos,
                    format!(
                        "{} grows to {} levels and {} nodes once this operation applies, past the {MAX_MERGED_DEPTH} levels or {MAX_MERGED_NODES} nodes a template may have with its patches",
                        patch.template, now.depth, now.nodes
                    ),
                )
                .fix("add less, or nest it less deep: patch a block nearer the top, or move repeated markup into a partial"),
            );
            out.over = true;
            break;
        }
    }
    out
}

fn mark(items: &mut [Item], origin: usize) {
    for item in items {
        item.origin = origin;
        if let Some(children) = item.node.children_mut() {
            mark(children, origin);
        }
    }
}

/// Where an operation applied: the level of its block, and the nodes it took out.
struct Change {
    depth: usize,
    removed: usize,
}

/// Find the block in `items` (at any depth, `items` at level `depth`) and apply; where it was found.
fn apply_op(items: &mut Vec<Item>, op: &Op, added: &mut Vec<Item>, depth: usize) -> Option<Change> {
    let found = items
        .iter()
        .position(|i| matches!(&i.node, Node::Block { name, .. } if *name == op.block));
    if let Some(at) = found {
        let mut removed = 0;
        match op.kind {
            OpKind::Add(Place::Above) => {
                let tail = items.split_off(at);
                items.append(added);
                items.extend(tail);
            }
            OpKind::Add(Place::Below) => {
                let tail = items.split_off(at + 1);
                items.append(added);
                items.extend(tail);
            }
            OpKind::Add(Place::Start) => {
                if let Some(children) = items.get_mut(at).and_then(|i| i.node.children_mut()) {
                    let tail = std::mem::take(children);
                    children.append(added);
                    children.extend(tail);
                }
            }
            OpKind::Add(Place::End) => {
                if let Some(children) = items.get_mut(at).and_then(|i| i.node.children_mut()) {
                    children.append(added);
                }
            }
            OpKind::Swap => {
                let tail = items.split_off(at + 1);
                removed = items.get(at..).map_or(0, |gone| size(gone).nodes);
                items.truncate(at);
                items.append(added);
                items.extend(tail);
            }
            OpKind::Remove => {
                removed = items.get(at..=at).map_or(0, |gone| size(gone).nodes);
                items.remove(at);
            }
        }
        return Some(Change { depth, removed });
    }
    items.iter_mut().find_map(|i| {
        i.node
            .children_mut()
            .and_then(|c| apply_op(c, op, added, depth + 1))
    })
}

/// Every block name in `items`, in document order.
#[must_use]
pub fn block_names(items: &[Item]) -> Vec<String> {
    let mut out = Vec::new();
    collect(items, &mut out);
    out
}

fn collect(items: &[Item], out: &mut Vec<String>) {
    for i in items {
        if let Node::Block { name, .. } = &i.node {
            out.push(name.clone());
        }
        collect(i.node.children(), out);
    }
}

/// The size of `items`, measured without recursion.
#[must_use]
pub fn size(items: &[Item]) -> Size {
    let mut out = Size::default();
    let mut stack: Vec<(&[Item], usize)> = vec![(items, 1)];
    while let Some((level, depth)) = stack.pop() {
        for item in level {
            out.nodes += 1;
            out.depth = out.depth.max(depth);
            let children = item.node.children();
            if !children.is_empty() {
                stack.push((children, depth + 1));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
