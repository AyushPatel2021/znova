//! Formula expressions ([`Expr`]) to SQL: exact decimal arithmetic with the six rounding modes, the
//! same digits as the formula specification (docs/decisions.md 4 "Module authoring").
//!
//! - `add`, `sub`, `mul` are Postgres `numeric` operators, which are exact.
//! - A cut to a scale is applied once, to the exact value. `half_up` is `round`, `down` is `trunc`;
//!   the other four modes read the value several times, so it is computed once in a subquery fenced
//!   with `OFFSET 0` (`"zn$e<k>"`), which the planner never pulls up (pulling it up would copy the
//!   operand into every use and grow with nesting).
//! - Division is never `/` (Postgres rounds a quotient at about 20 significant digits): it is `div`
//!   and `mod` on `num * 10^scale` and `NULLIF(den, 0)`, which are exact, in two fenced subqueries
//!   (`"zn$e<k>"`, `"zn$f<k>"`); a zero divisor gives NULL.
//! - Scale constants (`10^s`, `10^-s`) are structural literals written into the text; decimal
//!   literals are parameters. So the text of one formula is the same for every call.
//! - `Related` and `Sum` subqueries carry `tenant_id = $1` and the composite tenant equality with the
//!   row they start from (CLAUDE.md rule 8).
//! - A cut to the currency's decimals ([`Scale::Currency`]) reads `d` from the nearest enclosing
//!   [`Expr::Money`], computed once per row in two fenced subqueries: `(SELECT <value> FROM (SELECT
//!   zn_money_d("zn$k<k>"."r") AS "d" FROM (SELECT <decimals> AS "r" OFFSET 0) AS "zn$k<k>" OFFSET
//!   0) AS "zn$m<k>")`, `<decimals>` the one expression of [`crate::money`]. The inner fence keeps
//!   `zn_money_d`'s argument a column, so the planner inlines it (an argument read several times
//!   that holds a subquery is never inlined); the outer one computes `d` once. `half_up` is then
//!   `round(x, d)`, `down` `trunc(x, d)`, and the other modes and `div` take `zn_pow10(d)` and
//!   `zn_unit10(d)` where the fixed form writes its literals (docs/decisions.md 7.20 part 5).
//! - A `Sum` with a [`Mix`] checks its rows' currencies in the same aggregate: `CASE WHEN
//!   zn_money_mixed(<mixed>, <owner id>, <field>) = 0 THEN coalesce(sum(..), 0) END`, `<mixed>`
//!   `bool_and(<row currency> = <owner currency>) IS FALSE` into money, `count(DISTINCT <row
//!   currency>) > 1` into a decimal (`ZNM02` when true).
//! - A new value of the statement's own row is read as its column stores it (`::numeric(p,s)` for a
//!   [`Stored::Fixed`] column), so a same-row formula and a later `Recompute` over the stored row
//!   give the same digits, and a recompute of unchanged inputs writes nothing.
//!
//! Same-row formulas name the statement's target row by its alias; a [`Subst`] says what each of its
//! columns reads in that statement (the new value, an earlier computed column inlined, or the stored
//! value). [`check`] runs before anything is written: it refuses misuse (`ZN-S312`), malformed
//! literals (`ZN-S313`) and formulas over [`MAX_EXPR_NODES`], [`MAX_EXPR_FENCES`] or
//! [`MAX_STATEMENT_NODES`] once inlined (`ZN-S311`). It charges every node before it visits the
//! node's operands, so it never walks deeper than those limits, however deep the tree is; rendering
//! runs only after it.

use std::cmp::Ordering;

use super::writer::Writer;
use crate::error::RenderError;
use crate::ident::Ident;
use crate::query::{Col, Expr, Mix, Money, Related, Rounding, Rows, Scale, Stored, Sum, Value};

/// Most nodes one rendered formula expression may have, counted after earlier computed columns are
/// inlined: bounds the statement text and its parameters (CLAUDE.md rule 18).
pub const MAX_EXPR_NODES: usize = 256;

/// Most fenced subqueries one rendered formula expression may open (a `div` opens two, a `round`
/// other than `half_up` and `down` one): bounds the plan's subqueries and the parser's recursion.
pub const MAX_EXPR_FENCES: usize = 32;

/// Most nodes the formulas of one statement may have together, each counted as rendered (inlined):
/// bounds one statement however many formula columns it sets.
pub const MAX_STATEMENT_NODES: usize = 2048;

/// Most digits a formula literal may have, before and after the point together (a leading `0` and
/// zeros after the point count, so the bound holds the text length too): refused as `ZN-S313`
/// above it, like any other malformed literal (CLAUDE.md rule 18).
pub const MAX_LITERAL_DIGITS: usize = 40;

/// Alias of the source rows of an insert or update (`render::ROWS`).
const ROWS: &str = "\"zn$rows\"";

/// What a column of the target row reads in one statement.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Source<'a> {
    /// The new value: `"zn$rows"."<c>"`.
    Rows,
    /// The column is NULL in every row of the statement: `NULL`.
    Null,
    /// An earlier computed column (its index among the statement's computed columns): its
    /// expression, inlined.
    Computed(usize, &'a Expr),
}

/// How the columns of the statement's target row read inside its formulas.
#[derive(Debug)]
pub(crate) struct Subst<'a> {
    /// The alias formulas name the target row by.
    pub(crate) target: &'a Ident,
    /// Columns that do not read the stored row.
    pub(crate) columns: Vec<(&'a Ident, Source<'a>)>,
    /// `true` (update, recompute): any other column of the target reads its stored value, written
    /// `"<target>"."<c>"`. `false` (insert): there is no stored row, so it is refused.
    pub(crate) stored: bool,
}

impl<'a> Subst<'a> {
    /// `columns` read `Rows`, or `Null` where `present` is `false`; then each of `computed`.
    pub(crate) fn new(
        target: &'a Ident,
        columns: &'a [Ident],
        present: &[bool],
        computed: &'a [(Ident, Expr)],
        stored: bool,
    ) -> Self {
        let mut all: Vec<(&Ident, Source)> = columns
            .iter()
            .zip(present)
            .map(|(c, &p)| (c, if p { Source::Rows } else { Source::Null }))
            .collect();
        all.extend(
            computed
                .iter()
                .enumerate()
                .map(|(i, (c, e))| (c, Source::Computed(i, e))),
        );
        Self {
            target,
            columns: all,
            stored,
        }
    }

    fn source(&self, column: &Ident) -> Option<Source<'a>> {
        self.columns
            .iter()
            .find(|(c, _)| *c == column)
            .map(|(_, s)| *s)
    }
}

/// Size of an expression once rendered: nodes and fenced subqueries.
#[derive(Debug, Clone, Copy)]
struct Size {
    nodes: usize,
    fences: usize,
}

/// What a statement's formulas may still spend: the expression being measured and the statement.
struct Budget {
    nodes: usize,
    fences: usize,
    statement: usize,
}

fn too_large(what: &'static str, max: usize) -> RenderError {
    RenderError::ExprTooLarge { what, max }
}

impl Budget {
    /// Spends `size`, or refuses the expression the moment a limit is passed.
    fn charge(&mut self, size: Size) -> Result<(), RenderError> {
        self.nodes = self
            .nodes
            .checked_sub(size.nodes)
            .ok_or_else(|| too_large("nodes in one expression", MAX_EXPR_NODES))?;
        self.fences = self
            .fences
            .checked_sub(size.fences)
            .ok_or_else(|| too_large("fenced subqueries in one expression", MAX_EXPR_FENCES))?;
        self.statement = self
            .statement
            .checked_sub(size.nodes)
            .ok_or_else(|| too_large("nodes in one statement", MAX_STATEMENT_NODES))?;
        Ok(())
    }
}

const ONE: Size = Size {
    nodes: 1,
    fences: 0,
};

/// Checks the computed columns of one statement before it is rendered: each may read the columns
/// `sub` gives, a computed column before it (inlined, counted at its inlined size), and, when
/// `sub.stored`, any stored column of the target; never itself or a later one. `Sum` only where
/// `sums` (a `Recompute`; same-row formulas run before the children are written).
///
/// # Errors
/// `ZN-S312` misuse, `ZN-S313` a malformed literal, `ZN-S311` a formula over [`MAX_EXPR_NODES`],
/// [`MAX_EXPR_FENCES`] or, with the others of the statement, [`MAX_STATEMENT_NODES`].
pub(crate) fn check(
    computed: &[(Ident, Expr)],
    sub: &Subst,
    sums: bool,
) -> Result<(), RenderError> {
    let mut sizes: Vec<Size> = Vec::with_capacity(computed.len());
    let mut statement = MAX_STATEMENT_NODES;
    for (i, (column, e)) in computed.iter().enumerate() {
        let misuse = |why| RenderError::ComputedMisuse {
            column: column.as_str().to_owned(),
            why,
        };
        let mut budget = Budget {
            nodes: MAX_EXPR_NODES,
            fences: MAX_EXPR_FENCES,
            statement,
        };
        measure(e, &mut budget, &mut |c, stored| {
            if let Stored::Fixed { precision: 0, .. } = stored {
                return Err(misuse("reads a column declared with numeric precision 0"));
            }
            if c.alias != *sub.target {
                return Ok(None);
            }
            if let Some(j) = computed.iter().position(|(n, _)| *n == c.column) {
                return match j.cmp(&i) {
                    Ordering::Less => Ok(Some(sizes[j])),
                    Ordering::Equal => Err(misuse("reads itself")),
                    Ordering::Greater => Err(misuse("reads a computed column after it")),
                };
            }
            if sub.source(&c.column).is_some() || sub.stored {
                Ok(None)
            } else {
                Err(misuse(
                    "reads a column of the new row that is neither in columns nor computed before it",
                ))
            }
        })?;
        // Bounded now: `measure` walked the whole tree within the limits.
        if !sums && contains_sum(e) {
            return Err(misuse(
                "holds a sum: aggregates are recomputed after the child writes",
            ));
        }
        sizes.push(Size {
            nodes: MAX_EXPR_NODES - budget.nodes,
            fences: MAX_EXPR_FENCES - budget.fences,
        });
        statement = budget.statement;
    }
    Ok(())
}

/// Charges `e` to `budget`, each node before its operands; `inlined` gives the size a column is
/// replaced by (`None`: the column itself, one node) or refuses it. Literals are checked here too.
fn measure(
    e: &Expr,
    budget: &mut Budget,
    inlined: &mut impl FnMut(&Col, Stored) -> Result<Option<Size>, RenderError>,
) -> Result<(), RenderError> {
    match e {
        Expr::Col { col, stored } => budget.charge(inlined(col, *stored)?.unwrap_or(ONE))?,
        Expr::Lit(x) => {
            budget.charge(ONE)?;
            canonical(x)?;
        }
        Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) => {
            budget.charge(ONE)?;
            measure(a, budget, inlined)?;
            measure(b, budget, inlined)?;
        }
        Expr::Div { num, den, .. } => {
            budget.charge(Size {
                nodes: 1,
                fences: 2,
            })?;
            measure(num, budget, inlined)?;
            measure(den, budget, inlined)?;
        }
        Expr::Round { arg, mode, .. } => {
            let fences = usize::from(!matches!(mode, Rounding::HalfUp | Rounding::Down));
            budget.charge(Size { nodes: 1, fences })?;
            measure(arg, budget, inlined)?;
        }
        Expr::Money(m) => {
            // The hop to the currency's decimals and its two fences (`zn$k`, `zn$m`).
            budget.charge(Size {
                nodes: 1,
                fences: 2,
            })?;
            budget.charge(inlined(&m.currency, Stored::Exact)?.unwrap_or(ONE))?;
            measure(&m.value, budget, inlined)?;
        }
        Expr::Related(r) => {
            budget.charge(ONE)?;
            // The ref column is read in the outer row: it may be substituted like any other.
            budget.charge(inlined(&r.column, Stored::Exact)?.unwrap_or(ONE))?;
            measure(&r.value, budget, inlined)?;
        }
        Expr::Sum(x) => {
            budget.charge(ONE)?;
            if let Some(mix) = &x.mix {
                // The currency check beside the sum, and the target's currency it compares with,
                // read in the outer row: substituted like the money's currency.
                budget.charge(ONE)?;
                if let Some(owner) = &mix.owner {
                    budget.charge(inlined(owner, Stored::Exact)?.unwrap_or(ONE))?;
                }
            }
            measure(&x.of, budget, inlined)?;
        }
    }
    Ok(())
}

fn contains_sum(e: &Expr) -> bool {
    match e {
        Expr::Col { .. } | Expr::Lit(_) => false,
        Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) => contains_sum(a) || contains_sum(b),
        Expr::Div { num, den, .. } => contains_sum(num) || contains_sum(den),
        Expr::Round { arg, .. } => contains_sum(arg),
        Expr::Related(r) => contains_sum(&r.value),
        Expr::Money(m) => contains_sum(&m.value),
        Expr::Sum(_) => true,
    }
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?` with at most [`MAX_LITERAL_DIGITS`] digits.
fn canonical(x: &str) -> Result<(), RenderError> {
    let digits = x.strip_prefix('-').unwrap_or(x);
    let (int, frac) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let int_ok = int == "0" || (all_digits(int) && !int.starts_with('0'));
    let count = int.len() + frac.map_or(0, str::len);
    if int_ok && frac.is_none_or(all_digits) && count <= MAX_LITERAL_DIGITS {
        Ok(())
    } else {
        Err(RenderError::MalformedDecimal)
    }
}

/// `10^s` as a literal: `1` and `s` zeros.
fn pow(s: u8) -> String {
    let mut out = String::with_capacity(usize::from(s) + 1);
    out.push('1');
    out.extend(std::iter::repeat_n('0', usize::from(s)));
    out
}

/// `10^-s` as a literal: `1`, or `0.` with `s - 1` zeros and a `1`.
fn unit(s: u8) -> String {
    if s == 0 {
        return "1".to_owned();
    }
    let mut out = String::with_capacity(usize::from(s) + 2);
    out.push_str("0.");
    out.extend(std::iter::repeat_n('0', usize::from(s) - 1));
    out.push('1');
    out
}

/// Where a node renders: the statement's substitution and the row it reads (the target row, or
/// inside a `Related` value the related row), which a `Sum` sums for; the fence of the nearest
/// enclosing [`Expr::Money`] (`"zn$m<k>"`), whose `"d"` a currency cut reads; and the index of the
/// computed column the node belongs to, which a currency check names (`at`).
#[derive(Clone, Copy)]
struct At<'a> {
    sub: &'a Subst<'a>,
    row: &'a Ident,
    money: Option<usize>,
    field: usize,
}

/// Writes `e`, a formula on the target row of `sub`, as a `numeric` SQL expression; `field` is
/// its index among the statement's computed columns (the `at` its currency checks raise with).
/// Run [`check`] first: it is what refuses misuse and bounds the tree.
pub(crate) fn expr(w: &mut Writer, e: &Expr, sub: &Subst, field: usize) -> Result<(), RenderError> {
    node(
        w,
        e,
        At {
            sub,
            row: sub.target,
            money: None,
            field,
        },
    )
}

fn node(w: &mut Writer, e: &Expr, at: At) -> Result<(), RenderError> {
    match e {
        Expr::Col { col, stored } => column(w, col, Some(*stored), at)?,
        Expr::Lit(x) => {
            canonical(x)?;
            w.value(&Value::Decimal(x.clone()));
        }
        Expr::Add(a, b) => binary(w, a, " + ", b, at)?,
        Expr::Sub(a, b) => binary(w, a, " - ", b, at)?,
        Expr::Mul(a, b) => binary(w, a, " * ", b, at)?,
        Expr::Round { arg, scale, mode } => round(w, arg, *scale, *mode, at)?,
        Expr::Div {
            num,
            den,
            scale,
            mode,
        } => div(w, num, den, *scale, *mode, at)?,
        Expr::Related(r) => related(w, r, at)?,
        Expr::Sum(x) => sum(w, x, at)?,
        Expr::Money(m) => money(w, m, at)?,
    }
    Ok(())
}

/// A column: substituted when it is the target's, else `"a"."c"`. `numeric` (a formula input, with
/// its declared type) casts it to `numeric`, a new value of the target row to the type it is stored
/// as; `None` (a ref column) is written as it is.
fn column(w: &mut Writer, c: &Col, numeric: Option<Stored>, at: At) -> Result<(), RenderError> {
    let plain = if numeric.is_some() { "::numeric" } else { "" };
    if c.alias == *at.sub.target {
        match at.sub.source(&c.column) {
            Some(Source::Rows) => {
                w.push(ROWS);
                w.push(".");
                w.ident(&c.column);
                match numeric {
                    Some(Stored::Fixed { precision, scale }) => {
                        w.push("::numeric(");
                        w.push(&precision.to_string());
                        w.push(", ");
                        w.push(&scale.to_string());
                        w.push(")");
                    }
                    _ => w.push(plain),
                }
                return Ok(());
            }
            Some(Source::Null) => {
                w.push("NULL");
                w.push(plain);
                return Ok(());
            }
            // Every expression form is self-delimiting (parenthesised operators, calls,
            // subqueries, casts), so the inlined one needs no parentheses of its own.
            Some(Source::Computed(field, e)) => {
                // Its own computed column: a currency check inside names that one.
                return node(
                    w,
                    e,
                    At {
                        field,
                        money: None,
                        ..at
                    },
                );
            }
            None if !at.sub.stored => {
                return Err(RenderError::ComputedMisuse {
                    column: c.column.as_str().to_owned(),
                    why: "is read but the new row has no such column",
                });
            }
            None => {}
        }
    }
    w.col(c)?;
    w.push(plain);
    Ok(())
}

fn binary(w: &mut Writer, a: &Expr, op: &str, b: &Expr, at: At) -> Result<(), RenderError> {
    w.push("(");
    node(w, a, at)?;
    w.push(op);
    node(w, b, at)?;
    w.push(")");
    Ok(())
}

/// The three spellings of a cut's scale: `s` itself, `10^s` and `10^-s`. Fixed digits are literals;
/// the currency's decimals read the enclosing money fence's `"d"` (`ZN-S360` outside one).
struct Digits {
    s: String,
    pow: String,
    unit: String,
}

fn digits(scale: Scale, at: At) -> Result<Digits, RenderError> {
    match scale {
        Scale::Digits(s) => Ok(Digits {
            s: s.to_string(),
            pow: pow(s),
            unit: unit(s),
        }),
        Scale::Currency => {
            let k = at.money.ok_or(RenderError::NoDecimals)?;
            let d = format!("\"zn$m{k}\".\"d\"");
            Ok(Digits {
                pow: format!("{}({d})", crate::money::POW10_FUNCTION),
                unit: format!("{}({d})", crate::money::UNIT10_FUNCTION),
                s: d,
            })
        }
    }
}

/// `half_up` is `round(<x>, s)` and `down` is `trunc(<x>, s)`, inline; the other modes are
/// `(SELECT <cut> FROM (SELECT <x> AS "v" OFFSET 0) AS "zn$e<k>")` with `t = trunc("v", s)`.
fn round(
    w: &mut Writer,
    arg: &Expr,
    scale: Scale,
    mode: Rounding,
    at: At,
) -> Result<(), RenderError> {
    let Digits {
        s: scale,
        pow: pow10,
        unit: unit10,
    } = digits(scale, at)?;
    let t = format!("trunc(\"v\", {scale})");
    let cut = match mode {
        Rounding::HalfUp | Rounding::Down => {
            w.push(if mode == Rounding::HalfUp {
                "round("
            } else {
                "trunc("
            });
            node(w, arg, at)?;
            w.push(", ");
            w.push(&scale);
            w.push(")");
            return Ok(());
        }
        Rounding::Up => format!("{t} + sign(\"v\" - {t}) * {unit10}"),
        Rounding::Floor => format!("{t} - CASE WHEN \"v\" < {t} THEN {unit10} ELSE 0 END"),
        Rounding::Ceiling => format!("{t} + CASE WHEN \"v\" > {t} THEN {unit10} ELSE 0 END"),
        // A tie whose truncated digits are even keeps them; anything else rounds half up, which
        // is the even neighbour at a tie.
        Rounding::HalfEven => format!(
            "CASE WHEN abs(\"v\" - {t}) * 2 = {unit10} AND mod(trunc(\"v\" * {pow10}), 2) = 0 \
             THEN {t} \
             ELSE round(\"v\", {scale}) END"
        ),
    };
    let k = w.fence();
    w.push("(SELECT ");
    w.push(&cut);
    w.push(" FROM (SELECT ");
    node(w, arg, at)?;
    w.push(" AS \"v\" OFFSET 0) AS \"zn$e");
    w.push(&k.to_string());
    w.push("\")");
    Ok(())
}

/// The exact quotient cut by `mode`: `(SELECT (<q'>) * 10^-s FROM (SELECT div("n", "d") AS "q",
/// mod("n", "d") AS "r", "n", "d" FROM (SELECT <num> * 10^s AS "n", NULLIF(<den>, 0) AS "d"
/// OFFSET 0) AS "zn$e<k>" OFFSET 0) AS "zn$f<k>")`. `div` truncates toward zero; `q'` moves it one
/// unit away from zero (`away`, the quotient's sign) where the mode and the remainder say so.
fn div(
    w: &mut Writer,
    num: &Expr,
    den: &Expr,
    scale: Scale,
    mode: Rounding,
    at: At,
) -> Result<(), RenderError> {
    let Digits {
        pow: pow10,
        unit: unit10,
        ..
    } = digits(scale, at)?;
    let k = w.fence();
    let away = "sign(\"n\") * sign(\"d\")";
    let q = match mode {
        Rounding::Down => "\"q\"".to_owned(),
        Rounding::Up => format!("\"q\" + CASE WHEN \"r\" <> 0 THEN {away} ELSE 0 END"),
        Rounding::Floor => {
            format!("\"q\" - CASE WHEN \"r\" <> 0 AND {away} < 0 THEN 1 ELSE 0 END")
        }
        Rounding::Ceiling => {
            format!("\"q\" + CASE WHEN \"r\" <> 0 AND {away} > 0 THEN 1 ELSE 0 END")
        }
        Rounding::HalfUp => {
            format!("\"q\" + CASE WHEN abs(\"r\") * 2 >= abs(\"d\") THEN {away} ELSE 0 END")
        }
        Rounding::HalfEven => format!(
            "\"q\" + CASE WHEN abs(\"r\") * 2 > abs(\"d\") OR (abs(\"r\") * 2 = abs(\"d\") AND \
             mod(\"q\", 2) <> 0) THEN {away} ELSE 0 END"
        ),
    };
    w.push("(SELECT (");
    w.push(&q);
    w.push(") * ");
    w.push(&unit10);
    w.push(
        " FROM (SELECT div(\"n\", \"d\") AS \"q\", mod(\"n\", \"d\") AS \"r\", \"n\", \"d\" \
         FROM (SELECT ",
    );
    node(w, num, at)?;
    w.push(" * ");
    w.push(&pow10);
    w.push(" AS \"n\", NULLIF(");
    node(w, den, at)?;
    w.push(", 0) AS \"d\" OFFSET 0) AS \"zn$e");
    w.push(&k.to_string());
    w.push("\" OFFSET 0) AS \"zn$f");
    w.push(&k.to_string());
    w.push("\")");
    Ok(())
}

/// ` AND "<inner>"."tenant_id" = "<outer>"."tenant_id"`, unless `outer` is the target row of an
/// insert, which has no stored row yet: its tenant is `$1`, already required of `inner`.
fn same_tenant(w: &mut Writer, inner: &Ident, outer: &Ident, at: At) -> Result<(), RenderError> {
    if *outer == *at.sub.target && !at.sub.stored {
        return Ok(());
    }
    if !w.in_scope(outer) {
        return Err(RenderError::UnknownAlias(outer.as_str().to_owned()));
    }
    w.push(" AND ");
    w.ident(inner);
    w.push(".\"tenant_id\" = ");
    w.ident(outer);
    w.push(".\"tenant_id\"");
    Ok(())
}

/// `(SELECT <value> FROM "t" AS "x" WHERE "x"."tenant_id" = $1::int8 AND "x"."tenant_id" =
/// "<column's alias>"."tenant_id" AND "x"."id" = <column>)`; `value` reads the related row.
fn related(w: &mut Writer, r: &Related, at: At) -> Result<(), RenderError> {
    let outer = &r.column.alias;
    // The ref column is on a row already in scope (or the target row), never on `from` itself.
    if *outer != *at.sub.target && !w.in_scope(outer) {
        return Err(RenderError::UnknownAlias(outer.as_str().to_owned()));
    }
    w.enter(&r.from.alias)?;
    w.push("(SELECT ");
    node(
        w,
        &r.value,
        At {
            row: &r.from.alias,
            ..at
        },
    )?;
    w.push(" FROM ");
    w.ident(&r.from.table);
    w.push(" AS ");
    w.ident(&r.from.alias);
    w.push(" WHERE ");
    w.tenant_filter(&r.from.alias);
    same_tenant(w, &r.from.alias, outer, at)?;
    w.push(" AND ");
    w.ident(&r.from.alias);
    w.push(".\"id\" = ");
    column(w, &r.column, None, at)?;
    w.push(")");
    w.leave();
    Ok(())
}

/// `(SELECT coalesce(sum(<of>), 0) FROM ...)` over the children or linked rows of `at.row`.
fn sum(w: &mut Writer, x: &Sum, at: At) -> Result<(), RenderError> {
    let outer = at.row;
    match &x.rows {
        Rows::Children { from, inverse } => {
            w.enter(&from.alias)?;
            w.push("(SELECT ");
            mix_open(w, x.mix.as_ref(), &from.alias, at)?;
            w.push("coalesce(sum(");
            node(
                w,
                &x.of,
                At {
                    row: &from.alias,
                    ..at
                },
            )?;
            w.push("), 0)");
            mix_close(w, x.mix.as_ref());
            w.push(" FROM ");
            w.ident(&from.table);
            w.push(" AS ");
            w.ident(&from.alias);
            w.push(" WHERE ");
            w.tenant_filter(&from.alias);
            same_tenant(w, &from.alias, outer, at)?;
            w.push(" AND ");
            w.ident(&from.alias);
            w.push(".");
            w.ident(inverse);
            w.push(" = ");
            w.ident(outer);
            w.push(".\"id\")");
            w.leave();
        }
        Rows::Links {
            link,
            source,
            target,
            from,
        } => {
            w.enter(&link.alias)?;
            w.enter(&from.alias)?;
            w.push("(SELECT ");
            mix_open(w, x.mix.as_ref(), &from.alias, at)?;
            w.push("coalesce(sum(");
            node(
                w,
                &x.of,
                At {
                    row: &from.alias,
                    ..at
                },
            )?;
            w.push("), 0)");
            mix_close(w, x.mix.as_ref());
            w.push(" FROM ");
            w.ident(&link.table);
            w.push(" AS ");
            w.ident(&link.alias);
            w.push(" JOIN ");
            w.ident(&from.table);
            w.push(" AS ");
            w.ident(&from.alias);
            w.push(" ON ");
            w.ident(&from.alias);
            w.push(".\"tenant_id\" = ");
            w.ident(&link.alias);
            w.push(".\"tenant_id\" AND ");
            w.ident(&from.alias);
            w.push(".\"id\" = ");
            w.ident(&link.alias);
            w.push(".");
            w.ident(target);
            w.push(" WHERE ");
            w.tenant_filter(&link.alias);
            same_tenant(w, &link.alias, outer, at)?;
            w.push(" AND ");
            w.ident(&link.alias);
            w.push(".");
            w.ident(source);
            w.push(" = ");
            w.ident(outer);
            w.push(".\"id\")");
            w.leave();
            w.leave();
        }
    }
    Ok(())
}

/// `CASE WHEN zn_money_mixed(<mixed>, "<outer>"."id", <field>) = 0 THEN ` before a sum with a
/// [`Mix`]; nothing without one. `rows` is the alias of the summed rows, the outer row `at.row`.
fn mix_open(w: &mut Writer, mix: Option<&Mix>, rows: &Ident, at: At) -> Result<(), RenderError> {
    let Some(mix) = mix else {
        return Ok(());
    };
    w.push("CASE WHEN ");
    w.push(crate::money::MIXED_FUNCTION);
    w.push("(");
    if let Some(owner) = &mix.owner {
        w.push("bool_and(");
        w.ident(rows);
        w.push(".");
        w.ident(&mix.term);
        w.push(" = ");
        column(w, owner, None, at)?;
        w.push(") IS FALSE");
    } else {
        w.push("count(DISTINCT ");
        w.ident(rows);
        w.push(".");
        w.ident(&mix.term);
        w.push(") > 1");
    }
    w.push(", ");
    w.ident(at.row);
    w.push(".\"id\", ");
    w.push(&at.field.to_string());
    w.push(") = 0 THEN ");
    Ok(())
}

/// ` END` after a sum with a [`Mix`].
fn mix_close(w: &mut Writer, mix: Option<&Mix>) {
    if mix.is_some() {
        w.push(" END");
    }
}

/// `(SELECT <value> FROM (SELECT zn_money_d("zn$k<k>"."r") AS "d" FROM (SELECT <decimals> AS "r"
/// OFFSET 0) AS "zn$k<k>" OFFSET 0) AS "zn$m<k>")`: `value` with its currency's decimals at hand.
fn money(w: &mut Writer, m: &Money, at: At) -> Result<(), RenderError> {
    let outer = &m.currency.alias;
    // An insert's target row has nothing stored: its currency is the new value, its tenant `$1`.
    let stored_row = *outer != *at.sub.target || at.sub.stored;
    if stored_row && *outer != *at.sub.target && !w.in_scope(outer) {
        return Err(RenderError::UnknownAlias(outer.as_str().to_owned()));
    }
    let k = w.fence();
    w.push("(SELECT ");
    node(
        w,
        &m.value,
        At {
            money: Some(k),
            ..at
        },
    )?;
    w.push(" FROM (SELECT ");
    w.push(crate::money::DECIMALS_FUNCTION);
    w.push("(\"zn$k");
    w.push(&k.to_string());
    w.push("\".\"r\") AS \"d\" FROM (SELECT ");
    let tenant = stored_row.then(|| format!("\"{}\"", outer.as_str()));
    crate::money::decimals(w, &m.table, tenant.as_deref(), |w| {
        column(w, &m.currency, None, at)
    })?;
    w.push(" AS \"r\" OFFSET 0) AS \"zn$k");
    w.push(&k.to_string());
    w.push("\" OFFSET 0) AS \"zn$m");
    w.push(&k.to_string());
    w.push("\")");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_constants() {
        assert_eq!(pow(0), "1");
        assert_eq!(pow(3), "1000");
        assert_eq!(unit(0), "1");
        assert_eq!(unit(1), "0.1");
        assert_eq!(unit(3), "0.001");
        assert_eq!(pow(255).len(), 256);
        assert_eq!(unit(255).len(), 257);
    }

    #[test]
    fn canonical_literals() {
        for ok in [
            "0",
            "-0",
            "7",
            "-12",
            "0.5",
            "-0.25",
            "10.000",
            "1234567890123456789012345678901234567890",
        ] {
            assert_eq!(canonical(ok), Ok(()), "{ok}");
        }
        for bad in [
            "", "-", "01", "-01", "1.", ".5", "1e3", "+1", " 1", "1 ", "1.2.3", "--1", "0x1",
            "1,5", "NaN", "Infinity", "١",
        ] {
            assert_eq!(
                canonical(bad),
                Err(RenderError::MalformedDecimal),
                "{bad:?}"
            );
        }
    }
}
