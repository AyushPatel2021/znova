//! The element policy of one element (docs/decisions.md 4.4 part 5): what a view's markup may hold,
//! from `packages/sdk/src/view-policy.json`, the same file the build reads. Checked by `zn check` on
//! every element of every view, on every element a patch adds and on the keys a `set` writes.
//!
//! Each attribute and each directive gets at most one problem, so a refused key is never reported
//! twice. In order:
//!
//! - the rule 3 forms the build refuses with `ZN-E519` too (4.2 part 11.1, 4.4 part 8): a plain
//!   attribute named with a binding's prefix, a static `style` or `on*` attribute, an `innerHTML` or
//!   `outerHTML` key, `v-html`, `v-pre`, a `v-bind` with no argument or of an `on` key;
//! - the per-file bounds of a value (`MAX_VIEW_ATTR_BYTES`) and of an element (`MAX_VIEW_ATTRS`),
//!   with the code of the file holding it (`ZN-E519` a view, `ZN-E535` a patch);
//! - an explicit id (`ZN-E533`): static, `[a-z][a-z0-9_]*`, at most `MAX_VIEW_ID_BYTES`;
//! - the element, the attributes, the URLs, the directives with their arguments, modifiers and
//!   expressions, and one form per key (`ZN-E530`);
//! - a component's props: a prop it does not take, a required one missing (`ZN-E531`); a reference
//!   prop (a field, widget, action, roles, a view) must be static, so `zn check` can judge it
//!   (`ZN-E532`).

use std::borrow::Cow;

use zn_template::url::{Mode, static_url};

use crate::check::code;
use crate::manifest::{
    Arity, Directive, DirectivePolicy, Element, MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS,
    MAX_VIEW_ID_BYTES, ViewPolicy,
};
use crate::view_components::{Component, Components, PropKind};

/// One problem of an element, its pointer relative to the element's (`""` the element itself,
/// `/attributes/<name>`, `/directives/<k>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub at: String,
    pub message: String,
    pub fix: String,
}

/// What is checked: a whole element of a file, or the keys a `set` writes onto an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// An element as a file holds it: its tag, keys, required props and explicit id.
    Element,
    /// The keys of a `set` onto an element of the tag given: the keys alone (the `set` keys a patch
    /// may not write are `ZN-E535`, judged by the patch check).
    Keys,
}

/// The policy with what it needs to judge one element.
#[derive(Debug, Clone, Copy)]
pub struct Policy<'a> {
    pub rules: &'a ViewPolicy,
    pub components: &'a Components,
    /// The code of a per-file bound: `ZN-E519` in a view, `ZN-E535` in a patch.
    pub bound: &'static str,
}

/// What an element is.
#[derive(Clone, Copy)]
enum What<'a> {
    Html(&'a [String]),
    Component(&'a Component),
    Template,
}

/// Directives a `<template>` carries.
const TEMPLATE_DIRECTIVES: [&str; 5] = ["if", "else-if", "else", "for", "slot"];

/// Keys that name markup, compared lowercase without `-`.
const MARKUP_KEYS: [&str; 2] = ["innerhtml", "outerhtml"];

impl<'a> Policy<'a> {
    /// Every problem of `element` (its children are the caller's to walk).
    #[must_use]
    pub fn element(&self, element: &Element, scope: Scope) -> Vec<Problem> {
        let what = match self.what(&element.tag) {
            Ok(what) => what,
            Err(problem) => return vec![problem],
        };
        let mut problems = Vec::new();
        if scope == Scope::Element
            && element.attributes.len() + element.directives.len() > MAX_VIEW_ATTRS
        {
            problems.push(problem(
                self.bound,
                String::new(),
                format!(
                    "<{}> holds {} attributes and directives, more than {MAX_VIEW_ATTRS}",
                    element.tag,
                    element.attributes.len() + element.directives.len()
                ),
                "move the values into the view's script, or split the element",
            ));
        }
        // Each problem's pointer is written only when there is one: most elements have none.
        for (name, value) in &element.attributes {
            if let Some(mut p) = self.attribute(what, &element.tag, name, value, scope) {
                p.at = format!("/attributes/{}", escape(name));
                problems.push(p);
            }
        }
        for (k, d) in element.directives.iter().enumerate() {
            if let Some(mut p) = self.directive(what, &element.tag, d, scope) {
                p.at = format!("/directives/{k}");
                problems.push(p);
            }
        }
        if scope == Scope::Element
            && matches!(what, What::Template)
            && !element
                .directives
                .iter()
                .any(|d| TEMPLATE_DIRECTIVES.contains(&d.name.as_str()))
        {
            problems.push(problem(
                code::VIEW_POLICY,
                String::new(),
                "a <template> without v-if, v-else-if, v-else, v-for or v-slot".to_owned(),
                "give the <template> one of v-if, v-else-if, v-else, v-for or v-slot, or write its children without it",
            ));
        }
        Self::one_form(element, &mut problems);
        if scope == Scope::Element
            && let What::Component(c) = what
        {
            for p in c.props.iter().filter(|p| p.required) {
                if !holds_key(element, &p.name) {
                    problems.push(problem(
                        code::VIEW_COMPONENT,
                        String::new(),
                        format!("<{}> needs {}", c.name, p.name),
                        format!("write {}=\"...\" on the <{}>", p.name, c.name),
                    ));
                }
            }
        }
        problems
    }

    /// Whether `tag` is an HTML element of the allowlist, a component or `<template>`.
    fn what(&self, tag: &str) -> Result<What<'a>, Problem> {
        let rules = self.rules;
        if tag == "template" {
            return Ok(What::Template);
        }
        if !rules.grammars.tag.matches(tag) {
            return Err(problem(
                code::VIEW_POLICY,
                String::new(),
                format!("the tag <{tag}> is not lowercase kebab-case"),
                "write the tag in lowercase, a component by its kebab-case name (<action-button>)",
            ));
        }
        if rules.refused_tags.iter().any(|t| t == tag) {
            return Err(problem(
                code::VIEW_POLICY,
                String::new(),
                format!("the element <{tag}> is refused in a view"),
                "use the framework's components, or an HTML element of layout and text",
            ));
        }
        if let Some(own) = rules.html.get(tag) {
            return Ok(What::Html(own));
        }
        if let Some(c) = self.components.get(tag) {
            return Ok(What::Component(c));
        }
        let components: Vec<&str> = self
            .components
            .components()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        Err(problem(
            code::VIEW_COMPONENT,
            String::new(),
            format!("no component or allowed element <{tag}>"),
            format!(
                "use a component ({}) or an HTML element of layout and text",
                components.join(", ")
            ),
        ))
    }

    /// The problem of one static attribute, when it has one.
    fn attribute(
        &self,
        what: What<'_>,
        tag: &str,
        name: &str,
        value: &str,
        scope: Scope,
    ) -> Option<Problem> {
        // The caller writes the pointer.
        let at = String::new();
        if let Some((message, fix)) = static_form(name) {
            return Some(problem(code::VIEW, at, message, fix));
        }
        if value.len() > MAX_VIEW_ATTR_BYTES {
            return Some(problem(
                self.bound,
                at,
                format!(
                    "{name} holds {} bytes, more than {MAX_VIEW_ATTR_BYTES}",
                    value.len()
                ),
                "move the value into the view's script",
            ));
        }
        if name == "id" {
            if scope == Scope::Keys {
                return None;
            }
            return self
                .explicit_id(value)
                .map(|(message, fix)| problem(code::VIEW_ID, at, message, fix.to_owned()));
        }
        if let Some(p) = self.refused(name, &at) {
            return Some(p);
        }
        if let Err(p) = self.allows(what, tag, name, false, &at) {
            return Some(p);
        }
        let url = self.rules.url_attributes.iter().any(|u| u == name)
            || prop_kind(what, name) == Some(PropKind::Url);
        if url && let Err(why) = static_url(value, Mode::App) {
            return Some(problem(
                code::VIEW_POLICY,
                at,
                format!("{name} {value:?} is refused: {why}"),
                "link within the app (a relative path) or to https, http, mailto or tel",
            ));
        }
        None
    }

    /// The problem of one directive, when it has one.
    fn directive(&self, what: What<'_>, tag: &str, d: &Directive, scope: Scope) -> Option<Problem> {
        // The caller writes the pointer.
        let at = String::new();
        let shown = shown(d);
        if let Some((message, fix)) = directive_form(d, &shown) {
            return Some(problem(code::VIEW, at, message, fix));
        }
        if let Some(e) = d.expression.as_deref()
            && e.len() > MAX_VIEW_ATTR_BYTES
        {
            return Some(problem(
                self.bound,
                at,
                format!(
                    "{shown} holds an expression of {} bytes, more than {MAX_VIEW_ATTR_BYTES}",
                    e.len()
                ),
                "move the expression into the view's script",
            ));
        }
        let refuse = |message: String, fix: &str| {
            Some(problem(
                code::VIEW_POLICY,
                at.clone(),
                message,
                fix.to_owned(),
            ))
        };
        let Some(rule) = self.rules.directives.get(&d.name) else {
            let known: Vec<String> = self
                .rules
                .directives
                .keys()
                .map(|n| format!("v-{n}"))
                .collect();
            return refuse(
                format!("v-{} is not a directive a view may use", d.name),
                &format!("use one of: {}", known.join(", ")),
            );
        };
        if matches!(what, What::Template)
            && !TEMPLATE_DIRECTIVES.contains(&d.name.as_str())
            && !(d.name == "bind" && d.argument.as_deref() == Some("key"))
        {
            return refuse(
                format!("{shown} on a <template>"),
                "a <template> carries v-if, v-else-if, v-else, v-for, v-slot and :key only",
            );
        }
        if let Some(p) = self.parts(rule, d, &shown, &at) {
            return Some(p);
        }
        self.uses(what, tag, d, &shown, &at, scope)
    }

    /// A directive's argument, modifiers and expression against its rule.
    fn parts(
        &self,
        rule: &DirectivePolicy,
        d: &Directive,
        shown: &str,
        at: &str,
    ) -> Option<Problem> {
        let refuse = |message: String, fix: &str| {
            Some(problem(
                code::VIEW_POLICY,
                at.to_owned(),
                message,
                fix.to_owned(),
            ))
        };
        match (rule.argument, d.argument.as_deref()) {
            (Arity::None, Some(_)) => {
                return refuse(
                    format!("{shown} takes no argument"),
                    "write it without an argument",
                );
            }
            (Arity::Required, None) => {
                return refuse(
                    format!("{shown} with no argument"),
                    "name what it binds or listens to, e.g. @click or :label",
                );
            }
            _ => {}
        }
        if let Some(argument) = d.argument.as_deref() {
            let grammars = &self.rules.grammars;
            let grammar = if d.name == "on" {
                &grammars.event
            } else {
                &grammars.argument
            };
            if !grammar.matches(argument) {
                return refuse(
                    format!(
                        "the argument {argument:?} of {shown} is not a name ({})",
                        grammar.pattern()
                    ),
                    "write a static name in lowercase or camelCase, e.g. :label or @update:model-value",
                );
            }
        }
        if let Some(m) = d.modifiers.iter().find(|m| !rule.modifiers.contains(m)) {
            let allowed = if rule.modifiers.is_empty() {
                "none".to_owned()
            } else {
                rule.modifiers.join(", ")
            };
            return refuse(
                format!("the modifier .{m} on {shown}"),
                &format!("v-{} takes these modifiers: {allowed}", d.name),
            );
        }
        let blank = d.expression.as_deref().is_none_or(is_blank);
        match rule.expression {
            Arity::None if d.expression.is_some() => {
                return refuse(
                    format!("{shown} takes no expression"),
                    "write it without a value",
                );
            }
            Arity::Required if blank => {
                return refuse(
                    format!("{shown} has no expression"),
                    "give it an expression",
                );
            }
            _ => {}
        }
        None
    }

    /// What a directive does on this element: a binding's key, `v-slot` and `v-model` where they
    /// apply.
    fn uses(
        &self,
        what: What<'_>,
        tag: &str,
        d: &Directive,
        shown: &str,
        at: &str,
        scope: Scope,
    ) -> Option<Problem> {
        let refuse = |message: String, fix: &str| {
            Some(problem(
                code::VIEW_POLICY,
                at.to_owned(),
                message,
                fix.to_owned(),
            ))
        };
        match d.name.as_str() {
            "bind" => {
                let argument = d.argument.as_deref().unwrap_or_default();
                if argument == "id" {
                    if scope == Scope::Keys {
                        return None;
                    }
                    return Some(problem(
                        code::VIEW_ID,
                        at.to_owned(),
                        "a bound id: an element's id is its address in the tree".to_owned(),
                        "write the id as a static id=\"...\"".to_owned(),
                    ));
                }
                if let Some(p) = self.refused(argument, at) {
                    return Some(p);
                }
                if let Err(p) = self.allows(what, tag, argument, true, at) {
                    return Some(p);
                }
                bound_reference(what, argument, shown, at)
            }
            "slot" | "model" if matches!(what, What::Html(_)) => refuse(
                format!("{shown} on the HTML element <{tag}>"),
                "use it on a component (v-slot also on a <template> inside one)",
            ),
            "model" if matches!(what, What::Template) => refuse(
                format!("{shown} on a <template>"),
                "use v-model on a component",
            ),
            // `v-model:name` binds the prop it names, as `:name` does.
            "model" if !crate::mutant("model-allowed") => {
                bound_reference(what, d.argument.as_deref()?, shown, at)
            }
            _ => None,
        }
    }

    /// An explicit id's problem: `[a-z][a-z0-9_]*`, at most `MAX_VIEW_ID_BYTES`.
    fn explicit_id(&self, id: &str) -> Option<(String, &'static str)> {
        if id.len() > MAX_VIEW_ID_BYTES {
            return Some((
                format!(
                    "the id {id:?} has {} bytes, more than {MAX_VIEW_ID_BYTES}",
                    id.len()
                ),
                "shorten the id",
            ));
        }
        if !self.rules.grammars.id.matches(id) {
            return Some((
                format!(
                    "the id {id:?} is not snake_case ({})",
                    self.rules.grammars.id.pattern()
                ),
                "write the id in snake_case, e.g. id=\"main\"",
            ));
        }
        None
    }

    /// A key the policy refuses on every element.
    fn refused(&self, name: &str, at: &str) -> Option<Problem> {
        self.rules
            .refused_attributes
            .iter()
            .any(|r| r.eq_ignore_ascii_case(name))
            .then(|| {
                problem(
                    code::VIEW_POLICY,
                    at.to_owned(),
                    format!("{name} is refused in a view"),
                    "style with classes and tokens, show content with a field or a component, and link with href",
                )
            })
    }

    /// Whether an element of `what` takes the key `name`, static or `bound`.
    fn allows(
        &self,
        what: What<'_>,
        tag: &str,
        name: &str,
        bound: bool,
        at: &str,
    ) -> Result<(), Problem> {
        let rules = self.rules;
        // A <template> renders no element: a global attribute on it would be lost.
        if matches!(what, What::Template) {
            if name == "key" {
                return Ok(());
            }
            return Err(problem(
                code::VIEW_POLICY,
                at.to_owned(),
                format!("a <template> takes no attribute {name}"),
                "put the attribute on an element inside the <template>",
            ));
        }
        if rules.global.iter().any(|g| g == name) {
            return Ok(());
        }
        if let Some(prefix) = rules
            .global_prefixes
            .iter()
            .find(|p| name.starts_with(p.as_str()))
        {
            let suffix = &name[prefix.len()..];
            if rules.grammars.suffix.matches(suffix) {
                return Ok(());
            }
            return Err(problem(
                code::VIEW_POLICY,
                at.to_owned(),
                format!(
                    "{name}: the part after {prefix} is not a name ({})",
                    rules.grammars.suffix.pattern()
                ),
                format!("write {prefix}<name> in lowercase kebab-case"),
            ));
        }
        match what {
            What::Html(own) => {
                if own.iter().any(|a| a == name)
                    || (bound && rules.text_bindings.iter().any(|t| t == name))
                {
                    return Ok(());
                }
                let mut takes: Vec<&str> = rules.global.iter().map(String::as_str).collect();
                takes.extend(own.iter().map(String::as_str));
                Err(problem(
                    code::VIEW_POLICY,
                    at.to_owned(),
                    format!("<{tag}> takes no attribute {name}"),
                    format!("use one of: {}, aria-* or data-*", takes.join(", ")),
                ))
            }
            What::Component(c) => {
                if c.prop(&hyphenated(name)).is_some() {
                    return Ok(());
                }
                let props: Vec<&str> = c.props.iter().map(|p| p.name.as_str()).collect();
                Err(problem(
                    code::VIEW_COMPONENT,
                    at.to_owned(),
                    format!("<{tag}> takes no prop {name}"),
                    format!(
                        "use one of its props ({}) or a global attribute",
                        if props.is_empty() {
                            "none".to_owned()
                        } else {
                            props.join(", ")
                        }
                    ),
                ))
            }
            What::Template => Ok(()),
        }
    }

    /// Two keys of one element equal after Vue's normalising (camelCase and kebab-case name one
    /// prop), or a static attribute beside a binding of the same key, except `class`.
    fn one_form(element: &Element, problems: &mut Vec<Problem>) {
        // Each key with whether it is bound and where it is written: an attribute's name or a
        // directive's index; the pointer is written only for a clash.
        let mut seen: Vec<(Cow<'_, str>, bool)> = Vec::new();
        let attributes = element
            .attributes
            .keys()
            .map(|name| (hyphenated(name), false, Ok(name.as_str())));
        let directives = element
            .directives
            .iter()
            .enumerate()
            .map(|(k, d)| (Cow::Owned(directive_key(d)), d.name == "bind", Err(k)));
        for (key, bound, written) in attributes.chain(directives).collect::<Vec<_>>() {
            let clash = seen
                .iter()
                .any(|(k, b)| *k == key && !(key == "class" && *b != bound));
            if !clash {
                seen.push((key, bound));
                continue;
            }
            let at = match written {
                Ok(name) => format!("/attributes/{}", escape(name)),
                Err(k) => format!("/directives/{k}"),
            };
            if !problems.iter().any(|p| p.at == at) {
                problems.push(problem(
                    code::VIEW_POLICY,
                    at,
                    format!("{key} is written twice on <{}>", element.tag),
                    "write each key once, static or bound",
                ));
            }
        }
    }
}

/// Vue's `hyphenate`: an uppercase letter after a word character becomes `-` and its lowercase.
#[must_use]
pub fn hyphenate(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_ascii_uppercase() && previous.is_some_and(|p| p.is_ascii_alphanumeric() || p == '_')
        {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
        previous = Some(c);
    }
    out
}

/// The key a directive writes, for one form per key and for `set`: a binding its argument, a
/// listener `@<event>`, `v-model` its prop, any other its name (`if`, `show`).
#[must_use]
pub fn directive_key(d: &Directive) -> String {
    match (d.name.as_str(), d.argument.as_deref()) {
        ("bind", Some(a)) => hyphenate(a),
        ("on", Some(a)) => format!("@{}", hyphenate(a)),
        ("model", a) => hyphenate(a.unwrap_or("modelValue")),
        (name, _) => format!("v-{name}"),
    }
}

/// A JSON pointer segment: `~` as `~0`, `/` as `~1`.
#[must_use]
pub fn escape(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// The rule 3 form of a static attribute (`ZN-E519`), when it is one.
fn static_form(name: &str) -> Option<(String, String)> {
    if name.starts_with(['^', '.', ':', '@', '#'])
        || name.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("v-"))
    {
        return Some((
            format!(
                "the plain attribute {name}, named with a binding's prefix, which rule 3 refuses"
            ),
            "write plain attributes without a prefix".to_owned(),
        ));
    }
    if name.eq_ignore_ascii_case("style") {
        return Some((
            "a style attribute, which rule 3 refuses".to_owned(),
            "style through the view's <style scoped> or .css file, with tokens".to_owned(),
        ));
    }
    if is_on_key(name) {
        return Some((
            format!("an {name} attribute, which rule 3 refuses"),
            "listen with @ or v-on, e.g. @click".to_owned(),
        ));
    }
    if is_markup_key(name) {
        return Some((
            format!(
                "the plain attribute {name}, an innerHTML or outerHTML attribute, which rule 3 refuses"
            ),
            "show the value with a field or a component".to_owned(),
        ));
    }
    None
}

/// The rule 3 form of a directive (`ZN-E519`), when it is one.
fn directive_form(d: &Directive, shown: &str) -> Option<(String, String)> {
    let content = "show the value with a field or a component".to_owned();
    match d.name.as_str() {
        "html" => Some(("v-html, which rule 3 refuses".to_owned(), content)),
        "pre" => Some((
            "v-pre, which rule 3 refuses".to_owned(),
            "write the markup without v-pre: show literal text through a field or a component"
                .to_owned(),
        )),
        "bind" => match d.argument.as_deref() {
            None => Some((
                format!("{shown} with no argument, which rule 3 refuses"),
                "bind each attribute by name, e.g. :label".to_owned(),
            )),
            Some(a) if is_markup_key(a) => Some((
                format!("{shown}, an innerHTML or outerHTML binding, which rule 3 refuses"),
                content,
            )),
            Some(a) if is_on_key(a) => Some((
                format!("{shown}, a binding of an on key, which rule 3 refuses"),
                "listen with @ or v-on, e.g. @click".to_owned(),
            )),
            Some(_) => None,
        },
        _ => None,
    }
}

/// `on` followed by a letter, in any case.
fn is_on_key(name: &str) -> bool {
    name.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on"))
        && name[2..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
}

fn is_markup_key(name: &str) -> bool {
    let folded = || {
        name.chars()
            .filter(|&c| c != '-')
            .map(|c| c.to_ascii_lowercase())
    };
    MARKUP_KEYS.iter().any(|k| folded().eq(k.chars()))
}

/// [`hyphenate`] without a copy when there is no uppercase letter to change.
fn hyphenated(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(hyphenate(name))
    } else {
        Cow::Borrowed(name)
    }
}

/// Vue's white space (its tokenizer's ASCII set), never JavaScript's `trim()`.
fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|c| matches!(c, ' ' | '\t' | '\n' | '\u{c}' | '\r'))
}

/// A directive as an author writes it, for a message: `v-on:click.stop`, `:label`.
fn shown(d: &Directive) -> String {
    let mut out = format!("v-{}", d.name);
    if let Some(a) = &d.argument {
        out.push(':');
        out.push_str(a);
    }
    for m in &d.modifiers {
        out.push('.');
        out.push_str(m);
    }
    out
}

/// Whether `element` writes the key `prop`, static or bound.
fn holds_key(element: &Element, prop: &str) -> bool {
    element.attributes.keys().any(|k| hyphenate(k) == prop)
        || element.directives.iter().any(|d| {
            d.name == "bind" && d.argument.as_deref().is_some_and(|a| hyphenate(a) == prop)
        })
}

fn prop_kind(what: What<'_>, name: &str) -> Option<PropKind> {
    match what {
        What::Component(c) => c.prop(&hyphenated(name)).map(|p| p.kind),
        What::Html(_) | What::Template => None,
    }
}

/// Whether a prop of `kind` names something `zn check` judges ([`reference_code`]).
#[must_use]
pub fn is_reference(kind: PropKind) -> bool {
    matches!(
        kind,
        PropKind::Field | PropKind::Widget | PropKind::Action | PropKind::Roles | PropKind::View
    ) || (kind == PropKind::Target && !crate::mutant("not-a-reference"))
}

/// The code of a reference of `kind` that does not hold: a target's is its own (decisions 4.5 part 7).
#[must_use]
pub fn reference_code(kind: PropKind) -> &'static str {
    match kind {
        PropKind::Target if !crate::mutant("bound-code") => code::VIEW_TARGET,
        _ => code::VIEW_REFERENCE,
    }
}

/// The problem of binding `argument` on this element, when it is a prop that names a reference.
fn bound_reference(what: What<'_>, argument: &str, shown: &str, at: &str) -> Option<Problem> {
    let kind = prop_kind(what, argument).filter(|k| is_reference(*k))?;
    Some(problem(
        reference_code(kind),
        at.to_owned(),
        format!(
            "{shown} binds a {} reference, which zn check cannot see",
            reference_name(kind)
        ),
        format!("write {argument}=\"...\" as a static value"),
    ))
}

fn reference_name(kind: PropKind) -> &'static str {
    match kind {
        PropKind::Field => "field",
        PropKind::Widget => "widget",
        PropKind::Action => "action",
        PropKind::Roles => "role",
        PropKind::View => "view",
        PropKind::Target => "target",
        PropKind::Text | PropKind::Flag | PropKind::Url => "value",
    }
}

fn problem(code: &'static str, at: String, message: String, fix: impl Into<String>) -> Problem {
    Problem {
        code,
        at,
        message,
        fix: fix.into(),
    }
}

#[cfg(test)]
mod tests;
