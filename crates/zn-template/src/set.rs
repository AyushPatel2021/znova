//! The check of every template of an installation at once (docs/decisions.md 7.24 parts 3 and 5):
//! partials and patches are read first, each patch is applied to its template in the order the
//! sources come (the modules' dependency order), and every merged tree is checked against the
//! manifest. A problem names the source and the part of it that holds the fault; a problem in content
//! a patch added names the patch.

use std::collections::{BTreeMap, BTreeSet};

use crate::css;
use crate::patch::{self, Patch};
use crate::problem::{Code, Problem};
use crate::slots::{self, TextKind};
use crate::tree::{self, FieldValue, Item, Kind, Node, Template};
use crate::types::{self, Ctx, Located, Lookup, PartialRef, Schema};

/// One template file of an installation, with what its definition says about it.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Mail {
        module: &'a str,
        id: &'a str,
        model: &'a str,
        html: &'a str,
        css: &'a str,
        text: Option<&'a str>,
        subject: &'a str,
        data: bool,
    },
    Report {
        module: &'a str,
        id: &'a str,
        model: &'a str,
        layout: &'a str,
        filename: Option<&'a str>,
        data: bool,
        assets: &'a [String],
    },
    Partial {
        module: &'a str,
        id: &'a str,
        source: &'a str,
    },
    Patch {
        module: &'a str,
        id: &'a str,
        source: &'a str,
    },
}

impl Source<'_> {
    fn module(&self) -> &str {
        match self {
            Self::Mail { module, .. }
            | Self::Report { module, .. }
            | Self::Partial { module, .. }
            | Self::Patch { module, .. } => module,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Mail { id, .. }
            | Self::Report { id, .. }
            | Self::Partial { id, .. }
            | Self::Patch { id, .. } => id,
        }
    }
}

/// Which part of a source a problem points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// A mail's body.
    Html,
    /// A mail's stylesheet.
    Css,
    /// A mail's text part.
    Text,
    /// A mail's subject.
    Subject,
    /// A report's layout.
    Layout,
    /// A report's file name.
    Filename,
    /// A partial's or a patch's file.
    Source,
}

/// A problem of one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The index of the source in the list given to [`check`].
    pub source: usize,
    pub part: Part,
    pub problem: Problem,
}

/// A template to merge and check: where it came from and its tree.
struct Target {
    source: usize,
    part: Part,
    kind: Kind,
    model: String,
    data: bool,
    assets: Option<Vec<String>>,
    items: Vec<Item>,
    /// Sources of the patches applied, by origin (origin 0 is the template).
    origins: Vec<usize>,
    css: Option<css::Css>,
    /// A patch grew it past a merged bound (reported at that patch): nothing more applies to it and it
    /// is checked no further.
    over: bool,
}

/// Check every template of an installation. `sources` come in the modules' dependency order.
///
/// A partial rooted at no model is skipped here, and an include of it is not reported: its finding is
/// its caller's (zn-engine `check::templates::partial_models`, `ZN-E497`). A caller other than
/// `zn check` (a tenant override's save) checks the partials' models too, or calls through that check.
#[must_use]
#[allow(
    clippy::too_many_lines,
    reason = "read, patch, check: three passes over one list"
)]
pub fn check(sources: &[Source<'_>], schema: &dyn Schema) -> Vec<Finding> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<Finding>, source: usize, part: Part, problems: Vec<Problem>| {
        out.extend(problems.into_iter().map(|problem| Finding {
            source,
            part,
            problem,
        }));
    };
    // Read every file.
    let mut partials: BTreeMap<String, (usize, Target, tree::PartialHead)> = BTreeMap::new();
    // Partials whose fault is reported at their own file: an include of one is not reported again.
    let mut broken: BTreeSet<String> = BTreeSet::new();
    let mut patches: Vec<(usize, Patch)> = Vec::new();
    let mut targets: Vec<Target> = Vec::new();
    for (i, s) in sources.iter().enumerate() {
        match *s {
            Source::Partial { id, source, .. } => match tree::parse(source, Kind::Shared) {
                Ok(Template {
                    items,
                    partial: Some(head),
                }) => {
                    let target = Target {
                        source: i,
                        part: Part::Source,
                        kind: Kind::Shared,
                        model: head.model.clone(),
                        data: false,
                        assets: None,
                        items,
                        origins: vec![i],
                        over: false,
                        css: None,
                    };
                    partials.insert(id.to_owned(), (i, target, head));
                }
                Ok(Template { partial: None, .. }) => {
                    broken.insert(id.to_owned());
                }
                Err(p) => {
                    broken.insert(id.to_owned());
                    push(&mut out, i, Part::Source, p);
                }
            },
            Source::Patch { source, .. } => match patch::parse(source) {
                Ok(p) => patches.push((i, p)),
                Err(p) => push(&mut out, i, Part::Source, p),
            },
            Source::Mail {
                model,
                html,
                css,
                text,
                subject,
                data,
                ..
            } => {
                let sheet = match css::check(css) {
                    Ok(c) => Some(c),
                    Err(p) => {
                        push(&mut out, i, Part::Css, vec![p]);
                        None
                    }
                };
                match tree::parse(html, Kind::Mail) {
                    Ok(t) => targets.push(Target {
                        source: i,
                        part: Part::Html,
                        kind: Kind::Mail,
                        model: model.to_owned(),
                        data,
                        assets: None,
                        items: t.items,
                        origins: vec![i],
                        over: false,
                        css: sheet,
                    }),
                    Err(p) => push(&mut out, i, Part::Html, p),
                }
                if let Some(text) = text {
                    match tree::parse(text, Kind::Text) {
                        Ok(t) => targets.push(Target {
                            source: i,
                            part: Part::Text,
                            kind: Kind::Text,
                            model: model.to_owned(),
                            data,
                            assets: None,
                            items: t.items,
                            origins: vec![i],
                            over: false,
                            css: None,
                        }),
                        Err(p) => push(&mut out, i, Part::Text, p),
                    }
                }
                text_slots(
                    subject,
                    TextKind::Subject,
                    i,
                    Part::Subject,
                    model,
                    data,
                    &mut targets,
                    &mut out,
                );
            }
            Source::Report {
                model,
                layout,
                filename,
                data,
                assets,
                ..
            } => {
                match tree::parse(layout, Kind::Report) {
                    Ok(t) => targets.push(Target {
                        source: i,
                        part: Part::Layout,
                        kind: Kind::Report,
                        model: model.to_owned(),
                        data,
                        assets: Some(assets.to_vec()),
                        items: t.items,
                        origins: vec![i],
                        over: false,
                        css: None,
                    }),
                    Err(p) => push(&mut out, i, Part::Layout, p),
                }
                if let Some(name) = filename {
                    text_slots(
                        name,
                        TextKind::Filename,
                        i,
                        Part::Filename,
                        model,
                        data,
                        &mut targets,
                        &mut out,
                    );
                }
            }
        }
    }
    // A partial rooted at no model is its definition's finding (the caller's check of `of`): neither
    // it nor an include of it is checked further.
    partials.retain(|id, (i, _, head)| {
        let module = sources.get(*i).map_or("", Source::module);
        let known = matches!(
            schema.field(module, &head.model, "id"),
            Lookup::Found(_) | Lookup::Hidden { .. }
        );
        if !known {
            broken.insert(id.clone());
        }
        known
    });
    // Apply each patch to the body of its template, in the sources' order.
    for (i, p) in &patches {
        let by = sources.get(*i).map_or("", Source::module);
        let found = sources
            .iter()
            .position(|s| s.id() == p.template && !matches!(s, Source::Patch { .. }));
        let Some(t) = found else {
            out.push(Finding {
                source: *i,
                part: Part::Source,
                problem: Problem::new(
                    Code::Block,
                    p.template_pos,
                    format!("there is no mail, report or partial {}", p.template),
                )
                .fix("name the id of a template of this module or of one in depends"),
            });
            continue;
        };
        let owner = sources.get(t).map_or("", Source::module);
        if !schema.sees(by, owner) {
            out.push(Finding {
                source: *i,
                part: Part::Source,
                problem: Problem::new(
                    Code::Block,
                    p.template_pos,
                    format!(
                        "{by} patches {}, of {owner}, which it does not list in depends",
                        p.template
                    ),
                )
                .fix(format!("add {owner} to depends of {by}")),
            });
            continue;
        }
        let target = match sources.get(t) {
            Some(Source::Partial { id, .. }) => partials.get_mut(*id).map(|(_, target, _)| target),
            _ => targets
                .iter_mut()
                .find(|x| x.source == t && matches!(x.part, Part::Html | Part::Layout)),
        };
        // A template that did not parse is reported already, and one a patch grew past a merged bound
        // too.
        if let Some(target) = target
            && !target.over
        {
            let origin = target.origins.len();
            target.origins.push(*i);
            let applied = patch::apply(&mut target.items, p, origin);
            target.over = applied.over;
            push(&mut out, *i, Part::Source, applied.problems);
        }
    }
    // A partial grown past a merged bound is not walked, nor through its includes.
    partials.retain(|id, (_, target, _)| {
        if target.over {
            broken.insert(id.clone());
        }
        !target.over
    });
    // Check every merged tree.
    let partial_refs: BTreeMap<String, PartialRef<'_>> = partials
        .iter()
        .map(|(id, (i, target, head))| {
            (
                id.clone(),
                PartialRef {
                    module: sources.get(*i).map_or("", Source::module),
                    head,
                    items: &target.items,
                },
            )
        })
        .collect();
    let all = targets
        .iter()
        .filter(|t| !t.over)
        .chain(partials.values().map(|(_, t, _)| t));
    for target in all {
        let viewers: Vec<&str> = target
            .origins
            .iter()
            .map(|&s| sources.get(s).map_or("", Source::module))
            .collect();
        let mut located = blocks(&target.items);
        if let Some(sheet) = &target.css {
            classes(&target.items, sheet, &mut located);
        }
        let ctx = Ctx {
            schema,
            kind: target.kind,
            model: &target.model,
            data: target.data,
            viewers: &viewers,
            partials: &partial_refs,
            broken: &broken,
            assets: target.assets.as_deref(),
        };
        let (problems, _) = types::check(&target.items, &ctx);
        located.extend(problems);
        for Located { origin, problem } in located {
            let (source, part) = match target.origins.get(origin) {
                Some(&s) if origin > 0 => (s, Part::Source),
                _ => (target.source, target.part),
            };
            out.push(Finding {
                source,
                part,
                problem,
            });
        }
    }
    out.sort_by_key(|f| (f.source, f.part, f.problem.pos, f.problem.code));
    out.dedup();
    out
}

/// A subject or file name: its slots, checked as `<z-field path>`s of a text target.
#[allow(
    clippy::too_many_arguments,
    reason = "the text, where it came from and where its findings go"
)]
fn text_slots(
    text: &str,
    kind: TextKind,
    source: usize,
    part: Part,
    model: &str,
    data: bool,
    targets: &mut Vec<Target>,
    out: &mut Vec<Finding>,
) {
    match slots::parse(text, kind) {
        Ok(slots) => {
            let items = slots
                .into_iter()
                .map(|s| Item {
                    pos: s.pos,
                    origin: 0,
                    cond: None,
                    each: None,
                    node: Node::Field(FieldValue::Path(s.path, s.pos)),
                })
                .collect();
            targets.push(Target {
                source,
                part,
                kind: Kind::Text,
                model: model.to_owned(),
                data,
                assets: None,
                items,
                origins: vec![source],
                over: false,
                css: None,
            });
        }
        Err(problem) => out.push(Finding {
            source,
            part,
            problem,
        }),
    }
}

/// Block names unique in a merged tree (`ZN-E498`), the later one reported.
fn blocks(items: &[Item]) -> Vec<Located> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    walk(items, &mut |item| {
        if let Node::Block { name, .. } = &item.node {
            if seen.contains(name) {
                out.push(Located {
                    origin: item.origin,
                    problem: Problem::new(
                        Code::Block,
                        item.pos,
                        format!("block {name:?} is named twice once the patches apply"),
                    )
                    .fix("give the added block a name of its own"),
                });
            } else {
                seen.push(name.clone());
            }
        }
    });
    out
}

/// A mail's class names come from its stylesheet (`ZN-E495`).
fn classes(items: &[Item], sheet: &css::Css, out: &mut Vec<Located>) {
    walk(items, &mut |item| {
        if let Node::Element { attrs, .. } = &item.node {
            for (name, value) in attrs {
                if *name != "class" {
                    continue;
                }
                for c in value.split_whitespace() {
                    if !sheet.classes.contains(c) {
                        let known: Vec<&str> = sheet.classes.iter().map(String::as_str).collect();
                        out.push(Located {
                            origin: item.origin,
                            problem: Problem::new(
                                Code::Markup,
                                item.pos,
                                format!("class {c:?} is not in the mail's stylesheet"),
                            )
                            .fix(if known.is_empty() {
                                "add a .{c} rule to the stylesheet".replace("{c}", c)
                            } else {
                                format!("use one of {}, or add a rule for it", known.join(", "))
                            }),
                        });
                    }
                }
            }
        }
    });
}

fn walk(items: &[Item], f: &mut dyn FnMut(&Item)) {
    for item in items {
        f(item);
        walk(item.node.children(), f);
    }
}

#[cfg(test)]
mod tests;
