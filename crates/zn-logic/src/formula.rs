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
}

impl Fault {
    /// `ZN-H409` for an overflow; `ZN-E230`, the `zn check` finding, for a malformed formula.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Overflow(o) => o.code(),
            Self::Malformed { .. } => "ZN-E230",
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
        }
    }
}

impl std::error::Error for Fault {}

/// The formula's value over `row`, at its own result scale; `None` when it is empty.
///
/// # Errors
/// [`Fault::Overflow`] when an intermediate value leaves `numeric`'s range; [`Fault::Malformed`]
/// for a formula `zn check` refuses.
pub fn eval(f: &Formula, row: &impl RowSource) -> Result<Option<Dec>, Fault> {
    node(f, row, "")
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

fn node(f: &Formula, row: &impl RowSource, at: &str) -> Result<Option<Dec>, Fault> {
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
                if let Some(v) = node(&s.of, child, &format!("{at}/of"))? {
                    total = if terms == 0 { v } else { total.add(&v)? };
                    terms += 1;
                }
            }
            Ok(Some(total))
        }
        Formula::Op(o) => op(o, row, at),
    }
}

fn op(o: &OpNode, row: &impl RowSource, at: &str) -> Result<Option<Dec>, Fault> {
    if o.args.len() != o.op.arity() {
        return Err(malformed(at, "has the wrong number of arguments"));
    }
    let mut values = Vec::with_capacity(o.args.len());
    for (i, a) in o.args.iter().enumerate() {
        match node(a, row, &format!("{at}/args/{i}"))? {
            Some(v) => values.push(v),
            None => return Ok(None),
        }
    }
    let mode = o.mode.unwrap_or(Rounding::HalfUp);
    let scale = match o.scale {
        None => None,
        Some(FormulaScale::Digits(s)) => Some(s),
        // The currency's decimals become an input with the currency vectors (docs/decisions.md 7.20
        // part 5); until then no module builds such a cut (the SDK refuses it).
        Some(FormulaScale::Currency) => {
            return Err(malformed(
                &format!("{at}/scale"),
                "cuts to the currency's decimals, which this evaluator does not read yet",
            ));
        }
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
/// or a term has more decimals than that scale.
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
    if holds_sum(term) {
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
        let Some(mut value) = node(term, row, "/of")? else {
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

#[cfg(test)]
mod tests;
