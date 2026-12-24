//! Patches of templates by block name (docs/decisions.md 7.24 part 3, "Patches"): a module's
//! `patches/<name>.html` holds one `<z-patch template="<id>">` whose children are operations on named
//! blocks, the view patch operations (decisions 4 "Views"): `<z-before block>`, `<z-after block>`,
//! `<z-inside block at="first|last">` (last by default), `<z-replace block>` and `<z-hide block/>`.
//! They apply over the module set in dependency order; an operation whose block an earlier one
//! removed, or that the template never had, is refused (`ZN-E498`).

use crate::expr;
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
    /// The content it adds (empty for `hide`).
    pub items: Vec<Item>,
}

/// What an operation does with its block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Before,
    After,
    /// Inside the block: at its start (`true`) or its end.
    Inside {
        first: bool,
    },
    Replace,
    Hide,
}

const OPS: &str = "z-before, z-after, z-inside, z-replace and z-hide";

/// Read a patch file.
///
/// # Errors
/// `ZN-E495`-`ZN-E498` for its markup, its content and its operations.
pub fn parse(src: &str) -> Result<Patch, Vec<Problem>> {
    let nodes = markup::parse(src).map_err(|p| vec![p])?;
    let fix = "write a patch as one <z-patch template=\"<module>:<name>\"> holding z-before, z-after, z-inside, z-replace or z-hide elements, each with block=\"<name>\"";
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
    let kind = match el.name.as_str() {
        "z-before" => OpKind::Before,
        "z-after" => OpKind::After,
        "z-inside" => OpKind::Inside { first: false },
        "z-replace" => OpKind::Replace,
        "z-hide" => OpKind::Hide,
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
    let mut block = None;
    let mut kind = kind;
    for a in &el.attrs {
        match (a.name.as_str(), kind) {
            ("block", _) if expr::is_snake(&a.value) => block = Some(a.value.clone()),
            ("block", _) => problems.push(
                Problem::new(
                    Code::Block,
                    a.value_pos,
                    format!("block={:?} is not a block name", a.value),
                )
                .fix("name the block in snake_case"),
            ),
            ("at", OpKind::Inside { .. }) => match a.value.as_str() {
                "first" => kind = OpKind::Inside { first: true },
                "last" => kind = OpKind::Inside { first: false },
                _ => problems.push(
                    Problem::new(
                        Code::Markup,
                        a.value_pos,
                        format!("at={:?} is not first or last", a.value),
                    )
                    .fix("write at=\"first\" or at=\"last\""),
                ),
            },
            _ => problems.push(
                Problem::new(
                    Code::Markup,
                    a.pos,
                    format!("<{}> takes no attribute {}", el.name, a.name),
                )
                .fix("an operation takes block, and z-inside also at"),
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
    let has_content = el.children.iter().any(|c| !c.is_blank());
    if kind == OpKind::Hide && has_content {
        problems.push(
            Problem::new(Code::Markup, el.pos, "<z-hide> holds content")
                .fix("self-close it: <z-hide block=\"...\"/>"),
        );
        return None;
    }
    if kind != OpKind::Hide && !has_content {
        problems.push(
            Problem::new(Code::Block, el.pos, format!("<{}> adds nothing", el.name))
                .fix("put the content inside it, or use <z-hide> to remove the block"),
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

/// Apply `patch` to `items`, marking what it adds as from `origin`.
///
/// # Errors
/// Nothing is returned on success; each operation whose block is missing gives a `ZN-E498` problem at
/// the operation, and the rest still apply.
pub fn apply(items: &mut Vec<Item>, patch: &Patch, origin: usize) -> Vec<Problem> {
    let mut problems = Vec::new();
    for op in &patch.ops {
        let mut added = op.items.clone();
        mark(&mut added, origin);
        if !apply_op(items, op, &mut added) {
            problems.push(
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
        }
    }
    problems
}

fn mark(items: &mut [Item], origin: usize) {
    for item in items {
        item.origin = origin;
        if let Some(children) = item.node.children_mut() {
            mark(children, origin);
        }
    }
}

/// Find the block in `items` (at any depth) and apply; whether it was found.
fn apply_op(items: &mut Vec<Item>, op: &Op, added: &mut Vec<Item>) -> bool {
    let found = items
        .iter()
        .position(|i| matches!(&i.node, Node::Block { name, .. } if *name == op.block));
    if let Some(at) = found {
        match op.kind {
            OpKind::Before => {
                let tail = items.split_off(at);
                items.append(added);
                items.extend(tail);
            }
            OpKind::After => {
                let tail = items.split_off(at + 1);
                items.append(added);
                items.extend(tail);
            }
            OpKind::Inside { first } => {
                if let Some(children) = items.get_mut(at).and_then(|i| i.node.children_mut()) {
                    if first {
                        let tail = std::mem::take(children);
                        children.append(added);
                        children.extend(tail);
                    } else {
                        children.append(added);
                    }
                }
            }
            OpKind::Replace => {
                let tail = items.split_off(at + 1);
                items.truncate(at);
                items.append(added);
                items.extend(tail);
            }
            OpKind::Hide => {
                items.remove(at);
            }
        }
        return true;
    }
    items.iter_mut().any(|i| {
        i.node
            .children_mut()
            .is_some_and(|c| apply_op(c, op, added))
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

#[cfg(test)]
mod tests;
