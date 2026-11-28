//! Round-trip budgets (CLAUDE.md rule 17): every endpoint states how many statements and round trips
//! one call may send, and a test measures a call with [`measure`] and checks it with
//! [`Budget::check`].
//!
//! ```text
//! let (answer, sent) = zn_testkit::measure(server.get(ACME, USER, "demo:item", id)).await;
//! zn_testkit::Budget { statements: 1, round_trips: 1 }.check("read one", sent)?;
//! ```
//!
//! A budget is exact: above it the change raised a count (record why in `docs/decisions.md` and
//! raise the budget in the same change), below it the budget is stale and must come down, so a
//! budget always states what the code sends today.

pub use zn_sql::meter::{Counts, measure};

/// What one unit of work may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub statements: u32,
    pub round_trips: u32,
}

impl Budget {
    /// `Ok` when `sent` matches the budget exactly.
    ///
    /// # Errors
    /// A message naming `what`, the budget and what was sent, saying which way it is off.
    pub fn check(self, what: &str, sent: Counts) -> Result<(), String> {
        let got = (sent.statements, sent.round_trips);
        let budget = (self.statements, self.round_trips);
        if got == budget {
            return Ok(());
        }
        let advice = if got.0 > budget.0 || got.1 > budget.1 {
            "over budget: send fewer, or record in docs/decisions.md why it must rise"
        } else {
            "under budget: lower the budget to what is sent now"
        };
        Err(format!(
            "{what}: {advice}; budget {} statements, {} round trips; sent {sent}",
            self.statements, self.round_trips
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(statements: u32, round_trips: u32) -> Counts {
        Counts {
            statements,
            syncs: statements,
            prepares: 0,
            round_trips,
        }
    }

    #[test]
    fn a_budget_is_exact() {
        let b = Budget {
            statements: 2,
            round_trips: 1,
        };
        assert_eq!(b.check("x", sent(2, 1)), Ok(()));
        let over = b.check("x", sent(3, 1)).err().unwrap_or_default();
        assert!(
            over.starts_with("x: over budget") && over.contains("sent 3 statements"),
            "{over}"
        );
        let more_trips = b.check("x", sent(1, 2)).err().unwrap_or_default();
        assert!(more_trips.contains("over budget"), "{more_trips}");
        let under = b.check("x", sent(1, 1)).err().unwrap_or_default();
        assert!(under.contains("under budget"), "{under}");
    }
}
