//! The answer to a [`Read`]: decoded by the read's own layout, so every value comes back as the same
//! [`Value`] a flat select gives, nested rows included.

use super::{Row, chain};
use crate::decode::{Cell, Records};
use crate::error::DbError;
use crate::query::{Read, RefJoin, Value};

/// Everything one [`Read`] returns.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReadRows {
    /// The capped count, when the read asked for one.
    pub count: Option<Counted>,
    /// The page, in the root's order.
    pub rows: Vec<ReadRow>,
}

/// A count stopped at its cap: `n` is at most the cap, and `capped` says more rows match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub n: i64,
    pub capped: bool,
}

/// One root row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadRow {
    /// The root columns, in `root.columns` order.
    pub columns: Row,
    /// One per [`Read::refs`], in order.
    pub refs: Vec<Joined>,
    /// One per [`Read::nested`], in order.
    pub nested: Vec<NestedRows>,
}

/// The record a `ref` column names, as the caller may see it: no `id` when it names none or one the
/// caller cannot read.
#[derive(Debug, Clone, PartialEq)]
pub struct Joined {
    pub id: Option<i64>,
    /// The display column, when the join has one and the record is visible.
    pub display: Option<Value>,
}

/// The related rows of one root row, at most the nested cap; `more` says the cap cut some off.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NestedRows {
    pub rows: Vec<NestedRow>,
    pub more: bool,
}

/// One related row.
#[derive(Debug, Clone, PartialEq)]
pub struct NestedRow {
    /// In `Nested::columns` order.
    pub columns: Row,
    /// One per `Nested::refs`, in order.
    pub refs: Vec<Joined>,
}

fn shape(what: &str) -> DbError {
    DbError::Decode(format!("a read answer has another shape: {what}"))
}

/// Result columns each join adds: its id, and its display when it has one.
fn join_width(refs: &[RefJoin]) -> usize {
    refs.iter()
        .map(|r| 1 + usize::from(r.display.is_some()))
        .sum()
}

fn cell(r: &tokio_postgres::Row, i: usize) -> Result<Option<Value>, DbError> {
    r.try_get::<_, Cell>(i)
        .map(|c| c.0)
        .map_err(|e| DbError::Decode(chain(&e)))
}

/// Takes the joins' values off the front of `values`.
fn joined(
    refs: &[RefJoin],
    values: &mut impl Iterator<Item = Option<Value>>,
) -> Result<Vec<Joined>, DbError> {
    refs.iter()
        .map(|r| {
            let id = match values.next() {
                Some(Some(Value::Int(id))) => Some(id),
                Some(None) => None,
                _ => return Err(shape("a joined id is not an integer")),
            };
            let display = match (&r.display, id) {
                (Some(_), Some(_)) => values.next().flatten(),
                (Some(_), None) => {
                    values.next();
                    None
                }
                (None, _) => None,
            };
            Ok(Joined { id, display })
        })
        .collect()
}

/// Decodes the rows of `q`'s statement.
pub(crate) fn decode(q: &Read, rows: &[tokio_postgres::Row]) -> Result<ReadRows, DbError> {
    let lead = if q.count.is_some() { 2 } else { 0 };
    let width = lead + q.root.columns.len() + join_width(&q.refs) + q.nested.len();
    let mut out = ReadRows::default();
    if let Some(cap) = q.count {
        let first = rows.first().ok_or_else(|| shape("no count row"))?;
        let Some(Value::Int(n)) = cell(first, 0)? else {
            return Err(shape("the count is not an integer"));
        };
        let cap = i64::from(cap);
        out.count = Some(Counted {
            n: n.min(cap),
            capped: n > cap,
        });
    }
    for r in rows {
        if r.len() != width {
            return Err(shape(&format!("{} columns for {width}", r.len())));
        }
        // With a count, an empty page is one row whose page marker is NULL.
        if lead > 0 && cell(r, 1)?.is_none() {
            continue;
        }
        let mut i = lead;
        let mut take = |n: usize| -> Result<Row, DbError> {
            let values = (i..i + n).map(|k| cell(r, k)).collect();
            i += n;
            values
        };
        let columns = take(q.root.columns.len())?;
        let refs = joined(&q.refs, &mut take(join_width(&q.refs))?.into_iter())?;
        let mut nested = Vec::with_capacity(q.nested.len());
        for (k, n) in q.nested.iter().enumerate() {
            let cell: Records = r.try_get(i + k).map_err(|e| DbError::Decode(chain(&e)))?;
            let mut list = Vec::new();
            for values in cell.0.unwrap_or_default() {
                if values.len() != n.columns.len() + join_width(&n.refs) {
                    return Err(shape("a nested row has another width"));
                }
                let mut values = values.into_iter();
                let columns = values.by_ref().take(n.columns.len()).collect();
                let refs = joined(&n.refs, &mut values)?;
                list.push(NestedRow { columns, refs });
            }
            let cap = usize::try_from(n.cap).unwrap_or(usize::MAX);
            let more = list.len() > cap;
            list.truncate(cap);
            nested.push(NestedRows { rows: list, more });
        }
        out.rows.push(ReadRow {
            columns,
            refs,
            nested,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;
    use crate::query::{Col, Cond, TableRef};

    fn join(display: bool) -> RefJoin {
        let id = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{e}"));
        RefJoin {
            column: Col {
                alias: id("t0"),
                column: id("group"),
            },
            from: TableRef {
                table: id("demo_group"),
                alias: id("r1"),
            },
            filter: Cond::True,
            display: display.then(|| id("name")),
            inner: false,
        }
    }

    #[test]
    fn joins_take_their_columns_in_order() {
        let refs = [join(true), join(false), join(true)];
        assert_eq!(join_width(&refs), 5);
        let values = vec![
            Some(Value::Int(4)),
            Some(Value::Text("red".into())),
            None,
            None,
            // A hidden record's display is dropped even if a value were there.
            Some(Value::Text("stray".into())),
        ];
        let got = joined(&refs, &mut values.into_iter());
        assert_eq!(
            got,
            Ok(vec![
                Joined {
                    id: Some(4),
                    display: Some(Value::Text("red".into()))
                },
                Joined {
                    id: None,
                    display: None
                },
                Joined {
                    id: None,
                    display: None
                },
            ])
        );
        let bad = joined(&refs[..1], &mut vec![Some(Value::Bool(true))].into_iter());
        assert_eq!(bad.err().map(|e| e.code()), Some("ZN-S322"));
        let short = joined(&refs[..1], &mut Vec::new().into_iter());
        assert_eq!(short.err().map(|e| e.code()), Some("ZN-S322"));
    }
}
