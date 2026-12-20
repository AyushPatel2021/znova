//! The columns an install run made nullable while this process serves (docs/decisions.md section 3
//! "A field made optional during a rolling deploy").
//!
//! A keyset page reads a key's nullability from the manifests this process started with
//! ([`crate::records::cursor::Keys`]). A run of the next release may drop the `NOT NULL` of a
//! required field's column while this process still serves, and a page that assumes the column
//! never null (no `IS NULL` arm, a row comparison) would skip the rows a null lands in. So every
//! key on a required field counts as nullable (it fails closed, which costs speed, never rows),
//! unless a fresh view says its column was not relaxed:
//!
//! - The run records each column it relaxes in `zn_relaxed_column`, then waits G
//!   (`ZN_RELAX_WAIT_MS`) from the record's acknowledged commit before dropping the constraint.
//! - [`read`]: the recorded columns on the control connection, one keyset page of
//!   [`MAX_RELAXED_LIMIT`] per statement (one statement while fewer are recorded).
//! - [`start`]: the first read, before the listener; a start that cannot read it logs `ZN-H538` and
//!   serves with no view, every key failing closed, until a refresh succeeds.
//! - [`refresh`]: one read within the deadline, swapped in whole with
//!   [`AppState::replace_relaxed`]; a failure (`ZN-H538`, logged) keeps the last view, which then
//!   ages out on its own.
//! - [`watch`]: the background loop, every `ZN_RELAXED_REFRESH_MS` jittered by a fifth.
//!
//! A view is trusted until [`Relaxed::until`]: the instant its first page was sent, plus G, less
//! the range scanners' statement timeout (`ZN_DB_RANGE_STATEMENT_TIMEOUT_MS`) and [`MARGIN`]
//! ([`trust`]). A column recorded after that send has its constraint dropped at least G after the
//! send, and a statement sent before `until` takes its snapshot within its statement timeout and the
//! margin, so before the drop: while the column still holds no null. The check is made by `zn_sql::Db::read_trusting` right before the statement goes out on a
//! leased scanner, after every wait; anywhere else (a shared reader, a pool without scanners, a
//! statement that would go out later) the closed statement is sent.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use zn_sql::DbError;
use zn_sql::control::{Control, MAX_RELAXED_LIMIT, RelaxedColumn};

use crate::error::code;
use crate::state::AppState;

/// What a trusted statement keeps between its send and G beside its statement timeout: the network
/// transit the timeout does not count, and the clocks' drift over G.
pub const MARGIN: Duration = Duration::from_secs(1);

/// How long a view read at one instant is trusted after it, under the relax wait `wait` (G) and the
/// range scanners' statement timeout `statement`: G less both and [`MARGIN`], nothing when they
/// reach G. A statement sent within it has taken its snapshot before G ran out.
#[must_use]
pub fn trust(wait: Duration, statement: Duration) -> Duration {
    wait.saturating_sub(statement).saturating_sub(MARGIN)
}

/// The relaxed columns, as the last read found them, and until when they may be trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relaxed {
    /// Columns by table.
    columns: HashMap<String, HashSet<String>>,
    /// The first page's send plus the trust ([`trust`]); `None` before any read.
    until: Option<Instant>,
}

impl Relaxed {
    /// No view (before the start's read, and in tests): every key on a required field fails
    /// closed.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The view of `columns`, read by a statement sent at `sent`, trusted for `trust` after it
    /// ([`trust`]).
    #[must_use]
    pub fn read(
        columns: impl IntoIterator<Item = RelaxedColumn>,
        sent: Instant,
        trust: Duration,
    ) -> Self {
        let mut by_table: HashMap<String, HashSet<String>> = HashMap::new();
        for c in columns {
            by_table.entry(c.table).or_default().insert(c.column);
        }
        Self {
            columns: by_table,
            until: sent.checked_add(trust),
        }
    }

    /// Whether `column` of `table` was made nullable by a run.
    #[must_use]
    pub fn contains(&self, table: &str, column: &str) -> bool {
        self.columns
            .get(table)
            .is_some_and(|columns| columns.contains(column))
    }

    /// How many columns the view holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.columns.values().map(HashSet::len).sum()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// The instant a statement trusting this view must be sent before, while that is still ahead;
    /// `None` without a view or once it passed.
    #[must_use]
    pub fn until(&self) -> Option<Instant> {
        self.until.filter(|u| Instant::now() < *u)
    }
}

/// Every relaxed column, in key order, one statement per page of [`MAX_RELAXED_LIMIT`]: one while
/// fewer are recorded, two from exactly that many.
///
/// # Errors
/// The database error of a page (`ZN-S320`, `ZN-S321`, `ZN-S322`, a statement timeout).
pub async fn read(control: &Control) -> Result<Vec<RelaxedColumn>, DbError> {
    let mut all: Vec<RelaxedColumn> = Vec::new();
    loop {
        let page = control
            .relaxed_columns(all.last(), MAX_RELAXED_LIMIT)
            .await?;
        let full = page.len() >= MAX_RELAXED_LIMIT as usize;
        all.extend(page);
        if !full {
            return Ok(all);
        }
    }
}

/// Why a read failed (`ZN-H538`); the last view stays, and ages out.
#[derive(Debug)]
pub enum Failed {
    /// The read failed.
    Db(DbError),
    /// It did not answer within the deadline.
    Timeout(Duration),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = code::RELAXED_UNREAD;
        match self {
            Self::Db(e) => write!(
                f,
                "{code}: the relaxed columns could not be read ({e}); keyset pages fail closed \
                 once the last view ages out"
            ),
            Self::Timeout(d) => write!(
                f,
                "{code}: the relaxed columns were not read within {} ms; keyset pages fail closed \
                 once the last view ages out",
                d.as_millis()
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// One read within `deadline`, the view of it trusted for `trust` ([`trust`]), timed from before
/// the first page was sent.
async fn read_within(
    state: &AppState,
    deadline: Duration,
    trust: Duration,
) -> Result<Relaxed, Failed> {
    let sent = Instant::now();
    match tokio::time::timeout(deadline, read(state.control())).await {
        Ok(Ok(columns)) => Ok(Relaxed::read(columns, sent, trust)),
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(deadline)),
    }
}

/// The start's read within `deadline`, before anything is served; returns how many columns the
/// view holds.
///
/// # Errors
/// [`Failed`] (`ZN-H538`): the caller logs it and serves with no view, every key failing closed.
pub async fn start(state: &AppState, deadline: Duration, trust: Duration) -> Result<usize, Failed> {
    let view = read_within(state, deadline, trust).await?;
    let count = view.len();
    state.replace_relaxed(view);
    tracing::info!(relaxed = count, "relaxed columns read");
    Ok(count)
}

/// One refresh: a read within `deadline`, swapped in whole; a column new to the view is logged.
/// A failure keeps the last view and is logged (`ZN-H538`).
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`; the view is unchanged.
pub async fn refresh(
    state: &AppState,
    deadline: Duration,
    trust: Duration,
) -> Result<usize, Failed> {
    match read_within(state, deadline, trust).await {
        Ok(view) => {
            let count = view.len();
            let before = state.relaxed();
            for (table, columns) in &view.columns {
                for column in columns {
                    if !before.contains(table, column) {
                        tracing::info!(
                            table = table.as_str(),
                            column = column.as_str(),
                            "column made nullable by an install run: its keyset pages read nulls"
                        );
                    }
                }
            }
            state.replace_relaxed(view);
            Ok(count)
        }
        Err(e) => {
            tracing::warn!(
                code = code::RELAXED_UNREAD,
                error = %e,
                "relaxed columns refresh failed; the last view stays until it ages out"
            );
            Err(e)
        }
    }
}

/// Refreshes the view of `state` every `every` (jittered by a fifth either way), each read within
/// `every` and trusted for `trust` ([`trust`]), until aborted.
#[must_use]
pub fn watch(state: AppState, every: Duration, trust: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::holds::pause(every)).await;
            // Logged inside; the loop goes on either way.
            let _ = refresh(&state, every, trust).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(table: &str, column: &str) -> RelaxedColumn {
        RelaxedColumn {
            table: table.to_owned(),
            column: column.to_owned(),
        }
    }

    #[test]
    fn a_view_answers_for_its_columns_only() {
        let none = Relaxed::none();
        assert!(none.is_empty() && !none.contains("t", "c") && none.until().is_none());
        let now = Instant::now();
        let view = Relaxed::read(
            [col("t", "a"), col("t", "b"), col("u", "a"), col("t", "a")],
            now,
            Duration::from_secs(30),
        );
        assert_eq!(view.len(), 3);
        assert!(view.contains("t", "a") && view.contains("t", "b") && view.contains("u", "a"));
        assert!(!view.contains("u", "b") && !view.contains("v", "a"));
        assert_eq!(view.until(), Some(now + Duration::from_secs(30)));
    }

    #[test]
    fn a_view_is_trusted_until_its_send_plus_the_wait_less_the_statement_timeout_and_the_margin() {
        let secs = Duration::from_secs;
        // The defaults: G 30 s, range statements 8 s, the margin 1 s.
        assert_eq!(trust(secs(30), secs(8)), secs(21));
        // At the limit: G no longer than the statement timeout and the margin trusts nothing.
        assert_eq!(trust(secs(9), secs(8)), Duration::ZERO);
        assert_eq!(trust(secs(5), secs(8)), Duration::ZERO);
        assert_eq!(
            trust(secs(9) + Duration::from_millis(1), secs(8)),
            Duration::from_millis(1)
        );
        let long_ago = Instant::now()
            .checked_sub(secs(21))
            .unwrap_or_else(Instant::now);
        let aged = Relaxed::read([], long_ago, trust(secs(30), secs(8)));
        assert_eq!(aged.until(), None, "21 s old under a 21 s trust: past");
        let fresh = Relaxed::read([], Instant::now(), trust(secs(30), secs(8)));
        assert!(fresh.until().is_some());
        let tight = Relaxed::read([], Instant::now(), trust(secs(9), secs(8)));
        assert_eq!(tight.until(), None, "no trust: never before its instant");
    }

    #[test]
    fn a_failure_names_its_code_and_its_cause() {
        let late = Failed::Timeout(Duration::from_millis(2000)).to_string();
        assert!(
            late.starts_with("ZN-H538: the relaxed columns were not read within 2000 ms;"),
            "{late}"
        );
        let db = Failed::Db(DbError::Connect("refused".into())).to_string();
        assert!(
            db.starts_with("ZN-H538: the relaxed columns could not be read (")
                && db.contains("refused"),
            "{db}"
        );
    }
}
