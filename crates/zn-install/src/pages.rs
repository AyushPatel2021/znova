//! The recompute page settings (docs/decisions.md section 5 "Recompute pages"): how many rows one page
//! takes ([`PageRows`], `ZN_INSTALL_PAGE_ROWS`), how long a page waits for a row another
//! transaction holds ([`PageLock`], `ZN_INSTALL_PAGE_LOCK_MS`) and how long a page's compute call
//! may run ([`ComputeDeadline`], `ZN_INSTALL_COMPUTE_MS`), and how long a page may hold its rows
//! before the next page is halved ([`PageBudget`], `ZN_INSTALL_PAGE_BUDGET_MS`). Each is made only
//! through its checked constructors, so a value out of range never reaches the executor.

use std::num::NonZeroU32;
use std::time::Duration;

use crate::error::InstallError;

/// Rows per recompute page: the operator setting `ZN_INSTALL_PAGE_ROWS`, which `zn migrate
/// --page-rows` overrides for one run. A page is one transaction that reads and locks its rows,
/// calls the compute once on all of them and writes what changed, so the page size trades commits
/// (one per page) against how long each page holds its rows locked and how much one compute call
/// must do within its deadline ([`ComputeDeadline`], 1 s of wall time on the engine thread by
/// default, the batch's conversion included).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageRows(NonZeroU32);

impl PageRows {
    /// The environment variable that sets it.
    pub const VAR: &'static str = "ZN_INSTALL_PAGE_ROWS";
    /// The fewest rows per page: one row per transaction, the slowest and the gentlest.
    pub const MIN: u32 = 1;
    /// The most rows per page: what one read of the page may ask for (`zn_sql::render::MAX_LIMIT`).
    pub const MAX: u32 = zn_sql::render::MAX_LIMIT;
    /// The default, chosen by the benchmark in docs/decisions.md section 5 "Recompute pages".
    pub const DEFAULT: Self = Self(NonZeroU32::MIN.saturating_add(DEFAULT_PAGE_ROWS - 1));

    /// `rows` per page.
    ///
    /// # Errors
    /// `ZN-M110` when `rows` is not from [`PageRows::MIN`] to [`PageRows::MAX`].
    pub fn new(rows: u64) -> Result<Self, InstallError> {
        u32::try_from(rows)
            .ok()
            .filter(|r| (Self::MIN..=Self::MAX).contains(r))
            .and_then(NonZeroU32::new)
            .map(Self)
            .ok_or_else(|| InstallError::PageRows {
                given: rows.to_string(),
            })
    }

    /// The setting as written in the environment or on the command line: decimal digits only,
    /// surrounding white space ignored (as the server's other numeric settings).
    ///
    /// # Errors
    /// `ZN-M110` when `text` is not a whole number from [`PageRows::MIN`] to [`PageRows::MAX`]; the
    /// error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, InstallError> {
        let refused = || InstallError::PageRows {
            given: quoted(text),
        };
        number(text)
            .ok_or_else(refused)
            .and_then(|n| Self::new(n).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`PageRows::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M110`, as [`PageRows::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, InstallError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The rows per page.
    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }
}

impl Default for PageRows {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// [`PageRows::DEFAULT`] as a number, from 1 to [`PageRows::MAX`] (checked below at compile time).
const DEFAULT_PAGE_ROWS: u32 = 2000;
const _: () = assert!(DEFAULT_PAGE_ROWS >= PageRows::MIN && DEFAULT_PAGE_ROWS <= PageRows::MAX);

/// How long a recompute page waits for a row another transaction holds before it gives up, rolls
/// back (releasing every row it locked) and is tried again after a pause: the operator setting
/// `ZN_INSTALL_PAGE_LOCK_MS`, sent as the page transaction's `lock_timeout`. While a page waits it
/// keeps the rows it has locked so far, and a user's edit of one of them waits as long; the server
/// therefore refuses a value not below the request writers' `ZN_DB_LOCK_TIMEOUT_MS` (2 s by default),
/// so such an edit gets its row before it would answer `409` while the page's compute and write
/// stay under about 1.5 s (large pages, near 10,000 rows, weaken this), and unset it follows that
/// wait ([`PageLock::under`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageLock(Duration);

impl PageLock {
    /// The environment variable that sets it, in milliseconds.
    pub const VAR: &'static str = "ZN_INSTALL_PAGE_LOCK_MS";
    /// The shortest wait, in milliseconds.
    pub const MIN_MS: u64 = 1;
    /// The longest wait, in milliseconds: a minute.
    pub const MAX_MS: u64 = 60_000;
    /// The default: a quarter of the request writers' default 2 s lock wait.
    pub const DEFAULT: Self = Self(Duration::from_millis(500));

    /// A wait of `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-M112` when `ms` is not from [`PageLock::MIN_MS`] to [`PageLock::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, InstallError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(Duration::from_millis(ms)))
        } else {
            Err(InstallError::PageLock {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written in the environment: decimal digits only (milliseconds), surrounding
    /// white space ignored.
    ///
    /// # Errors
    /// `ZN-M112` when `text` is not a whole number from [`PageLock::MIN_MS`] to
    /// [`PageLock::MAX_MS`]; the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, InstallError> {
        let refused = || InstallError::PageLock {
            given: quoted(text),
        };
        number(text)
            .ok_or_else(refused)
            .and_then(|n| Self::new(n).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`PageLock::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M112`, as [`PageLock::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, InstallError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The wait.
    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }

    /// The default under the request writers' lock wait `writers`: [`PageLock::DEFAULT`], or a
    /// quarter of `writers` when that is shorter, and never under [`PageLock::MIN_MS`].
    #[must_use]
    pub fn under(writers: Duration) -> Self {
        let quarter = (writers / 4).max(Duration::from_millis(Self::MIN_MS));
        Self(quarter.min(Self::DEFAULT.0))
    }
}

impl Default for PageLock {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// `text` as a whole number: decimal digits only, white space around ignored.
pub(crate) fn number(text: &str) -> Option<u64> {
    let digits = text.trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// What a refusal quotes of a refused setting: at most its first 32 characters.
pub(crate) fn quoted(text: &str) -> String {
    text.chars().take(32).collect()
}

/// How long one recompute page's compute call may run before the engine interrupts it (`ZN-L601`,
/// wall time on the engine thread, the batch's conversion included): the operator setting
/// `ZN_INSTALL_COMPUTE_MS`, which `zn migrate --compute-ms` overrides for one run, sent with each
/// call (`zn_runtime::Call::cpu`). A page past it is halved and tried again; a page of one row past
/// it holds its tenant (`ZN-M130`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeDeadline(Duration);

impl ComputeDeadline {
    /// The environment variable that sets it, in milliseconds.
    pub const VAR: &'static str = "ZN_INSTALL_COMPUTE_MS";
    /// The shortest deadline, in milliseconds.
    pub const MIN_MS: u64 = 1;
    /// The longest deadline, in milliseconds: the engine's own ceiling on any call
    /// (`zn_runtime::Limits::max_cpu`, 30 s; a unit test keeps the two equal).
    pub const MAX_MS: u64 = 30_000;
    /// The default: the engine's deadline for every other call (`zn_runtime::Limits::cpu`, 1 s).
    pub const DEFAULT: Self = Self(Duration::from_millis(1000));

    /// A deadline of `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-M131` when `ms` is not from [`ComputeDeadline::MIN_MS`] to [`ComputeDeadline::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, InstallError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(Duration::from_millis(ms)))
        } else {
            Err(InstallError::ComputeMs {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written in the environment or on the command line: decimal digits only
    /// (milliseconds), surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M131` when `text` is not a whole number from [`ComputeDeadline::MIN_MS`] to
    /// [`ComputeDeadline::MAX_MS`]; the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, InstallError> {
        let refused = || InstallError::ComputeMs {
            given: quoted(text),
        };
        number(text)
            .ok_or_else(refused)
            .and_then(|n| Self::new(n).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`ComputeDeadline::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M131`, as [`ComputeDeadline::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, InstallError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The deadline.
    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for ComputeDeadline {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How long a recompute page may hold its rows locked, from the read that locks them to its
/// commit, before the pages after it are made smaller: the operator setting
/// `ZN_INSTALL_PAGE_BUDGET_MS`, which `zn migrate --page-budget-ms` overrides for one run. A page
/// that commits past it has done its work and keeps it (rolling it back would give no row back
/// sooner and would lock the rows a second time for the retry); the next page asks for half the
/// rows it held, and the rows stay halved for the rest of that compute group's pass over the
/// tenant, as after a compute call past its deadline. A page of one row past it changes nothing:
/// every row is still recomputed. The budget is the target that keeps a user's edit of a row a page
/// holds inside the request writers' `ZN_DB_LOCK_TIMEOUT_MS` (2 s by default) once the pages fit
/// it, so unset it is a quarter of that wait ([`PageBudget::under`]), as the page lock wait is
/// (docs/decisions.md section 5 "Recompute pages").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageBudget(Duration);

impl PageBudget {
    /// The environment variable that sets it, in milliseconds.
    pub const VAR: &'static str = "ZN_INSTALL_PAGE_BUDGET_MS";
    /// The shortest budget, in milliseconds: every page of more than one row halves the next.
    pub const MIN_MS: u64 = 1;
    /// The longest budget, in milliseconds: a minute, as the page lock wait.
    pub const MAX_MS: u64 = 60_000;
    /// The default: a quarter of the request writers' default 2 s lock wait.
    pub const DEFAULT: Self = Self(Duration::from_millis(500));

    /// A budget of `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-M145` when `ms` is not from [`PageBudget::MIN_MS`] to [`PageBudget::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, InstallError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(Duration::from_millis(ms)))
        } else {
            Err(InstallError::PageBudget {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written in the environment or on the command line: decimal digits only
    /// (milliseconds), surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M145` when `text` is not a whole number from [`PageBudget::MIN_MS`] to
    /// [`PageBudget::MAX_MS`]; the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, InstallError> {
        let refused = || InstallError::PageBudget {
            given: quoted(text),
        };
        number(text)
            .ok_or_else(refused)
            .and_then(|n| Self::new(n).map_err(|_| refused()))
    }

    /// The setting from the environment through `get`; unset, the default under the request
    /// writers' lock wait `writers` ([`PageBudget::under`]).
    ///
    /// # Errors
    /// `ZN-M145`, as [`PageBudget::parse`].
    pub fn from_vars(
        get: impl Fn(&str) -> Option<String>,
        writers: Duration,
    ) -> Result<Self, InstallError> {
        get(Self::VAR).map_or_else(|| Ok(Self::under(writers)), |text| Self::parse(&text))
    }

    /// The budget.
    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }

    /// The default under the request writers' lock wait `writers`: [`PageBudget::DEFAULT`], or a
    /// quarter of `writers` when that is shorter, and never under [`PageBudget::MIN_MS`].
    #[must_use]
    pub fn under(writers: Duration) -> Self {
        let quarter = (writers / 4).max(Duration::from_millis(Self::MIN_MS));
        Self(quarter.min(Self::DEFAULT.0))
    }
}

impl Default for PageBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What times a recompute page's hold against its [`PageBudget`], for tests only (the feature
/// `test-clock`, which only this crate's own dev-dependency enables): the wall clock, or a script
/// of holds, so a test decides which pages overrun without asserting anything about elapsed time.
#[cfg(feature = "test-clock")]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum PageClock {
    /// The monotonic wall clock, as every build without the feature.
    #[default]
    Wall,
    /// The committed pages of each compute group's pass over a tenant hold their rows for these
    /// durations in turn, the last one for every page after it (none: zero).
    Holds(Vec<Duration>),
    /// The wall clock, and the compute calls of each compute group's pass over a tenant answered in
    /// turn: `Some(wait)` a refused build of the module's runtime carrying `wait` (`ZN-L608`, as the
    /// engine pool answers inside a failed build's window), `None` the real call; every call past
    /// the script is real.
    Refused(Vec<Option<Duration>>),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(e: InstallError) -> (&'static str, String) {
        let code = e.code();
        match e {
            InstallError::PageRows { given }
            | InstallError::PageLock { given }
            | InstallError::ComputeMs { given }
            | InstallError::PageBudget { given } => (code, given),
            other => panic!("{other}"),
        }
    }

    #[test]
    fn page_rows_hold_from_one_to_the_page_read_limit() {
        assert_eq!(PageRows::DEFAULT.get().get(), 2000);
        assert_eq!(PageRows::default(), PageRows::DEFAULT);
        assert_eq!(crate::Options::default().page_rows, PageRows::DEFAULT);
        for at in [1, 2000, 10_000] {
            assert_eq!(PageRows::new(at).map(|p| u64::from(p.get().get())), Ok(at));
        }
        for past in [0, 10_001, u64::from(u32::MAX) + 1, u64::MAX] {
            assert_eq!(
                PageRows::new(past).map_err(given),
                Err(("ZN-M110", past.to_string()))
            );
        }
    }

    #[test]
    fn page_rows_parse_digits_only() {
        let rows = |text: &str| PageRows::parse(text).map(|p| p.get().get());
        assert_eq!(rows("1"), Ok(1));
        assert_eq!(rows("10000"), Ok(10_000));
        assert_eq!(rows(" 2500\n"), Ok(2500), "white space around is ignored");
        assert_eq!(rows("0010000"), Ok(10_000), "leading zeros");
        for bad in [
            "0", "10001", "", " ", "-1", "+5", "1e3", "2 000", "2,000", "x",
        ] {
            assert_eq!(
                rows(bad).map_err(given),
                Err(("ZN-M110", bad.to_owned())),
                "{bad:?}"
            );
        }
        let long = "9".repeat(40);
        assert_eq!(
            rows(&long).map_err(given),
            Err(("ZN-M110", "9".repeat(32))),
            "quoted cut"
        );
        let text = PageRows::parse("0").map_err(|e| e.to_string());
        assert_eq!(
            text,
            Err(
                "ZN-M110: \"0\" rows per recompute page: give a whole number from 1 to 10000 \
                 (ZN_INSTALL_PAGE_ROWS, zn migrate --page-rows)"
                    .to_owned()
            )
        );
    }

    #[test]
    fn page_rows_come_from_the_environment() {
        let unset = PageRows::from_vars(|_| None);
        assert_eq!(unset, Ok(PageRows::DEFAULT));
        let set = PageRows::from_vars(|k| (k == PageRows::VAR).then(|| "10000".to_owned()));
        assert_eq!(set.map(|p| p.get().get()), Ok(10_000));
        let bad = PageRows::from_vars(|k| (k == PageRows::VAR).then(|| "10001".to_owned()));
        assert_eq!(bad.map_err(given), Err(("ZN-M110", "10001".to_owned())));
    }

    #[test]
    fn the_page_lock_wait_holds_from_one_millisecond_to_a_minute() {
        assert_eq!(PageLock::DEFAULT.get(), Duration::from_millis(500));
        assert_eq!(PageLock::default(), PageLock::DEFAULT);
        assert_eq!(crate::Options::default().page_lock, PageLock::DEFAULT);
        for at in [1, 500, 60_000] {
            assert_eq!(
                PageLock::new(at).map(PageLock::get),
                Ok(Duration::from_millis(at))
            );
        }
        for past in [0, 60_001, u64::MAX] {
            assert_eq!(
                PageLock::new(past).map_err(given),
                Err(("ZN-M112", past.to_string()))
            );
        }
        let ms = |text: &str| PageLock::parse(text).map(PageLock::get);
        assert_eq!(ms(" 250 "), Ok(Duration::from_millis(250)));
        for bad in ["0", "60001", "", "0.5", "500ms", "-1"] {
            assert_eq!(
                ms(bad).map_err(given),
                Err(("ZN-M112", bad.to_owned())),
                "{bad:?}"
            );
        }
        let unset = PageLock::from_vars(|_| None);
        assert_eq!(unset, Ok(PageLock::DEFAULT));
        let set = PageLock::from_vars(|k| (k == PageLock::VAR).then(|| "60000".to_owned()));
        assert_eq!(set.map(PageLock::get), Ok(Duration::from_secs(60)));
        let text = PageLock::parse("0").map_err(|e| e.to_string());
        assert_eq!(
            text,
            Err(
                "ZN-M112: \"0\" ms for a recompute page's lock wait: give a whole number from 1 \
                 to 60000 (ZN_INSTALL_PAGE_LOCK_MS)"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_default_page_lock_wait_follows_a_shorter_writers_wait() {
        let under = |ms| PageLock::under(Duration::from_millis(ms)).get().as_millis();
        assert_eq!(
            under(2000),
            500,
            "the default writers' wait gives the default"
        );
        assert_eq!(under(60_000), 500, "a longer writers' wait never raises it");
        assert_eq!(under(1999), 499, "a shorter one gives a quarter");
        assert_eq!(under(3), 1, "never under one millisecond");
        assert_eq!(under(0), 1);
    }

    #[test]
    fn the_compute_deadline_holds_from_one_millisecond_to_the_engines_ceiling() {
        let limits = zn_runtime::Limits::default();
        assert_eq!(
            ComputeDeadline::DEFAULT.get(),
            limits.cpu,
            "the engine's default"
        );
        assert_eq!(
            Duration::from_millis(ComputeDeadline::MAX_MS),
            limits.max_cpu,
            "the engine's ceiling"
        );
        assert_eq!(ComputeDeadline::default(), ComputeDeadline::DEFAULT);
        assert_eq!(crate::Options::default().compute, ComputeDeadline::DEFAULT);
        for at in [1, 1000, 30_000] {
            assert_eq!(
                ComputeDeadline::new(at).map(ComputeDeadline::get),
                Ok(Duration::from_millis(at))
            );
        }
        for past in [0, 30_001, u64::MAX] {
            assert_eq!(
                ComputeDeadline::new(past).map_err(given),
                Err(("ZN-M131", past.to_string()))
            );
        }
        let ms = |text: &str| ComputeDeadline::parse(text).map(ComputeDeadline::get);
        assert_eq!(ms(" 100 "), Ok(Duration::from_millis(100)));
        for bad in ["0", "30001", "", "0.5", "1s", "-1"] {
            assert_eq!(
                ms(bad).map_err(given),
                Err(("ZN-M131", bad.to_owned())),
                "{bad:?}"
            );
        }
        let unset = ComputeDeadline::from_vars(|_| None);
        assert_eq!(unset, Ok(ComputeDeadline::DEFAULT));
        let var = |v: &'static str| {
            ComputeDeadline::from_vars(move |k| (k == ComputeDeadline::VAR).then(|| v.to_owned()))
        };
        assert_eq!(
            var("30000").map(ComputeDeadline::get),
            Ok(Duration::from_secs(30))
        );
        assert_eq!(var("0").map_err(given), Err(("ZN-M131", "0".to_owned())));
        let text = ComputeDeadline::parse("0").map_err(|e| e.to_string());
        assert_eq!(
            text,
            Err(
                "ZN-M131: \"0\" ms for a recompute page's compute call: give a whole number from 1 \
                 to 30000 (ZN_INSTALL_COMPUTE_MS, zn migrate --compute-ms)"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_page_budget_holds_from_one_millisecond_to_a_minute() {
        assert_eq!(PageBudget::DEFAULT.get(), Duration::from_millis(500));
        assert_eq!(PageBudget::default(), PageBudget::DEFAULT);
        assert_eq!(crate::Options::default().page_budget, PageBudget::DEFAULT);
        for at in [1, 500, 60_000] {
            assert_eq!(
                PageBudget::new(at).map(PageBudget::get),
                Ok(Duration::from_millis(at))
            );
        }
        for past in [0, 60_001, u64::MAX] {
            assert_eq!(
                PageBudget::new(past).map_err(given),
                Err(("ZN-M145", past.to_string()))
            );
        }
        let ms = |text: &str| PageBudget::parse(text).map(PageBudget::get);
        assert_eq!(ms(" 250 "), Ok(Duration::from_millis(250)));
        assert_eq!(ms("1"), Ok(Duration::from_millis(1)));
        assert_eq!(ms("60000"), Ok(Duration::from_secs(60)));
        for bad in ["0", "60001", "", " ", "0.5", "500ms", "-1", "+5"] {
            assert_eq!(
                ms(bad).map_err(given),
                Err(("ZN-M145", bad.to_owned())),
                "{bad:?}"
            );
        }
        let long = "9".repeat(40);
        assert_eq!(
            ms(&long).map_err(given),
            Err(("ZN-M145", "9".repeat(32))),
            "quoted cut"
        );
        let text = PageBudget::parse("0").map_err(|e| e.to_string());
        assert_eq!(
            text,
            Err(
                "ZN-M145: \"0\" ms for a recompute page's time budget: give a whole number from 1 \
                 to 60000 (ZN_INSTALL_PAGE_BUDGET_MS, zn migrate --page-budget-ms)"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_page_budget_comes_from_the_environment_or_follows_the_writers_wait() {
        let writers = Duration::from_millis(2000);
        let unset = PageBudget::from_vars(|_| None, writers);
        assert_eq!(unset, Ok(PageBudget::DEFAULT));
        let shorter = PageBudget::from_vars(|_| None, Duration::from_millis(1000));
        assert_eq!(shorter.map(PageBudget::get), Ok(Duration::from_millis(250)));
        let var = |v: &'static str| {
            PageBudget::from_vars(
                move |k| (k == PageBudget::VAR).then(|| v.to_owned()),
                writers,
            )
        };
        assert_eq!(
            var("60000").map(PageBudget::get),
            Ok(Duration::from_secs(60))
        );
        assert_eq!(var("1").map(PageBudget::get), Ok(Duration::from_millis(1)));
        assert_eq!(
            var("60001").map_err(given),
            Err(("ZN-M145", "60001".to_owned()))
        );
        assert_eq!(var("0").map_err(given), Err(("ZN-M145", "0".to_owned())));
        let under = |ms| {
            PageBudget::under(Duration::from_millis(ms))
                .get()
                .as_millis()
        };
        assert_eq!(
            under(2000),
            500,
            "the default writers' wait gives the default"
        );
        assert_eq!(under(60_000), 500, "a longer writers' wait never raises it");
        assert_eq!(under(1999), 499, "a shorter one gives a quarter");
        assert_eq!(under(3), 1, "never under one millisecond");
        assert_eq!(under(0), 1);
    }
}
