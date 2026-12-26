//! The element policy of view markup (docs/decisions.md 4.4 part 5), read from the SDK's
//! `packages/sdk/src/view-policy.json`: the one list both sides apply, the build per file and
//! `zn check` on every tree and every op's content (`ZN-E530`). The SDK imports the file; Rust
//! reads the same bytes at compile time into these typed tables at first use, so neither side holds
//! a copy of a list. Under the SDK's `src/` the file is in the build cache's SDK hash, so a change
//! rebuilds every module. This module only reads it; the checks are `views::policy`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use super::grammar::Grammar;

/// The file's text, as the SDK ships it.
pub const VIEW_POLICY_JSON: &str = include_str!("../../../../../packages/sdk/src/view-policy.json");

/// What view markup may hold. Names are as written in the file; both sides compare attribute keys
/// after Vue's normalising (camelCase and kebab-case name one key).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewPolicy {
    /// The HTML elements allowed (layout and text only), each with its own attributes.
    pub html: BTreeMap<String, Vec<String>>,
    /// Attributes any element takes.
    pub global: Vec<String>,
    /// Prefixes of attributes any element takes (`aria-`, `data-`), the rest in the suffix grammar.
    pub global_prefixes: Vec<String>,
    /// DOM keys a binding sets as text, never markup (`textContent`).
    pub text_bindings: Vec<String>,
    /// Attributes refused in every form, static or bound (`style`, `srcdoc`, `innerHTML`).
    pub refused_attributes: Vec<String>,
    /// Tags refused by name with their own test: Vue's built-ins and the HTML elements that embed,
    /// script, submit or move the page.
    pub refused_tags: Vec<String>,
    /// Attributes holding a URL: a static value is checked (app mode), a bound one wrapped.
    pub url_attributes: Vec<String>,
    /// The schemes a static URL may use; a value without a scheme is relative and accepted.
    pub url_schemes: Vec<String>,
    /// The directives allowed, by name without `v-`.
    pub directives: BTreeMap<String, DirectivePolicy>,
    /// The keys a `set` op may not write (4.4 part 6).
    pub set_refused: Vec<String>,
    pub grammars: Grammars,
}

/// What one directive takes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectivePolicy {
    pub argument: Arity,
    pub expression: Arity,
    /// Its closed list of modifiers; empty when it takes none.
    pub modifiers: Vec<String>,
}

/// Whether a part of a directive is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arity {
    None,
    Required,
    Optional,
}

/// The name grammars (4.4 part 5, [`Grammar`]).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grammars {
    /// A tag: lowercase, kebab-case for a component.
    pub tag: Grammar,
    /// A directive's argument (`:label`, `#footer`).
    pub argument: Grammar,
    /// An event's name, with one `:` part for `update:` events.
    pub event: Grammar,
    /// What follows `aria-` or `data-`.
    pub suffix: Grammar,
    /// An explicit id (at most [`super::MAX_VIEW_ID_BYTES`] bytes).
    pub id: Grammar,
}

/// The policy, read once.
///
/// # Errors
/// The file is not a policy (a bug of this repository, caught by this module's tests).
pub fn view_policy() -> Result<&'static ViewPolicy, &'static str> {
    static POLICY: OnceLock<Result<ViewPolicy, String>> = OnceLock::new();
    POLICY
        .get_or_init(|| read(VIEW_POLICY_JSON))
        .as_ref()
        .map_err(String::as_str)
}

/// A policy from `text`.
fn read(text: &str) -> Result<ViewPolicy, String> {
    serde_json::from_str(text).map_err(|e| format!("packages/sdk/src/view-policy.json: {e}"))
}

#[cfg(test)]
mod tests;
