//! The allowlist checker (docs/decisions.md 7.24 parts 4 and 5): it walks the markup and accepts
//! only the elements, attributes and placements its lists name, building the checked tree every later
//! step works on. A construct the reader might accept but these lists do not name is refused, so a
//! new construct is refused until a list names it. Expressions are parsed here (`crate::expr`) and
//! typed later against the manifest (`crate::types`).

use crate::expr::{self, Expr};
use crate::limits::{MAX_LOOP_DEPTH, MAX_LOOP_LIMIT};
use crate::markup::{self, Attr, Element};
use crate::problem::{Code, Pos, Problem};
use crate::url;

/// The HTML elements of a mail body (7.24 part 4). A report layout takes the same less `a`.
pub const HTML_ELEMENTS: [&str; 33] = [
    "a",
    "b",
    "blockquote",
    "br",
    "caption",
    "code",
    "div",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "hr",
    "i",
    "li",
    "ol",
    "p",
    "pre",
    "s",
    "small",
    "span",
    "strong",
    "sub",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "u",
    "ul",
];

/// The attributes every HTML element may carry (`href` only on `a`).
pub const HTML_ATTRIBUTES: [&str; 13] = [
    "class", "id", "title", "lang", "dir", "colspan", "rowspan", "align", "valign", "width",
    "height", "alt", "href",
];

/// The page elements of a report layout.
pub const REPORT_ELEMENTS: [&str; 8] = [
    "z-page",
    "z-header",
    "z-footer",
    "z-page-number",
    "z-columns",
    "z-break",
    "z-keep",
    "z-spacer",
];

/// The template elements, in every kind (`z-image` and `z-include` not in a text part).
pub const TEMPLATE_ELEMENTS: [&str; 8] = [
    "z-block",
    "z-field",
    "z-rich",
    "z-image",
    "z-include",
    "z-group",
    "z-more",
    "z-empty",
];

/// The class names a report layout may use: the brand theme's fixed list until the design pass
/// (7.24 "Not now": CSS for report layouts).
pub const REPORT_CLASSES: [&str; 15] = [
    "amount", "center", "heading", "label", "lead", "muted", "note", "number", "right", "small",
    "strong", "subtitle", "title", "total", "value",
];

/// Elements named only to give their refusal a clear reason.
const FORBIDDEN: [(&str, &str); 5] = [
    ("script", "templates run no script"),
    (
        "style",
        "a mail's styles live in its .css file and a report's in the brand theme",
    ),
    ("iframe", "templates embed nothing"),
    ("form", "templates take no input"),
    (
        "img",
        "images go through <z-image>, from a file field, a report asset or the brand logo",
    ),
];

/// What a template file is written for: its elements, its loops and what it may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A mail body (`mail/<name>/<name>.html`).
    Mail,
    /// A mail's hand-written text part (`mail/<name>/<name>.txt`): template elements and text only.
    Text,
    /// A report layout (`reports/<name>/<name>.html`).
    Report,
    /// A partial (`partials/<name>.html`) or a patch's content: checked against both kinds' lists,
    /// then against the kind of each template it lands in.
    Shared,
}

impl Kind {
    /// Whether its loops must say `z-limit` (output that cannot page: mail).
    #[must_use]
    pub const fn limits_loops(self) -> bool {
        matches!(self, Self::Mail | Self::Text)
    }

    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Mail => "a mail body",
            Self::Text => "a mail's text part",
            Self::Report => "a report layout",
            Self::Shared => "a partial",
        }
    }

    /// Whether element `name` is in this kind's lists.
    #[must_use]
    pub fn allows(self, name: &str) -> bool {
        let html = HTML_ELEMENTS.contains(&name);
        let report = REPORT_ELEMENTS.contains(&name);
        let template = TEMPLATE_ELEMENTS.contains(&name);
        match self {
            Self::Mail => html || template,
            Self::Text => template && name != "z-image" && name != "z-include",
            Self::Report => (html && name != "a") || report || template,
            Self::Shared => html || report || template,
        }
    }
}

/// A checked template file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub items: Vec<Item>,
    /// The root of a partial: the model it is rooted at and whether other modules may include it.
    pub partial: Option<PartialHead>,
}

/// The root element of a partial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialHead {
    pub model: String,
    pub public: bool,
}

/// One node with its condition and loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub pos: Pos,
    /// Which source the node came from: 0 for the template itself, else the patch that added it.
    pub origin: usize,
    pub cond: Option<Cond>,
    pub each: Option<Each>,
    pub node: Node,
}

/// `z-if`, `z-else-if`, `z-else`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cond {
    If(Expr),
    ElseIf(Expr),
    Else,
}

/// `z-for="<var> in <source>"` with its optional `z-limit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Each {
    pub var: String,
    pub source: Vec<String>,
    pub source_pos: Pos,
    pub limit: Option<u32>,
}

/// What `<z-field>` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Path(Vec<String>, Pos),
    Value(Expr),
}

/// Where `<z-image>` takes its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// A `file` field.
    Path(Vec<String>, Pos),
    /// A file of the report's `assets/` folder.
    Asset(String),
    /// The brand's logo.
    BrandLogo,
}

/// An attribute written from an expression (`:href`, `:title`, `:alt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dynamic {
    pub name: &'static str,
    pub expr: Expr,
}

/// The node kinds of a checked tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Text(String),
    /// An HTML element or a report page element, with its static and dynamic attributes.
    Element {
        name: &'static str,
        attrs: Vec<(&'static str, String)>,
        dynamic: Vec<Dynamic>,
        children: Vec<Item>,
    },
    Block {
        name: String,
        children: Vec<Item>,
    },
    Field(FieldValue),
    Rich(Vec<String>, Pos),
    Image {
        source: ImageSource,
        alt: Option<Dynamic>,
    },
    Include {
        partial: String,
        of: Option<(Vec<String>, Pos)>,
    },
    Group(Vec<Item>),
    More(Vec<Item>),
    Empty(Vec<Item>),
}

impl Node {
    /// The children, for a walk.
    #[must_use]
    pub fn children(&self) -> &[Item] {
        match self {
            Self::Element { children, .. }
            | Self::Block { children, .. }
            | Self::Group(children)
            | Self::More(children)
            | Self::Empty(children) => children,
            _ => &[],
        }
    }

    /// The children, to change them.
    pub fn children_mut(&mut self) -> Option<&mut Vec<Item>> {
        match self {
            Self::Element { children, .. }
            | Self::Block { children, .. }
            | Self::Group(children)
            | Self::More(children)
            | Self::Empty(children) => Some(children),
            _ => None,
        }
    }

    /// The element name the node was written as.
    #[must_use]
    pub fn element(&self) -> &str {
        match self {
            Self::Text(_) => "",
            Self::Element { name, .. } => name,
            Self::Block { .. } => "z-block",
            Self::Field(_) => "z-field",
            Self::Rich(..) => "z-rich",
            Self::Image { .. } => "z-image",
            Self::Include { .. } => "z-include",
            Self::Group(_) => "z-group",
            Self::More(_) => "z-more",
            Self::Empty(_) => "z-empty",
        }
    }
}

/// Read and check `src` as a template of `kind`.
///
/// # Errors
/// Every problem found: `ZN-E495` markup, `ZN-E496` expressions, `ZN-E497` loops, `ZN-E498` blocks.
pub fn parse(src: &str, kind: Kind) -> Result<Template, Vec<Problem>> {
    let nodes = markup::parse(src).map_err(|p| vec![p])?;
    build(&nodes, kind)
}

/// Check read markup as a template of `kind`.
///
/// # Errors
/// As [`parse`].
pub fn build(nodes: &[markup::Node], kind: Kind) -> Result<Template, Vec<Problem>> {
    let mut b = Builder {
        kind,
        problems: Vec::new(),
        blocks: Vec::new(),
    };
    let (items, partial) = if kind == Kind::Shared {
        match partial_root(nodes) {
            Ok((head, el)) => (b.items(&el.children, &Place::root(), 0), Some(head)),
            Err(p) => return Err(vec![p]),
        }
    } else {
        (b.items(nodes, &Place::root(), 0), None)
    };
    if b.problems.is_empty() {
        Ok(Template { items, partial })
    } else {
        Err(b.problems)
    }
}

/// Read a patch operation's content (checked as shared, then against its target's kind).
pub(crate) fn content(nodes: &[markup::Node], problems: &mut Vec<Problem>) -> Vec<Item> {
    let mut b = Builder {
        kind: Kind::Shared,
        problems: Vec::new(),
        blocks: Vec::new(),
    };
    let items = b.items(nodes, &Place::root(), 0);
    problems.append(&mut b.problems);
    items
}

/// The one root element of a partial, `<z-partial of="<model>" public="true">`.
fn partial_root(nodes: &[markup::Node]) -> Result<(PartialHead, &Element), Problem> {
    let fix = "write a partial as one <z-partial of=\"<module>:<model>\"> element, with public=\"true\" to let other modules include it";
    let mut roots = nodes.iter().filter(|n| !n.is_blank());
    let (Some(markup::Node::Element(el)), None) = (roots.next(), roots.next()) else {
        return Err(Problem::new(
            Code::Markup,
            Pos::START,
            "a partial is not one <z-partial> element",
        )
        .fix(fix));
    };
    if el.name != "z-partial" {
        return Err(Problem::new(
            Code::Markup,
            el.pos,
            format!("a partial's root is <{}>, not <z-partial>", el.name),
        )
        .fix(fix));
    }
    let mut model = None;
    let mut public = false;
    for a in &el.attrs {
        match a.name.as_str() {
            "of" if is_model_id(&a.value) => model = Some(a.value.clone()),
            "of" => {
                return Err(Problem::new(
                    Code::Markup,
                    a.value_pos,
                    format!("of={:?} is not a model id", a.value),
                )
                .fix(fix));
            }
            "public" => public = flag(a)?,
            _ => return Err(not_allowed(a, "z-partial", "of, public")),
        }
    }
    let Some(model) = model else {
        return Err(Problem::new(Code::Markup, el.pos, "<z-partial> names no model").fix(fix));
    };
    Ok((PartialHead { model, public }, el))
}

/// `<module>:<name>`, both `snake_case`.
#[must_use]
pub fn is_model_id(s: &str) -> bool {
    s.split_once(':')
        .is_some_and(|(m, n)| expr::is_snake(m) && expr::is_snake(n))
}

fn flag(a: &Attr) -> Result<bool, Problem> {
    match a.value.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(Problem::new(
            Code::Markup,
            a.value_pos,
            format!("{}={:?} is not true or false", a.name, a.value),
        )
        .fix(format!("write {}=\"true\" or leave it out", a.name))),
    }
}

fn not_allowed(a: &Attr, element: &str, allowed: &str) -> Problem {
    Problem::new(
        Code::Markup,
        a.pos,
        format!("<{element}> takes no attribute {}", a.name),
    )
    .fix(if allowed.is_empty() {
        format!("<{element}> takes no attributes")
    } else {
        format!("<{element}> takes {allowed}")
    })
}

/// Where a node sits: what encloses it, for placement rules.
#[derive(Debug, Clone, Copy)]
struct Place {
    /// Loops around it in this file.
    loops: usize,
    /// Directly inside `<z-page>`.
    in_page: bool,
    /// At the root of the file.
    root: bool,
}

impl Place {
    const fn root() -> Self {
        Self {
            loops: 0,
            in_page: false,
            root: true,
        }
    }
}

struct Builder {
    kind: Kind,
    problems: Vec<Problem>,
    blocks: Vec<String>,
}

/// What a sibling before a node allows after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Before {
    Nothing,
    /// A `z-if` or `z-else-if` chain is open.
    Chain,
    /// A loop with a limit, waiting for its `z-more`.
    LimitedLoop,
    /// A loop without a limit, or a `z-more`: a `z-empty` may follow.
    Loop,
}

impl Builder {
    fn problem(&mut self, p: Problem) {
        self.problems.push(p);
    }

    fn items(&mut self, nodes: &[markup::Node], place: &Place, depth: usize) -> Vec<Item> {
        let mut out = Vec::new();
        let mut before = Before::Nothing;
        for node in nodes {
            match node {
                markup::Node::Text { text, pos } => {
                    if node.is_blank() {
                        // White space between siblings keeps a chain open.
                    } else {
                        if before == Before::LimitedLoop {
                            self.problem(more_missing(*pos));
                        }
                        before = Before::Nothing;
                    }
                    out.push(Item {
                        pos: *pos,
                        origin: 0,
                        cond: None,
                        each: None,
                        node: Node::Text(text.clone()),
                    });
                }
                markup::Node::Element(el) => {
                    if before == Before::LimitedLoop && el.name != "z-more" {
                        self.problem(more_missing(el.pos));
                    }
                    let item = self.element(el, place, depth, before);
                    before = match &item {
                        Some(i) if i.each.as_ref().is_some_and(|e| e.limit.is_some()) => {
                            Before::LimitedLoop
                        }
                        Some(i) if i.each.is_some() => Before::Loop,
                        Some(Item {
                            node: Node::More(_),
                            ..
                        }) => Before::Loop,
                        Some(Item {
                            cond: Some(Cond::If(_) | Cond::ElseIf(_)),
                            ..
                        }) => Before::Chain,
                        _ => Before::Nothing,
                    };
                    if let Some(item) = item {
                        out.push(item);
                    }
                }
            }
        }
        if before == Before::LimitedLoop
            && let Some(last) = out.iter().rev().find(|i| i.each.is_some())
        {
            self.problem(more_missing(last.pos));
        }
        out
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one arm per element kind of the allowlist"
    )]
    fn element(
        &mut self,
        el: &Element,
        place: &Place,
        depth: usize,
        before: Before,
    ) -> Option<Item> {
        let name = el.name.as_str();
        if let Some((_, why)) = FORBIDDEN.iter().find(|(f, _)| *f == name) {
            self.problem(
                Problem::new(Code::Markup, el.pos, format!("<{name}> is refused: {why}"))
                    .fix("remove it"),
            );
            return None;
        }
        if !self.kind.allows(name) {
            let list = match self.kind {
                Kind::Text => {
                    "z-block, z-field, z-rich, z-group, z-more and z-empty around plain text"
                        .to_owned()
                }
                _ => format!(
                    "the HTML elements {} and the z- elements",
                    HTML_ELEMENTS.join(", ")
                ),
            };
            let why = if name == "a" && self.kind == Kind::Report {
                ": a printed page has no links"
            } else {
                ""
            };
            self.problem(
                Problem::new(
                    Code::Markup,
                    el.pos,
                    format!(
                        "<{name}> is not an element of {}{why}",
                        self.kind.describe()
                    ),
                )
                .fix(format!("use {list}")),
            );
            return None;
        }
        let control = self.control(el, before);
        let (cond, each) = control?;
        let loops = place.loops + usize::from(each.is_some());
        if each.is_some() && loops > MAX_LOOP_DEPTH {
            self.problem(
                Problem::new(
                    Code::Loop,
                    el.pos,
                    format!("loops are nested more than {MAX_LOOP_DEPTH} deep"),
                )
                .fix("read the inner rows in the data step, or show them in a report of their own"),
            );
        }
        let inner = Place {
            loops,
            in_page: name == "z-page",
            root: false,
        };
        let node = match name {
            "z-block" => {
                let block = self.one_attr(el, "name", &[])?;
                if !expr::is_snake(&block.value) {
                    self.problem(
                        Problem::new(
                            Code::Block,
                            block.value_pos,
                            format!("block name {:?} is not snake_case", block.value),
                        )
                        .fix("name blocks in snake_case, e.g. terms"),
                    );
                } else if self.blocks.contains(&block.value) {
                    self.problem(
                        Problem::new(
                            Code::Block,
                            block.value_pos,
                            format!("block {:?} is named twice", block.value),
                        )
                        .fix("give every block its own name: patches find blocks by name"),
                    );
                } else {
                    self.blocks.push(block.value.clone());
                }
                Node::Block {
                    name: block.value.clone(),
                    children: self.items(&el.children, &inner, depth + 1),
                }
            }
            "z-field" => {
                self.empty(el);
                self.only(el, &["path", "value"]);
                match (el.attr("path"), el.attr("value")) {
                    (Some(p), None) => Node::Field(FieldValue::Path(self.path(p)?, p.value_pos)),
                    (None, Some(v)) => Node::Field(FieldValue::Value(self.expr(v)?)),
                    _ => {
                        self.problem(Problem::new(Code::Markup, el.pos, "<z-field> needs exactly one of path and value").fix("write <z-field path=\"total\"/> or <z-field value=\"money(total)\"/>"));
                        return None;
                    }
                }
            }
            "z-rich" => {
                self.empty(el);
                let p = self.one_attr(el, "path", &[])?;
                Node::Rich(self.path(p)?, p.value_pos)
            }
            "z-image" => self.image(el)?,
            "z-include" => {
                self.empty(el);
                self.only(el, &["partial", "of"]);
                let Some(partial) = el.attr("partial") else {
                    self.problem(
                        Problem::new(Code::Markup, el.pos, "<z-include> names no partial")
                            .fix("write <z-include partial=\"<module>:<name>\"/>"),
                    );
                    return None;
                };
                if !is_model_id(&partial.value) {
                    self.problem(
                        Problem::new(
                            Code::Loop,
                            partial.value_pos,
                            format!("partial={:?} is not <module>:<name>", partial.value),
                        )
                        .fix("name a partial as <module>:<name>, e.g. base:address"),
                    );
                    return None;
                }
                let of = match el.attr("of") {
                    Some(a) => Some((self.path(a)?, a.value_pos)),
                    None => None,
                };
                Node::Include {
                    partial: partial.value.clone(),
                    of,
                }
            }
            "z-group" => {
                self.only(el, &[]);
                Node::Group(self.items(&el.children, &inner, depth + 1))
            }
            "z-more" | "z-empty" => {
                self.only(el, &[]);
                let children = self.items(&el.children, &inner, depth + 1);
                if name == "z-more" {
                    if before != Before::LimitedLoop {
                        self.problem(
                            Problem::new(
                                Code::Loop,
                                el.pos,
                                "<z-more> follows no loop with z-limit",
                            )
                            .fix("put <z-more> right after the element with z-for and z-limit"),
                        );
                    }
                    Node::More(children)
                } else {
                    if !matches!(before, Before::Loop) {
                        self.problem(Problem::new(Code::Loop, el.pos, "<z-empty> follows no loop").fix("put <z-empty> right after the loop, after its <z-more> when it has one"));
                    }
                    Node::Empty(children)
                }
            }
            _ => self.html(el, place, &inner, depth)?,
        };
        Some(Item {
            pos: el.pos,
            origin: 0,
            cond,
            each,
            node,
        })
    }

    /// `z-if`, `z-else-if`, `z-else`, `z-for` and `z-limit`, where an element may carry them.
    fn control(&mut self, el: &Element, before: Before) -> Option<(Option<Cond>, Option<Each>)> {
        let name = el.name.as_str();
        let carries = !matches!(
            name,
            "z-more" | "z-empty" | "z-page" | "z-header" | "z-footer"
        );
        let mut cond = None;
        let mut each = None;
        let mut limit = None;
        let mut ok = true;
        for a in &el.attrs {
            let is_control = matches!(
                a.name.as_str(),
                "z-if" | "z-else-if" | "z-else" | "z-for" | "z-limit"
            );
            if !is_control {
                continue;
            }
            if !carries {
                self.problem(Problem::new(Code::Markup, a.pos, format!("<{name}> takes no {}", a.name)).fix("put the condition or loop on an element inside it, or around it in a <z-group>"));
                ok = false;
                continue;
            }
            match a.name.as_str() {
                "z-if" | "z-else-if" => {
                    if cond.is_some() {
                        self.problem(
                            Problem::new(Code::Markup, a.pos, "an element carries two conditions")
                                .fix("give each element one of z-if, z-else-if and z-else"),
                        );
                        ok = false;
                    }
                    let e = self.expr(a)?;
                    cond = Some(if a.name == "z-if" {
                        Cond::If(e)
                    } else {
                        Cond::ElseIf(e)
                    });
                }
                "z-else" => {
                    if cond.is_some() {
                        self.problem(
                            Problem::new(Code::Markup, a.pos, "an element carries two conditions")
                                .fix("give each element one of z-if, z-else-if and z-else"),
                        );
                        ok = false;
                    }
                    if !a.value.is_empty() && a.value != "true" {
                        self.problem(
                            Problem::new(Code::Markup, a.value_pos, "z-else takes no condition")
                                .fix("write z-else=\"\", or z-else-if=\"...\" for a condition"),
                        );
                        ok = false;
                    }
                    cond = Some(Cond::Else);
                }
                "z-for" => each = Some(self.each(a)?),
                _ => limit = Some(self.limit(a)?),
            }
        }
        if matches!(cond, Some(Cond::ElseIf(_) | Cond::Else)) && before != Before::Chain {
            self.problem(
                Problem::new(Code::Markup, el.pos, "z-else-if or z-else follows no z-if")
                    .fix("put it on the element right after the one with z-if or z-else-if"),
            );
            ok = false;
        }
        if cond.is_some() && each.is_some() {
            self.problem(
                Problem::new(
                    Code::Markup,
                    el.pos,
                    "an element carries both a condition and a loop",
                )
                .fix("wrap the loop in <z-group z-if=\"...\">, so which runs first is plain"),
            );
            ok = false;
        }
        match (&mut each, limit) {
            (Some(e), l) => e.limit = l,
            (None, Some(_)) => {
                self.problem(
                    Problem::new(Code::Loop, el.pos, "z-limit without z-for")
                        .fix("put z-limit on the element with z-for"),
                );
                ok = false;
            }
            (None, None) => {}
        }
        if let Some(e) = &each
            && e.limit.is_none()
            && self.kind.limits_loops()
        {
            self.problem(Problem::new(Code::Loop, el.pos, "a loop in mail has no z-limit").fix(format!(
                "write z-limit=\"<n>\" (at most {MAX_LOOP_LIMIT}) and a <z-more> after it with a link to the rest: a mail cannot page"
            )));
            ok = false;
        }
        ok.then_some((cond, each))
    }

    fn each(&mut self, a: &Attr) -> Option<Each> {
        let fix = "write z-for=\"<name> in <relation>\", e.g. z-for=\"line in lines\"";
        let mut words = a.value.split_whitespace();
        let (Some(var), Some("in"), Some(source), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            self.problem(
                Problem::new(
                    Code::Expr,
                    a.value_pos,
                    format!("z-for={:?} is not <name> in <path>", a.value),
                )
                .fix(fix),
            );
            return None;
        };
        if !expr::is_snake(var) {
            self.problem(
                Problem::new(
                    Code::Expr,
                    a.value_pos,
                    format!("{var:?} is not a loop variable name"),
                )
                .fix(fix),
            );
            return None;
        }
        let source_pos = a.value_pos;
        let source = match expr::parse_path(source, source_pos) {
            Ok(s) => s,
            Err(p) => {
                self.problem(p);
                return None;
            }
        };
        Some(Each {
            var: var.to_owned(),
            source,
            source_pos,
            limit: None,
        })
    }

    fn limit(&mut self, a: &Attr) -> Option<u32> {
        let n = a
            .value
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_LOOP_LIMIT).contains(n) && !a.value.starts_with('0'));
        if n.is_none() {
            self.problem(
                Problem::new(
                    Code::Loop,
                    a.value_pos,
                    format!(
                        "z-limit={:?} is not a number from 1 to {MAX_LOOP_LIMIT}",
                        a.value
                    ),
                )
                .fix(format!("write a number of rows, at most {MAX_LOOP_LIMIT}")),
            );
        }
        n
    }

    fn expr(&mut self, a: &Attr) -> Option<Expr> {
        match expr::parse(&a.value, a.value_pos) {
            Ok(e) => Some(e),
            Err(p) => {
                self.problem(p);
                None
            }
        }
    }

    fn path(&mut self, a: &Attr) -> Option<Vec<String>> {
        match expr::parse_path(&a.value, a.value_pos) {
            Ok(p) => Some(p),
            Err(p) => {
                self.problem(p);
                None
            }
        }
    }

    /// No content inside an element that holds none.
    fn empty(&mut self, el: &Element) {
        if el.children.iter().any(|c| !c.is_blank()) {
            self.problem(
                Problem::new(Code::Markup, el.pos, format!("<{}> holds content", el.name))
                    .fix(format!("self-close it: <{} ... />", el.name)),
            );
        }
    }

    /// Attributes other than the control ones are among `allowed`.
    fn only(&mut self, el: &Element, allowed: &[&str]) {
        for a in &el.attrs {
            if !is_control(&a.name) && !allowed.contains(&a.name.as_str()) {
                let p = refusal(a, &el.name)
                    .unwrap_or_else(|| not_allowed(a, &el.name, &allowed.join(", ")));
                self.problem(p);
            }
        }
    }

    /// The one attribute `name` (required), and nothing else but `also`.
    fn one_attr<'e>(&mut self, el: &'e Element, name: &str, also: &[&str]) -> Option<&'e Attr> {
        let mut allowed = vec![name];
        allowed.extend_from_slice(also);
        self.only(el, &allowed);
        let found = el.attr(name);
        if found.is_none() {
            self.problem(
                Problem::new(Code::Markup, el.pos, format!("<{}> needs {name}", el.name))
                    .fix(format!("write <{} {name}=\"...\">", el.name)),
            );
        }
        found
    }

    fn image(&mut self, el: &Element) -> Option<Node> {
        self.empty(el);
        self.only(
            el,
            &["path", "asset", "brand", "width", "height", "alt", ":alt"],
        );
        let fix = "give exactly one of path=\"<file field>\", asset=\"<file of assets/>\" and brand=\"logo\"";
        let sources: Vec<&Attr> = el
            .attrs
            .iter()
            .filter(|a| matches!(a.name.as_str(), "path" | "asset" | "brand"))
            .collect();
        let [source] = sources.as_slice() else {
            self.problem(
                Problem::new(Code::Markup, el.pos, "<z-image> needs exactly one source").fix(fix),
            );
            return None;
        };
        let source = match source.name.as_str() {
            "path" => ImageSource::Path(self.path(source)?, source.value_pos),
            "brand" if source.value == "logo" => ImageSource::BrandLogo,
            "brand" => {
                self.problem(
                    Problem::new(
                        Code::Markup,
                        source.value_pos,
                        format!("brand={:?} is no brand image", source.value),
                    )
                    .fix("write brand=\"logo\""),
                );
                return None;
            }
            _ => {
                if self.kind != Kind::Report {
                    self.problem(
                        Problem::new(
                            Code::Markup,
                            source.pos,
                            format!(
                                "asset is a report's own file, and this is {}",
                                self.kind.describe()
                            ),
                        )
                        .fix("use a file field (path) or the brand logo"),
                    );
                    return None;
                }
                if !is_asset_name(&source.value) {
                    self.problem(Problem::new(Code::Markup, source.value_pos, format!("asset={:?} is not a file name of assets/", source.value)).fix("name a .png, .jpg, .jpeg or .svg file of the report's assets/ folder, without a path"));
                    return None;
                }
                ImageSource::Asset(source.value.clone())
            }
        };
        for a in &el.attrs {
            if matches!(a.name.as_str(), "width" | "height") && !in_range(&a.value, 1, 10_000) {
                self.problem(
                    Problem::new(
                        Code::Markup,
                        a.value_pos,
                        format!(
                            "{}={:?} is not a number of pixels from 1 to 10000",
                            a.name, a.value
                        ),
                    )
                    .fix("write a whole number of pixels"),
                );
            }
        }
        let alt = match el.attr(":alt") {
            Some(a) if el.attr("alt").is_some() => {
                self.problem(
                    Problem::new(
                        Code::Markup,
                        a.pos,
                        "alt is given twice, static and dynamic",
                    )
                    .fix("keep one of alt and :alt"),
                );
                None
            }
            Some(a) => Some(Dynamic {
                name: "alt",
                expr: self.expr(a)?,
            }),
            None => None,
        };
        Some(Node::Image { source, alt })
    }

    /// An HTML element or a report page element.
    #[allow(
        clippy::too_many_lines,
        reason = "placement, then each attribute, then the children"
    )]
    fn html(&mut self, el: &Element, place: &Place, inner: &Place, depth: usize) -> Option<Node> {
        let name = static_name(&el.name)?;
        let page = REPORT_ELEMENTS.contains(&name);
        match name {
            "z-page" if self.kind == Kind::Shared => {
                self.problem(
                    Problem::new(
                        Code::Markup,
                        el.pos,
                        "a partial or a patch holds no <z-page>",
                    )
                    .fix("put pages in the report layout itself"),
                );
            }
            "z-page" if !place.root => {
                self.problem(
                    Problem::new(Code::Markup, el.pos, "<z-page> sits inside another element")
                        .fix("put <z-page> at the root of the report layout"),
                );
            }
            "z-header" | "z-footer" if !place.in_page => {
                self.problem(
                    Problem::new(
                        Code::Markup,
                        el.pos,
                        format!("<{name}> is not directly inside <z-page>"),
                    )
                    .fix(format!("put <{name}> directly inside <z-page>")),
                );
            }
            _ => {}
        }
        if name == "z-page" {
            for twice in ["z-header", "z-footer"] {
                let n = el
                    .children
                    .iter()
                    .filter(|c| matches!(c, markup::Node::Element(e) if e.name == twice))
                    .count();
                if n > 1 {
                    self.problem(
                        Problem::new(
                            Code::Markup,
                            el.pos,
                            format!("<z-page> holds {n} <{twice}> elements"),
                        )
                        .fix(format!("keep one <{twice}> per page")),
                    );
                }
            }
        }
        let void = matches!(name, "br" | "hr" | "z-break" | "z-page-number" | "z-spacer");
        if void {
            self.empty(el);
        }
        let mut attrs = Vec::new();
        let mut dynamic = Vec::new();
        for a in &el.attrs {
            if is_control(&a.name) {
                continue;
            }
            if let Some(d) = a.name.strip_prefix(':') {
                let allowed = if page {
                    None
                } else {
                    match d {
                        "href" if name == "a" => Some("href"),
                        "title" => Some("title"),
                        _ => None,
                    }
                };
                let Some(dn) = allowed else {
                    let p = Problem::new(
                        Code::Markup,
                        a.pos,
                        format!("<{name}> takes no dynamic {}", a.name),
                    )
                    .fix("only :href on <a> and :title on HTML elements take expressions");
                    self.problem(p);
                    continue;
                };
                if el.attr(dn).is_some() {
                    self.problem(
                        Problem::new(
                            Code::Markup,
                            a.pos,
                            format!("{dn} is given twice, static and dynamic"),
                        )
                        .fix(format!("keep one of {dn} and :{dn}")),
                    );
                    continue;
                }
                if let Some(e) = self.expr(a) {
                    dynamic.push(Dynamic { name: dn, expr: e });
                }
                continue;
            }
            match self.attribute(name, a) {
                Ok(Some(n)) => attrs.push((n, a.value.clone())),
                Ok(None) => {}
                Err(p) => self.problem(p),
            }
        }
        let children = if void {
            Vec::new()
        } else {
            self.items(&el.children, inner, depth + 1)
        };
        Some(Node::Element {
            name,
            attrs,
            dynamic,
            children,
        })
    }

    /// A static attribute of an HTML or page element, its value checked.
    fn attribute(&self, element: &'static str, a: &Attr) -> Result<Option<&'static str>, Problem> {
        if let Some(p) = refusal(a, element) {
            return Err(p);
        }
        let page_attrs: &[&'static str] = match element {
            "z-page" => &["size", "orientation", "margin"],
            "z-page-number" => &["total"],
            "z-columns" => &["count"],
            "z-spacer" => &["height"],
            _ if REPORT_ELEMENTS.contains(&element) => &[],
            _ => &HTML_ATTRIBUTES,
        };
        let Some(&name) = page_attrs.iter().find(|n| **n == a.name) else {
            return Err(not_allowed(a, element, &page_attrs.join(", ")));
        };
        let v = a.value.as_str();
        let at = a.value_pos;
        let fail = |why: &str, fix: &str| {
            Err(Problem::new(
                Code::Markup,
                at,
                format!("{name}={v:?} on <{element}>: {why}"),
            )
            .fix(fix.to_owned()))
        };
        let ok = match name {
            "href" if element != "a" => {
                return Err(not_allowed(
                    a,
                    element,
                    "the HTML attributes; href only on <a>",
                ));
            }
            "href" => {
                return match url::static_href(v) {
                    Ok(()) => Ok(Some(name)),
                    Err(why) => fail(
                        &why,
                        "link with https, http, mailto, tel or cid, written in full",
                    ),
                };
            }
            "class" => {
                let names: Vec<&str> = v.split_whitespace().collect();
                if names.is_empty() || !names.iter().all(|c| is_class(c)) {
                    return fail(
                        "not a list of class names",
                        "write lower case class names separated by spaces",
                    );
                }
                if self.kind == Kind::Report
                    && let Some(c) = names.iter().find(|c| !REPORT_CLASSES.contains(c))
                {
                    return fail(
                        &format!("{c:?} is not a class of the brand theme"),
                        &format!("use one of {}", REPORT_CLASSES.join(", ")),
                    );
                }
                true
            }
            "id" => is_class(v),
            "title" | "alt" => true,
            "lang" => is_lang(v),
            "dir" => matches!(v, "ltr" | "rtl" | "auto"),
            "colspan" | "rowspan" => in_range(v, 1, 1000),
            "align" => matches!(v, "left" | "center" | "right" | "justify"),
            "valign" => matches!(v, "top" | "middle" | "bottom" | "baseline"),
            "width" | "height" if element == "z-spacer" => in_range(v, 1, 500),
            "width" | "height" => in_range(v.strip_suffix('%').unwrap_or(v), 1, 10_000),
            "size" => matches!(v, "a4" | "a5" | "letter" | "legal"),
            "orientation" => matches!(v, "portrait" | "landscape"),
            "margin" => v == "0" || in_range(v, 1, 100),
            "total" => matches!(v, "true" | "false"),
            "count" => in_range(v, 2, 4),
            _ => false,
        };
        if ok {
            Ok(Some(name))
        } else {
            fail("not a value it takes", &value_fix(name))
        }
    }
}

fn value_fix(name: &str) -> String {
    match name {
        "id" => "write a lower case name".to_owned(),
        "lang" => "write a language tag, e.g. en or pt-BR".to_owned(),
        "dir" => "write ltr, rtl or auto".to_owned(),
        "colspan" | "rowspan" => "write a number from 1 to 1000".to_owned(),
        "align" => "write left, center, right or justify".to_owned(),
        "valign" => "write top, middle, bottom or baseline".to_owned(),
        "width" | "height" => "write a whole number of pixels or a percentage (millimetres on <z-spacer>, at most 500)".to_owned(),
        "size" => "write a4, a5, letter or legal".to_owned(),
        "orientation" => "write portrait or landscape".to_owned(),
        "margin" => "write millimetres from 0 to 100".to_owned(),
        "total" => "write true or false".to_owned(),
        "count" => "write 2, 3 or 4 columns".to_owned(),
        _ => "see the template language in the docs".to_owned(),
    }
}

/// The refusal of an attribute no element may carry, with its reason.
fn refusal(a: &Attr, element: &str) -> Option<Problem> {
    let why = if a.name == "style" {
        "a style attribute is refused: styles come from the stylesheet or the brand theme"
    } else if a.name.starts_with("on") {
        "event attributes are refused: templates run no script"
    } else if a.name == "src" {
        "a static src is refused: images go through <z-image>"
    } else {
        return None;
    };
    Some(
        Problem::new(
            Code::Markup,
            a.pos,
            format!("{} on <{element}>: {why}", a.name),
        )
        .fix("remove it"),
    )
}

fn is_control(name: &str) -> bool {
    matches!(name, "z-if" | "z-else-if" | "z-else" | "z-for" | "z-limit")
}

fn static_name(name: &str) -> Option<&'static str> {
    HTML_ELEMENTS
        .iter()
        .chain(REPORT_ELEMENTS.iter())
        .find(|n| **n == name)
        .copied()
}

fn more_missing(pos: Pos) -> Problem {
    Problem::new(Code::Loop, pos, "a loop with z-limit is not followed by <z-more>")
        .fix("write <z-more> right after it, saying how many rows were left out (more.count) and where to see them: nothing is cut silently")
}

/// `[a-z][a-z0-9_-]*`.
fn is_class(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// `[a-z]{2,3}(-[A-Za-z0-9]{1,8})*`.
fn is_lang(s: &str) -> bool {
    let mut parts = s.split('-');
    parts
        .next()
        .is_some_and(|p| (2..=3).contains(&p.len()) && p.chars().all(|c| c.is_ascii_lowercase()))
        && parts.all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// A whole number from `lo` to `hi`, written without a leading zero.
fn in_range(s: &str, lo: u32, hi: u32) -> bool {
    !s.starts_with('0') && s.parse::<u32>().is_ok_and(|n| (lo..=hi).contains(&n))
}

/// A file name of a report's `assets/`: `[a-z0-9][a-z0-9_-]*` and `.png`, `.jpg`, `.jpeg` or `.svg`.
#[must_use]
pub fn is_asset_name(s: &str) -> bool {
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    matches!(ext, "png" | "jpg" | "jpeg" | "svg")
        && stem
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && stem
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests;
