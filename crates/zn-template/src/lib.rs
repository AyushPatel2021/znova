//! The template language (docs/decisions.md 7.24): one strict markup for mail bodies, report layouts
//! and partials, a closed expression grammar, and the checks `zn check`, the registry load and the
//! tenant override save share. TP0 holds the contract only: the reader ([`markup`]), the expression
//! parser ([`expr`]), the allowlist checker over the syntax tree ([`tree`]), the mail stylesheet's
//! allowlist ([`css`]), text templates with `{path}` slots ([`slots`]), patches by block name
//! ([`patch`]), the typed checks against the manifest as a module sees it ([`types`]) and the
//! installation-wide check ([`set`]). The evaluator and the writers come with TP2.
//!
//! Every refusal is a [`Problem`] with a `ZN-E495`-`ZN-E499` code and a place; the caller names the
//! file. No dependency: the reader, the parser and the checks are small and ours.

#![forbid(unsafe_code)]

pub mod css;
pub mod expr;
pub mod limits;
pub mod markup;
pub mod patch;
mod problem;
pub mod set;
pub mod slots;
pub mod tree;
pub mod types;
pub mod url;

pub use problem::{Code, Pos, Problem};
