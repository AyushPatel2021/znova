//! A database a newer `zn` migrated: its ledger holds framework migrations this binary does not know
//! (docs/decisions.md section 5 "An older binary on a newer database", #986). This planner is then
//! older than the one that made the schema, so what it would call unwanted may be the newer one's own
//! work: the installed modules, and the release before them, serve with nothing planned, and anything
//! else is `ZN-M114`, which says why and what to run instead ([`crate::stand`] decides which).

use std::fmt;

/// The most ids a text names before it counts the others.
const NAMED: usize = 5;

/// What the ledger holds that this binary does not know, and why a run or a start stops at it
/// (`ZN-M114`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    /// The unknown framework migrations, sorted. Empty only for [`NewerCause::Tenant`], when the
    /// newer release differs in its modules alone.
    pub ids: Vec<String>,
    pub cause: NewerCause,
}

/// Why this binary does nothing on a newer database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewerCause {
    /// The modules are neither the installed ones nor those of the release before.
    Target,
    /// A downgrade would first run the contract of `release`, the newer zn's.
    ContractPending { release: i64 },
    /// `release` stopped part way: only the zn that recorded it finishes it.
    Unfinished { release: i64 },
    /// The run was asked to contract.
    Contract,
    /// This binary has framework migrations of its own to apply (`pending`): the two histories
    /// differ.
    Diverged { pending: Vec<String> },
    /// `zn tenant create`: a run here moves no tenant, so the new one would have no data.
    Tenant,
}

/// `ids` as the texts and the logs name them: the first five, then how many more.
#[must_use]
pub fn named(ids: &[String]) -> String {
    let first = ids[..ids.len().min(NAMED)].join(", ");
    match ids.len().saturating_sub(NAMED) {
        0 => first,
        more => format!("{first} and {more} more"),
    }
}

impl fmt::Display for Newer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ids.is_empty() {
            f.write_str("a newer release is installed in this database; ")?;
        } else {
            write!(
                f,
                "a newer zn migrated this database (framework migration(s) this zn does not know: \
                 {}); ",
                named(&self.ids)
            )?;
        }
        match &self.cause {
            NewerCause::Target => f.write_str(
                "these modules are neither the installed ones nor those of the release before: use \
                 the newer zn, or go back on purpose with zn migrate --downgrade",
            ),
            NewerCause::ContractPending { release } => write!(
                f,
                "a downgrade to these modules needs the contract of release {release} first, which \
                 only the newer zn runs: run zn migrate --contract with the newer zn and the \
                 installed modules, then zn migrate --downgrade with this one"
            ),
            NewerCause::Unfinished { release } => write!(
                f,
                "release {release} stopped part way: finish it with the newer zn (zn migrate on the \
                 modules it was going to)"
            ),
            NewerCause::Contract => f.write_str(
                "only the newer zn contracts here: run zn migrate --contract with it, or run zn \
                 migrate without --contract",
            ),
            NewerCause::Diverged { pending } => write!(
                f,
                "this zn has {} of its own to apply ({}), so the two histories differ: use a zn that \
                 knows both",
                pending.len(),
                named(pending)
            ),
            NewerCause::Tenant => f.write_str(
                "a tenant is created by the zn and the modules of the installed release: run zn \
                 tenant create with them (the same host resumes a tenant left half created)",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("later-000{i}-x")).collect()
    }

    #[test]
    fn a_text_names_five_ids_and_counts_the_others() {
        assert_eq!(named(&[]), "");
        assert_eq!(named(&ids(1)), "later-0001-x");
        let five = "later-0001-x, later-0002-x, later-0003-x, later-0004-x, later-0005-x";
        assert_eq!(named(&ids(5)), five);
        assert_eq!(named(&ids(7)), format!("{five} and 2 more"));
    }

    #[test]
    fn every_cause_says_what_to_run() {
        let all = [
            (NewerCause::Target, "zn migrate --downgrade"),
            (
                NewerCause::ContractPending { release: 7 },
                "the contract of release 7 first",
            ),
            (
                NewerCause::Unfinished { release: 8 },
                "release 8 stopped part way: finish it with the newer zn",
            ),
            (NewerCause::Contract, "only the newer zn contracts"),
            (
                NewerCause::Diverged { pending: ids(6) },
                "this zn has 6 of its own to apply (later-0001-x, later-0002-x, later-0003-x, \
                 later-0004-x, later-0005-x and 1 more)",
            ),
            (NewerCause::Tenant, "the same host resumes"),
        ];
        for (cause, text) in all {
            let newer = Newer { ids: ids(1), cause };
            let shown = newer.to_string();
            assert!(shown.contains(text), "{shown}");
            assert!(shown.contains("does not know: later-0001-x); "), "{shown}");
        }
        let modules_only = Newer {
            ids: vec![],
            cause: NewerCause::Tenant,
        };
        let shown = modules_only.to_string();
        assert!(shown.starts_with("a newer release is installed"), "{shown}");
    }
}
