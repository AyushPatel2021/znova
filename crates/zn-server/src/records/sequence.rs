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

use axum::http::StatusCode;
use zn_engine::manifest::Date;
use zn_engine::registry::{Field, Model, Operation};
use zn_sql::query::{CmpOp, Cond, Value};
use zn_sql::sequence::{Numbered, Reset, UpdateFill};
use zn_sql::{DbError, Ident};

use super::{col, related_scope};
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
    let Some(principal) = state.registry().principal() else {
        return Ok(false);
    };
    if caller.user.is_none() {
        return Ok(false);
    }
    Ok(
        related_scope(state, caller, principal.model, Operation::Update)?
            .is_some_and(|scope| scope.rows == Cond::True),
    )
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

/// The answer to a failed draw: `409 ZN-H812` for a record without a date, keeping a number of
/// another period or whose series the counter map missed (`ZN-S353`, each rule its own message and
/// fix), `409 ZN-S351` for a counter at its maximum, else the database's.
pub(crate) fn draw_error(e: &DbError) -> ApiError {
    match e {
        DbError::Series { rule, ids } => {
            let (message, fix) = if *rule == zn_sql::sequence::SERIES_MISSED {
                (
                    format!(
                        "{} record(s) to number match no counter of their series; nothing was \
                         written",
                        ids.len()
                    ),
                    "a fault of the server, not of the record: try again, and report it if it \
                     repeats",
                )
            } else {
                (
                    format!(
                        "{} record(s) to number have no series date, or keep a number of another \
                         period than their date",
                        ids.len()
                    ),
                    "give the record a date, inside the period its kept number shows",
                )
            };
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

#[cfg(test)]
mod tests;
