//! Conditions: constant folding, then rendering with two-valued logic.

use super::writer::{Writer, one_kind};
use crate::error::RenderError;
use crate::param::array_text;
use crate::query::{CmpOp, Col, Cond, Exists, Value};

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
        // No row to be one of: nothing matches. (No columns stays, for the renderer to refuse.)
        Cond::RowIn { cols, rows } if rows.is_empty() && !cols.is_empty() => Cond::False,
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
/// plain SQL `NOT IN` (see the `In` arm), and a `Not` directly around an `Exists` is `NOT EXISTS` in a
/// read ([`not_exists`]).
pub(crate) fn cond(w: &mut Writer, c: &Cond) -> Result<(), RenderError> {
    match c {
        Cond::True => w.push("TRUE"),
        Cond::False => w.push("FALSE"),
        Cond::Cmp { col, op: o, value } => {
            w.col(col)?;
            w.push(op(*o));
            w.value(value);
        }
        Cond::Local { col, op: o, at } => {
            w.col(col)?;
            w.push(op(*o));
            super::bucket::local_time(w, at);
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
            w.array(Value::Text(array_text(values)), cast, ")");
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
        Cond::Not(inner) => match &**inner {
            Cond::Exists(e)
                if (w.is_read_only()
                    || std::env::var("MUTANT").is_ok_and(|v| v == "write-join"))
                    && !std::env::var("MUTANT").is_ok_and(|v| v == "read-subplan") =>
            {
                not_exists(w, e)?
            }
            inner => negation(w, true, |w| cond(w, inner))?,
        },
        Cond::Exists(e) => exists(w, e)?,
        Cond::Row { terms, op: o } => row(w, terms, *o)?,
        Cond::RowIn { cols, rows } => row_in(w, cols, rows)?,
        Cond::Cascade(t) => super::cascade::term(w, t)?,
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

/// `("a"."x", "a"."y") > ($2::int8, $3::text)`: one row comparison, each value bound with its own
/// cast as in a single comparison. An empty row is refused (`ZN-S302`): SQL has no empty row.
fn row(w: &mut Writer, terms: &[(Col, Value)], o: CmpOp) -> Result<(), RenderError> {
    if terms.is_empty() {
        return Err(RenderError::Empty("a row comparison"));
    }
    w.push("(");
    for (i, (col, _)) in terms.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.col(col)?;
    }
    w.push(")");
    w.push(op(o));
    w.push("(");
    for (i, (_, value)) in terms.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.value(value);
    }
    w.push(")");
    Ok(())
}

/// `(a."id", a."version") IN (SELECT * FROM unnest($2::int8[], $3::int8[]))`: one array parameter
/// per column, so the statement's size does not grow with the rows (docs/decisions.md 3.1 "Undo",
/// the version guard). `fold` turned no rows into `FALSE`.
fn row_in(w: &mut Writer, cols: &[Col], rows: &[Vec<Value>]) -> Result<(), RenderError> {
    if cols.is_empty() {
        return Err(RenderError::Empty("a row membership's columns"));
    }
    if rows.len() > super::MAX_ROW_IN_ROWS {
        return Err(RenderError::TooManyRows {
            got: rows.len(),
            max: super::MAX_ROW_IN_ROWS,
        });
    }
    if let Some((row, r)) = rows.iter().enumerate().find(|(_, r)| r.len() != cols.len()) {
        return Err(RenderError::RowWidth {
            row,
            expected: cols.len(),
            got: r.len(),
        });
    }
    w.push("(");
    for (i, col) in cols.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.col(col)?;
    }
    w.push(") IN (SELECT * FROM unnest(");
    for (i, col) in cols.iter().enumerate() {
        let column = rows.iter().filter_map(|r| r.get(i));
        let at = || {
            format!(
                "the rows for {}.{}",
                col.alias.as_str(),
                col.column.as_str()
            )
        };
        let kind = one_kind(column.clone(), &at)?;
        if i > 0 {
            w.push(", ");
        }
        let cast = kind.map_or("text", |k| k.cast());
        w.array(Value::Text(array_text(column)), cast, "");
    }
    w.push("))");
    Ok(())
}

/// `NOT EXISTS (...)`, only in a statement that neither locks nor writes a row ([`Writer::for_read`]).
/// An `EXISTS` is never null, so there it means what `(EXISTS (...)) IS NOT TRUE` does, and Postgres
/// turns it into an anti join: a page probes the target of each row it reads, where the other form is a
/// hashed subplan that reads every matching target before the first row.
///
/// An `UPDATE`, `DELETE` or `SELECT ... FOR UPDATE` that waited for another writer judges the row's new
/// version again. It runs a subplan again for that version, but an anti join keeps the "no match" it
/// found for the old one, so a row the other writer moved out of the condition would be written. Those
/// statements keep `IS NOT TRUE` (docs/decisions.md section 4 "Filters"). A `Recompute` reads its rows in
/// a subquery, whose version from before the wait Postgres keeps in either form; it has the safe form
/// like every write, and its caller locks the rows first.
fn not_exists(w: &mut Writer, e: &Exists) -> Result<(), RenderError> {
    w.push("NOT ");
    exists(w, e)
}
