//! Gapless numbering on the write paths (docs/decisions.md 7.17, SQ1).
//!
//! - A write notes the records it makes due for a number ([`zn_sql::sequence::Numbering`]): the records a create
//!   makes of a model numbered on create, and the records a create or an update puts at one of the
//!   `when` values of a model numbered on a state. A number the caller gives on a create is kept (it
//!   raises its series' counter past it) and needs `sequence.manage` (`403 ZN-H810`).
//! - The assigning write fills a null series date with the tenant's today, in its own statement
//!   ([`zn_sql::sequence::InsertFill`], [`zn_sql::sequence::UpdateFill`]).
//! - The draw is one statement sent with the transaction's `COMMIT` (`key::commit`), after every
//!   lock the write took; a schedule page sends it before its job commits.
//! - A number never changes (`409 ZN-H811`, refused when the update is read); a numbered record's
//!   series never changes (`409 ZN-H812`): its scope fields and the period of its date are part of
//!   the update's guard ([`series_guard`]), and a draw whose record has no date or keeps a number of
//!   another period answers the same code.

use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use zn_engine::manifest::Date;
use zn_engine::registry::{Field, Model};
use zn_sql::query::{CmpOp, Cond, Value};
use zn_sql::sequence::{Numbered, Reset, UpdateFill};
use zn_sql::{DbError, Ident};

use super::col;
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// The numbered fields of `model`, as the draw reads them.
///
/// # Errors
/// A declaration the registry should have refused: `500`.
pub(crate) fn numbered(model: &Model) -> Result<Vec<(&Field, Numbered)>, ApiError> {
    model.numbered().map_err(|e| ApiError::internal(&e))
}

/// The guard an update of `columns` to `values` adds for `field` (`ZN-H812`): the record is not yet
/// numbered, or its scope fields keep their values and its date stays in its period. `None` when the
/// update writes neither.
///
/// # Errors
/// A column that is not a valid name (never).
pub(crate) fn series_guard(
    field: &Numbered,
    columns: &[Ident],
    values: &[Option<Value>],
) -> Result<Option<Cond>, ApiError> {
    if !zn_sql::sequence::moves_series(field, columns) {
        return Ok(None);
    }
    let mut same = Vec::new();
    for (c, v) in columns.iter().zip(values) {
        if field.scope.contains(c) {
            same.push(match v {
                Some(v) => Cond::Cmp {
                    col: col(c)?,
                    op: CmpOp::Eq,
                    value: v.clone(),
                },
                None => Cond::IsNull {
                    col: col(c)?,
                    negated: false,
                },
            });
        }
        if field.date.as_ref() == Some(c) && field.reset != Reset::Never {
            match v.as_ref().and_then(|v| period(field.reset, v)) {
                Some((first, last)) => {
                    same.push(Cond::Cmp {
                        col: col(c)?,
                        op: CmpOp::Ge,
                        value: Value::Date(first),
                    });
                    same.push(Cond::Cmp {
                        col: col(c)?,
                        op: CmpOp::Le,
                        value: Value::Date(last),
                    });
                }
                // A null date, or one that is not a date: no period keeps it.
                None => same.push(Cond::False),
            }
        }
    }
    Ok(Some(Cond::Or(vec![
        Cond::IsNull {
            col: col(&field.column)?,
            negated: false,
        },
        Cond::And(same),
    ])))
}

/// The first and last day of the period of `reset` holding `date`.
fn period(reset: Reset, date: &Value) -> Option<(String, String)> {
    let Value::Date(text) = date else {
        return None;
    };
    let d = Date::parse(text)?;
    let last_day = |month: u8| -> u8 {
        let leap =
            d.year.is_multiple_of(4) && (!d.year.is_multiple_of(100) || d.year.is_multiple_of(400));
        match month {
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 31,
        }
    };
    let day = |m: u8, day: u8| format!("{:04}-{m:02}-{day:02}", d.year);
    Some(match reset {
        Reset::Never => return None,
        Reset::Year => (day(1, 1), day(12, 31)),
        Reset::Month => (day(d.month, 1), day(d.month, last_day(d.month))),
        Reset::Day => (text.clone(), text.clone()),
    })
}

/// Whether the caller may give a number itself (`sequence.manage`): a signed-in account-wide
/// administrator, whose update right on the principal model no record rule narrows (the gate of
/// the password route, decisions 7.9). No AI path may (7.17 part 5); none writes records yet.
///
/// # Errors
/// The compiler's errors on the principal model's access.
pub(crate) fn manages(state: &AppState, caller: &Caller) -> Result<bool, ApiError> {
    if caller.user.is_none() {
        return Ok(false);
    }
    caller.account_admin(state)
}

/// `403 ZN-H810`: a number given on a create by a caller without `sequence.manage`.
pub(crate) fn explicit_refused(model: &Model, field: &Field, at: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        code::SEQUENCE_EXPLICIT,
        format!(
            "{}.{} is numbered by its sequence; only an administrator gives a number",
            model.id, field.name
        ),
    )
    .at(format!("{at}/{}", field.name))
    .fix("leave the field out: the record gets the next number of its series")
}

/// `409 ZN-H811`: an update that writes a numbered field.
pub(crate) fn immutable(name: &str, at: String) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::SEQUENCE_IMMUTABLE,
        format!("{name:?} is numbered by its sequence and never changes"),
    )
    .at(at)
}

/// `409 ZN-H812`: an update that would move numbered record `id` into another series.
pub(crate) fn series_moved(id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::SEQUENCE_SERIES,
        format!(
            "record {id} is numbered: its scope fields and the period of its date no longer change"
        ),
    )
    .fix("keep the scope fields, and the date inside the period its number shows")
}

/// The answer to a failed draw: `409 ZN-H812` for a record without a date, dated in a year its
/// number's two digits cannot tell apart, keeping a number of another period or of no real date,
/// or whose series the counter map missed (`ZN-S353`, each rule its own message and fix), `409
/// ZN-S351` for a counter at its maximum, `409 ZN-H416` for a drawn number another record holds
/// already (the draw writes only numbers and its counter, which it upserts, so a unique index it
/// breaks is a number's), else the database's.
pub(crate) fn draw_error(e: &DbError) -> ApiError {
    match e {
        DbError::Series { rule, ids } => {
            let (message, fix) = series_refused(*rule, ids.len());
            let mut answer =
                ApiError::new(StatusCode::CONFLICT, code::SEQUENCE_SERIES, message).fix(fix);
            if let Some(id) = ids.first() {
                answer.extra = Some(Box::new(("id", serde_json::json!(id))));
            }
            answer
        }
        DbError::CounterMax => ApiError::new(
            StatusCode::CONFLICT,
            e.code(),
            "the series' counter is at its maximum; it is never wrapped",
        ),
        _ if e.sqlstate() == Some("23505") && !std::env::var("MUTANT").is_ok_and(|v| v == "F") => ApiError::new(
            StatusCode::CONFLICT,
            code::UNIQUE,
            "the next number of the series is already taken",
        )
        .fix(
            "an administrator creates a record with the next free number, which moves the series \
             past it",
        ),
        _ => ApiError::db(e),
    }
}

/// What a single update of `model` writing `columns` to `values` adds for its numbered fields: the
/// series guards (`ZN-H812`), the fields it makes due, and the fills of their series dates.
///
/// # Errors
/// A broken declaration (`500`).
#[allow(
    clippy::type_complexity,
    reason = "the three parts the update threads through its statement, named at the call"
)]
pub(crate) fn update(
    model: &Model,
    columns: &[Ident],
    values: &[Option<Value>],
) -> Result<(Vec<Cond>, Vec<Numbered>, Vec<UpdateFill>), ApiError> {
    let numbered = numbered(model)?;
    let mut guards = Vec::new();
    let mut due = Vec::new();
    for (_, n) in &numbered {
        guards.extend(series_guard(n, columns, values)?);
        if zn_sql::sequence::update_picks(n, columns, values) {
            due.push(n.clone());
        }
    }
    let fills = zn_sql::sequence::update_fills(numbered.iter().map(|(_, n)| n), columns);
    Ok((guards, due, fills))
}

// ── draw metrics | #557 ──

/// The reasons a numbered write is refused, as the metrics label them, each with the answer code
/// that counts it (`zn_sequence_refused_total{reason}`, decisions 7.17 part 7). `ZN-H816` is the
/// answer of a field held after a point-in-time restore (`SQ4a`), counted as soon as it exists.
/// `ZN-H416` is counted for the draw's own clash only: a unique rule a write breaks itself never
/// passes the meter.
pub const REFUSALS: [(&str, &str); 6] = [
    ("explicit", code::SEQUENCE_EXPLICIT),
    ("immutable", code::SEQUENCE_IMMUTABLE),
    ("series", code::SEQUENCE_SERIES),
    ("held", "ZN-H816"),
    ("exhausted", "ZN-S351"),
    ("taken", code::UNIQUE),
];

/// What the draws of this process gave and refused since start: the numbers the draw statement gave
/// per kind, and the refusals by [`REFUSALS`] reason. Counts only, never a tenant, model, field or
/// series (rule 20).
#[derive(Debug, Default)]
pub struct SequenceMeter {
    gapless: AtomicU64,
    fast: AtomicU64,
    refused: [AtomicU64; 6],
}

/// A snapshot of [`SequenceMeter`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SequenceStat {
    /// Numbers the draw statement gave to gapless fields.
    pub gapless: u64,
    /// Numbers the draw statement gave to fast fields.
    pub fast: u64,
    /// `403 ZN-H810`: a number given by a caller who does not manage sequences.
    pub explicit: u64,
    /// `409 ZN-H811`: an update writing a numbered field.
    pub immutable: u64,
    /// `409 ZN-H812`: a write that would move a numbered record into another series, or a record
    /// its draw could not number in its series.
    pub series: u64,
    /// `409 ZN-H816`: a field held after a point-in-time restore.
    pub held: u64,
    /// `409 ZN-S351`: a counter at its maximum.
    pub exhausted: u64,
    /// `409 ZN-H416`: a drawn number another record holds already, so its series is blocked.
    pub taken: u64,
}

impl SequenceMeter {
    /// Counts the numbers a committed draw gave.
    pub fn drawn(&self, d: &zn_sql::sequence::Drawn) {
        self.gapless.fetch_add(d.gapless, Ordering::Relaxed);
        self.fast.fetch_add(d.fast, Ordering::Relaxed);
    }

    /// Counts `answer` when its code is one of [`REFUSALS`]; any other answer counts nothing.
    pub fn refused(&self, answer: &ApiError) {
        if let Some(at) = REFUSALS.iter().position(|(_, c)| *c == answer.code)
            && let Some(counter) = self.refused.get(at)
        {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The counts since start.
    #[must_use]
    pub fn snapshot(&self) -> SequenceStat {
        let refused = |at: usize| {
            self.refused
                .get(at)
                .map_or(0, |c| c.load(Ordering::Relaxed))
        };
        SequenceStat {
            gapless: self.gapless.load(Ordering::Relaxed),
            fast: self.fast.load(Ordering::Relaxed),
            explicit: refused(0),
            immutable: refused(1),
            series: refused(2),
            held: refused(3),
            exhausted: refused(4),
            taken: refused(5),
        }
    }
}

/// The message and the fix of `n` records the draw refused by `rule` of [`DbError::Series`].
fn series_refused(rule: u32, n: usize) -> (String, &'static str) {
    use zn_sql::sequence::{KEPT_PARTS, SERIES_MISSED, YEAR_OUTSIDE, YEARS_AHEAD, YEARS_BACK};
    match rule {
        SERIES_MISSED => (
            format!(
                "{n} record(s) to number match no counter of their series; nothing was written"
            ),
            "a fault of the server, not of the record: try again, and report it if it repeats",
        ),
        YEAR_OUTSIDE => (
            format!(
                "{n} record(s) to number are dated more than {YEARS_BACK} years back or \
                 {YEARS_AHEAD} ahead, and the number shows only two digits of the year"
            ),
            "check the year of the record's date",
        ),
        KEPT_PARTS => (
            "the given number shows no real date".to_owned(),
            "correct the number",
        ),
        _ => (
            format!(
                "{n} record(s) to number have no series date, or keep a number of another period \
                 than their date"
            ),
            "give the record a date, inside the period its kept number shows",
        ),
    }
}

#[cfg(test)]
mod tests;
