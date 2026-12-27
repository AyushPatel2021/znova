//! The answer budget, static part (CLAUDE.md rule 18): every [`Read`] is bounded by the most values
//! its answer can hold ([`Read::cells`]), computed from the plan before the statement is rendered,
//! so a refusal costs no database work. [`crate::Db::read`] and [`crate::Tx::read`] call [`check`]
//! first with the pool's [`crate::DbConfig::answer_cells`], so the bound holds for every `Read`,
//! whichever channel sends it. It is a protection limit on one answer, never a cap on data: callers
//! cut their pages to it before sending (the record API does, `docs/decisions.md` section 3 "No
//! data caps"), so reaching it means a caller forgot to. `Select` and `Aggregate` (`Db::select`,
//! `Tx::select`, `aggregate`) are not budgeted here; their callers bound them.

use crate::error::DbError;
use crate::query::Read;

/// Refuses `q` when its answer could hold more than `max` values.
///
/// # Errors
/// `ZN-S332` ([`DbError::AnswerCells`]) with the count asked for and the bound.
pub(crate) fn check(q: &Read, max: u64) -> Result<(), DbError> {
    let asked = q.cells();
    if asked > max {
        Err(DbError::AnswerCells { asked, max })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;

/// Refuses the grouped read `q` when its answer could hold more than `max` values
/// ([`crate::query::GroupedRead::cells`]), like [`check`].
///
/// # Errors
/// `ZN-S332` ([`DbError::AnswerCells`]) with the count asked for and the bound.
pub(crate) fn check_grouped(q: &crate::query::GroupedRead, max: u64) -> Result<(), DbError> {
    let asked = q.cells();
    if asked > max {
        Err(DbError::AnswerCells { asked, max })
    } else {
        Ok(())
    }
}
