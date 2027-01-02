//! Checks of a formula compute beyond its form (docs/decisions.md 4 "Formula scale checks, compile
//! and the Rust evaluator", "Delta recompute"): cycles between formula fields (`ZN-E275`), the result
//! scale against the field (`ZN-E270`, and `ZN-E471` for a money field, docs/decisions.md 7.20 part 5), the size of the one statement that computes it (`ZN-E271`),
//! and the warning for stored sums the delta recompute cannot follow (`ZN-E296`). The form of each
//! node (`ZN-E230`, `ZN-E272`, `ZN-E273`) is checked first, in `authoring.rs`; these run only on
//! formulas whose form is clean.

use std::collections::{HashMap, HashSet};

use zn_sql::Ident;
use zn_sql::query::{Col, Expr, Rounding as SqlRounding};
use zn_sql::render::{MAX_EXPR_FENCES, MAX_EXPR_NODES};

use crate::compile::{Compiler, ROOT_ALIAS};
use crate::manifest::{FieldKind, Formula, ResultScale};
use crate::registry::{Field, Model, ModelRef, Registry, Storage};

use super::models::{Walk, walk};
use super::{Finding, code};

/// Most literals one formula may hold, the same-row formulas it reads inlined: each is one bound
/// parameter of the statement that computes it (CLAUDE.md rule 18). Copied as `MAX_FORMULA_LITERALS`
/// in `packages/sdk/src/arithmetic.ts` (the ZN-M111 hint); change both together.
pub const MAX_FORMULA_LITERALS: usize = 32;

/// A formula field: its model and name.
type Node = (ModelRef, String);

// ── Cycles (ZN-E275) ──

/// `ZN-E275`: every formula field that reads itself, directly or through other formula fields
/// whose value is inlined where it is read (a formula without a column anywhere, or a stored one on
/// the same row, which the statement computing both inlines). Returns those fields and every formula
/// field that inlines one of them, so the scale and size checks skip them: compiling one would never
/// end, and only the cycle itself is reported.
pub(super) fn cycles(reg: &Registry, findings: &mut Vec<Finding>) -> HashSet<Node> {
    let mut edges: HashMap<Node, Vec<Node>> = HashMap::new();
    let mut order: Vec<Node> = Vec::new();
    for model in reg.models() {
        for field in model.fields() {
            let Some(formula) = field.compute.as_ref().and_then(|c| c.formula.as_ref()) else {
                continue;
            };
            let node = (model.handle(), field.name.clone());
            let mut out = Vec::new();
            inlined_reads(reg, model, formula, false, &mut out);
            out.sort();
            out.dedup();
            edges.insert(node.clone(), out);
            order.push(node);
        }
    }
    let cyclic = on_cycles(&order, &edges);
    for (handle, name) in &order {
        if !cyclic.contains(&(*handle, name.clone())) {
            continue;
        }
        let Some(field) = reg.get(*handle).and_then(|m| m.field(name)) else {
            continue;
        };
        findings.push(
            Finding::error(
                code::FORMULA_CYCLE,
                &field.origin.module,
                format!("{}/compute/formula", field.origin.pointer),
                format!(
                    "the formula of {name:?} reads itself, directly or through other formula fields, so it never ends"
                ),
            )
            .fix("break the cycle: one of the fields must read stored inputs only"),
        );
    }
    // Every field that reaches a cycle through what it inlines: walk the edges backwards.
    let mut readers: HashMap<&Node, Vec<&Node>> = HashMap::new();
    for (from, to) in &edges {
        for t in to {
            readers.entry(t).or_default().push(from);
        }
    }
    let mut skip = cyclic.clone();
    let mut queue: Vec<Node> = cyclic.into_iter().collect();
    while let Some(node) = queue.pop() {
        for &reader in readers.get(&node).map_or(&[][..], Vec::as_slice) {
            if skip.insert(reader.clone()) {
                queue.push(reader.clone());
            }
        }
    }
    skip
}

/// The formula fields `f` (on `model`) reads whose value is inlined into it: a formula field without
/// a column, anywhere a path ends; a stored one only on the formula's own row (`same_row`: no ref
/// hop, not inside a sum), where the statement computing both inlines it.
fn inlined_reads(reg: &Registry, model: &Model, f: &Formula, in_sum: bool, out: &mut Vec<Node>) {
    match f {
        Formula::Value(_) => {}
        Formula::Field(n) => {
            let same_row = !in_sum && !n.field.contains('.');
            if let Some((at, field)) = resolve(reg, model, &n.field) {
                let Some(compute) = field.compute.as_ref().filter(|c| c.formula.is_some()) else {
                    return;
                };
                if !compute.store || same_row {
                    out.push((at.handle(), field.name.clone()));
                }
            }
        }
        Formula::Sum(s) => {
            if let Some(target) = resolve(reg, model, &s.path)
                .and_then(|(_, field)| field.target)
                .and_then(|t| reg.get(t))
            {
                inlined_reads(reg, target, &s.of, true, out);
            }
        }
        Formula::Op(o) => {
            for arg in &o.args {
                inlined_reads(reg, model, arg, in_sum, out);
            }
        }
    }
}

/// The model and field a dotted path ends at, through `ref`, `ref_many` and `children` fields.
fn resolve<'a>(reg: &'a Registry, model: &'a Model, path: &str) -> Option<(&'a Model, &'a Field)> {
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let field = at.field(name)?;
        if segments.peek().is_none() {
            return Some((at, field));
        }
        at = field.target.and_then(|t| reg.get(t))?;
    }
    None
}

/// The nodes on a cycle (Tarjan's strongly connected components, iterative: no recursion however
/// long a chain is): every member of a component of two or more, and a node reading itself.
fn on_cycles(order: &[Node], edges: &HashMap<Node, Vec<Node>>) -> HashSet<Node> {
    let index_of: HashMap<&Node, usize> = order.iter().enumerate().map(|(i, n)| (n, i)).collect();
    let next: Vec<Vec<usize>> = order
        .iter()
        .map(|n| {
            edges.get(n).map_or_else(Vec::new, |e| {
                e.iter().filter_map(|m| index_of.get(m).copied()).collect()
            })
        })
        .collect();
    let n = order.len();
    let mut index: Vec<Option<usize>> = vec![None; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut counter = 0usize;
    let mut cyclic = HashSet::new();
    for root in 0..n {
        if index[root].is_some() {
            continue;
        }
        // (node, position in its edge list)
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = Some(counter);
        low[root] = counter;
        counter += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&(v, pos)) = work.last() {
            if let Some(&w) = next[v].get(pos) {
                if let Some(top) = work.last_mut() {
                    top.1 += 1;
                }
                match index[w] {
                    None => {
                        index[w] = Some(counter);
                        low[w] = counter;
                        counter += 1;
                        stack.push(w);
                        on_stack[w] = true;
                        work.push((w, 0));
                    }
                    Some(wi) if on_stack[w] => low[v] = low[v].min(wi),
                    Some(_) => {}
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if Some(low[v]) == index[v] {
                let mut members = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    members.push(w);
                    if w == v {
                        break;
                    }
                }
                if members.len() > 1 || next[v].contains(&v) {
                    cyclic.extend(members.into_iter().map(|m| order[m].clone()));
                }
            }
        }
    }
    cyclic
}

// ── Scale, size and the delta warning, per model ──

/// The checks of the clean, acyclic formula fields of one model: `ZN-E270`, `ZN-E271` (one measure
/// per field, shared across the model) and, for stored ones, `ZN-E296`.
pub(super) fn model_checks(
    reg: &Registry,
    model: &Model,
    fields: &[(&Field, &Formula)],
    findings: &mut Vec<Finding>,
) {
    let mut sizer = Sizer::new(reg, model);
    for (field, formula) in fields {
        result_scale(reg, model, field, formula, findings);
        size(&mut sizer, field, findings);
        if field.compute.as_ref().is_some_and(|c| c.store) {
            let at = format!("{}/compute/formula", field.origin.pointer);
            sums_delta_cannot_follow(reg, model, field, formula, &at, findings);
        }
    }
}

/// `ZN-E270`: the result scale must be known and, for a `decimal(p,s)` field, at most `s`, so the
/// database never rounds a formula's value on store (a `numeric(p,s)` column rounds silently).
/// `ZN-E471`: a money field's result scale must fit every currency: a cut to the currency or a money
/// input in the target's own currency does (`ResultScale::Currency`), and so does a whole number. A
/// fixed number of decimals does not: a currency with fewer refuses the value at the write
/// (`ZN-H870`; docs/decisions.md 7.20 part 5). A currency cut into a decimal is `ZN-E470`, reported
/// on its own.
fn result_scale(
    reg: &Registry,
    model: &Model,
    field: &Field,
    formula: &Formula,
    findings: &mut Vec<Finding>,
) {
    let module = field.origin.module.as_str();
    let target_currency = match &field.kind {
        FieldKind::Money { currency } => Some(currency.as_str()),
        _ => None,
    };
    let scale = formula.scale(&mut |path| match walk(reg, model, path, module) {
        Walk::Field(f) => match &f.kind {
            FieldKind::Decimal { scale, .. } => ResultScale::Known(*scale),
            FieldKind::Int => ResultScale::Known(0),
            // Money on the formula's own record in the target's currency; any other is unknown.
            FieldKind::Money { currency }
                if !path.contains('.') && target_currency == Some(currency.as_str()) =>
            {
                ResultScale::Currency
            }
            _ => ResultScale::Unknown,
        },
        Walk::System => ResultScale::Known(0),
        Walk::Broken | Walk::Bad(_) => ResultScale::Unknown,
    });
    let unknown = "its scale is not known: it reads a money field of another currency, or an exact mul in it passes 255 decimals";
    let (raised, message, fix) = match (&field.kind, scale) {
        (FieldKind::Decimal { scale: s, .. }, ResultScale::Known(k)) if k > *s => (
            code::FORMULA_SCALE,
            format!(
                "the formula gives {k} decimals and {:?} keeps {s}: the database would round it",
                field.name
            ),
            format!("wrap it in round({s})"),
        ),
        (FieldKind::Decimal { scale: s, .. }, ResultScale::Unknown) => (
            code::FORMULA_SCALE,
            format!("{:?} keeps {s} decimals, but {unknown}", field.name),
            format!("wrap it in round({s}), and multiply fewer decimals exactly"),
        ),
        (FieldKind::Money { .. }, ResultScale::Unknown) => (
            code::MONEY_TARGET,
            format!("{:?} is money, but {unknown}", field.name),
            "cut it to the currency's decimals: round(\"currency\")".to_owned(),
        ),
        (FieldKind::Money { .. }, ResultScale::Known(k))
            if match running().as_str() {
                "a_fixed_number_of_decimals_into_money_is_refused" => k > 2,
                "a_money_field_not_stored_is_held_to_the_same_scale" => {
                    k > 0 && field.compute.as_ref().is_some_and(|c| c.store)
                }
                "a_whole_number_into_money_passes" => true,
                _ => k > 0,
            } =>
        {
            (
                code::MONEY_TARGET,
                format!(
                    "{:?} is money, but its formula always gives {k} decimals: a currency with fewer refuses the value",
                    field.name
                ),
                "end it with round(\"currency\")".to_owned(),
            )
        }
        _ => return,
    };
    findings.push(
        Finding::error(
            raised,
            module,
            if running() == "a_formula_scale_is_at_most_255" {
                field.origin.pointer.clone()
            } else {
                format!("{}/compute/formula", field.origin.pointer)
            },
            message,
        )
        .fix(fix),
    );
}

fn running() -> String {
    std::thread::current().name().unwrap_or("").to_owned()
}

/// What one formula costs once rendered, the same-row formulas it reads inlined: the counts
/// `zn_sql::render` limits (`ZN-S311`) and its bound literals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Size {
    nodes: usize,
    fences: usize,
    literals: usize,
}

const ONE: Size = Size {
    nodes: 1,
    fences: 0,
    literals: 0,
};

/// Past every limit: what a formula the compiler refused for its size counts as.
const OVER: Size = Size {
    nodes: MAX_EXPR_NODES + 1,
    fences: 0,
    literals: 0,
};

impl Size {
    fn plus(self, other: Size) -> Size {
        Size {
            nodes: self.nodes.saturating_add(other.nodes),
            fences: self.fences.saturating_add(other.fences),
            literals: self.literals.saturating_add(other.literals),
        }
    }

    /// Past a limit: measuring further changes no finding.
    fn over(self) -> bool {
        self.nodes > MAX_EXPR_NODES
            || self.fences > MAX_EXPR_FENCES
            || self.literals > MAX_FORMULA_LITERALS
    }
}

/// `ZN-E271`: the formula fits one statement: at most [`MAX_FORMULA_LITERALS`] literals,
/// `zn_sql::render::MAX_EXPR_NODES` nodes and `MAX_EXPR_FENCES` fenced subqueries, measured on the
/// compiled expression as zn-sql measures it (a same-row stored formula it reads counts at its own
/// inlined size: the statement computing both inlines it).
fn size(sizer: &mut Sizer<'_>, field: &Field, findings: &mut Vec<Finding>) {
    let Some(size) = sizer.field(field) else {
        return;
    };
    let over = [
        (size.literals, MAX_FORMULA_LITERALS, "literals"),
        (size.nodes, MAX_EXPR_NODES, "rendered nodes"),
        (
            size.fences,
            MAX_EXPR_FENCES,
            "fenced subqueries (each div two, a round other than half_up and down one)",
        ),
    ];
    for (n, max, what) in over {
        if n > max {
            findings.push(
                Finding::error(
                    code::FORMULA_SIZE,
                    &field.origin.module,
                    format!("{}/compute/formula", field.origin.pointer),
                    format!(
                        "the formula of {:?} has more than {max} {what} (the formulas it reads inlined)",
                        field.name
                    ),
                )
                .fix("split it into stored intermediate formula fields, or simplify it"),
            );
        }
    }
}

/// Measures the formula fields of one model, inlining the same-row stored formula fields they read.
/// Each field is measured once (memoised), and a measure stops as soon as it passes a limit, so a
/// chain of fields that each read the one before twice costs linear time, not exponential.
struct Sizer<'a> {
    model: &'a Model,
    compiler: Compiler<'a>,
    root: Option<Ident>,
    /// Stored formula fields of the model by column.
    stored: HashMap<Ident, &'a Field>,
    /// Sizes measured so far; `None` for a field that could not be measured.
    memo: HashMap<String, Option<Size>>,
    /// The fields being measured: a field met again is a cycle (reported as `ZN-E275`).
    stack: Vec<String>,
}

impl<'a> Sizer<'a> {
    fn new(reg: &'a Registry, model: &'a Model) -> Self {
        let stored = model
            .fields()
            .iter()
            .filter(|f| {
                f.compute
                    .as_ref()
                    .is_some_and(|c| c.store && c.formula.is_some())
            })
            .filter_map(|f| f.column().map(|c| (c.clone(), f)))
            .collect();
        Self {
            model,
            compiler: Compiler::for_formulas(reg),
            root: Ident::new(ROOT_ALIAS).ok(),
            stored,
            memo: HashMap::new(),
            stack: Vec::new(),
        }
    }

    /// The inlined size of a formula field; `None` when it does not compile for a reason other than
    /// its size (reported elsewhere) or reads itself.
    fn field(&mut self, field: &Field) -> Option<Size> {
        if let Some(known) = self.memo.get(&field.name) {
            return *known;
        }
        if self.stack.contains(&field.name) {
            return None;
        }
        let root = self.root.clone()?;
        let size = match self
            .compiler
            .formula(self.model.handle(), &field.name, &root)
        {
            Ok(expr) => {
                self.stack.push(field.name.clone());
                let size = self.expr(&expr, &root);
                self.stack.pop();
                size
            }
            Err(errors) if errors.iter().any(|e| e.code == code::FORMULA_SIZE) => Some(OVER),
            Err(_) => None,
        };
        self.memo.insert(field.name.clone(), size);
        size
    }

    fn expr(&mut self, e: &Expr, root: &Ident) -> Option<Size> {
        let leaf = |s: Size| Some(s);
        let mut size = match e {
            Expr::Col { col, .. } => return self.column(col, root),
            Expr::Lit(_) => {
                return leaf(Size {
                    nodes: 1,
                    fences: 0,
                    literals: 1,
                });
            }
            Expr::Div { .. } => Size {
                nodes: 1,
                fences: 2,
                literals: 0,
            },
            Expr::Round { mode, .. } => Size {
                nodes: 1,
                fences: usize::from(!matches!(mode, SqlRounding::HalfUp | SqlRounding::Down)),
                literals: 0,
            },
            Expr::Add(..) | Expr::Mul(..) | Expr::Sub(..) => ONE,
            // A sum with its currency check is one node more, and the target's currency the check
            // compares with is read on the row (inlined like any column), as zn-sql charges it.
            Expr::Sum(s) => match &s.mix {
                None => ONE,
                Some(mix) => match &mix.owner {
                    None => ONE.plus(ONE),
                    Some(owner) => ONE.plus(ONE).plus(self.column(owner, root)?),
                },
            },
            Expr::Related(r) => ONE.plus(self.column(&r.column, root)?),
            // The hop to the currency's decimals: one node and its two fences, as zn-sql charges it.
            Expr::Money(m) => Size {
                nodes: 1,
                fences: 2,
                literals: 0,
            }
            .plus(self.column(&m.currency, root)?),
        };
        let parts: Vec<&Expr> = match e {
            Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) => vec![a, b],
            Expr::Div { num, den, .. } => vec![num, den],
            Expr::Round { arg, .. } => vec![arg],
            Expr::Related(r) => vec![&r.value],
            Expr::Money(m) => vec![&m.value],
            Expr::Sum(s) => vec![&s.of],
            Expr::Col { .. } | Expr::Lit(_) => vec![],
        };
        for part in parts {
            if size.over() {
                break;
            }
            size = size.plus(self.expr(part, root)?);
        }
        Some(size)
    }

    /// A column of the root row computed by a stored formula: its inlined size; any other column
    /// one node; `None` when the inlined formula cannot be measured.
    fn column(&mut self, col: &Col, root: &Ident) -> Option<Size> {
        if col.alias != *root {
            return Some(ONE);
        }
        let Some(field) = self.stored.get(&col.column).copied() else {
            return Some(ONE);
        };
        self.field(field)
    }
}

// ── Delta recompute (docs/decisions.md 4 "Delta recompute") ──

/// `ZN-E296` (warning): a stored `sum` the delta recompute cannot follow, so its owners are
/// recomputed in full: its term reads through a `ref` of the summed rows (a change of the referenced
/// record changes the term of every row pointing at it), or it sums over `ref_many` (a link change
/// is no child write with a term of its own).
fn sums_delta_cannot_follow(
    reg: &Registry,
    model: &Model,
    field: &Field,
    formula: &Formula,
    at: &str,
    findings: &mut Vec<Finding>,
) {
    match formula {
        Formula::Field(_) | Formula::Value(_) => {}
        Formula::Sum(s) => {
            let relation = resolve(reg, model, &s.path);
            let over_links = relation.is_some_and(|(_, f)| matches!(f.storage, Storage::Link(_)));
            let why = if over_links {
                Some(format!(
                    "the stored sum {:?} is over the ref_many {:?}: each link change recomputes the owner in full",
                    field.name, s.path
                ))
            } else {
                ref_read(&s.of).map(|path| {
                    format!(
                        "the stored sum {:?} over {:?} reads {path:?} through a ref: a change of the referenced record recomputes every owner in full",
                        field.name, s.path
                    )
                })
            };
            if let Some(message) = why {
                findings.push(
                    Finding::warning(code::SUM_THROUGH_REF, &field.origin.module, at.to_owned(), message)
                        .fix("store the referenced value on the child, or accept a full recompute of every owner on each change of the referenced record or link"),
                );
            }
            if let Some(target) = relation
                .and_then(|(_, f)| f.target)
                .and_then(|t| reg.get(t))
            {
                sums_delta_cannot_follow(reg, target, field, &s.of, &format!("{at}/of"), findings);
            }
        }
        Formula::Op(o) => {
            for (i, arg) in o.args.iter().enumerate() {
                sums_delta_cannot_follow(
                    reg,
                    model,
                    field,
                    arg,
                    &format!("{at}/args/{i}"),
                    findings,
                );
            }
        }
    }
}

/// The first field path of a sum's term that goes through a `ref` (a dotted path), not looking into
/// a nested sum (checked on its own).
fn ref_read(term: &Formula) -> Option<&str> {
    match term {
        Formula::Field(f) => f.field.contains('.').then_some(f.field.as_str()),
        Formula::Value(_) | Formula::Sum(_) => None,
        Formula::Op(o) => o.args.iter().find_map(ref_read),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use zn_sql::query::{
        Cond, CurrencyTable, Mix, Money, Recompute, Rows, Scale, Stored, Sum, TableRef, TenantId,
    };

    use super::*;
    use crate::manifest::Manifest;
    use crate::physical::Catalog;

    fn id(s: &str) -> Ident {
        Ident::new(s).unwrap()
    }

    fn read(alias: &str, column: &str) -> Expr {
        Expr::Col {
            col: Col {
                alias: id(alias),
                column: id(column),
            },
            stored: Stored::Exact,
        }
    }

    fn add(a: Expr, b: Expr) -> Expr {
        Expr::Add(Box::new(a), Box::new(b))
    }

    fn half_up(arg: Expr) -> Expr {
        Expr::Round {
            arg: Box::new(arg),
            scale: Scale::Digits(2),
            mode: SqlRounding::HalfUp,
        }
    }

    fn mixed_sum(owner: Option<Col>) -> Expr {
        Expr::Sum(Box::new(Sum {
            rows: Rows::Children {
                from: TableRef {
                    table: id("calc_line"),
                    alias: id("l"),
                },
                inverse: id("record"),
            },
            of: read("l", "amount"),
            mix: Some(Mix {
                term: id("currency"),
                owner,
            }),
        }))
    }

    /// `e` grown to exactly `nodes` nodes as both measures count them: `e + (c + c + ...)`, under
    /// one half-up round (one node, no fence) when the parity needs it.
    fn grown(e: Expr, from: usize, nodes: usize) -> Expr {
        let rest = nodes - from;
        let mut chain = read(ROOT_ALIAS, "fee");
        for _ in 1..rest / 2 {
            chain = add(chain, read(ROOT_ALIAS, "fee"));
        }
        let grown = add(e, chain);
        if rest % 2 == 1 { half_up(grown) } else { grown }
    }

    fn renders(e: &Expr) -> Result<(), &'static str> {
        let q = Recompute {
            tenant: TenantId(7),
            from: TableRef {
                table: id("calc_record"),
                alias: id(ROOT_ALIAS),
            },
            set: vec![(id("total"), e.clone())],
            rows: Cond::True,
        };
        zn_sql::render::recompute(&q)
            .map(|_| ())
            .map_err(|e| e.code())
    }

    #[test]
    fn a_money_and_its_mixed_sums_are_sized_as_zn_sql_charges_them() {
        let json = include_str!("../../tests/fixtures/formulas.json");
        let manifest: Manifest = serde_json::from_str(json).unwrap();
        let reg = crate::check::run(&[manifest], &Catalog::default()).0;
        let model = reg.model("calc:record").unwrap();
        let mut sizer = Sizer::new(&reg, model);
        let root = id(ROOT_ALIAS);
        let owner = Col {
            alias: root.clone(),
            column: id("currency"),
        };
        // The money: one node, two fences and its currency; a sum into money: the sum, its check
        // and the owner's currency; a sum into a decimal: the sum and its check.
        let e = Expr::Money(Box::new(Money {
            currency: owner.clone(),
            table: CurrencyTable {
                table: id("currency"),
                decimals: id("decimals"),
            },
            value: add(
                add(mixed_sum(Some(owner)), mixed_sum(None)),
                read(ROOT_ALIAS, "fee"),
            ),
        }));
        let size = sizer.expr(&e, &root).unwrap();
        assert_eq!(
            size,
            Size {
                nodes: 2 + 1 + 1 + (3 + 1) + (2 + 1) + 1,
                fences: 2,
                literals: 0
            }
        );
        // At the node limit both accept it; one node more both refuse.
        let at = grown(e, size.nodes, MAX_EXPR_NODES);
        let limit = sizer.expr(&at, &root).unwrap();
        assert_eq!(limit.nodes, MAX_EXPR_NODES);
        assert!(!limit.over());
        assert_eq!(renders(&at), Ok(()));
        let over = half_up(at);
        assert!(sizer.expr(&over, &root).unwrap().over());
        assert_eq!(renders(&over), Err("ZN-S311"));
    }
}
