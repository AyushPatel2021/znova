//! The answer budget, static part (CLAUDE.md rule 18): every [`Read`] is bounded by the most values
//! its answer can hold ([`Read::cells`]), computed from the plan before the statement is rendered,
//! so a refusal costs no database work. [`crate::Db::read`] and [`crate::Tx::read`] call [`check`]
//! first, so the bound holds for every `Read`, whichever channel sends it. `Select` and `Aggregate`
//! (`Db::select`, `Tx::select`, `aggregate`) are not budgeted here; their callers bound them.

use crate::error::DbError;
use crate::query::{MAX_ANSWER_CELLS, Read};

/// Refuses `q` when its answer could hold more than [`MAX_ANSWER_CELLS`] values.
///
/// # Errors
/// `ZN-S332` ([`DbError::AnswerCells`]) with the count asked for and the bound.
pub(crate) fn check(q: &Read) -> Result<(), DbError> {
    let asked = q.cells();
    if asked > MAX_ANSWER_CELLS {
        Err(DbError::AnswerCells {
            asked,
            max: MAX_ANSWER_CELLS,
        })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
