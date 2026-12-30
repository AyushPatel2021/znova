//! The formula evaluator in Rust (docs/decisions.md 4 "Module authoring"; notes contracts-next 1.6):
//! a formula compute's IR ([`Formula`]) evaluated over one record and what it reaches, with the digits
//! the SQL rendering (`zn_sql::query::Expr`) and the bundle's JavaScript give. The write path uses it
//! where a formula's value is needed before the statement that stores it (a `get` compute or a check
//! reading it, C4c); `spec/vectors/formula.json` keeps the three evaluators equal (`formula/tests.rs`).
//!
//! Semantics (contracts-next 1.2): a field reads its stored value; a literal is exact; `add`, `sub`
//! and an exact `mul` are exact; `mul` with a scale, `div` and `round` cut once, to the exact value, by
//! their mode (default `half_up`); any empty operand makes the result empty, so does a zero divisor;
//! `sum` skips empty terms and is `0` (scale 0) over no rows. In-process: no statement, no sandbox.

use std::fmt;

use zn_engine::manifest::{Arith, Formula, FormulaScale, OpNode, Rounding};

use crate::decimal::{Dec, Overflow};

/// One record as a formula reads it: its own values, values through `ref` paths, and the rows of its
/// relations (each again a `RowSource`, for a `sum`'s term).
pub trait RowSource: Sized {
    /// The value at `path`: a field of this record, or a dotted path through `ref` fields
    /// (`customer.region.factor`). `None` when the value is empty or a link on the way is.
    fn value(&self, path: &str) -> Option<Dec>;

    /// The rows of the `children` or `ref_many` relation `path` (a `ref_many` row once per link).
    fn rows(&self, path: &str) -> &[Self];
}

/// Why a formula gives no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// The value is outside what may be stored (`ZN-H409`, [`Overflow`]).
    Overflow(Overflow),
    /// The formula is malformed: wrong arguments or scale, a literal that is not a decimal.
    /// `zn check` refuses each of these first (`ZN-E230`, `ZN-E273`), so an installed formula never
    /// gives it.
    Malformed {
        /// JSON pointer into the formula.
        pointer: String,
        why: &'static str,
    },
    /// A cut to the currency's decimals evaluated without them (`ZN-S360`): [`eval`] given a formula
    /// that needs [`eval_money`]; an internal error.
    NoDecimals,
    /// The record's currency has no decimals: no currency, or one the caller cannot read
    /// (`ZN-H411`).
    NoCurrency,
    /// The record's currency declares decimals outside 0 to 18 (`ZN-S363`); the text found.
    Decimals { found: String },
    /// A sum of children's money mixes currencies (`ZN-H871`): into money a child in another
    /// currency than the record's, into a decimal children in two currencies; the relation's path.
    Mixed { path: String },
}

impl Fault {
    /// `ZN-H409` for an overflow; `ZN-E230`, the `zn check` finding, for a malformed formula.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Overflow(o) => o.code(),
            Self::Malformed { .. } => "ZN-E230",
            Self::NoDecimals => "ZN-S360",
            Self::NoCurrency => "ZN-H411",
            Self::Decimals { .. } => "ZN-S363",
            Self::Mixed { .. } => "ZN-H871",
        }
    }
}

impl From<Overflow> for Fault {
    fn from(o: Overflow) -> Self {
        Self::Overflow(o)
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow(o) => o.fmt(f),
            Self::Malformed { pointer, why } => {
                write!(f, "{}: the formula at {pointer:?} {why}", self.code())
            }
            Self::NoDecimals => write!(
                f,
                "{}: a formula cuts to the currency's decimals, but its evaluator was given none \
                 (internal)",
                self.code()
            ),
            Self::NoCurrency => write!(
                f,
                "{}: this record's currency has no decimals (no currency, or one the caller cannot \
                 read)",
                self.code()
            ),
            Self::Decimals { found } => write!(
                f,
                "{}: a currency's decimals are {found:?}, not a whole number from 0 to \
                 {MAX_CURRENCY_DECIMALS}",
                self.code()
            ),
            Self::Mixed { path } => write!(
                f,
                "{}: the sum of {path:?} adds amounts in more than one currency",
                self.code()
            ),
        }
    }
}

impl std::error::Error for Fault {}

/// The formula's value over `row`, at its own result scale; `None` when it is empty.
///
/// # Errors
/// [`Fault::Overflow`] when an intermediate value leaves `numeric`'s range; [`Fault::Malformed`]
/// for a formula `zn check` refuses; [`Fault::NoDecimals`] for a cut to the currency, which needs
/// [`eval_money`], refused before any operand is read, so an empty value or an empty sum refuses too.
pub fn eval(f: &Formula, row: &impl RowSource) -> Result<Option<Dec>, Fault> {
    if f.has_currency_cut() {
        return Err(Fault::NoDecimals);
    }
    node(f, row, "", None)
}

/// [`eval`], then the check against the target `decimal(precision, scale)` every write makes
/// ([`Dec::fits`]); a `money` target (`None`) keeps any value.
///
/// # Errors
/// As [`eval`], and [`Fault::Overflow`] when the value does not fit the target.
pub fn eval_into(
    f: &Formula,
    row: &impl RowSource,
    target: Option<(u8, u8)>,
) -> Result<Option<Dec>, Fault> {
    let value = eval(f, row)?;
    if let (Some(v), Some((precision, scale))) = (&value, target) {
        v.fits(precision, scale)?;
    }
    Ok(value)
}

fn malformed(pointer: &str, why: &'static str) -> Fault {
    Fault::Malformed {
        pointer: pointer.to_owned(),
        why,
    }
}

/// `f`'s value over `row`; `places` is the record's currency decimals when the formula cuts to them
/// (the owner's, also inside a sum's term).
fn node(
    f: &Formula,
    row: &impl RowSource,
    at: &str,
    places: Option<u16>,
) -> Result<Option<Dec>, Fault> {
    match f {
        Formula::Field(n) => Ok(row.value(&n.field)),
        Formula::Value(v) => v.value.parse::<Dec>().map(Some).map_err(|_| {
            malformed(
                &format!("{at}/value"),
                "holds a literal that is not a decimal",
            )
        }),
        Formula::Sum(s) => {
            let mut total = Dec::zero();
            let mut terms = 0usize;
            for child in row.rows(&s.path) {
                if let Some(v) = node(&s.of, child, &format!("{at}/of"), places)? {
                    total = if terms == 0 { v } else { total.add(&v)? };
                    terms += 1;
                }
            }
            Ok(Some(total))
        }
        Formula::Op(o) => op(o, row, at, places),
    }
}

fn op(
    o: &OpNode,
    row: &impl RowSource,
    at: &str,
    places: Option<u16>,
) -> Result<Option<Dec>, Fault> {
    if o.args.len() != o.op.arity() {
        return Err(malformed(at, "has the wrong number of arguments"));
    }
    let mut values = Vec::with_capacity(o.args.len());
    for (i, a) in o.args.iter().enumerate() {
        match node(a, row, &format!("{at}/args/{i}"), places)? {
            Some(v) => values.push(v),
            None => return Ok(None),
        }
    }
    let mode = o.mode.unwrap_or(Rounding::HalfUp);
    let scale = match o.scale {
        None => None,
        Some(FormulaScale::Digits(s)) => Some(s),
        // The record's currency decimals, read once before any operand ([`eval_money`]).
        Some(FormulaScale::Currency) => Some(places.ok_or(Fault::NoDecimals)?),
    };
    let (a, b) = match values.as_slice() {
        [a] => (a, None),
        [a, b] => (a, Some(b)),
        _ => return Err(malformed(at, "has the wrong number of arguments")),
    };
    let needs = || malformed(at, "has no scale");
    Ok(match (o.op, b, scale) {
        (Arith::Add, Some(b), None) => Some(a.add(b)?),
        (Arith::Sub, Some(b), None) => Some(a.sub(b)?),
        (Arith::Mul, Some(b), None) => Some(a.mul(b)?),
        (Arith::Mul, Some(b), Some(s)) => Some(a.mul(b)?.round(s, mode)?),
        (Arith::Div, Some(b), Some(s)) => a.div(b, s, mode)?,
        (Arith::Round, None, Some(s)) => Some(a.round(s, mode)?),
        (Arith::Div | Arith::Round, _, None) => return Err(needs()),
        (Arith::Add | Arith::Sub, _, Some(_)) => {
            return Err(malformed(&format!("{at}/scale"), "takes no scale"));
        }
        _ => return Err(malformed(at, "has the wrong number of arguments")),
    })
}

// ── Delta recompute (docs/decisions.md 4 "Delta recompute") ──

/// The relation a stored sum adds up over, as the registry declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation<'a> {
    /// `children`: `inverse` names the child's reference to its owner.
    Children { inverse: &'a str },
    /// `ref_many`: a link change is no child write with a term of its own.
    Links,
}

/// The change one child row's write makes to a stored sum, per owner: what `zn_sql::query::Adjust`
/// adds, so a child write costs O(changed owners) instead of summing every child again. `old` is the
/// row before the write (`None` for a create), `new` after it (`None` for a delete); `relation` is
/// what the sum is over (its `inverse`, read as the owner's id). A child moved between owners gives
/// minus its old term on the old owner and plus its new term on the new one; an empty term counts
/// as nothing (a `sum` skips it), an owner without a change is left out, and the deltas are in
/// owner order. The term is evaluated by [`eval`], so the digits are the ones SQL adds.
///
/// `Ok(None)` when the delta cannot follow the formula and the owners need a full `Recompute`: the
/// formula is not a `sum` over one `children` relation (optionally rounded to a scale every term
/// already fits, as `round(sum(lines.amount), 2)`), the relation is a `ref_many`, the term holds a
/// `sum` itself (a grandchild's write changes a child's term: the owners are recomputed in full),
/// the term cuts to the currency (its decimals are the owner's, which the child row does not hold),
/// or a term has more decimals than that scale. A sum whose term reads the children's money goes
/// through [`delta_money`] instead, which carries each change's currency for the `Adjust`'s check:
/// the formula alone does not say which fields are money, so the caller chooses.
///
/// # Errors
/// As [`eval`]; [`Fault::Malformed`] when the inverse value is not a record id.
pub fn delta<R: RowSource>(
    f: &Formula,
    relation: Relation<'_>,
    old: Option<&R>,
    new: Option<&R>,
) -> Result<Option<Vec<(i64, Dec)>>, Fault> {
    let Relation::Children { inverse } = relation else {
        return Ok(None);
    };
    let (term, cut) = match f {
        Formula::Sum(s) if !s.path.contains('.') => (&*s.of, None),
        Formula::Op(o) if o.op == Arith::Round => match (o.args.as_slice(), o.scale) {
            ([Formula::Sum(s)], Some(FormulaScale::Digits(scale))) if !s.path.contains('.') => {
                (&*s.of, Some(scale))
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    if holds_sum(term) || term.has_currency_cut() {
        return Ok(None);
    }
    let mut out: Vec<(i64, Dec)> = Vec::new();
    for (row, minus) in [(old, true), (new, false)] {
        let Some(row) = row else {
            continue;
        };
        let Some(owner) = row.value(inverse) else {
            continue;
        };
        let owner: i64 = owner
            .to_string()
            .parse()
            .map_err(|_| malformed("", "names an owner that is not a record id"))?;
        let Some(mut value) = node(term, row, "/of", None)? else {
            continue;
        };
        if let Some(scale) = cut {
            if value.scale() > scale {
                return Ok(None);
            }
            value = value.round(scale, Rounding::Down)?;
        }
        if minus {
            value = Dec::zero().sub(&value)?;
        }
        match out.iter_mut().find(|(o, _)| *o == owner) {
            Some((_, sum)) => *sum = sum.add(&value)?,
            None => out.push((owner, value)),
        }
    }
    out.retain(|(_, d)| !d.is_zero());
    out.sort_by_key(|(o, _)| *o);
    Ok(Some(out))
}

/// Whether `f` holds a `sum`.
fn holds_sum(f: &Formula) -> bool {
    match f {
        Formula::Field(_) | Formula::Value(_) => false,
        Formula::Sum(_) => true,
        Formula::Op(o) => o.args.iter().any(holds_sum),
    }
}

// ── Money (docs/decisions.md 7.20 part 5) ──

/// The most decimals a currency declares (docs/decisions.md 7.20 part 2): a cut to the currency at
/// more is refused (`ZN-S363`).
pub const MAX_CURRENCY_DECIMALS: u16 = 18;

/// What a formula over money reads besides its operands: the path of the target currency's decimals,
/// which every cut to the currency reads (once per record, before any operand), and, for the
/// run-time mix check of a sum of children's money, the target's currency reference, each relation's
/// currency reference on its rows, the money fields those rows hold and what the formula writes
/// into. The JavaScript evaluator takes the same context (`FormulaMoney` in the SDK's records.ts).
#[derive(Debug, Clone, Copy)]
pub struct Money<'a> {
    /// The path of the target currency's decimals (`currency.decimals`).
    pub decimals: &'a str,
    /// The target's currency reference (`currency`); without one no sum into money is checked, and a
    /// decimal target has none: its rows share a currency.
    pub currency: Option<&'a str>,
    /// Each relation's currency reference on its rows (`("lines", "currency")`); a sum over a
    /// relation not listed is not checked.
    pub terms: &'a [(&'a str, &'a str)],
    /// The money fields a sum's term may read, relative to the record (`lines.charge`): a sum whose
    /// term reads one is checked, a sum of a decimal term never is.
    pub money: &'a [&'a str],
    /// What the formula writes into.
    pub into: MoneyTarget,
}

/// The kind of field a formula over money writes into: into money every term of a checked sum is in
/// the record's currency, into a decimal the terms share one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneyTarget {
    Money,
    Decimal,
}

/// [`eval`] with the money context: when the formula cuts to the currency, the record's decimals are
/// read and checked first, before any operand (so a refusal never depends on an empty operand);
/// then every sum whose term reads a child's money is checked for currencies that mix (every child
/// counts, also one whose term is empty, and an empty currency never mixes); then the formula is
/// evaluated, every cut to the currency at the record's decimals, also inside a sum's term.
///
/// # Errors
/// As [`eval`]; [`Fault::NoCurrency`] when the decimals are empty, [`Fault::Decimals`] when they are
/// not a whole number from 0 to [`MAX_CURRENCY_DECIMALS`], [`Fault::Mixed`] for a sum that mixes
/// currencies.
pub fn eval_money(
    f: &Formula,
    row: &impl RowSource,
    money: &Money<'_>,
) -> Result<Option<Dec>, Fault> {
    let places = if f.has_currency_cut() {
        Some(decimals(row.value(money.decimals))?)
    } else {
        None
    };
    mixes(f, row, money)?;
    node(f, row, "", places)
}

/// The record's currency decimals, checked.
fn decimals(value: Option<Dec>) -> Result<u16, Fault> {
    let value = value.ok_or(Fault::NoCurrency)?;
    let text = value.to_string();
    text.parse::<u16>()
        .ok()
        .filter(|d| *d <= MAX_CURRENCY_DECIMALS)
        .ok_or(Fault::Decimals { found: text })
}

/// [`Fault::Mixed`] for the first sum of `f` whose term reads a child's money and whose children
/// mix currencies; a sum inside a sum's term is not looked at (`zn check` refuses money read there,
/// `ZN-E472`).
fn mixes(f: &Formula, row: &impl RowSource, money: &Money<'_>) -> Result<(), Fault> {
    match f {
        Formula::Field(_) | Formula::Value(_) => Ok(()),
        Formula::Op(o) => o.args.iter().try_for_each(|a| mixes(a, row, money)),
        Formula::Sum(s) => {
            let Some((_, currency)) = money.terms.iter().find(|(path, _)| *path == s.path) else {
                return Ok(());
            };
            if !reads_money(&s.of, &s.path, money.money) {
                return Ok(());
            }
            let children = row.rows(&s.path).iter().filter_map(|c| c.value(currency));
            let mixed = match money.into {
                MoneyTarget::Money => {
                    let mine = money.currency.and_then(|owner| row.value(owner));
                    mine.is_some_and(|mine| {
                        children
                            .into_iter()
                            .any(|c| c.compare(&mine) != std::cmp::Ordering::Equal)
                    })
                }
                MoneyTarget::Decimal => {
                    let mut first: Option<Dec> = None;
                    let mut two = false;
                    for c in children {
                        match &first {
                            None => first = Some(c),
                            Some(one) => two |= c.compare(one) != std::cmp::Ordering::Equal,
                        }
                    }
                    two
                }
            };
            if mixed {
                return Err(Fault::Mixed {
                    path: s.path.clone(),
                });
            }
            Ok(())
        }
    }
}

/// Whether `f`, a term over the rows at `prefix`, reads one of the `money` fields.
fn reads_money(f: &Formula, prefix: &str, money: &[&str]) -> bool {
    match f {
        Formula::Field(n) => money.iter().any(|m| {
            m.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|field| field == n.field)
        }),
        Formula::Value(_) => false,
        Formula::Sum(s) => reads_money(&s.of, &format!("{prefix}.{}", s.path), money),
        Formula::Op(o) => o.args.iter().any(|a| reads_money(a, prefix, money)),
    }
}

// ── A delta of children's money (docs/decisions.md 4 "Delta recompute", 7.20 part 5, O8) ──

/// The change one child row's write makes to a stored sum of the children's money into a money
/// field, with the currency each change is in, for `zn_sql::query::Adjust` and its
/// `AdjustMix`: every owner the write touches, a zero change included (a child in another currency
/// mixes even when it adds nothing), in owner order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoneyDelta {
    pub owners: Vec<i64>,
    pub deltas: Vec<Dec>,
    /// One per owner: the currency of the children whose change made its delta, `None` when none
    /// of them has one (a null currency never mixes).
    pub currencies: Vec<Option<i64>>,
}

/// [`delta`] for a sum whose term reads the children's money into a money field: `currency` names
/// the child's currency reference. Follows `sum(<child money>)` cut to the currency (the children's
/// amounts fit their own currency, so in the owner's the cut changes nothing, and in another one the
/// `Adjust`'s check refuses them) or to digits every term already fits; anything else is `Ok(None)`,
/// as for [`delta`]. A sum of money into a `decimal` never follows a delta: whether its children
/// share one currency is a question about all of them (7.20).
///
/// # Errors
/// As [`delta`]; [`Fault::Mixed`] when the children one owner's change comes from are in two
/// currencies (one of them is not the owner's, whatever it is), and [`Fault::Malformed`] when a
/// currency is not a record id.
pub fn delta_money<R: RowSource>(
    f: &Formula,
    relation: Relation<'_>,
    currency: &str,
    old: Option<&R>,
    new: Option<&R>,
) -> Result<Option<MoneyDelta>, Fault> {
    let Relation::Children { inverse } = relation else {
        return Ok(None);
    };
    let (path, term, cut) = match f {
        Formula::Op(o) if o.op == Arith::Round => match (o.args.as_slice(), o.scale) {
            ([Formula::Sum(s)], Some(FormulaScale::Digits(scale))) if !s.path.contains('.') => {
                (&s.path, &*s.of, Some(scale))
            }
            ([Formula::Sum(s)], Some(FormulaScale::Currency)) if !s.path.contains('.') => {
                (&s.path, &*s.of, None)
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    if holds_sum(term) || term.has_currency_cut() {
        return Ok(None);
    }
    let id = |v: Dec, why: &'static str| -> Result<i64, Fault> {
        v.to_string().parse().map_err(|_| malformed("", why))
    };
    // (owner, delta, currency) per owner touched.
    let mut out: Vec<(i64, Dec, Option<i64>)> = Vec::new();
    for (row, minus) in [(old, true), (new, false)] {
        let Some(row) = row else {
            continue;
        };
        let Some(owner) = row.value(inverse) else {
            continue;
        };
        let owner = id(owner, "names an owner that is not a record id")?;
        let money = row
            .value(currency)
            .map(|c| id(c, "names a currency that is not a record id"))
            .transpose()?;
        let mut value = match node(term, row, "/of", None)? {
            Some(v) => v,
            None => Dec::zero(),
        };
        if let Some(scale) = cut {
            if value.scale() > scale {
                return Ok(None);
            }
            value = value.round(scale, Rounding::Down)?;
        }
        if minus {
            value = Dec::zero().sub(&value)?;
        }
        match out.iter_mut().find(|(o, _, _)| *o == owner) {
            Some((_, sum, seen)) => {
                *sum = sum.add(&value)?;
                match (*seen, money) {
                    (Some(a), Some(b)) if a != b => {
                        return Err(Fault::Mixed { path: path.clone() });
                    }
                    (None, Some(b)) => *seen = Some(b),
                    _ => {}
                }
            }
            None => out.push((owner, value, money)),
        }
    }
    out.sort_by_key(|(o, _, _)| *o);
    Ok(Some(MoneyDelta {
        owners: out.iter().map(|(o, _, _)| *o).collect(),
        currencies: out.iter().map(|(_, _, c)| *c).collect(),
        deltas: out.into_iter().map(|(_, d, _)| d).collect(),
    }))
}

#[cfg(test)]
mod tests;
