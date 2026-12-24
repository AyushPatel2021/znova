//! The typed checks against the manifest as a module sees it (docs/decisions.md 7.24 part 5): every
//! path resolves from its scope, chains at most [`MAX_PATH_STEPS`] fields from the template's model
//! and never ends at or crosses a `secret` field; functions get arguments of their kinds; conditions
//! are booleans; a loop's source is a relation or a data list; loops nest at most [`MAX_LOOP_DEPTH`]
//! deep and, in mail, their limits multiply to at most [`MAX_LOOP_ROWS`]; an include names a partial
//! the module sees, bound to a `ref` of its model, with no cycle and at most [`MAX_INCLUDE_DEPTH`]
//! deep; every element fits the kind of the template it lands in. The model comes in through
//! [`Schema`], so this crate depends on no other.

use std::collections::{BTreeMap, BTreeSet};

use crate::expr::{CmpOp, Expr, ExprKind, Func, Lit};
use crate::limits::{
    MAX_INCLUDE_DEPTH, MAX_LOOP_DEPTH, MAX_LOOP_ROWS, MAX_PATH_STEPS, MAX_TEMPLATE_PATHS,
};
use crate::problem::{Code, Pos, Problem};
use crate::tree::{Cond, Dynamic, FieldValue, ImageSource, Item, Kind, Node, PartialHead};

/// What the checks need from the manifest.
pub trait Schema {
    /// The field `name` of `model`, as module `viewer` sees it.
    fn field(&self, viewer: &str, model: &str, name: &str) -> Lookup;
    /// Whether module `viewer` may use what module `owner` declares.
    fn sees(&self, viewer: &str, owner: &str) -> bool;
}

/// A field lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(FieldType),
    /// Declared by a module the viewer does not depend on.
    Hidden {
        owner: String,
    },
    /// No such field; `fields` lists the model's fields for the fix.
    Missing {
        fields: String,
    },
    /// The model or field failed to resolve and is reported elsewhere.
    Broken,
}

/// A field's kind as templates see it, and whether it is secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldType {
    pub kind: FieldKind,
    pub secret: bool,
}

/// Field kinds, folded to what a template does with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldKind {
    /// `string`, `text`, `email`, `phone`, `url`.
    Text,
    Bool,
    Int,
    Decimal,
    Money,
    Date,
    Datetime,
    /// With its values.
    Enum(Vec<String>),
    /// A `ref` to the model.
    Ref(String),
    /// A `children` or `ref_many` relation to the model.
    Many(String),
    File,
    /// `rich_text`.
    Rich,
    Json,
}

/// A partial an include may name.
#[derive(Debug, Clone, Copy)]
pub struct PartialRef<'a> {
    pub module: &'a str,
    pub head: &'a PartialHead,
    pub items: &'a [Item],
}

/// What a template's check knows about it.
pub struct Ctx<'a> {
    pub schema: &'a dyn Schema,
    /// The kind of the template the items land in.
    pub kind: Kind,
    /// The template's model.
    pub model: &'a str,
    /// Whether its definition has a data step.
    pub data: bool,
    /// The module of each origin (0: the template's own module, then each patch's).
    pub viewers: &'a [&'a str],
    pub partials: &'a BTreeMap<String, PartialRef<'a>>,
    /// Partials that exist but are not checked: their fault is reported at their own file.
    pub broken: &'a BTreeSet<String>,
    /// The report's asset file names (`None` outside a report).
    pub assets: Option<&'a [String]>,
}

/// A problem and the source it belongs to (an index into [`Ctx::viewers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub origin: usize,
    pub problem: Problem,
}

/// The roots of a path that are not fields.
pub const ROOTS: [&str; 6] = ["data", "brand", "recipient", "doc", "loop", "more"];

/// The type of a value in an expression.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Text,
    Bool,
    Int,
    Decimal,
    Money,
    Date,
    Datetime,
    Enum(Vec<String>),
    Ref(String),
    /// A loop's row of the model.
    Record(String),
    Many(String),
    File,
    Rich,
    Json,
    /// A value of the data step, whose shape the manifest does not hold yet.
    Any,
    Null,
}

impl Ty {
    fn from(kind: &FieldKind) -> Self {
        match kind {
            FieldKind::Text => Self::Text,
            FieldKind::Bool => Self::Bool,
            FieldKind::Int => Self::Int,
            FieldKind::Decimal => Self::Decimal,
            FieldKind::Money => Self::Money,
            FieldKind::Date => Self::Date,
            FieldKind::Datetime => Self::Datetime,
            FieldKind::Enum(v) => Self::Enum(v.clone()),
            FieldKind::Ref(m) => Self::Ref(m.clone()),
            FieldKind::Many(m) => Self::Many(m.clone()),
            FieldKind::File => Self::File,
            FieldKind::Rich => Self::Rich,
            FieldKind::Json => Self::Json,
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Text => "text".to_owned(),
            Self::Bool => "a boolean".to_owned(),
            Self::Int => "an integer".to_owned(),
            Self::Decimal => "a decimal".to_owned(),
            Self::Money => "money".to_owned(),
            Self::Date => "a date".to_owned(),
            Self::Datetime => "a date and time".to_owned(),
            Self::Enum(_) => "an enum".to_owned(),
            Self::Ref(m) => format!("a reference to {m}"),
            Self::Record(m) => format!("a row of {m}"),
            Self::Many(m) => format!("a list of {m}"),
            Self::File => "a file".to_owned(),
            Self::Rich => "rich text".to_owned(),
            Self::Json => "JSON".to_owned(),
            Self::Any => "a data value".to_owned(),
            Self::Null => "null".to_owned(),
        }
    }

    fn boolish(&self) -> bool {
        matches!(self, Self::Bool | Self::Any)
    }

    fn numeric(&self) -> bool {
        matches!(self, Self::Int | Self::Decimal | Self::Money)
    }

    fn dated(&self) -> bool {
        matches!(self, Self::Date | Self::Datetime)
    }

    /// What `<z-field>` can write, formatted by kind.
    fn displayable(&self) -> Result<(), &'static str> {
        match self {
            Self::Record(_) => Err("write name(...) or one of its fields"),
            Self::Many(_) => Err("loop over it with z-for, or write count(...)"),
            Self::File => Err("show it with <z-image path=\"...\"/>"),
            Self::Rich => Err("write it with <z-rich path=\"...\"/>"),
            Self::Json => Err("JSON has no format: show the fields it came from"),
            Self::Null => Err("write a value"),
            _ => Ok(()),
        }
    }
}

/// Check `items` of a template (merged with its patches) against the manifest. Returns the problems
/// and the distinct field paths the template reads.
#[must_use]
pub fn check(items: &[Item], ctx: &Ctx<'_>) -> (Vec<Located>, BTreeSet<String>) {
    let mut w = Walker {
        ctx,
        out: Vec::new(),
        paths: BTreeSet::new(),
        boundary: None,
    };
    let scope = Scope {
        model: ctx.model.to_owned(),
        vars: Vec::new(),
        loops: 0,
        rows: 1,
        more: false,
        includes: Vec::new(),
        data: ctx.data,
        partial: None,
    };
    w.items(items, &scope);
    if w.paths.len() > MAX_TEMPLATE_PATHS {
        w.out.push(Located {
            origin: 0,
            problem: Problem::new(Code::Expr, None, format!("the template reads {} field paths, over the {MAX_TEMPLATE_PATHS} one template may read", w.paths.len()))
                .fix("compute what the template needs in the data step, or split it into partials"),
        });
    }
    (w.out, w.paths)
}

/// A loop variable.
#[derive(Debug, Clone)]
struct Var {
    name: String,
    ty: Ty,
    /// Fields from the template's model to the loop's rows.
    steps: usize,
    /// The path from the template's model, for counting reads.
    prefix: String,
}

#[derive(Debug, Clone)]
struct Scope {
    model: String,
    vars: Vec<Var>,
    loops: usize,
    /// The product of the limits of the loops around (mail).
    rows: u64,
    /// Inside a `<z-more>`.
    more: bool,
    /// The partials being included, outermost first.
    includes: Vec<String>,
    data: bool,
    /// The module of the partial being walked through an include.
    partial: Option<String>,
}

/// An include being walked: its problems at the partial's own pointer are its own check's; only what
/// crosses the boundary is reported, at the include.
#[derive(Debug, Clone)]
struct Boundary {
    origin: usize,
    pos: Pos,
    partial: String,
}

struct Walker<'a> {
    ctx: &'a Ctx<'a>,
    out: Vec<Located>,
    paths: BTreeSet<String>,
    boundary: Option<Boundary>,
}

impl Walker<'_> {
    /// Report `problem` of `item`. Inside an include only problems that cross the boundary
    /// (`crossing`) are kept, moved to the include.
    fn report(&mut self, origin: usize, problem: Problem, crossing: bool) {
        match &self.boundary {
            None => self.out.push(Located { origin, problem }),
            Some(b) if crossing => {
                let message = format!("through the partial {}: {}", b.partial, problem.located());
                let mut moved = Problem::new(problem.code, b.pos, message);
                moved.fix = problem.fix;
                self.out.push(Located {
                    origin: b.origin,
                    problem: moved,
                });
            }
            Some(_) => {}
        }
    }

    fn viewer<'s>(&'s self, origin: usize, scope: &'s Scope) -> &'s str {
        if let Some(m) = &scope.partial {
            return m;
        }
        self.ctx
            .viewers
            .get(origin)
            .or_else(|| self.ctx.viewers.first())
            .copied()
            .unwrap_or("")
    }

    fn items(&mut self, items: &[Item], scope: &Scope) {
        for item in items {
            self.item(item, scope);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one arm per node kind of the checked tree"
    )]
    fn item(&mut self, item: &Item, scope: &Scope) {
        let o = item.origin;
        if let Some(Cond::If(e) | Cond::ElseIf(e)) = &item.cond
            && let Some(ty) = self.expr(e, o, scope)
            && !ty.boolish()
        {
            self.report(
                o,
                Problem::new(
                    Code::Expr,
                    e.pos,
                    format!("the condition is {}, not a boolean", ty.name()),
                )
                .fix("compare it (== != < <= > >=), or test it with empty(...)"),
                false,
            );
        }
        let mut inner = scope.clone();
        if let Some(each) = &item.each {
            if self.ctx.kind.limits_loops() && each.limit.is_none() {
                self.report(
                    o,
                    Problem::new(
                        Code::Loop,
                        item.pos,
                        format!("a loop in {} has no z-limit", self.ctx.kind.describe()),
                    )
                    .fix("write z-limit=\"<n>\" and a <z-more> after it: a mail cannot page"),
                    true,
                );
            }
            inner.loops += 1;
            if inner.loops > MAX_LOOP_DEPTH {
                self.report(o, Problem::new(Code::Loop, item.pos, format!("loops are nested more than {MAX_LOOP_DEPTH} deep")).fix("read the inner rows in the data step, or show them in a report of their own"), true);
            }
            if let Some(limit) = each.limit {
                inner.rows = inner.rows.saturating_mul(u64::from(limit));
                if self.ctx.kind.limits_loops() && inner.rows > MAX_LOOP_ROWS {
                    self.report(o, Problem::new(Code::Loop, item.pos, format!("the limits of nested loops multiply to {}, over the {MAX_LOOP_ROWS} rows one render may read", inner.rows)).fix("lower the z-limits, or show the inner rows in a report"), true);
                }
            }
            match self.loop_source(each, o, scope) {
                Some(var) => {
                    if let Some(why) = self.var_clash(&var.name, o, scope) {
                        self.report(
                            o,
                            Problem::new(Code::Expr, each.source_pos, why)
                                .fix("name the loop variable after one row, e.g. line"),
                            false,
                        );
                    }
                    inner.vars.push(var);
                }
                None => {
                    // The source is refused; check the body with an untyped variable.
                    inner.vars.push(Var {
                        name: each.var.clone(),
                        ty: Ty::Any,
                        steps: 0,
                        prefix: String::new(),
                    });
                }
            }
        }
        match &item.node {
            Node::Text(_) => {}
            Node::Element {
                name,
                dynamic,
                children,
                ..
            } => {
                if !self.ctx.kind.allows(name) {
                    let why = if *name == "a" {
                        ": a printed page has no links"
                    } else {
                        ""
                    };
                    self.report(
                        o,
                        Problem::new(
                            Code::Markup,
                            item.pos,
                            format!(
                                "<{name}> is not an element of {}{why}",
                                self.ctx.kind.describe()
                            ),
                        )
                        .fix("use elements of the template's kind"),
                        true,
                    );
                }
                for d in dynamic {
                    self.dynamic(d, o, &inner);
                }
                self.items(children, &inner);
            }
            Node::Block { children, .. } | Node::Group(children) | Node::Empty(children) => {
                self.items(children, &inner);
            }
            Node::More(children) => {
                let mut more = inner.clone();
                more.more = true;
                self.items(children, &more);
            }
            Node::Field(FieldValue::Path(path, pos)) => {
                if let Some(ty) = self.path(path, *pos, o, &inner)
                    && let Err(fix) = ty.displayable()
                {
                    self.report(
                        o,
                        Problem::new(
                            Code::Expr,
                            *pos,
                            format!(
                                "{} is {}, which z-field cannot write",
                                path.join("."),
                                ty.name()
                            ),
                        )
                        .fix(fix),
                        false,
                    );
                }
            }
            Node::Field(FieldValue::Value(e)) => {
                if let Some(ty) = self.expr(e, o, &inner)
                    && let Err(fix) = ty.displayable()
                {
                    self.report(
                        o,
                        Problem::new(
                            Code::Expr,
                            e.pos,
                            format!("the value is {}, which z-field cannot write", ty.name()),
                        )
                        .fix(fix),
                        false,
                    );
                }
            }
            Node::Rich(path, pos) => {
                if let Some(ty) = self.path(path, *pos, o, &inner)
                    && ty != Ty::Rich
                {
                    self.report(
                        o,
                        Problem::new(
                            Code::Expr,
                            *pos,
                            format!("{} is {}, not rich text", path.join("."), ty.name()),
                        )
                        .fix("use <z-field> for other kinds"),
                        false,
                    );
                }
            }
            Node::Image { source, alt } => {
                if !self.ctx.kind.allows("z-image") {
                    self.report(
                        o,
                        Problem::new(
                            Code::Markup,
                            item.pos,
                            format!(
                                "<z-image> is not an element of {}",
                                self.ctx.kind.describe()
                            ),
                        )
                        .fix("leave images out of a text part"),
                        true,
                    );
                }
                match source {
                    ImageSource::Path(path, pos) => {
                        if let Some(ty) = self.path(path, *pos, o, &inner)
                            && ty != Ty::File
                        {
                            self.report(
                                o,
                                Problem::new(
                                    Code::Expr,
                                    *pos,
                                    format!("{} is {}, not a file", path.join("."), ty.name()),
                                )
                                .fix("name a file field"),
                                false,
                            );
                        }
                    }
                    ImageSource::Asset(name) => match self.ctx.assets {
                        Some(list) if list.iter().any(|a| a == name) => {}
                        Some(list) => self.report(
                            o,
                            Problem::new(
                                Code::Report,
                                item.pos,
                                format!("the report has no asset {name:?}"),
                            )
                            .fix(if list.is_empty() {
                                "add the file to the report's assets/ folder".to_owned()
                            } else {
                                format!("name one of {}", list.join(", "))
                            }),
                            true,
                        ),
                        None => self.report(
                            o,
                            Problem::new(
                                Code::Markup,
                                item.pos,
                                format!(
                                    "asset is a report's own file, and this is {}",
                                    self.ctx.kind.describe()
                                ),
                            )
                            .fix("use a file field (path) or the brand logo"),
                            true,
                        ),
                    },
                    ImageSource::BrandLogo => {}
                }
                if let Some(d) = alt {
                    self.dynamic(d, o, &inner);
                }
            }
            Node::Include { partial, of } => self.include(item, partial, of.as_ref(), &inner),
        }
    }

    fn var_clash(&self, name: &str, origin: usize, scope: &Scope) -> Option<String> {
        if ROOTS.contains(&name) {
            return Some(format!("the loop variable {name:?} hides the root {name}"));
        }
        if scope.vars.iter().any(|v| v.name == name) {
            return Some(format!(
                "the loop variable {name:?} is already a loop variable around it"
            ));
        }
        if matches!(
            self.ctx
                .schema
                .field(self.viewer(origin, scope), &scope.model, name),
            Lookup::Found(_) | Lookup::Hidden { .. }
        ) {
            return Some(format!(
                "the loop variable {name:?} hides the field {name} of {}",
                scope.model
            ));
        }
        None
    }

    fn loop_source(
        &mut self,
        each: &crate::tree::Each,
        origin: usize,
        scope: &Scope,
    ) -> Option<Var> {
        let (ty, steps, prefix) = self.resolve(&each.source, each.source_pos, origin, scope)?;
        let ty = match ty {
            Ty::Many(model) => Ty::Record(model),
            Ty::Any => Ty::Any,
            other => {
                self.report(
                    origin,
                    Problem::new(
                        Code::Expr,
                        each.source_pos,
                        format!(
                            "z-for runs over {}, which is {}, not a relation or a data list",
                            each.source.join("."),
                            other.name()
                        ),
                    )
                    .fix("loop over a children or ref_many field, or a list of the data step"),
                    false,
                );
                return None;
            }
        };
        Some(Var {
            name: each.var.clone(),
            ty,
            steps,
            prefix,
        })
    }

    fn dynamic(&mut self, d: &Dynamic, origin: usize, scope: &Scope) {
        if let Some(ty) = self.expr(&d.expr, origin, scope)
            && !matches!(ty, Ty::Text | Ty::Any)
        {
            self.report(origin, Problem::new(Code::Expr, d.expr.pos, format!(":{} is {}, not text", d.name, ty.name())).fix("format it with a function (money, number, date, label, name, link) or name a text field"), false);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "each include rule in the order it applies"
    )]
    fn include(&mut self, item: &Item, id: &str, of: Option<&(Vec<String>, Pos)>, scope: &Scope) {
        let o = item.origin;
        let viewer = self.viewer(o, scope).to_owned();
        if !self.ctx.kind.allows("z-include") {
            self.report(
                o,
                Problem::new(
                    Code::Markup,
                    item.pos,
                    format!(
                        "<z-include> is not an element of {}",
                        self.ctx.kind.describe()
                    ),
                )
                .fix("write the text part without partials"),
                true,
            );
            return;
        }
        let Some(p) = self.ctx.partials.get(id).copied() else {
            if self.ctx.broken.contains(id) {
                return;
            }
            let known: Vec<&str> = self.ctx.partials.keys().map(String::as_str).collect();
            self.report(
                o,
                Problem::new(Code::Loop, item.pos, format!("there is no partial {id}")).fix(
                    if known.is_empty() {
                        "add it as partials/<name>.html".to_owned()
                    } else {
                        format!("name one of {}", known.join(", "))
                    },
                ),
                true,
            );
            return;
        };
        if p.module != viewer && !(p.head.public && self.ctx.schema.sees(&viewer, p.module)) {
            let why = if p.head.public {
                format!("{viewer} does not list {} in depends", p.module)
            } else {
                format!("it is private to {}", p.module)
            };
            self.report(o, Problem::new(Code::Loop, item.pos, format!("the partial {id} cannot be included here: {why}")).fix("include a public partial of a module in depends, or mark the partial public=\"true\""), true);
            return;
        }
        if scope.includes.iter().any(|i| i == id) {
            self.report(
                o,
                Problem::new(
                    Code::Loop,
                    item.pos,
                    format!("the partial {id} includes itself"),
                )
                .fix("break the cycle of includes"),
                true,
            );
            return;
        }
        if scope.includes.len() + 1 > MAX_INCLUDE_DEPTH {
            self.report(
                o,
                Problem::new(
                    Code::Loop,
                    item.pos,
                    format!("includes are nested more than {MAX_INCLUDE_DEPTH} deep"),
                )
                .fix("include fewer partials inside each other"),
                true,
            );
            return;
        }
        let bound = match of {
            Some((path, pos)) => match self.path(path, *pos, o, scope) {
                Some(Ty::Ref(m) | Ty::Record(m)) => Some((m, *pos)),
                Some(Ty::Any) => None,
                Some(other) => {
                    self.report(
                        o,
                        Problem::new(
                            Code::Loop,
                            *pos,
                            format!(
                                "of={} is {}, not a reference to {}",
                                path.join("."),
                                other.name(),
                                p.head.model
                            ),
                        )
                        .fix(format!(
                            "bind the partial to a ref field to {}",
                            p.head.model
                        )),
                        false,
                    );
                    return;
                }
                None => return,
            },
            None => Some((scope.model.clone(), item.pos)),
        };
        if let Some((model, pos)) = bound
            && model != p.head.model
        {
            self.report(
                o,
                Problem::new(
                    Code::Loop,
                    pos,
                    format!(
                        "the partial {id} is rooted at {}, and it is bound to {model}",
                        p.head.model
                    ),
                )
                .fix(format!("bind it with of=\"<a ref to {}>\"", p.head.model)),
                false,
            );
            return;
        }
        let inner = Scope {
            model: p.head.model.clone(),
            vars: Vec::new(),
            loops: scope.loops,
            rows: scope.rows,
            more: false,
            includes: {
                let mut i = scope.includes.clone();
                i.push(id.to_owned());
                i
            },
            data: false,
            partial: Some(p.module.to_owned()),
        };
        let outer = self.boundary.clone();
        if self.boundary.is_none() {
            self.boundary = Some(Boundary {
                origin: o,
                pos: item.pos,
                partial: id.to_owned(),
            });
        }
        let saved = std::mem::take(&mut self.paths);
        self.items(p.items, &inner);
        self.paths = saved;
        self.boundary = outer;
    }

    /// The type of a path, or `None` when it is refused (reported).
    fn path(&mut self, path: &[String], pos: Pos, origin: usize, scope: &Scope) -> Option<Ty> {
        self.resolve(path, pos, origin, scope).map(|(ty, _, _)| ty)
    }

    /// The type, the fields chained from the template's model and the full path of a path.
    #[allow(clippy::too_many_lines, reason = "one arm per root of a path")]
    fn resolve(
        &mut self,
        path: &[String],
        pos: Pos,
        origin: usize,
        scope: &Scope,
    ) -> Option<(Ty, usize, String)> {
        let text = path.join(".");
        let refuse = |w: &mut Self, why: String, fix: String| {
            w.report(origin, Problem::new(Code::Expr, pos, why).fix(fix), false);
            None
        };
        let Some((first, rest)) = path.split_first() else {
            return refuse(
                self,
                "the path is empty".to_owned(),
                "name a field".to_owned(),
            );
        };
        let fixed = |ty: Ty| Some((ty, 0, String::new()));
        let member = |names: &[(&str, Ty)], root: &str| -> Result<Ty, String> {
            match rest {
                [m] => names
                    .iter()
                    .find(|(n, _)| n == m)
                    .map(|(_, t)| t.clone())
                    .ok_or_else(|| {
                        format!(
                            "{root} has no {m:?}; it has {}",
                            names.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
                        )
                    }),
                _ => Err(format!(
                    "{text} is not one of {}",
                    names
                        .iter()
                        .map(|(n, _)| format!("{root}.{n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        };
        if let Some(var) = scope.vars.iter().rev().find(|v| v.name == *first) {
            return match &var.ty {
                Ty::Record(model) => self.walk(
                    model.clone(),
                    rest,
                    var.steps,
                    &var.prefix,
                    pos,
                    origin,
                    scope,
                    &text,
                ),
                _ => Some((Ty::Any, var.steps, String::new())),
            };
        }
        // A root named like a field of the model would hide the field: neither is read.
        if ROOTS.contains(&first.as_str())
            && matches!(
                self.ctx
                    .schema
                    .field(self.viewer(origin, scope), &scope.model, first),
                Lookup::Found(_) | Lookup::Hidden { .. }
            )
        {
            return refuse(
                self,
                format!(
                    "{text} starts with {first}, which is both a root of the template language and a field of {}",
                    scope.model
                ),
                format!(
                    "rename the field {first} of {}: the root {first} has the same name and would hide it",
                    scope.model
                ),
            );
        }
        let roots = match first.as_str() {
            "loop" if scope.vars.is_empty() => {
                return refuse(
                    self,
                    "loop is only known inside a loop".to_owned(),
                    "use loop.number, loop.first and loop.last inside the element with z-for"
                        .to_owned(),
                );
            }
            "loop" => member(
                &[("number", Ty::Int), ("first", Ty::Bool), ("last", Ty::Bool)],
                "loop",
            ),
            "more" if !scope.more => {
                return refuse(
                    self,
                    "more is only known inside <z-more>".to_owned(),
                    "use more.count inside the <z-more> after a limited loop".to_owned(),
                );
            }
            "more" => member(&[("count", Ty::Int)], "more"),
            "data" if scope.partial.is_some() => {
                return refuse(
                    self,
                    "a partial has no data step".to_owned(),
                    "read fields of the partial's model".to_owned(),
                );
            }
            "data" if !scope.data => {
                return refuse(
                    self,
                    "data is only known when the definition has a data function".to_owned(),
                    "add data: \"<function>\" to the definition, or read a field".to_owned(),
                );
            }
            "data" => return fixed(Ty::Any),
            "brand" => member(
                &[
                    ("logo", Ty::File),
                    ("color", Ty::Text),
                    ("accent", Ty::Text),
                ],
                "brand",
            ),
            "recipient" => member(&[("name", Ty::Text), ("language", Ty::Text)], "recipient"),
            "doc" => member(&[("printed_at", Ty::Datetime)], "doc"),
            _ => return self.walk(scope.model.clone(), path, 0, "", pos, origin, scope, &text),
        };
        match roots {
            Ok(ty) => fixed(ty),
            Err(why) => refuse(
                self,
                why,
                "see the roots of a path in the template language".to_owned(),
            ),
        }
    }

    /// Walk `segments` from `model` through `ref` fields.
    #[allow(
        clippy::too_many_arguments,
        reason = "the walk's place, its counters and its report"
    )]
    fn walk(
        &mut self,
        model: String,
        segments: &[String],
        steps: usize,
        prefix: &str,
        pos: Pos,
        origin: usize,
        scope: &Scope,
        text: &str,
    ) -> Option<(Ty, usize, String)> {
        let viewer = self.viewer(origin, scope).to_owned();
        let mut at = model;
        let mut steps = steps;
        let mut full = prefix.to_owned();
        let mut ty = Ty::Record(at.clone());
        let fail = |w: &mut Self, why: String, fix: String| {
            w.report(origin, Problem::new(Code::Expr, pos, why).fix(fix), false);
            None
        };
        for (i, name) in segments.iter().enumerate() {
            let last = i + 1 == segments.len();
            let field = match self.ctx.schema.field(&viewer, &at, name) {
                Lookup::Found(f) => f,
                Lookup::Hidden { owner } => {
                    return fail(
                        self,
                        format!(
                            "{text}: {name:?} is declared by {owner}, which {viewer} does not list in depends"
                        ),
                        format!("add {owner} to depends of {viewer}"),
                    );
                }
                Lookup::Missing { fields } => {
                    return fail(
                        self,
                        format!("{text}: {at} has no field {name:?}"),
                        format!("name one of its fields: {fields}"),
                    );
                }
                Lookup::Broken => return None,
            };
            steps += 1;
            if !full.is_empty() {
                full.push('.');
            }
            full.push_str(name);
            if field.secret {
                return fail(
                    self,
                    format!("{text}: {name:?} is secret, and a template never shows a secret"),
                    "show a field that is not secret".to_owned(),
                );
            }
            if steps > MAX_PATH_STEPS {
                return fail(
                    self,
                    format!(
                        "{text} chains {steps} fields from the template's model, over the {MAX_PATH_STEPS} a path may"
                    ),
                    "store the far value on a nearer record with a compute, and read that"
                        .to_owned(),
                );
            }
            ty = Ty::from(&field.kind);
            if last {
                break;
            }
            match &field.kind {
                FieldKind::Ref(target) => at.clone_from(target),
                FieldKind::Many(_) => {
                    return fail(
                        self,
                        format!("{text}: {name:?} is a list, and a path cannot continue past it"),
                        format!("loop over it: z-for=\"row in {name}\""),
                    );
                }
                _ => {
                    return fail(
                        self,
                        format!(
                            "{text}: {name:?} is not a relation, so the path cannot continue past it"
                        ),
                        "end the path at it".to_owned(),
                    );
                }
            }
        }
        if !matches!(ty, Ty::Record(_)) && scope.partial.is_none() {
            self.paths.insert(full.clone());
        }
        Some((ty, steps, full))
    }

    /// The type of an expression, or `None` when a part of it is refused (reported).
    fn expr(&mut self, e: &Expr, origin: usize, scope: &Scope) -> Option<Ty> {
        let refuse = |w: &mut Self, at: Pos, why: String, fix: &str| {
            w.report(origin, Problem::new(Code::Expr, at, why).fix(fix), false);
            None
        };
        match &e.kind {
            ExprKind::Lit(Lit::Str(_)) => Some(Ty::Text),
            ExprKind::Lit(Lit::Int(_)) => Some(Ty::Int),
            ExprKind::Lit(Lit::Decimal(_)) => Some(Ty::Decimal),
            ExprKind::Lit(Lit::Bool(_)) => Some(Ty::Bool),
            ExprKind::Lit(Lit::Null) => Some(Ty::Null),
            ExprKind::Path(p) => self.path(p, e.pos, origin, scope),
            ExprKind::Not(inner) => {
                let ty = self.expr(inner, origin, scope)?;
                if ty.boolish() {
                    Some(Ty::Bool)
                } else {
                    refuse(
                        self,
                        inner.pos,
                        format!("not applies to {}, not a boolean", ty.name()),
                        "negate a condition",
                    )
                }
            }
            ExprKind::And(items) | ExprKind::Or(items) => {
                let mut ok = true;
                for i in items {
                    match self.expr(i, origin, scope) {
                        Some(ty) if ty.boolish() => {}
                        Some(ty) => {
                            refuse(
                                self,
                                i.pos,
                                format!("and and or join conditions, and this is {}", ty.name()),
                                "compare it, or test it with empty(...)",
                            );
                            ok = false;
                        }
                        None => ok = false,
                    }
                }
                ok.then_some(Ty::Bool)
            }
            ExprKind::Cmp(op, l, r) => {
                let lt = self.expr(l, origin, scope)?;
                let rt = self.expr(r, origin, scope)?;
                match compare(*op, &lt, &rt, l, r) {
                    Ok(()) => Some(Ty::Bool),
                    Err(why) => refuse(
                        self,
                        e.pos,
                        why,
                        "compare values of one kind: numbers, dates, text with ==, enums with one of their values",
                    ),
                }
            }
            ExprKind::Fallback(items) => {
                let mut first: Option<Ty> = None;
                for (k, i) in items.iter().enumerate() {
                    let ty = self.expr(i, origin, scope)?;
                    if k == 0 && ty == Ty::Null {
                        return refuse(
                            self,
                            i.pos,
                            "null ?? ... always takes the fallback".to_owned(),
                            "start with the value that may be null",
                        );
                    }
                    match &first {
                        None => first = Some(ty),
                        Some(f) if same_family(f, &ty) || ty == Ty::Null => {}
                        Some(f) => {
                            return refuse(
                                self,
                                i.pos,
                                format!(
                                    "the fallback is {}, and the value is {}",
                                    ty.name(),
                                    f.name()
                                ),
                                "give a fallback of the same kind",
                            );
                        }
                    }
                }
                first
            }
            ExprKind::Call(f, args) => self.call(*f, args, e.pos, origin, scope),
        }
    }

    fn call(
        &mut self,
        f: Func,
        args: &[Expr],
        pos: Pos,
        origin: usize,
        scope: &Scope,
    ) -> Option<Ty> {
        let name = f.name();
        let refuse = |w: &mut Self, at: Pos, why: String, fix: String| {
            w.report(origin, Problem::new(Code::Expr, at, why).fix(fix), false);
            None
        };
        let (min, max, usage) = signature(f);
        if args.len() < min || args.len() > max {
            return refuse(
                self,
                pos,
                format!(
                    "{name}() takes {}, and is given {}",
                    arity(min, max),
                    args.len()
                ),
                format!("write {usage}"),
            );
        }
        let mut types = Vec::with_capacity(args.len());
        for a in args {
            types.push(self.expr(a, origin, scope)?);
        }
        let first = types.first().cloned().unwrap_or(Ty::Null);
        let want = |ok: bool, what: &str| {
            if ok || first == Ty::Any {
                Ok(())
            } else {
                Err(format!(
                    "{name}() takes {what}, and is given {}",
                    first.name()
                ))
            }
        };
        let check = match f {
            Func::Money => want(first == Ty::Money, "money"),
            Func::Number | Func::Percent => want(
                matches!(first, Ty::Int | Ty::Decimal),
                "an integer or a decimal",
            ),
            Func::Date => want(first.dated(), "a date or a date and time"),
            Func::Datetime | Func::Time => want(first == Ty::Datetime, "a date and time"),
            Func::Label => want(matches!(first, Ty::Enum(_)), "an enum"),
            Func::Name | Func::Link => want(
                matches!(first, Ty::Ref(_) | Ty::Record(_)),
                "a reference or a loop's row",
            ),
            Func::T => match args.first().map(|a| &a.kind) {
                Some(ExprKind::Lit(Lit::Str(key))) if is_key(key) => Ok(()),
                _ => Err("t() takes a catalog key as a literal, e.g. t('quote.thanks')".to_owned()),
            },
            Func::Count => match (args.first().map(|a| &a.kind), &first) {
                (Some(ExprKind::Path(_)), Ty::Many(_) | Ty::Any) => Ok(()),
                _ => Err(format!(
                    "count() takes a list field, and is given {}",
                    first.name()
                )),
            },
            Func::Empty => Ok(()),
            Func::Upper | Func::Lower | Func::Truncate => want(first == Ty::Text, "text"),
        };
        if let Err(why) = check {
            return refuse(self, pos, why, format!("write {usage}"));
        }
        // The second argument: a literal of its kind.
        if let (Some(second), Some(ty)) = (args.get(1), types.get(1)) {
            let ok = match f {
                Func::Number | Func::Percent => {
                    matches!(second.kind, ExprKind::Lit(Lit::Int(n)) if (0..=12).contains(&n))
                }
                Func::Date | Func::Datetime | Func::Time => {
                    matches!(&second.kind, ExprKind::Lit(Lit::Str(s)) if matches!(s.as_str(), "short" | "medium" | "long" | "full"))
                }
                Func::T => matches!(ty, Ty::Int | Ty::Any),
                Func::Truncate => {
                    matches!(second.kind, ExprKind::Lit(Lit::Int(n)) if (1..=10_000).contains(&n))
                }
                _ => false,
            };
            if !ok {
                return refuse(
                    self,
                    second.pos,
                    format!("the second argument of {name}() is not one it takes"),
                    format!("write {usage}"),
                );
            }
        }
        Some(match f {
            Func::Count => Ty::Int,
            Func::Empty => Ty::Bool,
            _ => Ty::Text,
        })
    }
}

/// Least and most arguments, and how to call it.
const fn signature(f: Func) -> (usize, usize, &'static str) {
    match f {
        Func::Money => (1, 1, "money(<money field>)"),
        Func::Number => (1, 2, "number(<number>, <places 0 to 12>?)"),
        Func::Percent => (1, 2, "percent(<number>, <places 0 to 12>?)"),
        Func::Date => (1, 2, "date(<date>, 'short' | 'medium' | 'long' | 'full'?)"),
        Func::Datetime => (
            1,
            2,
            "datetime(<date and time>, 'short' | 'medium' | 'long' | 'full'?)",
        ),
        Func::Time => (
            1,
            2,
            "time(<date and time>, 'short' | 'medium' | 'long' | 'full'?)",
        ),
        Func::Label => (1, 1, "label(<enum field>)"),
        Func::Name => (1, 1, "name(<ref field or loop row>)"),
        Func::T => (1, 2, "t('<catalog key>', <count>?)"),
        Func::Count => (1, 1, "count(<list field>)"),
        Func::Empty => (1, 1, "empty(<value>)"),
        Func::Upper => (1, 1, "upper(<text>)"),
        Func::Lower => (1, 1, "lower(<text>)"),
        Func::Truncate => (2, 2, "truncate(<text>, <characters 1 to 10000>)"),
        Func::Link => (1, 1, "link(<ref field or loop row>)"),
    }
}

fn arity(min: usize, max: usize) -> String {
    match (min, max) {
        (1, 1) => "one argument".to_owned(),
        (a, b) if a == b => format!("{a} arguments"),
        (a, b) => format!("{a} or {b} arguments"),
    }
}

/// A catalog key: dotted `snake_case`.
fn is_key(s: &str) -> bool {
    !s.is_empty() && s.split('.').all(crate::expr::is_snake)
}

fn same_family(a: &Ty, b: &Ty) -> bool {
    a == b
        || matches!(a, Ty::Any)
        || matches!(b, Ty::Any)
        || (a.numeric() && b.numeric())
        || (a.dated() && b.dated())
        || matches!(
            (a, b),
            (Ty::Enum(_), Ty::Text | Ty::Enum(_)) | (Ty::Text, Ty::Enum(_))
        )
        || matches!((a, b), (Ty::Ref(x) | Ty::Record(x), Ty::Ref(y) | Ty::Record(y)) if x == y)
}

/// Whether `l op r` compares values of one kind.
fn compare(op: CmpOp, lt: &Ty, rt: &Ty, l: &Expr, r: &Expr) -> Result<(), String> {
    let pair = format!("{} with {}", lt.name(), rt.name());
    if matches!(lt, Ty::Any) || matches!(rt, Ty::Any) {
        return Ok(());
    }
    if *lt == Ty::Null || *rt == Ty::Null {
        return if op.orders() {
            Err(format!("null has no order ({pair})"))
        } else {
            Ok(())
        };
    }
    for (ty, other) in [(lt, r), (rt, l)] {
        if let (Ty::Enum(values), ExprKind::Lit(Lit::Str(v))) = (ty, &other.kind)
            && !values.contains(v)
        {
            return Err(format!(
                "the enum has no value {v:?}; it has {}",
                values.join(", ")
            ));
        }
    }
    let unordered = |t: &Ty| {
        matches!(
            t,
            Ty::Text | Ty::Enum(_) | Ty::Bool | Ty::Ref(_) | Ty::Record(_)
        )
    };
    let comparable = matches!(
        lt,
        Ty::Text
            | Ty::Bool
            | Ty::Int
            | Ty::Decimal
            | Ty::Money
            | Ty::Date
            | Ty::Datetime
            | Ty::Enum(_)
            | Ty::Ref(_)
            | Ty::Record(_)
    );
    if !comparable || !same_family(lt, rt) {
        return Err(format!("it compares {pair}"));
    }
    if op.orders() && (unordered(lt) || unordered(rt)) {
        return Err(format!(
            "{} has no order",
            if unordered(lt) { lt.name() } else { rt.name() }
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
