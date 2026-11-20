//! Conditions: constant folding, then rendering with two-valued logic.

use super::writer::{Writer, one_kind};
use crate::error::RenderError;
use crate::param::array_text;
use crate::query::{CmpOp, Cond, Exists, Value};

/// Removes constants so they never reach SQL or bind parameters: `True`/`False` absorb or vanish in
/// `And`/`Or`, empty lists become constants, `Not` of a constant flips, and an `Exists` whose filter is
/// `False` is `False`. The result is `True`, `False`, or a tree without either.
pub(crate) fn fold(c: &Cond) -> Cond {
    match c {
        Cond::In {
            values, negated, ..
        } if values.is_empty() => {
            if *negated {
                Cond::True
            } else {
                Cond::False
            }
        }
        Cond::And(cs) => junction(cs, true),
        Cond::Or(cs) => junction(cs, false),
        Cond::Not(inner) => match fold(inner) {
            Cond::True => Cond::False,
            Cond::False => Cond::True,
            f => Cond::Not(Box::new(f)),
        },
        Cond::Exists(e) => match fold(&e.filter) {
            Cond::False => Cond::False,
            filter => Cond::Exists(Box::new(Exists {
                from: e.from.clone(),
                join: e.join.clone(),
                filter,
            })),
        },
        _ => c.clone(),
    }
}

/// Folds an `And` (`all == true`) or an `Or`.
fn junction(cs: &[Cond], all: bool) -> Cond {
    let (neutral, absorbing) = if all {
        (Cond::True, Cond::False)
    } else {
        (Cond::False, Cond::True)
    };
    let mut out = Vec::with_capacity(cs.len());
    for c in cs {
        let f = fold(c);
        if f == absorbing {
            return absorbing;
        }
        if f != neutral {
            out.push(f);
        }
    }
    match out.len() {
        0 => neutral,
        1 => out.swap_remove(0),
        _ if all => Cond::And(out),
        _ => Cond::Or(out),
    }
}

/// Writes ` AND <filter>` unless the folded filter is `True`.
pub(crate) fn and_filter(w: &mut Writer, filter: &Cond) -> Result<(), RenderError> {
    let folded = fold(filter);
    if folded != Cond::True {
        w.push(" AND ");
        cond(w, &folded)?;
    }
    Ok(())
}

fn op(o: CmpOp) -> &'static str {
    match o {
        CmpOp::Eq => " = ",
        CmpOp::Ne => " IS DISTINCT FROM ",
        CmpOp::Lt => " < ",
        CmpOp::Le => " <= ",
        CmpOp::Gt => " > ",
        CmpOp::Ge => " >= ",
    }
}

/// Renders a folded condition. `Not` and a negated `Like` use `(x) IS NOT TRUE`, so a NULL column
/// counts as "not matching" and its negation matches, as two-valued logic requires. A negated `In` is
/// plain SQL `NOT IN` (see the `In` arm).
fn cond(w: &mut Writer, c: &Cond) -> Result<(), RenderError> {
    match c {
        Cond::True => w.push("TRUE"),
        Cond::False => w.push("FALSE"),
        Cond::Cmp { col, op: o, value } => {
            w.col(col)?;
            w.push(op(*o));
            w.value(value);
        }
        Cond::In {
            col,
            values,
            negated,
        } => {
            let at = || {
                format!(
                    "the list for {}.{}",
                    col.alias.as_str(),
                    col.column.as_str()
                )
            };
            let kind = one_kind(values, &at)?;
            w.col(col)?;
            // `<> ALL(list)` is `NOT IN (list)` with the list as one array parameter: a NULL
            // column matches neither form; the engine adds `IS NULL` where it wants those rows.
            w.push(if *negated { " <> ALL(" } else { " = ANY(" });
            // `fold` turned an empty list into a constant, so a kind exists.
            let cast = kind.map_or("text", |k| k.cast());
            w.bound(Value::Text(array_text(values)), cast, "[])");
        }
        Cond::IsNull { col, negated } => {
            w.col(col)?;
            w.push(if *negated { " IS NOT NULL" } else { " IS NULL" });
        }
        Cond::Like {
            col,
            pattern,
            case_insensitive,
            negated,
        } => negation(w, *negated, |w| {
            w.col(col)?;
            w.push(if *case_insensitive {
                " ILIKE "
            } else {
                " LIKE "
            });
            w.value(&Value::Text(pattern.clone()));
            // The engine escapes `%`, `_` and `\` with a backslash. An E-string is a backslash under
            // every `standard_conforming_strings` setting.
            w.push(" ESCAPE E'\\\\'");
            Ok(())
        })?,
        Cond::And(cs) => list(w, cs, " AND ")?,
        Cond::Or(cs) => list(w, cs, " OR ")?,
        Cond::Not(inner) => negation(w, true, |w| cond(w, inner))?,
        Cond::Exists(e) => exists(w, e)?,
    }
    Ok(())
}

fn negation(
    w: &mut Writer,
    negated: bool,
    body: impl FnOnce(&mut Writer) -> Result<(), RenderError>,
) -> Result<(), RenderError> {
    if negated {
        w.push("(");
        body(w)?;
        w.push(") IS NOT TRUE");
        Ok(())
    } else {
        body(w)
    }
}

fn list(w: &mut Writer, cs: &[Cond], sep: &str) -> Result<(), RenderError> {
    w.push("(");
    for (i, c) in cs.iter().enumerate() {
        if i > 0 {
            w.push(sep);
        }
        cond(w, c)?;
    }
    w.push(")");
    Ok(())
}

/// `EXISTS (SELECT 1 FROM t AS b WHERE b.tenant_id = $1 AND b.tenant_id = <outer>.tenant_id AND
/// <join> AND <filter>)`. The inner table carries the tenant predicate like every other reference; the
/// equality with the outer row's tenant lets the planner use composite keys.
fn exists(w: &mut Writer, e: &Exists) -> Result<(), RenderError> {
    let outer = w.current().cloned();
    w.enter(&e.from.alias)?;
    w.push("EXISTS (SELECT 1 FROM ");
    w.ident(&e.from.table);
    w.push(" AS ");
    w.ident(&e.from.alias);
    w.push(" WHERE ");
    w.tenant_filter(&e.from.alias);
    if let Some(outer) = outer {
        w.push(" AND ");
        w.ident(&e.from.alias);
        w.push(".\"tenant_id\" = ");
        w.ident(&outer);
        w.push(".\"tenant_id\"");
    }
    for (inner, outer) in &e.join {
        w.push(" AND ");
        w.col(inner)?;
        w.push(" = ");
        w.col(outer)?;
    }
    // Already folded together with the enclosing condition.
    if e.filter != Cond::True {
        w.push(" AND ");
        cond(w, &e.filter)?;
    }
    w.push(")");
    w.leave();
    Ok(())
}
