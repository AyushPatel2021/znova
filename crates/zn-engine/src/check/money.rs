//! Money and languages in the manifest (docs/decisions.md 7.20 parts 2, 3, 5 and 8):
//!
//! - `ZN-E470`: a cut to the currency's decimals (`scale: "currency"`) in a formula whose target is
//!   not a `money` field, at the cut's `scale`;
//! - `ZN-E472`: a formula into a `money` or `decimal` target reads money of two currencies (a `money`
//!   target's own currency counts as one), or money through a `ref` path, at the second money input.
//!   A child's money in a `sum` counts as the target's currency into money and as its own currency
//!   field into a decimal (the run-time check holds the rest), so into money too the rows of one
//!   relation keep one currency field, the one that check compares; money read inside a sum inside a
//!   sum is refused there, since no check covers a grandchild's currency;
//! - `ZN-E473`: a `money` field's or argument's currency `ref` does not point at the currency model,
//!   is not required, or no model declares the currency capability; or a stored money field computed
//!   by a logic function does not depend on its currency, so a currency switch would keep its old
//!   value unfitted (a switch re-fits only the money nobody computes, O5);
//! - `ZN-E474`: the currency capability declared by more than one model, or naming a field that is not
//!   what its key needs (`registry::currency::problems`);
//! - `ZN-E479`: a module's source `language` that is not a BCP 47 tag, or written as `en`.
//!
//! `ZN-E471` for the money target's result scale is in `formula.rs` with `ZN-E270`; `ZN-E478`, the
//! principal's language, is checked while the registry is built (`registry/principal.rs`). Nothing here
//! allocates for an installation without money, a currency capability or a currency cut: a pointer is
//! written only for a finding.

use super::{Finding, code};
use crate::compile::money_read;
use crate::manifest::{FieldKind, Formula, FormulaScale, Manifest};
use crate::registry::{Field, Model, Registry, currency};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    capability(reg, findings);
    currency_refs(reg, findings);
    computed_money(reg, findings);
    for model in reg.models() {
        for field in model.fields() {
            let Some(formula) = field.compute.as_ref().and_then(|c| c.formula.as_ref()) else {
                continue;
            };
            let target = match &field.kind {
                FieldKind::Money { currency } => Target::Money(currency),
                FieldKind::Decimal { .. } => Target::Decimal,
                _ => Target::Other,
            };
            let mut walk = Walk {
                reg,
                field,
                target,
                seen: None,
                rows: Vec::new(),
                findings: &mut *findings,
            };
            walk.node(model, formula, None, &At::Root);
        }
    }
}

// ── The capability (ZN-E474) ──

fn capability(reg: &Registry, findings: &mut Vec<Finding>) {
    let mut first: Option<&Model> = None;
    for model in reg.currency_models() {
        let module = model.origin.module.as_str();
        // Built only for a finding: a clean pass allocates nothing.
        let at = || format!("{}/capabilities/currency", model.origin.pointer);
        if let Some(first) = first {
            findings.push(
                Finding::error(
                    code::CURRENCY_CAPABILITY,
                    module,
                    at(),
                    format!(
                        "{:?} already declares the currency capability; one model holds currencies",
                        first.id
                    ),
                )
                .fix("remove capabilities.currency from one of the two models"),
            );
            continue;
        }
        first = Some(model);
        for (key, message, fix) in currency::problems(model) {
            let pointer = format!("{}/{key}", at());
            findings
                .push(Finding::error(code::CURRENCY_CAPABILITY, module, pointer, message).fix(fix));
        }
    }
}

// ── A money field's currency (ZN-E473) ──

/// What the currency reference of every `money` field and argument must point at.
fn currency_refs(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        for field in model.fields() {
            let FieldKind::Money { currency } = &field.kind else {
                continue;
            };
            // Not a reference at all is `ZN-E128`.
            let Some(reference) = model
                .field(currency)
                .filter(|r| matches!(r.kind, FieldKind::Ref { .. }))
            else {
                continue;
            };
            let target = reference.target;
            let pointer = || format!("{}/type/currency", field.origin.pointer);
            refused_ref(
                reg,
                findings,
                &field.origin.module,
                pointer,
                (currency, target, reference.required),
            );
        }
        for action in &model.actions {
            for (p, param) in action.params.iter().enumerate() {
                let FieldKind::Money { currency } = &param.kind else {
                    continue;
                };
                let Some(reference) = action
                    .params
                    .iter()
                    .find(|q| q.name == *currency && matches!(q.kind, FieldKind::Ref { .. }))
                else {
                    continue;
                };
                let pointer = || format!("{}/params/{p}/type/currency", action.origin.pointer);
                let named = (currency.as_str(), reference.target, reference.required);
                refused_ref(reg, findings, &action.origin.module, pointer, named);
            }
        }
    }
}

/// `ZN-E473` for a currency reference `(name, target, required)` that is not a required reference to
/// the currency model. Silent when the capability is declared but wrong (`ZN-E474` says so).
fn refused_ref(
    reg: &Registry,
    findings: &mut Vec<Finding>,
    module: &str,
    pointer: impl FnOnce() -> String,
    (name, target, required): (&str, Option<crate::registry::ModelRef>, bool),
) {
    let Some(declared) = reg.currency() else {
        if reg.currency_models().next().is_none() {
            findings.push(
                Finding::error(
                    code::CURRENCY_REF,
                    module,
                    pointer(),
                    format!(
                        "{name:?} names the currency, but no installed model declares the currency capability"
                    ),
                )
                .fix("depend on the module whose currency model declares capabilities.currency"),
            );
        }
        return;
    };
    let model = reg.get(declared.model).map_or("", |m| m.id.as_str());
    if target.is_some_and(|t| t != declared.model) {
        findings.push(
            Finding::error(
                code::CURRENCY_REF,
                module,
                pointer(),
                format!("{name:?} does not point at the currency model {model:?}"),
            )
            .fix(format!("make {name:?} a reference to {model:?}")),
        );
    } else if target.is_some() && !required {
        findings.push(
            Finding::error(
                code::CURRENCY_REF,
                module,
                pointer(),
                format!("{name:?} is not required: an amount without a currency is not an amount"),
            )
            .fix(format!("make {name:?} required")),
        );
    }
}

// ── Formulas: a currency cut (ZN-E470) and mixed currencies (ZN-E472) ──

#[derive(Clone, Copy)]
enum Target<'a> {
    /// A `money` target and its currency reference.
    Money(&'a str),
    Decimal,
    Other,
}

/// Where a node stands in its formula, written out only for a finding.
enum At<'a> {
    Root,
    Arg(&'a At<'a>, usize),
    Of(&'a At<'a>),
}

impl At<'_> {
    fn write(&self, out: &mut String) {
        match self {
            Self::Root => {}
            Self::Arg(up, i) => {
                up.write(out);
                out.push_str("/args/");
                out.push_str(&i.to_string());
            }
            Self::Of(up) => {
                up.write(out);
                out.push_str("/of");
            }
        }
    }
}

/// The `sum` paths a node stands inside, innermost first.
struct Sums<'a> {
    path: &'a str,
    up: Option<&'a Sums<'a>>,
}

impl Sums<'_> {
    /// The dotted path from the formula's record to `currency` on the term record.
    fn path_to(&self, currency: &str) -> String {
        let mut out = currency.to_owned();
        let mut at = Some(self);
        while let Some(s) = at {
            out.insert(0, '.');
            out.insert_str(0, s.path);
            at = s.up;
        }
        out
    }
}

/// The currency of a money input: the target's, a currency reference of the formula's record, or
/// one of a `sum`'s term record (its dotted path; written only for money inside a sum into a decimal).
#[derive(Clone, PartialEq, Eq)]
enum Source<'a> {
    Target,
    Own(&'a str),
    Child(String),
}

struct Walk<'r, 'f> {
    reg: &'r Registry,
    field: &'r Field,
    target: Target<'r>,
    /// The currency of the money read so far.
    seen: Option<Source<'r>>,
    /// Into money, each relation whose rows' money was read, with that money's currency field.
    rows: Vec<(String, &'r str)>,
    findings: &'f mut Vec<Finding>,
}

impl<'r> Walk<'r, '_> {
    /// `model` is the record the node is read on: the formula's own, or a `sum`'s term record.
    fn node(&mut self, model: &'r Model, f: &'r Formula, sums: Option<&Sums<'_>>, at: &At<'_>) {
        match f {
            Formula::Value(_) => {}
            Formula::Field(n) => self.input(model, &n.field, sums, at),
            Formula::Sum(s) => {
                let Some(term) = resolve(self.reg, model, &s.path).and_then(|f| f.target) else {
                    return;
                };
                let Some(term) = self.reg.get(term) else {
                    return;
                };
                let inner = Sums {
                    path: &s.path,
                    up: sums,
                };
                self.node(term, &s.of, Some(&inner), &At::Of(at));
            }
            Formula::Op(o) => {
                if o.scale == Some(FormulaScale::Currency)
                    && !matches!(self.target, Target::Money(_))
                {
                    self.currency_cut(at);
                }
                for (i, arg) in o.args.iter().enumerate() {
                    self.node(model, arg, sums, &At::Arg(at, i));
                }
            }
        }
    }

    fn input(&mut self, model: &'r Model, path: &str, sums: Option<&Sums<'_>>, at: &At<'_>) {
        let (Target::Money(_) | Target::Decimal) = self.target else {
            return;
        };
        let Some(read) = resolve(self.reg, model, path) else {
            return;
        };
        let FieldKind::Money { currency } = &read.kind else {
            return;
        };
        // No check covers the currency of a grandchild's money (docs/decisions.md 7.20 part 5, O5):
        // neither the run-time mix check, which looks at one sum's children, nor the delta path.
        if sums.is_some_and(|s| s.up.is_some()) {
            self.mixed(
                at,
                "reads money inside a sum inside a sum, whose currency no check covers",
                ONE_CURRENCY,
            );
            return;
        }
        if path.contains('.') {
            self.mixed(
                at,
                "reads money through a reference, which is in that record's currency",
                ONE_CURRENCY,
            );
            return;
        }
        if let (Target::Money(_), Some(sums)) = (self.target, sums) {
            match self.rows.iter().find(|(path, _)| path == sums.path) {
                None => self.rows.push((sums.path.to_owned(), currency)),
                Some((_, first)) if *first == currency => {}
                Some(_) => {
                    self.mixed(
                        at,
                        "reads one relation's money in two currency fields, and the run-time check compares one",
                        "store each sum in its own money field, then add the two",
                    );
                    return;
                }
            }
        }
        let source = match (self.target, sums) {
            (Target::Money(_), Some(_)) => Source::Target,
            (Target::Money(own), None) if own == currency => Source::Target,
            (_, None) => Source::Own(currency.as_str()),
            (_, Some(sums)) => Source::Child(sums.path_to(currency)),
        };
        // A money target's own currency is the first one met.
        if self.seen.is_none() && matches!(self.target, Target::Money(_)) {
            self.seen = Some(Source::Target);
        }
        match &self.seen {
            None => self.seen = Some(source),
            Some(seen) if *seen == source => {}
            Some(_) => self.mixed(at, "mixes money of two currencies", ONE_CURRENCY),
        }
    }

    fn pointer(&self, at: &At<'_>) -> String {
        let mut out = format!("{}/compute/formula", self.field.origin.pointer);
        at.write(&mut out);
        out
    }

    fn currency_cut(&mut self, at: &At<'_>) {
        let pointer = format!("{}/scale", self.pointer(at));
        self.findings.push(
            Finding::error(
                code::CURRENCY_CUT,
                &self.field.origin.module,
                pointer,
                format!(
                    "{:?} is not money, so it has no currency to cut to",
                    self.field.name
                ),
            )
            .fix("cut to a number of digits, such as round(2), or compute a money field"),
        );
    }

    fn mixed(&mut self, at: &At<'_>, what: &str, fix: &str) {
        let pointer = self.pointer(at);
        self.findings.push(
            Finding::error(
                code::MONEY_MIX,
                &self.field.origin.module,
                pointer,
                format!("the formula of {:?} {what}", self.field.name),
            )
            .fix(fix),
        );
    }
}

/// How to fix a formula that reads money of a second currency.
const ONE_CURRENCY: &str = "compute amounts of one currency only: the target's own, read on the same record or summed over its children";

/// The model and field a dotted path ends at, through `ref`, `ref_many` and `children` fields.
fn resolve<'a>(reg: &'a Registry, model: &'a Model, path: &str) -> Option<&'a Field> {
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let field = at.field(name)?;
        if segments.peek().is_none() {
            return Some(field);
        }
        at = field.target.and_then(|t| reg.get(t))?;
    }
    None
}

// ── A module's source language (ZN-E479) ──

/// The longest language tag `base:language.code` holds, as the manifest schema says.
pub const MAX_LANGUAGE_TAG: usize = 35;

/// `ZN-E479` for a module `language` that is not a BCP 47 tag of base's grammar, or is `en`, the
/// default that is never written.
pub(super) fn language(manifest: &Manifest, findings: &mut Vec<Finding>) {
    let Some(tag) = manifest.module.language.as_deref() else {
        return;
    };
    let message = if tag == "en" {
        "en is the default source language and is left out".to_owned()
    } else if tag.len() > MAX_LANGUAGE_TAG || !is_tag(tag) {
        format!("{tag:?} is not a BCP 47 language tag such as fr, pt-BR or sr-Latn")
    } else {
        return;
    };
    findings.push(
        Finding::error(
            code::MODULE_LANGUAGE,
            &manifest.module.name,
            "/module/language",
            message,
        )
        .fix("write the tag the labels are written in, or leave language out for en"),
    );
}

/// Base's `LANGUAGE_TAG`: a language (2-3 or 5-8 lowercase letters), an optional script (an
/// uppercase letter and three lowercase), an optional region (two uppercase letters or three
/// digits), then variants (5-8 lowercase letters or digits, or a digit and three of them).
pub(crate) fn is_tag(tag: &str) -> bool {
    let lower = |s: &str| s.bytes().all(|b| b.is_ascii_lowercase());
    let alnum = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    let mut parts = tag.split('-').peekable();
    let Some(language) = parts.next() else {
        return false;
    };
    if !(matches!(language.len(), 2 | 3 | 5..=8) && lower(language)) {
        return false;
    }
    let script = |s: &str| {
        let b = s.as_bytes();
        b.len() == 4 && b[0].is_ascii_uppercase() && lower(&s[1..])
    };
    let region = |s: &str| {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase()))
            || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
    };
    if parts.peek().is_some_and(|s| script(s)) {
        parts.next();
    }
    if parts.peek().is_some_and(|s| region(s)) {
        parts.next();
    }
    parts.all(|v| {
        (matches!(v.len(), 5..=8) && alnum(v))
            || (v.len() == 4 && v.as_bytes()[0].is_ascii_digit() && alnum(v))
    })
}

// ── A computed money field follows its currency (ZN-E473, O5) ──

/// `ZN-E473` for a stored money field a logic function computes whose `depends` do not reach its
/// currency (the reference itself, or a path through it): a currency switch recomputes only what
/// depends on it, and would only re-fit the old amount of such a field (decisions 7.20 part 4), so
/// it must be recomputed, and written through the fit, in the switch's transaction. Formula
/// computes derive their `depends` (`ZN-E230`); one without a cut is re-fitted on a switch.
fn computed_money(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        for field in model.fields() {
            let (FieldKind::Money { currency }, Some(compute)) = (&field.kind, &field.compute)
            else {
                continue;
            };
            if !compute.store || compute.formula.is_some() {
                continue;
            }
            if crate::money::follows_currency(&compute.depends, currency) {
                continue;
            }
            findings.push(
                Finding::error(
                    code::CURRENCY_REF,
                    &field.origin.module,
                    format!("{}/compute/depends", field.origin.pointer),
                    format!(
                        "{:?} is money computed by {:?}, but its depends do not name its currency {currency:?}: a currency switch would keep the old amount",
                        field.name, compute.function
                    ),
                )
                .fix(format!("add {currency:?} (or {currency}.<field>) to its depends")),
            );
        }
    }
}

// ── What the run-time mix check reads (docs/decisions.md 7.20 part 5) | #996 ──

/// Adds to `paths` what the mix check of `formula`, stored in `field`, compares: for each `sum` whose
/// term reads its rows' money, their currency (`lines.currency`), in the order the sums are read, then
/// into money the target's own. A path already listed stays where it is, and each relation gives its
/// first currency field only (`ZN-E472` refuses a second). The SDK's build derives the same list
/// (`currencyReads` in glue.ts).
pub(super) fn mix_paths(
    reg: &Registry,
    model: &Model,
    field: &Field,
    formula: &Formula,
    paths: &mut Vec<String>,
) {
    let own = match &field.kind {
        FieldKind::Money { currency } => Some(currency),
        FieldKind::Decimal { .. } => None,
        _ => return,
    };
    let mut relations = Vec::new();
    rows_currencies(reg, model, formula, &mut relations, paths);
    if let Some(own) = own.filter(|own| !relations.is_empty() && !paths.contains(own)) {
        paths.push(own.clone());
    }
}

/// The rows' part of [`mix_paths`]: `relations` holds the path of each relation whose money was read.
fn rows_currencies<'f>(
    reg: &Registry,
    model: &Model,
    f: &'f Formula,
    relations: &mut Vec<&'f str>,
    paths: &mut Vec<String>,
) {
    match f {
        Formula::Field(_) | Formula::Value(_) => {}
        Formula::Op(o) => {
            for arg in &o.args {
                rows_currencies(reg, model, arg, relations, paths);
            }
        }
        Formula::Sum(s) => {
            let currency = resolve(reg, model, &s.path)
                .and_then(|relation| reg.get(relation.target?))
                .and_then(|rows| money_read(rows, &s.of));
            let Some(currency) = currency.filter(|_| !relations.contains(&s.path.as_str())) else {
                return;
            };
            relations.push(&s.path);
            let path = format!("{}.{currency}", s.path);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
}
