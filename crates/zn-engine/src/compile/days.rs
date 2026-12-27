//! A date compared with a datetime: the whole day in the user's time zone, each date at its own
//! midnight in the offset it has that day (docs/decisions.md 7.1 "A date's midnight in its own
//! offset", #810). The instants are resolved by Postgres's zone data ([`Cond::Local`]), never by an
//! offset in Rust: a CET user in December filtering 1 July gets 30 June 22:00Z up to 1 July 22:00Z.

use std::sync::Arc;

use zn_sql::query::{CmpOp, Col, Cond, LocalTime, Value};

use super::date::{self, parse_date};
use super::value::is_timestamp;
use super::{Compiler, or};
use crate::check::code;
use crate::filter::{Condition, FilterValue, Op};

/// One value of a day condition: a whole day (its local midnight and the next one) or an instant
/// given beside days in a list (compared as it is).
enum Item {
    Day(LocalTime, LocalTime),
    At(Value),
}

impl Compiler<'_> {
    /// A whole day given for a datetime (a date string or `$date`) means the instants from its local
    /// midnight up to the next one. A list may mix days and RFC 3339 instants (an instant matches
    /// itself). `None` when no value is a day, or a value is neither (`scalar` reports it), or a
    /// `$date` does not read (`scalar` reports it too).
    pub(crate) fn days(&mut self, col: &Col, c: &Condition, vat: &str) -> Option<Cond> {
        let items: Vec<&FilterValue> = match &c.value {
            FilterValue::List(items) if !items.is_empty() => items.iter().collect(),
            FilterValue::List(_) => return None,
            v => vec![v],
        };
        let mut values = Vec::with_capacity(items.len());
        // The zone once per condition, shared by every bound of it.
        let mut zone: Option<Arc<str>> = None;
        for (k, item) in items.iter().enumerate() {
            let day = match item {
                FilterValue::String(s) if is_timestamp(s) => {
                    values.push(Item::At(Value::Timestamp(s.clone())));
                    continue;
                }
                FilterValue::String(s) => parse_date(s)?,
                FilterValue::Date(expr) => date::relative(expr, self.ctx.today).ok()?,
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
            let zone = zone.get_or_insert_with(|| Arc::from(self.ctx.zone()));
            values.push(Item::Day(midnight(day, zone), midnight(next, zone)));
        }
        if !values.iter().any(|v| matches!(v, Item::Day(..))) {
            return None;
        }
        let local = |op: CmpOp, at: LocalTime| Cond::Local {
            col: col.clone(),
            op,
            at,
        };
        let cmp = |op: CmpOp, value: Value| Cond::Cmp {
            col: col.clone(),
            op,
            value,
        };
        let within = |item: Item| match item {
            Item::Day(from, to) => Cond::And(vec![local(CmpOp::Ge, from), local(CmpOp::Lt, to)]),
            Item::At(value) => cmp(CmpOp::Eq, value),
        };
        let mut values = values.into_iter();
        let first = values.next()?;
        Some(match (c.op, first) {
            (Op::Eq, first) => within(first),
            (Op::Ne, first) => Cond::Not(Box::new(within(first))),
            (Op::In, first) => or(std::iter::once(first).chain(values).map(within).collect()),
            (Op::NotIn, first) => Cond::Not(Box::new(or(std::iter::once(first)
                .chain(values)
                .map(within)
                .collect()))),
            (Op::Lt, Item::Day(from, _)) => local(CmpOp::Lt, from),
            (Op::Le, Item::Day(_, to)) => local(CmpOp::Lt, to),
            (Op::Gt, Item::Day(_, to)) => local(CmpOp::Ge, to),
            (_, Item::Day(from, _)) => local(CmpOp::Ge, from),
            (op, Item::At(value)) => cmp(super::value::cmp(op), value),
        })
    }
}

/// `day`'s local midnight in `zone`, for Postgres to resolve.
fn midnight(day: date::Date, zone: &Arc<str>) -> LocalTime {
    LocalTime {
        local: day.to_string(),
        zone: Arc::clone(zone),
    }
}
