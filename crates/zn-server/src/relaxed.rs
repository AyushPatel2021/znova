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
//! - The run records each column it relaxes in `zn_relaxed_column`, then waits G from the record's
//!   commit on the database's clock before dropping the constraint.
//! - [`read`]: the recorded columns on the control connection, one keyset page of
//!   [`MAX_RELAXED_LIMIT`] per statement (one statement while fewer are recorded), with the
//!   database's instant until which the view may be trusted: the read's transaction start plus the
//!   lesser of this server's G and the stored G (`zn_relaxed_mark`), less the range statement
//!   timeout and [`MARGIN`]. No mark (no run of a framework with the view yet): no trust.
//! - [`start`]: the first read, before the listener; a start that cannot read it logs `ZN-H538` and
//!   serves with no view, every key failing closed, until a refresh succeeds.
//! - [`refresh`]: one read within the deadline, swapped in whole with
//!   [`AppState::replace_relaxed`]; a failure (`ZN-H538`, logged and counted) keeps the last view,
//!   which then ages out on its own.
//! - [`watch`]: the background loop, every `ZN_RELAXED_REFRESH_MS` jittered by a fifth.
//!
//! A page trusting the view carries the database's instant into its statement, whose guard raises
//! once the statement starts at or after it (`zn_sql::Db::read_trusting`, which then sends the
//! closed page): one clock, the database's, so a pooler's queue or this host's clock cannot widen
//! the window. This machine's instant ([`Relaxed::trust`]: the read's send plus the same trust) is
//! only a cheap pre-check that skips a page bound to be refused.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use zn_sql::DbError;
use zn_sql::control::{Control, MAX_RELAXED_LIMIT, RelaxedColumn};
use zn_sql::db::{Sent, Trust};

use crate::error::code;
use crate::state::AppState;

/// What a trusted statement keeps between its start and G beside its statement timeout: the time
/// between the start the guard reads and the statement timeout's own start.
pub const MARGIN: Duration = Duration::from_secs(1);

/// How a view is read: within `deadline`, under this server's G (`wait`) and the range statement
/// timeout (`statement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub deadline: Duration,
    pub wait: Duration,
    pub statement: Duration,
}

impl Reading {
    /// G in ms, as the view's read sends it.
    fn wait_ms(&self) -> i64 {
        millis(self.wait)
    }

    /// What the trust keeps from G (ms): the statement timeout and [`MARGIN`].
    fn keep_ms(&self) -> i64 {
        millis(self.statement.saturating_add(MARGIN))
    }
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// The relaxed columns, as the last read found them, and until when they may be trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relaxed {
    /// Columns by table.
    columns: HashMap<String, HashSet<String>>,
    /// The trust on this machine's clock (the read's send plus the trust) and on the database's;
    /// `None` before any read, or without a mark.
    until: Option<(Instant, String)>,
}

impl Relaxed {
    /// No view (before the start's read, and in tests): every key on a required field fails
    /// closed.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The view of `columns`, read by a statement sent at `sent`, trusted as the database said
    /// (`trust`: its instant and the trust in ms; `None` without a mark).
    #[must_use]
    pub fn read(
        columns: impl IntoIterator<Item = RelaxedColumn>,
        sent: Instant,
        trust: Option<(String, i64)>,
    ) -> Self {
        let mut by_table: HashMap<String, HashSet<String>> = HashMap::new();
        for c in columns {
            by_table.entry(c.table).or_default().insert(c.column);
        }
        let until = trust.and_then(|(db, ms)| {
            let ms = u64::try_from(ms).ok()?;
            Some((sent.checked_add(Duration::from_millis(ms))?, db))
        });
        Self {
            columns: by_table,
            until,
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

    /// The trust a page carries ([`zn_sql::db::Trust`]) while this machine's pre-check still allows
    /// it; `None` without a view, without a mark, or once it passed.
    #[must_use]
    pub fn trust(&self) -> Option<Trust<'_>> {
        self.until
            .as_ref()
            .filter(|(at, _)| Instant::now() < *at)
            .map(|(at, db)| Trust {
                until: *at,
                until_db: db,
            })
    }
}

/// Every relaxed column, in key order, one statement per page of [`MAX_RELAXED_LIMIT`]: one while
/// fewer are recorded, two from exactly that many; and the first page's trust (its instant and ms).
/// A later page starts later, so its instant is later too unless the stored G was lowered between
/// them; a lowered G keeps the one before as the floor of every run's wait for its length and the
/// margin (docs/decisions.md section 3 "Stored G"), so the first page's trust never outlasts what a
/// run waits.
///
/// # Errors
/// The database error of a page (`ZN-S320`, `ZN-S321`, `ZN-S322`, a statement timeout).
pub async fn read(
    control: &Control,
    reading: &Reading,
) -> Result<(Vec<RelaxedColumn>, Option<(String, i64)>), DbError> {
    let mut all: Vec<RelaxedColumn> = Vec::new();
    let mut trust = None;
    let mut first = true;
    loop {
        let page = control
            .relaxed_columns(
                all.last(),
                MAX_RELAXED_LIMIT,
                reading.wait_ms(),
                reading.keep_ms(),
            )
            .await?;
        if first {
            trust = page.until.zip(page.trust_ms);
            first = false;
        }
        let full = page.columns.len() >= MAX_RELAXED_LIMIT as usize;
        all.extend(page.columns);
        if !full {
            return Ok((all, trust));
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

/// One read within the deadline, timed on this machine from before the first page was sent.
async fn read_within(state: &AppState, reading: &Reading) -> Result<Relaxed, Failed> {
    let sent = Instant::now();
    match tokio::time::timeout(reading.deadline, read(state.control(), reading)).await {
        Ok(Ok((columns, trust))) => {
            if let Some((_, ms)) = &trust {
                short_trust(state, reading, *ms);
            }
            Ok(Relaxed::read(columns, sent, trust))
        }
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(reading.deadline)),
    }
}

/// The start's read, before anything is served; returns how many columns the view holds.
///
/// # Errors
/// [`Failed`] (`ZN-H538`): the caller logs it and serves with no view, every key failing closed.
pub async fn start(state: &AppState, reading: &Reading) -> Result<usize, Failed> {
    let watch = state.relaxed_watch();
    let view = match read_within(state, reading).await {
        Ok(view) => view,
        Err(e) => {
            watch.failed();
            return Err(e);
        }
    };
    let count = view.len();
    state.replace_relaxed(view);
    watch.succeeded();
    tracing::info!(relaxed = count, "relaxed columns read");
    Ok(count)
}

/// One refresh: a read within the deadline, swapped in whole; a column new to the view is logged.
/// A failure keeps the last view, and is counted and logged (`ZN-H538`).
///
/// # Errors
/// [`Failed`] when the read failed or ran past the deadline; the view is unchanged.
pub async fn refresh(state: &AppState, reading: &Reading) -> Result<usize, Failed> {
    let watch = state.relaxed_watch();
    match read_within(state, reading).await {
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
            watch.succeeded();
            Ok(count)
        }
        Err(e) => {
            watch.failed();
            tracing::warn!(
                code = code::RELAXED_UNREAD,
                error = %e,
                "relaxed columns refresh failed; the last view stays until it ages out"
            );
            Err(e)
        }
    }
}

/// Refreshes the view of `state` every `reading.deadline` (jittered by a fifth either way), each
/// read within it, until aborted.
#[must_use]
pub fn watch(state: AppState, reading: Reading) -> JoinHandle<()> {
    state.relaxed_watch().set_interval(reading.deadline);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::holds::pause(reading.deadline)).await;
            // Counted and logged inside; the loop goes on either way.
            let _ = refresh(&state, &reading).await;
        }
    })
}

/// The continued pages over a required field, by the statement they sent (rule 20).
#[derive(Debug, Default)]
pub struct Pages {
    trusted: AtomicU64,
    closed: AtomicU64,
    refused: AtomicU64,
    /// Reads whose trust was shorter than [`oldest`] (`ZN-H660`).
    short: AtomicU64,
    /// Whether the last read's trust was short: `ZN-H660` is logged on the change into short (the
    /// start's read included), not on every refresh while it stays short.
    short_now: AtomicBool,
}

impl Pages {
    /// Counts a page that sent `sent`.
    pub fn count(&self, sent: Sent) {
        let counter = match sent {
            Sent::Trusted => &self.trusted,
            Sent::Closed => &self.closed,
            Sent::Refused => &self.refused,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Notes a read of the view whose trust was `short` or not: counts a short one and answers
    /// whether to log it, which only the first of a run of short reads does.
    fn note_trust(&self, short: bool) -> bool {
        if !short {
            self.short_now.store(false, Ordering::Relaxed);
            return false;
        }
        self.short.fetch_add(1, Ordering::Relaxed);
        !self.short_now.swap(true, Ordering::Relaxed)
    }
}

/// [`AppState::relaxed_stats`]: the view and the pages that read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelaxedStats {
    /// Columns in the view now.
    pub columns: usize,
    /// Reads that replaced the view (the start's and the refreshes').
    pub refreshes: u64,
    /// Reads that failed and kept the last view (`ZN-H538`).
    pub failures: u64,
    /// Failures since the last success.
    pub failing: u32,
    /// Time since the view was last read.
    pub age: Duration,
    /// Continued pages over a required field that sent the trusted statement.
    pub trusted: u64,
    /// Those that sent the closed one (no fresh view, or off a leased scanner).
    pub closed: u64,
    /// Those whose trusted statement the database refused, then sent the closed one.
    pub refused: u64,
    /// Reads whose trust was shorter than the oldest a view gets between refreshes ([`oldest`],
    /// `ZN-H660`).
    pub short_trusts: u64,
}

impl RelaxedStats {
    /// The stats of `columns` in the view, its reads `reads` and the pages `pages`.
    #[must_use]
    pub fn of(columns: usize, reads: crate::holds::HoldStats, pages: &Pages) -> Self {
        Self {
            columns,
            refreshes: reads.refreshes,
            failures: reads.failures,
            failing: reads.failing,
            age: reads.age,
            trusted: pages.trusted.load(Ordering::Relaxed),
            closed: pages.closed.load(Ordering::Relaxed),
            refused: pages.refused.load(Ordering::Relaxed),
            short_trusts: pages.short.load(Ordering::Relaxed),
        }
    }
}

// ── a trust shorter than the refreshes ──

/// F: the oldest a view in use gets while its refreshes succeed, `refresh` the interval: its own
/// read (within one interval, the trust counting from that read's start), the pause before the next
/// (up to 1.2 intervals, jittered by a fifth) and that next read (within one more): 3.2 intervals.
#[must_use]
pub fn oldest(refresh: Duration) -> Duration {
    refresh.saturating_mul(16) / 5
}

/// Whether a trust of `trust_ms` lasts less than [`oldest`] under `reading`'s refresh.
fn is_short(reading: &Reading, trust_ms: i64) -> bool {
    trust_ms < millis(oldest(reading.deadline))
}

/// Counts a read whose trust of `trust_ms` ends before the next refresh can replace it, and logs
/// it (`ZN-H660`) when the read before was not short: pages then go closed (slower, never a row
/// skipped), usually because the stored G is below this server's. One line per change into short,
/// not one per refresh (about 1,800 an hour at the default refresh).
fn short_trust(state: &AppState, reading: &Reading, trust_ms: i64) {
    if !state
        .relaxed_pages()
        .note_trust(is_short(reading, trust_ms))
    {
        return;
    }
    tracing::warn!(
        code = code::RELAXED_SHORT_TRUST,
        trust_ms,
        oldest_ms = millis(oldest(reading.deadline)),
        wait_ms = reading.wait_ms(),
        "the relaxed-column view is trusted for less than the oldest a view gets between \
         refreshes; continued pages over required fields go closed before the next refresh \
         (a stored G below this server's G, or a long statement timeout)"
    );
}

// ── continued pages that never trust a view ──

/// Counts a continued page of a related list or of groups (`records/related.rs`, `records/group.rs`)
/// whose keys a view would loosen ([`crate::records::cursor::Keys::trusting`]): those pages always
/// send the closed read, so they count as closed (rule 20, `zn_relaxed_pages_total`).
pub fn count_continued(state: &AppState, keys: &crate::records::cursor::Keys) {
    if keys.trusting(&state.relaxed()).is_some() {
        state.relaxed_pages().count(Sent::Closed);
    }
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

    fn db(ms: i64) -> (String, i64) {
        ("2026-12-21T10:00:00Z".to_owned(), ms)
    }

    #[test]
    fn a_view_answers_for_its_columns_only() {
        let none = Relaxed::none();
        assert!(none.is_empty() && !none.contains("t", "c") && none.trust().is_none());
        let now = Instant::now();
        let view = Relaxed::read(
            [col("t", "a"), col("t", "b"), col("u", "a"), col("t", "a")],
            now,
            Some(db(30_000)),
        );
        assert_eq!(view.len(), 3);
        assert!(view.contains("t", "a") && view.contains("t", "b") && view.contains("u", "a"));
        assert!(!view.contains("u", "b") && !view.contains("v", "a"));
        let trust = view.trust().unwrap_or_else(|| panic!("trusted"));
        assert_eq!(trust.until, now + Duration::from_secs(30));
        assert_eq!(trust.until_db, "2026-12-21T10:00:00Z");
    }

    #[test]
    fn a_view_is_trusted_for_what_the_database_said_and_never_without_a_mark() {
        // No mark: no trust, however fresh.
        assert!(Relaxed::read([], Instant::now(), None).trust().is_none());
        // A trust of nothing, or below it (G shorter than the statement timeout and the margin),
        // is past at once; no instant before the process started is needed.
        assert!(
            Relaxed::read([], Instant::now(), Some(db(0)))
                .trust()
                .is_none()
        );
        assert!(
            Relaxed::read([], Instant::now(), Some(db(-5_000)))
                .trust()
                .is_none()
        );
        assert!(
            Relaxed::read([], Instant::now(), Some(db(21_000)))
                .trust()
                .is_some()
        );
        let reading = Reading {
            deadline: Duration::from_secs(2),
            wait: Duration::from_secs(30),
            statement: Duration::from_secs(8),
        };
        assert_eq!((reading.wait_ms(), reading.keep_ms()), (30_000, 9_000));
    }

    #[test]
    fn pages_are_counted_by_the_statement_they_sent() {
        let pages = Pages::default();
        for sent in [Sent::Trusted, Sent::Trusted, Sent::Closed, Sent::Refused] {
            pages.count(sent);
        }
        let reads = crate::holds::Watch::new().counts(0);
        let stats = RelaxedStats::of(3, reads, &pages);
        assert_eq!(
            (stats.columns, stats.trusted, stats.closed, stats.refused),
            (3, 2, 1, 1)
        );
        assert_eq!((stats.refreshes, stats.failures, stats.failing), (0, 0, 0));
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

    // ── a trust shorter than the refreshes ──

    #[test]
    fn a_trust_shorter_than_three_refreshes_and_a_fifth_is_short() {
        assert_eq!(oldest(Duration::from_secs(2)), Duration::from_millis(6_400));
        assert_eq!(
            oldest(Duration::from_millis(100)),
            Duration::from_millis(320)
        );
        let reading = Reading {
            deadline: Duration::from_secs(2),
            wait: Duration::from_secs(30),
            statement: Duration::from_secs(8),
        };
        // The defaults: G 30 s less 9 s is 21 s, well above 6.4 s.
        assert!(!is_short(&reading, 21_000));
        assert!(!is_short(&reading, 6_400), "at the bound");
        assert!(is_short(&reading, 6_399));
        // A stored G of 10 s under this server's 30 s leaves 1 s.
        assert!(is_short(&reading, 1_000));
        assert!(is_short(&reading, -5_000));
    }

    #[test]
    fn a_run_of_short_trusts_counts_each_and_logs_the_first() {
        let pages = Pages::default();
        let counted = |pages: &Pages| {
            RelaxedStats::of(0, crate::holds::Watch::new().counts(0), pages).short_trusts
        };
        // Two short refreshes: two counts, one line.
        assert!(pages.note_trust(true), "the change into short is logged");
        assert!(!pages.note_trust(true), "a second short refresh is not");
        assert_eq!(counted(&pages), 2);
        // A trust long enough ends the run unlogged and uncounted; the next short one logs again.
        assert!(!pages.note_trust(false));
        assert_eq!(counted(&pages), 2);
        assert!(pages.note_trust(true));
        assert_eq!(counted(&pages), 3);
    }
}
