//! A date compared with a datetime: the whole day in the user's time zone.

use zn_sql::query::{CmpOp, Col, Cond, Value};

use super::date::{self, parse_date};
use super::value::is_timestamp;
use super::{Compiler, or};
use crate::check::code;
use crate::filter::{Condition, FilterValue, Op};

impl Compiler<'_> {
    /// A whole day given for a datetime (a date string or `$date`) means the instants from its local
    /// midnight up to the next one. `None` when the value is not a day (or a list of days).
    pub(crate) fn days(&mut self, col: &Col, c: &Condition, vat: &str) -> Option<Cond> {
        let items: Vec<&FilterValue> = match &c.value {
            FilterValue::List(items) if !items.is_empty() => items.iter().collect(),
            FilterValue::List(_) => return None,
            v => vec![v],
        };
        let mut ranges = Vec::with_capacity(items.len());
        for (k, item) in items.iter().enumerate() {
            let day = match item {
                FilterValue::String(s) if !is_timestamp(s) => parse_date(s)?,
                FilterValue::Date(expr) => match date::relative(expr, self.ctx.today) {
                    Ok(day) => day,
                    Err(_) => return None, // reported by `scalar`
                },
                _ => return None,
            };
            let Some(next) = day.add_days(1) else {
                let at = if matches!(c.value, FilterValue::List(_)) {
                    format!("{vat}/{k}")
                } else {
                    vat.to_owned()
                };
                self.error(
                    code::VALUE_TYPE,
                    at,
                    "the day after 9999-12-31 cannot be expressed",
                    None,
                );
                return Some(Cond::False);
            };
            let from = Value::Timestamp(self.midnight(&day.to_string()));
            let to = Value::Timestamp(self.midnight(&next.to_string()));
            ranges.push((from, to));
        }
        let within = |(from, to): (Value, Value)| {
            Cond::And(vec![
                Cond::Cmp {
                    col: col.clone(),
                    op: CmpOp::Ge,
                    value: from,
                },
                Cond::Cmp {
                    col: col.clone(),
                    op: CmpOp::Lt,
                    value: to,
                },
            ])
        };
        let mut ranges = ranges.into_iter();
        let first = ranges.next()?;
        Some(match c.op {
            Op::Eq => within(first),
            Op::Ne => Cond::Not(Box::new(within(first))),
            Op::In => or(std::iter::once(first).chain(ranges).map(within).collect()),
            Op::NotIn => Cond::Not(Box::new(or(std::iter::once(first)
                .chain(ranges)
                .map(within)
                .collect()))),
            Op::Lt => Cond::Cmp {
                col: col.clone(),
                op: CmpOp::Lt,
                value: first.0,
            },
            Op::Le => Cond::Cmp {
                col: col.clone(),
                op: CmpOp::Lt,
                value: first.1,
            },
            Op::Gt => Cond::Cmp {
                col: col.clone(),
                op: CmpOp::Ge,
                value: first.1,
            },
            _ => Cond::Cmp {
                col: col.clone(),
                op: CmpOp::Ge,
                value: first.0,
            },
        })
    }
}
