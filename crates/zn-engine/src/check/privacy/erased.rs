//! `ZN-E266` for database check constraints (decisions 7.11 part 1, As built PV0): a check that names a
//! personal field of a model an anonymisation reaches must hold for the values the anonymisation
//! writes, since an erasure skips module logic but never the database, and a check that refused them
//! would stop the erasure. Each conjunct of the check's top-level `and` that names such a field is
//! evaluated with the written values: a conjunct naming none held before the anonymisation and still
//! holds, since nothing it reads changes. A value the check cannot know (a field that is kept or
//! recomputed, a context value, a relative date, an ordering under a collation, one instant written in
//! two ways, a case the database folds its own way) makes the conjunct
//! "may not hold", which is refused like "does not hold": the module gives the field an `erase` value
//! the check accepts, or lets the check accept what is written.

use std::cmp::Ordering;

use serde_json::Value as Json;

use super::Checks;
use crate::check::code;
use crate::compile::int_text;
use crate::filter::{Condition, Filter, FilterValue, Op};
use crate::manifest::{Constraint, FieldKind};
use crate::registry::Field;

/// What an anonymisation leaves in a field.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Leaves<'a> {
    /// Unchanged or recomputed: not personal, or computed.
    Kept,
    /// The module's `erase` literal.
    Value(&'a Json),
    /// The kind's placeholder on a required field: `erased-<id>` for string and text, with
    /// `@erased.invalid` after it for email, a document holding it for rich text.
    Placeholder(&'a FieldKind),
    /// Null, on an optional field.
    Null,
    /// Nothing it may write: a required field with no `erase` value and no placeholder, which is
    /// `ZN-E266` on the field already.
    Refused,
}

/// What an anonymisation writes into `f`.
fn leaves(f: &Field) -> Leaves<'_> {
    if !f.pii || f.compute.is_some() {
        return Leaves::Kept;
    }
    match (&f.erase, f.required) {
        (Some(value), _) => Leaves::Value(value),
        (None, false) => Leaves::Null,
        (None, true) if f.kind.has_placeholder() => Leaves::Placeholder(&f.kind),
        (None, true) => Leaves::Refused,
    }
}

/// Whether a filter holds over an anonymised record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    Yes,
    No,
    /// It depends on a value the check cannot know.
    Maybe,
}

impl Holds {
    fn of(b: bool) -> Self {
        if b { Self::Yes } else { Self::No }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Yes, Self::Yes) => Self::Yes,
            _ => Self::Maybe,
        }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Yes, _) | (_, Self::Yes) => Self::Yes,
            (Self::No, Self::No) => Self::No,
            _ => Self::Maybe,
        }
    }

    fn not(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
            Self::Maybe => Self::Maybe,
        }
    }
}

/// The placeholder's fixed start: a string operand that does not start with it never equals one.
const PLACEHOLDER_PREFIX: &str = "erased-";

/// `filter` split at its top-level `and`s, each part with its pointer below `at`.
fn conjuncts<'a>(filter: &'a Filter, at: &str, out: &mut Vec<(&'a Filter, String)>) {
    if let Filter::And(items) = filter {
        for (i, item) in items.iter().enumerate() {
            conjuncts(item, &format!("{at}/and/{i}"), out);
        }
    } else {
        out.push((filter, at.to_owned()));
    }
}

/// Every condition path of `filter`.
fn paths<'a>(filter: &'a Filter, out: &mut Vec<&'a str>) {
    match filter {
        Filter::And(items) | Filter::Or(items) => {
            for item in items {
                paths(item, out);
            }
        }
        Filter::Not(inner) => paths(inner, out),
        Filter::Cond(c) => out.push(c.path.as_str()),
        Filter::Window(w) => {
            out.push(w.start.as_str());
            out.extend(w.end.as_deref());
        }
    }
}

impl Checks<'_, '_> {
    /// `ZN-E266` on every check constraint of this (anonymisable) model that the values an
    /// anonymisation writes do not satisfy, or may not; `why` says why an anonymisation reaches it.
    pub(super) fn erased_checks(&mut self, why: &str) {
        let model = self.model;
        for (k, constraint) in model.constraints.iter().enumerate() {
            let Constraint::Check { name, filter, .. } = constraint else {
                continue;
            };
            let mut parts = Vec::new();
            conjuncts(
                filter,
                &format!("{}/constraints/{k}/filter", self.base()),
                &mut parts,
            );
            for (part, at) in parts {
                let mut named = Vec::new();
                paths(part, &mut named);
                let written: Vec<&Field> = named
                    .iter()
                    .filter_map(|p| model.field(p))
                    .filter(|f| leaves(f) != Leaves::Kept)
                    .collect();
                // Nothing it reads changes, or a field it reads is refused already.
                if written.is_empty() || written.iter().any(|f| leaves(f) == Leaves::Refused) {
                    continue;
                }
                let holds = self.holds(part);
                if holds == Holds::Yes {
                    continue;
                }
                let mut values: Vec<String> = written.iter().map(|f| shown(f)).collect();
                values.sort();
                values.dedup();
                let verdict = if holds == Holds::No {
                    "does not hold"
                } else {
                    "cannot be shown to hold"
                };
                self.push(
                    code::ERASE_VALUE,
                    &model.origin.module.clone(),
                    at,
                    format!(
                        "the check {name:?} of {:?} {verdict} for the values an anonymisation writes ({}), and an anonymisation reaches the model ({why})",
                        model.id,
                        values.join(", ")
                    ),
                    "give those fields erase values the check accepts, or let the check accept what an anonymisation writes",
                );
                break;
            }
        }
    }

    fn holds(&self, filter: &Filter) -> Holds {
        match filter {
            Filter::And(items) => items
                .iter()
                .fold(Holds::Yes, |acc, item| acc.and(self.holds(item))),
            Filter::Or(items) => items
                .iter()
                .fold(Holds::No, |acc, item| acc.or(self.holds(item))),
            Filter::Not(inner) => self.holds(inner).not(),
            Filter::Cond(c) => match self.model.field(&c.path) {
                Some(f) => condition(f, leaves(f), c),
                None => Holds::Maybe,
            },
            // Its bounds are strings the compiler reads (#603 PR 1): not decided here.
            Filter::Window(_) => Holds::Maybe,
        }
    }
}

/// `<field> = <what an anonymisation writes>`, for the message.
fn shown(f: &Field) -> String {
    let value = match leaves(f) {
        Leaves::Value(v) => v.to_string(),
        Leaves::Placeholder(FieldKind::Email) => "erased-<id>@erased.invalid".to_owned(),
        Leaves::Placeholder(_) => "erased-<id>".to_owned(),
        Leaves::Null => "null".to_owned(),
        Leaves::Kept | Leaves::Refused => "?".to_owned(),
    };
    format!("{} = {value}", f.name)
}

/// One condition over what an anonymisation leaves in `f`, with the filter's two-valued meaning
/// (`compile::value`): a null test is exact, `!=` and `not in` hold on null, every other operator
/// does not.
fn condition(f: &Field, left: Leaves<'_>, c: &Condition) -> Holds {
    if matches!(c.value, FilterValue::Ctx(_) | FilterValue::Date(_)) {
        return Holds::Maybe;
    }
    let null = match left {
        Leaves::Null => true,
        Leaves::Value(v) => v.is_null(),
        Leaves::Placeholder(_) => false,
        Leaves::Kept | Leaves::Refused => return Holds::Maybe,
    };
    if c.value == FilterValue::Null && matches!(c.op, Op::Eq | Op::Ne) {
        return Holds::of(null == (c.op == Op::Eq));
    }
    if null {
        return Holds::of(matches!(c.op, Op::Ne | Op::NotIn));
    }
    match c.op {
        Op::In | Op::NotIn => {
            let FilterValue::List(items) = &c.value else {
                return Holds::Maybe;
            };
            let any = items
                .iter()
                .fold(Holds::No, |acc, item| acc.or(equals(f, left, item)));
            if c.op == Op::In { any } else { any.not() }
        }
        Op::Eq => equals(f, left, &c.value),
        Op::Ne => equals(f, left, &c.value).not(),
        Op::Lt | Op::Le | Op::Gt | Op::Ge => match left {
            Leaves::Value(v) => ordered(f, v, &c.value).map_or(Holds::Maybe, |o| {
                Holds::of(match c.op {
                    Op::Lt => o == Ordering::Less,
                    Op::Le => o != Ordering::Greater,
                    Op::Gt => o == Ordering::Greater,
                    _ => o != Ordering::Less,
                })
            }),
            _ => Holds::Maybe,
        },
        Op::Contains | Op::IContains | Op::StartsWith => {
            let FilterValue::String(needle) = &c.value else {
                return Holds::Maybe;
            };
            match left {
                // The database folds the case of text past ASCII by its own locale.
                Leaves::Value(Json::String(text))
                    if c.op == Op::IContains && !(text.is_ascii() && needle.is_ascii()) =>
                {
                    Holds::Maybe
                }
                Leaves::Value(Json::String(text)) => Holds::of(match c.op {
                    Op::Contains => text.contains(needle.as_str()),
                    Op::IContains => text.to_lowercase().contains(&needle.to_lowercase()),
                    _ => text.starts_with(needle.as_str()),
                }),
                Leaves::Placeholder(_) if needle.is_empty() => Holds::Yes,
                _ => Holds::Maybe,
            }
        }
    }
}

/// Whether what `f` holds equals the operand `right`.
fn equals(f: &Field, left: Leaves<'_>, right: &FilterValue) -> Holds {
    match left {
        // A rich text placeholder is a document: only a null test knows it.
        Leaves::Placeholder(kind) if *kind != FieldKind::RichText => match right {
            FilterValue::String(s) if !s.starts_with(PLACEHOLDER_PREFIX) => Holds::No,
            _ => Holds::Maybe,
        },
        Leaves::Value(v) => match (v, right) {
            // One instant has many texts (offsets, fractions): only the same text is sure.
            (Json::String(a), FilterValue::String(b)) if f.kind == FieldKind::Datetime => {
                if a == b { Holds::Yes } else { Holds::Maybe }
            }
            (Json::String(a), FilterValue::String(b)) if !numeric(&f.kind) => Holds::of(a == b),
            (Json::Bool(a), FilterValue::Bool(b)) => Holds::of(a == b),
            _ => ordered(f, v, right).map_or(Holds::Maybe, |o| Holds::of(o == Ordering::Equal)),
        },
        Leaves::Placeholder(_) | Leaves::Null | Leaves::Kept | Leaves::Refused => Holds::Maybe,
    }
}

fn numeric(kind: &FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Int | FieldKind::Decimal { .. } | FieldKind::Money { .. }
    )
}

/// How the erase literal `v` of `f` orders against `right`, when that is certain: numbers (a decimal
/// written as a string included), and ISO dates (`YYYY-MM-DD`, whose text order is the date order).
/// `None` for anything else: a text order follows the database's collation.
fn ordered(f: &Field, v: &Json, right: &FilterValue) -> Option<Ordering> {
    match (v, right) {
        (Json::Number(a), FilterValue::Number(b)) => number_order(a, b),
        // A whole number may be compared with as its decimal text.
        (Json::Number(a), FilterValue::String(b)) if f.kind == FieldKind::Int => {
            Some(a.as_i64()?.cmp(&int_text(b)?))
        }
        (Json::String(a), FilterValue::Number(b)) if numeric(&f.kind) => a
            .parse::<serde_json::Number>()
            .ok()
            .and_then(|a| number_order(&a, b)),
        (Json::String(a), FilterValue::String(b)) if f.kind == FieldKind::Date => {
            (iso_date(a) && iso_date(b)).then(|| a.cmp(b))
        }
        _ => None,
    }
}

/// Two numbers' order: exact for integers, and for others only when they differ clearly.
fn number_order(a: &serde_json::Number, b: &serde_json::Number) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        return Some(x.cmp(&y));
    }
    if a.to_string() == b.to_string() {
        return Some(Ordering::Equal);
    }
    let (x, y) = (a.as_f64()?, b.as_f64()?);
    let scale = x.abs().max(y.abs()).max(1.0);
    if (x - y).abs() > scale * 1e-9 {
        x.partial_cmp(&y)
    } else {
        None
    }
}

fn iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}
