//! Formula computes to the query model (docs/decisions.md 4 "Module authoring"; contracts-next 1.5):
//! a field's [`Formula`] becomes a `zn_sql::query::Expr` on the row at an alias, compiled once per
//! installed registry (formulas have no `$ctx`), so the write path computes it in the statement that
//! writes its inputs, or in a `Recompute` after the child writes.
//!
//! - A field of the row is a column read as its declared type ([`Stored`] from the field kind:
//!   `decimal(p,s)` is `Fixed`, `int`, `money` and the integer system columns `Exact`).
//! - A `ref` path is a [`Related`] hop per `ref` (aliases `f1`, `f2`, ...: names the filter compiler
//!   (`t<n>`) and the read joins never give); a `sum` a [`Sum`] over `children` or `ref_many` rows.
//! - A field computed by a formula and not stored has no column: its formula is inlined where it is
//!   read. A stored formula field is a column: the statement computing both inlines the earlier one
//!   (zn-sql, `Plan::formulas` gives the order).
//! - Trusted (decisions 2.2): computes read without the caller's scope. Every mistake here is one
//!   `zn check` refuses first, so the errors are internal (`ZN-F299`), except a formula past
//!   `MAX_EXPR_NODES` nodes, where compiling stops (`ZN-E271`, as `zn check` reports it).

use std::sync::LazyLock;

use zn_sql::Ident;
use zn_sql::query::{
    Col, CurrencyTable, Expr, Mix, Money, Related, Rows, Scale, Stored, Sum, TableRef,
};
use zn_sql::render::MAX_EXPR_NODES;

use super::{CompileError, Compiler, Ctx, Date, INLINE_COMPANIES};
use crate::check::code;
use crate::manifest::{Arith, FieldKind, Formula, FormulaScale, OpNode, Rounding};
use crate::physical::{LINK_SOURCE, LINK_TARGET};
use crate::registry::{Field, Model, ModelRef, Registry, Storage};

/// Formulas nest at most this deep, inlined fields included (`zn check` refuses deeper ones,
/// `ZN-E230`); the bound keeps the compile's recursion finite even on a cycle.
const MAX_FORMULA_DEPTH: usize = 64;

/// System columns a formula may read: the integer ones (`int8`, stored as written).
const INTEGER_SYSTEM_COLUMNS: [&str; 4] = ["id", "version", "created_by", "updated_by"];

/// The context a formula compile runs under: none of its values is ever read (formulas have no
/// `$ctx` or `$date`), so it holds no user, company or tenant.
static NO_CALLER: LazyLock<Ctx> = LazyLock::new(|| Ctx {
    user: None,
    company: None,
    companies: super::Companies::Listed(Vec::new()),
    tenant: 0,
    today: Date::UNIX_EPOCH,
    zone: std::borrow::Cow::Borrowed(crate::compile::UTC),
    inline_companies: INLINE_COMPANIES,
    filter_limits: crate::compile::FilterLimits::DEFAULT,
});

/// Where a path ends: at a value, or at a relation a `sum` adds `of` over.
#[derive(Clone, Copy)]
enum Leaf<'f> {
    Value,
    Sum(&'f Formula),
}

/// One formula compile: the aliases given so far and how deep it is.
struct Walk {
    next: usize,
    depth: usize,
    /// Nodes built so far, as zn-sql counts them once rendered.
    nodes: usize,
    /// What a sum of money met here is checked against (docs/decisions.md 7.20 part 5): the
    /// formula's own target, or the inlined formula's being compiled.
    into: Into,
}

/// The target a sum of children's money adds into, for its currency check ([`Mix`]).
#[derive(Clone)]
enum Into {
    /// Not a number target that holds money (or inside a sum's term): no check.
    Unchecked,
    /// A `decimal`: the rows in one currency.
    Decimal,
    /// A `money` field: every row in the currency its `ref` column (on the formula's row) names.
    Money(Col),
}

impl<'a> Compiler<'a> {
    /// A compiler for formulas only ([`Compiler::formula`]): no caller, because formulas read no
    /// `$ctx`. Built once per registry by `zn_logic::Plan`.
    #[must_use]
    pub fn for_formulas(reg: &'a Registry) -> Self {
        Self::new(reg, &NO_CALLER)
    }

    /// The formula of `field` on `model` as an [`Expr`] at `alias`: fields become columns, `ref`
    /// paths [`Related`] hops (aliases `f1`, `f2`, ...), `sum` a [`Sum`] over the relation. Trusted
    /// (computes read without the caller's scope, decisions 2.2); the field must be a formula compute
    /// that passed `zn check`.
    ///
    /// # Errors
    /// `ZN-E271` when the formula passes [`MAX_EXPR_NODES`] nodes with the formulas it reads
    /// inlined (compiling stops there); `ZN-F299` internal (a registry handle from another
    /// registry, a field that is not a formula, a formula `zn check` refuses). Neither after a
    /// clean `zn check`.
    pub fn formula(
        &mut self,
        model: ModelRef,
        field: &str,
        alias: &Ident,
    ) -> Result<Expr, Vec<CompileError>> {
        let fallback = Expr::Lit("0".to_owned());
        let Some(m) = self.model(model) else {
            return self.finish(fallback);
        };
        let Some(formula) = m
            .field(field)
            .and_then(|f| f.compute.as_ref())
            .and_then(|c| c.formula.as_ref())
        else {
            self.error(
                code::INTERNAL,
                "",
                format!("{:?} has no formula field {field:?}", m.id),
                None,
            );
            return self.finish(fallback);
        };
        let Some(target) = m.field(field) else {
            return self.finish(fallback);
        };
        let mut walk = Walk {
            next: 1,
            depth: 0,
            nodes: 0,
            into: Into::Unchecked,
        };
        let expr = self.money_formula(m, target, alias, formula, "", &mut walk);
        self.finish(expr.unwrap_or(fallback))
    }

    fn formula_node(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        f: &Formula,
        at: &str,
        walk: &mut Walk,
    ) -> Option<Expr> {
        if walk.depth >= MAX_FORMULA_DEPTH {
            // Only formulas it inlines can take it here (`zn check` caps one formula's own depth,
            // ZN-E230, and refuses cycles, ZN-E275): too large for one statement.
            self.error(
                code::FORMULA_SIZE,
                at,
                format!(
                    "the formula nests deeper than {MAX_FORMULA_DEPTH} once the formulas it reads are inlined"
                ),
                Some("split it into stored intermediate formula fields, or simplify it".to_owned()),
            );
            return None;
        }
        if !self.formula_spend(walk, 1, at) {
            return None;
        }
        walk.depth += 1;
        let out = match f {
            Formula::Field(n) => {
                let segments: Vec<&str> = n.field.split('.').collect();
                self.formula_path(model, alias, &segments, Leaf::Value, at, walk)
            }
            Formula::Value(v) => Some(Expr::Lit(v.value.clone())),
            Formula::Sum(s) => {
                let segments: Vec<&str> = s.path.split('.').collect();
                self.formula_path(model, alias, &segments, Leaf::Sum(&s.of), at, walk)
            }
            Formula::Op(o) => self.formula_op(model, alias, o, at, walk),
        };
        walk.depth -= 1;
        out
    }

    fn formula_op(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        o: &OpNode,
        at: &str,
        walk: &mut Walk,
    ) -> Option<Expr> {
        if o.args.len() != o.op.arity() {
            self.internal(at, format!("{:?} takes {} arguments", o.op, o.op.arity()));
            return None;
        }
        // A `mul` with a scale is two nodes: the product and its cut.
        if o.op == Arith::Mul && o.scale.is_some() && !self.formula_spend(walk, 1, at) {
            return None;
        }
        let mut args = Vec::with_capacity(o.args.len());
        for (i, a) in o.args.iter().enumerate() {
            args.push(Box::new(self.formula_node(
                model,
                alias,
                a,
                &format!("{at}/args/{i}"),
                walk,
            )?));
        }
        let mode = sql_mode(o.mode.unwrap_or_default());
        let scale = match o.scale {
            None => None,
            Some(FormulaScale::Digits(s)) => {
                if let Ok(s) = u8::try_from(s) {
                    Some(Scale::Digits(s))
                } else {
                    self.internal(&format!("{at}/scale"), "the scale is above 255".to_owned());
                    return None;
                }
            }
            // The decimals of the nearest enclosing money ([`Compiler::money_formula`] wraps every
            // money formula that cuts to its currency), read once per record (docs/decisions.md 7.20
            // part 5).
            Some(FormulaScale::Currency) => Some(Scale::Currency),
        };
        let mut args = args.into_iter();
        let (a, b) = (args.next()?, args.next());
        Some(match (o.op, b, scale) {
            (Arith::Add, Some(b), None) => Expr::Add(a, b),
            (Arith::Sub, Some(b), None) => Expr::Sub(a, b),
            (Arith::Mul, Some(b), None) => Expr::Mul(a, b),
            (Arith::Mul, Some(b), Some(scale)) => Expr::Round {
                arg: Box::new(Expr::Mul(a, b)),
                scale,
                mode,
            },
            (Arith::Div, Some(den), Some(scale)) => Expr::Div {
                num: a,
                den,
                scale,
                mode,
            },
            (Arith::Round, None, Some(scale)) => Expr::Round {
                arg: a,
                scale,
                mode,
            },
            _ => {
                self.internal(at, format!("{:?} has the wrong scale", o.op));
                return None;
            }
        })
    }

    /// The path `segments` from the row of `model` at `alias`, ending at a value or a sum; `at`
    /// points at the formula node that names the path.
    fn formula_path(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        segments: &[&str],
        leaf: Leaf<'_>,
        at: &str,
        walk: &mut Walk,
    ) -> Option<Expr> {
        let (&name, rest) = segments.split_first()?;
        let Some(field) = model.field(name) else {
            if rest.is_empty()
                && matches!(leaf, Leaf::Value)
                && INTEGER_SYSTEM_COLUMNS.contains(&name)
            {
                let column = self.ident(name)?;
                return Some(Expr::col(Col {
                    alias: alias.clone(),
                    column,
                }));
            }
            self.internal(at, format!("{:?} has no field {name:?}", model.id));
            return None;
        };
        let target = field.target.and_then(|t| self.reg.get(t));
        match (rest, leaf, &field.kind, &field.storage, target) {
            ([], Leaf::Value, _, Storage::Column(c), _) => {
                let Some(stored) = stored(&field.kind) else {
                    self.internal(at, format!("{name:?} is not a number field"));
                    return None;
                };
                Some(Expr::Col {
                    col: Col {
                        alias: alias.clone(),
                        column: c.clone(),
                    },
                    stored,
                })
            }
            ([], Leaf::Value, _, Storage::Virtual, _) => {
                self.inlined(model, field, alias, at, walk)
            }
            ([], Leaf::Sum(of), FieldKind::Children { inverse, .. }, _, Some(target)) => {
                let Some(inverse) = target.field(inverse).and_then(Field::column).cloned() else {
                    self.internal(at, format!("the inverse of {name:?} is not a column"));
                    return None;
                };
                let a = self.formula_alias(walk)?;
                let (of, mix) = self.sum_term(target, &a, of, &format!("{at}/of"), walk)?;
                Some(Expr::Sum(Box::new(Sum {
                    rows: Rows::Children {
                        from: TableRef {
                            table: target.table.clone(),
                            alias: a,
                        },
                        inverse,
                    },
                    of,
                    mix,
                })))
            }
            ([], Leaf::Sum(of), FieldKind::RefMany { .. }, Storage::Link(link), Some(target)) => {
                let l = self.formula_alias(walk)?;
                let a = self.formula_alias(walk)?;
                let (source, target_col) = (self.ident(LINK_SOURCE)?, self.ident(LINK_TARGET)?);
                let (of, mix) = self.sum_term(target, &a, of, &format!("{at}/of"), walk)?;
                Some(Expr::Sum(Box::new(Sum {
                    rows: Rows::Links {
                        link: TableRef {
                            table: link.clone(),
                            alias: l,
                        },
                        source,
                        target: target_col,
                        from: TableRef {
                            table: target.table.clone(),
                            alias: a,
                        },
                    },
                    of,
                    mix,
                })))
            }
            ([_, ..], _, FieldKind::Ref { .. }, Storage::Column(c), Some(target)) => {
                // The hop and the ref column it reads.
                if !self.formula_spend(walk, 2, at) {
                    return None;
                }
                let a = self.formula_alias(walk)?;
                let value = self.formula_path(target, &a, rest, leaf, at, walk)?;
                Some(Expr::Related(Box::new(Related {
                    column: Col {
                        alias: alias.clone(),
                        column: c.clone(),
                    },
                    from: TableRef {
                        table: target.table.clone(),
                        alias: a,
                    },
                    value,
                })))
            }
            _ => {
                self.internal(at, format!("{name:?} cannot be read here by a formula"));
                None
            }
        }
    }

    /// A formula field without a column: its own formula, on the same row.
    fn inlined(
        &mut self,
        model: &'a Model,
        field: &Field,
        alias: &Ident,
        at: &str,
        walk: &mut Walk,
    ) -> Option<Expr> {
        let Some(formula) = field.compute.as_ref().and_then(|c| c.formula.as_ref()) else {
            self.internal(
                at,
                format!("{:?} is not stored and not a formula", field.name),
            );
            return None;
        };
        // The field node read here is replaced by the formula, not rendered itself.
        walk.nodes = walk.nodes.saturating_sub(1);
        self.money_formula(model, field, alias, formula, at, walk)
    }

    /// Charges `n` nodes; `false` (with `ZN-E271`) once the formula passes [`MAX_EXPR_NODES`], so a
    /// chain of inlined formulas that each read the one before twice stops at the limit instead of
    /// growing exponentially (rule 18).
    fn formula_spend(&mut self, walk: &mut Walk, n: usize, at: &str) -> bool {
        walk.nodes = walk.nodes.saturating_add(n);
        if walk.nodes <= MAX_EXPR_NODES {
            return true;
        }
        if !self.errors.iter().any(|e| e.code == code::FORMULA_SIZE) {
            self.error(
                code::FORMULA_SIZE,
                at,
                format!(
                    "the formula has more than {MAX_EXPR_NODES} nodes once the formulas it reads are inlined"
                ),
                Some("split it into stored intermediate formula fields, or simplify it".to_owned()),
            );
        }
        false
    }

    fn formula_alias(&mut self, walk: &mut Walk) -> Option<Ident> {
        let n = walk.next;
        walk.next += 1;
        self.ident(&format!("f{n}"))
    }

    fn internal(&mut self, at: &str, message: String) {
        self.error(code::INTERNAL, at, message, None);
    }

    // ── Money (docs/decisions.md 7.20 part 5, MO2b) ──

    /// `formula`, the formula of `field` on `model` at `alias`, with the money check of what it adds
    /// into: its sums of children's money get their [`Mix`] against `field` (a `money` field's
    /// currency, a `decimal`'s one currency), and a money formula that cuts to its currency is
    /// wrapped in an [`Expr::Money`] naming that currency, so its cuts read the record's decimals once
    /// (an inlined money formula of another field wraps its own: the innermost money wins).
    fn money_formula(
        &mut self,
        model: &'a Model,
        field: &Field,
        alias: &Ident,
        formula: &Formula,
        at: &str,
        walk: &mut Walk,
    ) -> Option<Expr> {
        let currency = match &field.kind {
            FieldKind::Money { currency } => {
                let Some(column) = model.field(currency).and_then(Field::column).cloned() else {
                    self.internal(at, format!("the currency {currency:?} is not a column"));
                    return None;
                };
                Some(Col {
                    alias: alias.clone(),
                    column,
                })
            }
            _ => None,
        };
        let into = match (&field.kind, &currency) {
            (_, Some(c)) => Into::Money(c.clone()),
            (FieldKind::Decimal { .. }, None) => Into::Decimal,
            _ => Into::Unchecked,
        };
        let outer = std::mem::replace(&mut walk.into, into);
        let value = self.formula_node(model, alias, formula, at, walk);
        walk.into = outer;
        let value = value?;
        let Some(currency) = currency.filter(|_| formula.has_currency_cut()) else {
            return Some(value);
        };
        // The hop to the decimals: one node and the currency column it reads (zn-sql adds its two
        // fences, which `zn check`'s `ZN-E271` counts on this expression).
        if !self.formula_spend(walk, 2, at) {
            return None;
        }
        let table = self.currency_table(at)?;
        Some(Expr::Money(Box::new(Money {
            currency,
            table,
            value,
        })))
    }

    /// A sum's term `of` on the `term` rows at `alias`, compiled with no check of its own (`zn check`
    /// refuses money read in a sum inside a sum, `ZN-E472`), and the sum's [`Mix`] when the term reads
    /// money and the sum adds into money or a decimal: its rows' currency column against the target's.
    fn sum_term(
        &mut self,
        term: &'a Model,
        alias: &Ident,
        of: &Formula,
        at: &str,
        walk: &mut Walk,
    ) -> Option<(Expr, Option<Mix>)> {
        let outer = std::mem::replace(&mut walk.into, Into::Unchecked);
        let value = self.formula_node(term, alias, of, at, walk);
        walk.into = outer;
        let value = value?;
        let owner = match &walk.into {
            Into::Unchecked => return Some((value, None)),
            Into::Decimal => None,
            Into::Money(c) => Some(c.clone()),
        };
        let Some(currency) = money_read(term, of) else {
            return Some((value, None));
        };
        let Some(column) = term.field(currency).and_then(Field::column).cloned() else {
            self.internal(at, format!("the currency {currency:?} is not a column"));
            return None;
        };
        // The check is one node more than the sum, and into money the owner's currency read.
        let extra = if owner.is_some() { 2 } else { 1 };
        if !self.formula_spend(walk, extra, at) {
            return None;
        }
        Some((
            value,
            Some(Mix {
                term: column,
                owner,
            }),
        ))
    }

    /// The currency model's table and decimals column; an internal error without the capability
    /// (`zn check` refuses a money field then, `ZN-E473`).
    fn currency_table(&mut self, at: &str) -> Option<CurrencyTable> {
        let currency = self.reg.currency();
        let found = currency.and_then(|c| {
            let model = self.reg.get(c.model)?;
            let decimals = model.field(&c.decimals).and_then(Field::column)?.clone();
            Some(CurrencyTable {
                table: model.table.clone(),
                decimals,
            })
        });
        if found.is_none() {
            self.internal(
                at,
                "a currency cut with no model holding currencies (capabilities.currency)"
                    .to_owned(),
            );
        }
        found
    }
}

/// The currency field (on `model`) of the money a sum's term `of` reads on its own row, if any:
/// `zn check` admits money of one currency only there (`ZN-E472`), so the first one met is it.
fn money_read<'m>(model: &'m Model, of: &Formula) -> Option<&'m str> {
    match of {
        Formula::Value(_) | Formula::Sum(_) => None,
        Formula::Field(n) if n.field.contains('.') => None,
        Formula::Field(n) => match &model.field(&n.field)?.kind {
            FieldKind::Money { currency } => Some(currency.as_str()),
            _ => None,
        },
        Formula::Op(o) => o.args.iter().find_map(|a| money_read(model, a)),
    }
}

/// How a number field's column stores a value: `decimal(p,s)` rounds to `s` and refuses past `p`;
/// `int` and `money` (unconstrained `numeric`) store it as written. `None` for any other kind.
#[must_use]
fn stored(kind: &FieldKind) -> Option<Stored> {
    match kind {
        FieldKind::Decimal { precision, scale } => Some(Stored::Fixed {
            precision: *precision,
            scale: *scale,
        }),
        FieldKind::Int | FieldKind::Money { .. } => Some(Stored::Exact),
        _ => None,
    }
}

fn sql_mode(mode: Rounding) -> zn_sql::query::Rounding {
    match mode {
        Rounding::HalfUp => zn_sql::query::Rounding::HalfUp,
        Rounding::HalfEven => zn_sql::query::Rounding::HalfEven,
        Rounding::Down => zn_sql::query::Rounding::Down,
        Rounding::Up => zn_sql::query::Rounding::Up,
        Rounding::Floor => zn_sql::query::Rounding::Floor,
        Rounding::Ceiling => zn_sql::query::Rounding::Ceiling,
    }
}

#[cfg(test)]
mod tests;
