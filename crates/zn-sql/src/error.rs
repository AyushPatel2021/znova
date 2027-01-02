//! Typed errors of this crate. Every variant carries a stable `ZN-S3xx` code listed in
//! `docs/error-codes.md`; messages never contain bound values, so they are safe to log.

use std::fmt;
use std::time::Duration;

use crate::db::Lane;
use crate::query::{Agg, Verdict};

/// A query model value that cannot be rendered. Every one of these is a bug in the caller (the engine
/// built an impossible statement), never a user input problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// `ZN-S301`: `limit` above [`crate::render::MAX_LIMIT`].
    LimitTooHigh { limit: u32, max: u32 },
    /// `ZN-S302`: a list that must not be empty is empty (`what` names it).
    Empty(&'static str),
    /// `ZN-S303`: a row has a different number of values than the column list.
    RowWidth {
        row: usize,
        expected: usize,
        got: usize,
    },
    /// `ZN-S304`: a table alias or a column appears twice where names must be unique.
    DuplicateName(String),
    /// `ZN-S305`: `tenant_id` or `id` in an insert or update column list.
    SystemColumn(String),
    /// `ZN-S306`: more bound parameters than the wire protocol allows.
    TooManyParams(usize),
    /// `ZN-S307`: a measure other than `count` without a column.
    MeasureWithoutColumn(Agg),
    /// `ZN-S308`: values of different kinds in one `In` list, one insert/update column or one
    /// column of a row membership's rows ([`crate::query::Cond::RowIn`]).
    MixedKinds(String),
    /// `ZN-S309`: a column refers to an alias that is not in scope, or a walk's edge leaves from a
    /// tag nothing reaches ([`crate::query::Reach`]).
    UnknownAlias(String),
    /// `ZN-S310`: the same record id twice in one batched update.
    DuplicateId(i64),
    /// `ZN-S311`: formulas over a size limit after inlining (`what` names it: nodes or fenced
    /// subqueries in one expression, nodes in one statement), refused when the limit is passed.
    ExprTooLarge { what: &'static str, max: usize },
    /// `ZN-S312`: a computed column is misused (`column` names it, `why` says how).
    ComputedMisuse { column: String, why: &'static str },
    /// `ZN-S313`: a formula decimal literal is not in canonical form. The literal is a bound value,
    /// so it is never quoted.
    MalformedDecimal,
    /// `ZN-S317`: a [`crate::query::Guard`] or [`crate::query::Lock`] that cannot be rendered
    /// (`why` says how: no check, a probe without ids, a lock cap of 0).
    Guard(&'static str),
    /// `ZN-S314`: a row membership ([`crate::query::Cond::RowIn`]) holds more rows than
    /// [`crate::render::MAX_ROW_IN_ROWS`].
    TooManyRows { got: usize, max: usize },
    /// `ZN-S315`: a statement sent through a method that would drop its answer (`why` names the
    /// statement and the method to use).
    WrongMethod(&'static str),
    /// `ZN-S350`: a sequence format or draw that cannot be rendered (`what` says why: a part outside
    /// the grammar, a width out of range, a start out of range, nothing to draw); refused before
    /// anything is sent.
    Sequence(String),
    /// `ZN-S360`: a cut to the currency's decimals ([`crate::query::Scale::Currency`]) outside an
    /// [`crate::query::Expr::Money`], which gives them (docs/decisions.md 7.20 part 5). Never
    /// reached after a clean `zn check`.
    NoDecimals,
    /// `ZN-S398`: a delete job's overlay read ([`crate::query::OverlaySelect`]) or term
    /// ([`crate::query::CascadeTerm`]) asked out of shape (`why` says how: no column, a column
    /// twice, a key column, a type the overlay cannot hold, a column the select does not read, a
    /// filter or order on an overlaid column, a job id below 1, a term naming nothing).
    Overlay(&'static str),
    /// `ZN-S399`: a delete job's statement asked out of shape (`why` says how: a cursor above
    /// its octets, a walk page of no rows, a next place or adoption cursor that is no walk, an
    /// escapee page without its cursor, a start without roots).
    Cascade(&'static str),
    /// `ZN-S318`: a bulk insert's model out of shape ([`crate::bulk::Bulk`]; `why` says how: a
    /// parent that is not an earlier model, a position outside the parent's rows, positions not one
    /// per row, the parent column also written, a model of another tenant, `returning` given, a
    /// runs sink naming a column twice).
    BulkParent {
        model: usize,
        row: usize,
        why: &'static str,
    },
    /// `ZN-S319`: a bulk insert page's parameters take more bytes of its `Bind` message than
    /// Postgres reads in one message ([`crate::bulk::MAX_PAGE_BYTES`]), refused before anything is
    /// sent: the bytes they take and the most.
    PageTooLarge { bytes: usize, max: usize },
}

impl RenderError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::LimitTooHigh { .. } => "ZN-S301",
            Self::Empty(_) => "ZN-S302",
            Self::RowWidth { .. } => "ZN-S303",
            Self::DuplicateName(_) => "ZN-S304",
            Self::SystemColumn(_) => "ZN-S305",
            Self::TooManyParams(_) => "ZN-S306",
            Self::MeasureWithoutColumn(_) => "ZN-S307",
            Self::MixedKinds(_) => "ZN-S308",
            Self::UnknownAlias(_) => "ZN-S309",
            Self::DuplicateId(_) => "ZN-S310",
            Self::ExprTooLarge { .. } => "ZN-S311",
            Self::ComputedMisuse { .. } => "ZN-S312",
            Self::MalformedDecimal => "ZN-S313",
            Self::Guard(_) => "ZN-S317",
            Self::TooManyRows { .. } => "ZN-S314",
            Self::WrongMethod(_) => "ZN-S315",
            Self::Sequence(_) => "ZN-S350",
            Self::NoDecimals => "ZN-S360",
            Self::Overlay(_) => "ZN-S398",
            Self::Cascade(_) => "ZN-S399",
            Self::BulkParent { .. } => "ZN-S318",
            Self::PageTooLarge { .. } => "ZN-S319",
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::LimitTooHigh { limit, max } => {
                write!(f, "limit {limit} exceeds the maximum {max}")
            }
            Self::Empty(what) => write!(f, "{what} is empty"),
            Self::RowWidth { row, expected, got } => {
                write!(f, "row {row} has {got} values for {expected} columns")
            }
            Self::DuplicateName(n) => write!(f, "{n:?} appears twice"),
            Self::SystemColumn(n) => {
                write!(f, "{n:?} is written by the framework, not in a column list")
            }
            Self::TooManyParams(n) => {
                write!(f, "{n} parameters exceed the protocol limit of 65535")
            }
            Self::MeasureWithoutColumn(a) => write!(f, "{a:?} needs a column"),
            Self::MixedKinds(at) => write!(f, "values of different kinds in {at}"),
            Self::UnknownAlias(a) => write!(f, "alias {a:?} is not in scope"),
            Self::DuplicateId(id) => write!(f, "record id {id} appears twice in one update"),
            Self::ExprTooLarge { what, max } => write!(f, "a formula has more than {max} {what}"),
            Self::ComputedMisuse { column, why } => write!(f, "computed column {column:?} {why}"),
            Self::MalformedDecimal => f.write_str(
                "a formula literal is not a canonical decimal (-?(0|[1-9][0-9]*)(.[0-9]+)?)",
            ),
            Self::Guard(why) => write!(f, "a guard or lock is malformed: {why}"),
            Self::TooManyRows { got, max } => {
                write!(
                    f,
                    "a row membership holds {got} rows, above the maximum {max}"
                )
            }
            Self::WrongMethod(why) => write!(f, "sent through the wrong method: {why}"),
            Self::Sequence(what) => write!(f, "a sequence draw cannot be rendered: {what}"),
            Self::NoDecimals => f.write_str(
                "a formula cuts to the currency's decimals outside the money node that reads them",
            ),
            Self::Overlay(why) => write!(f, "a delete job's overlay or term is malformed: {why}"),
            Self::Cascade(why) => write!(f, "a delete job's statement is malformed: {why}"),
            Self::BulkParent { model, row, why } => {
                write!(f, "bulk insert model {model}, row {row}: {why}")
            }
            Self::PageTooLarge { bytes, max } => write!(
                f,
                "a bulk insert page's parameters take {bytes} bytes, above the {max} one message \
                 carries: send fewer rows per page"
            ),
        }
    }
}

impl std::error::Error for RenderError {}

/// A failure while talking to Postgres or turning its answer into values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    /// `ZN-S320`: the connection string is invalid or the server cannot be reached.
    Connect(String),
    /// `ZN-S321`: the server rejected a statement. `sqlstate` is the five-character Postgres code
    /// (`23505` unique violation, `42501` insufficient privilege, ...); `constraint` names the violated
    /// constraint when there is one. The message never carries bound values or row detail: the
    /// server's detail is never kept, and for data exceptions (SQLSTATE class `22`, whose server
    /// messages quote the offending input) the message is replaced by a generic text.
    Query {
        sqlstate: Option<String>,
        constraint: Option<String>,
        message: String,
    },
    /// `ZN-S322`: a result column has a type or value that has no [`crate::query::Value`] form.
    Decode(String),
    /// `ZN-S323`: a statement for one tenant was run inside a transaction opened for another.
    TenantMismatch { transaction: i64, statement: i64 },
    /// `ZN-S324`: the async runtime could not be started.
    Runtime(String),
    /// `ZN-S325`: a pooled connection still carries a session-level tenant setting.
    SessionTenant(String),
    /// A statement could not be rendered; carries the renderer's own code.
    Render(RenderError),
    /// The connection string's TLS settings are refused or cannot be set up; carries its own code.
    Tls(TlsError),
    /// `ZN-S326`: the connection limits contradict each other, or the server does not apply what a
    /// connection asked for at startup (a pooler that drops startup options).
    Limits(String),
    /// `ZN-S327`: no connection of the lane was free within the wait.
    Busy { lane: Lane, waited_ms: u64 },
    /// `ZN-S328`: the server is older than Postgres 18 (`server_version_num` below 180000, as
    /// read; `unknown` when it did not answer one).
    OldServer(String),
    /// `ZN-S320`: the server ended the transaction or its connection while it was open
    /// (`idle_in_transaction_session_timeout` `25P03`, `transaction_timeout` `25P04`, or the
    /// connection was lost mid-transaction); nothing of it was committed. A connection lost at the
    /// `COMMIT` itself is [`DbError::CommitUnknown`] instead.
    Ended(String),
    /// `ZN-S321`: a read (point or range lane) waited past its `lock_timeout` (`sqlstate`
    /// [`LOCK_NOT_AVAILABLE`]) or lost a deadlock while it waited ([`DEADLOCK_DETECTED`]). Reads
    /// take only `AccessShareLock`, so this means a schema change holds the table, never that
    /// another change holds a record.
    ReadLocked {
        lane: Lane,
        sqlstate: &'static str,
        message: String,
    },
    /// `ZN-S329`: the connection was lost, or the server ended the session, after `COMMIT` was sent
    /// and before its answer came: the transaction may have committed (a session terminated while
    /// it waited for a synchronous standby has committed locally) or not. Read before repeating it.
    CommitUnknown(String),
    /// `ZN-S332`: a read whose answer could hold more values than one answer may
    /// ([`crate::query::Read::cells`] above `max`, [`crate::query::MAX_ANSWER_CELLS`]); refused
    /// before anything is sent.
    AnswerCells { asked: u64, max: u64 },
    /// `ZN-S390`: a cross-tenant listing ([`crate::across`]) asked with a bound outside its range
    /// (`what` names it: the limit, the scan, the cap); refused before anything is sent.
    Listing {
        what: &'static str,
        asked: u32,
        min: u32,
        max: u32,
    },
    /// `ZN-S316`: a wave used wrongly (`what` says how: no statement to send, more than
    /// [`crate::db::MAX_WAVE_ITEMS`]); refused before anything is sent.
    Wave(String),
    /// `ZN-S330`: a [`crate::query::Guard`] check failed in SQL: its verdict, the op it belongs
    /// to and at most [`crate::query::GUARD_IDS`] failing ids (ids only, never values).
    Verdict {
        verdict: Verdict,
        op: u32,
        ids: Vec<i64>,
    },
    /// `ZN-S334`: a [`crate::query::Lock`] matched more rows than its `cap`; the statement failed in
    /// SQL, so its wave did not commit. The work belongs in a job.
    LockCap { cap: u32 },
    /// `ZN-S334`: a [`crate::query::Lock`] asks a `cap`, or a [`crate::query::DeleteKeyed`] names
    /// more keys, than the pool's [`crate::DbConfig::lock_cap`]; refused before anything is sent.
    LockCapSetting { asked: u32, max: u32 },
    /// `ZN-S335`: a read could not get the answer memory it needed within its wait
    /// ([`crate::DbConfig::answer_memory`]): before it was sent (nothing sent), or for its first row.
    /// `tenant_share` when the tenant held its half, else every permit was in use. Busy, not too
    /// big: retry shortly.
    AnswerMemory { tenant_share: bool, waited_ms: u64 },
    /// `ZN-S395`: the framework migration lock stayed held by another session for the whole wait
    /// ([`crate::control::LockWait`]); nothing was applied. The text never names the holder.
    MigrationLockBusy { waited_ms: u64 },
    /// `ZN-S396`: a migration lock wait outside [`crate::control::LockWait::MIN_MS`] to
    /// [`crate::control::LockWait::MAX_MS`], or not a whole number of milliseconds; `given` is the
    /// text as written, cut at 32 characters.
    LockWaitSetting { given: String },
    /// `ZN-S397`: a concurrent DDL lock wait outside [`crate::control::ConcurrentLock::MIN_MS`] to
    /// [`crate::control::ConcurrentLock::MAX_MS`], or not a whole number of milliseconds; `given` is
    /// the text as written, cut at 32 characters.
    ConcurrentLockSetting { given: String },
    /// `ZN-S353`: the sequence draw found records it cannot number in their series (`rule`
    /// [`crate::sequence::DATE_NULL`]: the declared series date is null; [`crate::sequence::KEPT_PERIOD`]:
    /// a kept number's date parts name another period than its record's date;
    /// [`crate::sequence::SERIES_MISSED`]: the counter map misses the record's series key;
    /// [`crate::sequence::YEAR_OUTSIDE`]: the date is outside the 100 years a two-digit year tells
    /// apart; [`crate::sequence::KEPT_PARTS`]: a kept number shows no real date); at most 10 ids,
    /// never values. Nothing was committed.
    Series { rule: u32, ids: Vec<i64> },
    /// `ZN-S351`: a series' counter (the next number) would pass its maximum
    /// ([`crate::sequence::COUNTER_MAX`]), so the largest number a series issues or keeps is one
    /// below it; never wrapped. Nothing was committed.
    CounterMax,
    /// `ZN-S333`: a delete's walk read other rows than its lock read, `tries` times in a row: other
    /// transactions kept attaching rows below the delete, or moving them away, while it locked
    /// them (docs/decisions.md 2.2 "Rows attached during a walk"). Nothing was deleted; retry
    /// shortly.
    Unsettled { tries: u32 },
    /// `ZN-S337`: an aggregate read (a group, an exact count) found no slot of the request pool's
    /// aggregate share within its wait ([`crate::DbConfig::aggregates`]; docs/decisions.md 8
    /// "Aggregate share"); nothing was sent. `tenant_share` when the tenant held its share, else
    /// every slot was in use: for the log and the metrics only, never the caller's answer. Busy, not
    /// too big: retry shortly.
    AggregateBusy { tenant_share: bool, waited_ms: u64 },
    /// `ZN-S361`, `ZN-S362`, `ZN-S363` or `ZN-S365`: a money function refused a value in SQL
    /// (docs/decisions.md 7.20 parts 4 and 5; [`crate::money::MoneyState`] says which). `at` is the
    /// index the statement gave the function, per state: `ZNM01`, and `ZNM03` or `ZNM04` raised by
    /// `zn_money_fit`, carry the [`crate::query::Fit`]'s `at`; `ZNM02` carries the computed or set
    /// column's index (an [`crate::query::Adjust`] sends 0); `ZNM03` or `ZNM04` raised by a cut
    /// (`zn_money_d`, `zn_pow10`, `zn_unit10`) carry `None`, as they have no index to give. `row` is
    /// the owner a sum mixed for (`ZNM02` only), else `None`. Never a value.
    Money {
        state: crate::money::MoneyState,
        at: Option<u16>,
        row: Option<i64>,
    },
    /// `ZN-S305`: the database refused an id a statement gave (`428C9`: an insert or merge giving
    /// `id`, or an update setting it, on a column generated always; docs/decisions.md 7.1 "Record ids
    /// are the framework's"). The renderer refuses the same first ([`RenderError::SystemColumn`]),
    /// so only owner SQL or a framework bug reaches it. Nothing was written.
    IdGiven,
    /// `ZN-S393`: a table's id counter reached its end ([`crate::ddl::ID_MAX`], 2^53-1; `2200H`), so
    /// the next create is refused; ids never wrap. The whole statement failed, nothing was written.
    IdsSpent,
}

impl DbError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Connect(_) | Self::Ended(_) => "ZN-S320",
            Self::Query { .. } | Self::ReadLocked { .. } => "ZN-S321",
            Self::Decode(_) => "ZN-S322",
            Self::TenantMismatch { .. } => "ZN-S323",
            Self::Runtime(_) => "ZN-S324",
            Self::SessionTenant(_) => "ZN-S325",
            Self::Render(e) => e.code(),
            Self::Tls(e) => e.code(),
            Self::Limits(_) => "ZN-S326",
            Self::Busy { .. } => "ZN-S327",
            Self::OldServer(_) => "ZN-S328",
            Self::CommitUnknown(_) => "ZN-S329",
            Self::AnswerCells { .. } => "ZN-S332",
            Self::Listing { .. } => "ZN-S390",
            Self::Wave(_) => "ZN-S316",
            Self::Verdict { .. } => "ZN-S330",
            Self::LockCap { .. } | Self::LockCapSetting { .. } => "ZN-S334",
            Self::AnswerMemory { .. } => "ZN-S335",
            Self::MigrationLockBusy { .. } => "ZN-S395",
            Self::LockWaitSetting { .. } => "ZN-S396",
            Self::ConcurrentLockSetting { .. } => "ZN-S397",
            Self::Series { .. } => "ZN-S353",
            Self::CounterMax => "ZN-S351",
            Self::Unsettled { .. } => "ZN-S333",
            Self::AggregateBusy { .. } => "ZN-S337",
            Self::Money { state, .. } => state.code(),
            Self::IdGiven => "ZN-S305",
            Self::IdsSpent => "ZN-S393",
        }
    }

    /// The Postgres SQLSTATE of a rejected statement.
    #[must_use]
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Query { sqlstate, .. } => sqlstate.as_deref(),
            Self::ReadLocked { sqlstate, .. } => Some(sqlstate),
            Self::Verdict { verdict, .. } => Some(verdict.sqlstate()),
            Self::LockCap { .. } => Some(LOCK_CAP_STATE),
            Self::Series { .. } => Some(crate::sequence::SERIES_STATE),
            Self::CounterMax => Some("23514"),
            Self::Money { state, .. } => Some(state.sqlstate()),
            Self::IdGiven => Some(ID_GIVEN),
            Self::IdsSpent => Some(IDS_SPENT),
            _ => None,
        }
    }

    /// How soon a retry may get past this error, for every channel's answer (`Retry-After`): every
    /// connection busy, a lock wait, a transaction lost to another (a deadlock `40P01` or a
    /// serialization failure `40001`, #762) and a delete's walk that did not settle 1 s, a statement
    /// past its bound 2 s; `None` for anything a quick retry does not fix.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Busy { .. }
            | Self::ReadLocked { .. }
            | Self::AnswerMemory { .. }
            | Self::Unsettled { .. }
            | Self::AggregateBusy { .. } => Some(Duration::from_secs(1)),
            _ => match self.sqlstate() {
                Some(LOCK_NOT_AVAILABLE | DEADLOCK_DETECTED | SERIALIZATION_FAILURE) => {
                    Some(Duration::from_secs(1))
                }
                Some(QUERY_CANCELED) => Some(Duration::from_secs(2)),
                _ => None,
            },
        }
    }
}

/// SQLSTATE `lock_not_available`: a lock wait ran past `lock_timeout`.
pub const LOCK_NOT_AVAILABLE: &str = "55P03";
/// SQLSTATE `deadlock_detected`: the transaction was chosen to end a deadlock and rolled back (#762).
pub const DEADLOCK_DETECTED: &str = "40P01";
/// SQLSTATE `serialization_failure`: the transaction lost a serialization conflict and rolled
/// back (#762).
pub const SERIALIZATION_FAILURE: &str = "40001";
/// SQLSTATE `query_canceled`: a statement ran past `statement_timeout`.
pub const QUERY_CANCELED: &str = "57014";

impl DbError {
    /// The text of the migration lock errors ([`DbError::MigrationLockBusy`],
    /// [`DbError::LockWaitSetting`], [`DbError::ConcurrentLockSetting`]), after their code.
    fn fmt_migration_lock(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MigrationLockBusy { waited_ms } => write!(
                f,
                "another process holds the framework migration lock; gave up after {waited_ms} ms \
                 (ZN_MIGRATION_LOCK_WAIT_MS); stop or wait for the other `zn migrate` or server start"
            ),
            Self::LockWaitSetting { given } => write!(
                f,
                "the migration lock wait {given:?} is not a whole number of milliseconds from {} \
                 to {}",
                crate::control::LockWait::MIN_MS,
                crate::control::LockWait::MAX_MS
            ),
            Self::ConcurrentLockSetting { given } => write!(
                f,
                "the concurrent DDL lock wait {given:?} (ZN_INSTALL_CONCURRENT_LOCK_MS) is not a \
                 whole number of milliseconds from {} to {}",
                crate::control::ConcurrentLock::MIN_MS,
                crate::control::ConcurrentLock::MAX_MS
            ),
            _ => Ok(()),
        }
    }

    /// [`DbError::ReadLocked`]'s text, with the SQLSTATE it saw.
    fn fmt_read_locked(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::ReadLocked {
            lane,
            sqlstate,
            message,
        } = self
        else {
            return Ok(());
        };
        write!(
            f,
            "statement failed ({sqlstate}) on a {lane}: {message} (a schema change holds the table)"
        )
    }
}

impl DbError {
    /// The text of the sequence draw's refusals ([`DbError::Series`], [`DbError::CounterMax`]),
    /// after their code.
    fn fmt_sequence(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Series { rule, ids } => write!(
                f,
                "records {ids:?} cannot be numbered in their series ({})",
                match *rule {
                    crate::sequence::KEPT_PERIOD => {
                        "a kept number names another period than its record's date"
                    }
                    crate::sequence::SERIES_MISSED => "the counter map misses their series",
                    crate::sequence::YEAR_OUTSIDE => {
                        "the date is outside the 100 years a two-digit year tells apart"
                    }
                    crate::sequence::KEPT_PARTS => "a kept number shows no real date",
                    _ => "the series date is null",
                }
            ),
            Self::CounterMax => write!(
                f,
                "a series' counter would pass its maximum of {} (the largest number a series \
                 issues or keeps is {}); nothing was committed",
                crate::sequence::COUNTER_MAX,
                crate::sequence::COUNTER_MAX - 1
            ),
            _ => Ok(()),
        }
    }

    /// The text of [`DbError::AggregateBusy`] after its code (#606).
    fn fmt_aggregate(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AggregateBusy {
                tenant_share,
                waited_ms,
            } => write!(
                f,
                "no aggregate slot came within {waited_ms} ms ({}); nothing was sent, retry shortly",
                if *tenant_share {
                    "the tenant holds its share"
                } else {
                    "every slot is in use"
                }
            ),
            _ => Ok(()),
        }
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Render(e) => return e.fmt(f),
            Self::Tls(e) => return e.fmt(f),
            _ => write!(f, "{}: ", self.code())?,
        }
        match self {
            Self::Connect(m) => write!(f, "cannot connect to Postgres: {m}"),
            Self::Query {
                sqlstate, message, ..
            } => match sqlstate {
                Some(s) => write!(f, "statement failed ({s}): {message}"),
                None => write!(f, "statement failed: {message}"),
            },
            Self::Decode(m) => write!(f, "cannot decode a result value: {m}"),
            Self::TenantMismatch {
                transaction,
                statement,
            } => write!(
                f,
                "statement for tenant {statement} in a transaction for tenant {transaction}"
            ),
            Self::Runtime(m) => write!(f, "cannot start the async runtime: {m}"),
            Self::SessionTenant(v) => {
                write!(
                    f,
                    "a pooled connection carries session tenant setting {v:?}"
                )
            }
            Self::AnswerCells { asked, max } => write!(
                f,
                "the answer could hold {asked} values; one answer holds at most {max}"
            ),
            Self::Render(_) | Self::Tls(_) => Ok(()),
            Self::Limits(m) => write!(f, "connection limits: {m}"),
            Self::Busy { lane, waited_ms } => write!(
                f,
                "every {lane} connection is busy (waited {waited_ms} ms); retry shortly"
            ),
            Self::MigrationLockBusy { .. }
            | Self::LockWaitSetting { .. }
            | Self::ConcurrentLockSetting { .. } => self.fmt_migration_lock(f),
            Self::OldServer(v) => write!(
                f,
                "the database server is version {v} (server_version_num); znova needs Postgres 18 \
                 or later"
            ),
            Self::Ended(m) => write!(f, "the transaction was ended: {m}"),
            Self::ReadLocked { .. } => self.fmt_read_locked(f),
            Self::CommitUnknown(m) => write!(
                f,
                "the connection was lost before the commit was answered, so it may or may not have \
                 committed: {m}; read before repeating it"
            ),
            Self::Listing {
                what,
                asked,
                min,
                max,
            } => write!(
                f,
                "the cross-tenant listing's {what} is {asked}; it must be between {min} and {max}"
            ),
            Self::Wave(what) => write!(f, "a wave cannot be sent: {what}"),
            Self::Verdict { verdict, op, ids } => write!(
                f,
                "a guard found {verdict:?} ({}) for op {op}, ids {ids:?}",
                verdict.sqlstate()
            ),
            Self::LockCap { cap } => write!(
                f,
                "a lock matched more than its cap of {cap} rows; nothing was committed (more rows \
                 than that are work for a job)"
            ),
            Self::LockCapSetting { asked, max } => write!(
                f,
                "a statement asks to lock or delete {asked} rows (a lock's cap or a keyed \
                 delete's keys); this pool takes at most {max} (lock_cap)"
            ),
            Self::AnswerMemory {
                tenant_share,
                waited_ms,
            } => write!(
                f,
                "no answer memory came within {waited_ms} ms ({}); retry shortly",
                if *tenant_share {
                    "the tenant holds its share"
                } else {
                    "every permit is in use"
                }
            ),
            Self::Series { .. } | Self::CounterMax => self.fmt_sequence(f),
            Self::Unsettled { tries } => write!(
                f,
                "the rows below a delete kept changing while it locked them ({tries} walks); \
                 nothing was deleted, retry shortly"
            ),
            Self::AggregateBusy { .. } | Self::Money { .. } => self.fmt_late(f),
            Self::IdGiven | Self::IdsSpent => self.fmt_ids(f),
        }
    }
}

impl std::error::Error for DbError {}

impl From<RenderError> for DbError {
    fn from(e: RenderError) -> Self {
        Self::Render(e)
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(e: tokio_postgres::Error) -> Self {
        match e.as_db_error() {
            Some(db) if ENDED.contains(&db.code().code()) => {
                Self::Ended(format!("{} ({})", db.message(), db.code().code()))
            }
            Some(db) if let Some(v) = verdict(db.code().code(), db.detail()) => v,
            Some(db) if let Some(m) = money(db.code().code(), db.detail()) => m,
            Some(db) if let Some(i) = ids(db.code().code()) => i,
            Some(db)
                if db.code().code() == "23514"
                    && db.constraint() == Some(crate::sequence::NEXT_CHECK) =>
            {
                Self::CounterMax
            }
            Some(db) => {
                let sqlstate = db.code().code();
                Self::Query {
                    sqlstate: Some(sqlstate.to_owned()),
                    constraint: db.constraint().map(str::to_owned),
                    message: safe_message(sqlstate, db.message()),
                }
            }
            None if e.is_closed() => Self::Connect(e.to_string()),
            None => Self::Query {
                sqlstate: None,
                constraint: None,
                message: e.to_string(),
            },
        }
    }
}

/// SQLSTATEs with which the server ends a session holding a transaction: idle in it too long
/// (`25P03`) or in it too long at all (`25P04`).
const ENDED: [&str; 2] = ["25P03", "25P04"];

/// The SQLSTATE `zn_guard` raises when a [`crate::query::Lock`] matched more rows than its cap.
pub(crate) const LOCK_CAP_STATE: &str = "ZNV06";

/// A `zn_guard` raise (`ZNV01`-`ZNV07`, `DETAIL` `{"op": n, "rule": n, "ids": [...]}`) as its
/// error; `None` for any other SQLSTATE, or a `DETAIL` that is not ours (then it stays a plain
/// [`DbError::Query`], which keeps its SQLSTATE).
fn verdict(sqlstate: &str, detail: Option<&str>) -> Option<DbError> {
    if !sqlstate.starts_with("ZNV") {
        return None;
    }
    let detail: serde_json::Value = serde_json::from_str(detail?).ok()?;
    let number = |key: &str| {
        detail
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let (op, rule) = (number("op")?, number("rule")?);
    let ids = detail
        .get("ids")?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_i64)
        .collect::<Option<Vec<i64>>>()?;
    if sqlstate == LOCK_CAP_STATE {
        return Some(DbError::LockCap { cap: rule });
    }
    if sqlstate == crate::sequence::SERIES_STATE {
        return Some(DbError::Series { rule, ids });
    }
    Verdict::from_sqlstate(sqlstate, rule).map(|verdict| DbError::Verdict { verdict, op, ids })
}

impl DbError {
    /// The text of [`DbError::AggregateBusy`] and [`DbError::Money`] after their code; for money,
    /// what was refused, its index and record, never the value.
    fn fmt_late(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::Money { state, at, row } = self else {
            return self.fmt_aggregate(f);
        };
        f.write_str(state.describe())?;
        if let Some(at) = at {
            write!(f, " (at {at})")?;
        }
        if let Some(row) = row {
            write!(f, " (record {row})")?;
        }
        Ok(())
    }
}

/// A money function's raise (`ZNM01`-`ZNM04`, `DETAIL` `{"at": n[, "owner": id]}` or none) as its
/// error; `None` for any other SQLSTATE. A `DETAIL` that is not ours leaves `at` and `row` empty.
fn money(sqlstate: &str, detail: Option<&str>) -> Option<DbError> {
    let state = crate::money::MoneyState::from_sqlstate(sqlstate)?;
    let detail: Option<serde_json::Value> = detail.and_then(|d| serde_json::from_str(d).ok());
    let number = |key: &str| {
        detail
            .as_ref()
            .and_then(|d| d.get(key))
            .and_then(serde_json::Value::as_i64)
    };
    Some(DbError::Money {
        state,
        at: number("at").and_then(|n| u16::try_from(n).ok()),
        row: number("owner"),
    })
}

/// The server's message, unless it may echo a bound value: data exceptions (class `22`, e.g.
/// `invalid input syntax for type numeric: "..."`) get a generic text instead.
fn safe_message(sqlstate: &str, message: &str) -> String {
    if sqlstate.starts_with("22") {
        "a value is invalid for its type or out of range (data exception)".to_owned()
    } else {
        message.to_owned()
    }
}

/// Why a connection string's TLS settings are refused (docs/decisions.md "Database TLS"). Messages
/// never quote the connection string, which may hold a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    /// `ZN-S370`: `sslmode=disable` for a host that is not a loopback address or a Unix socket.
    Plaintext,
    /// `ZN-S371`: an `sslmode` other than `verify-full` and `disable` (the value, clipped).
    Unsupported(String),
    /// `ZN-S372`: the `sslrootcert` file cannot be read or holds no valid CA certificate.
    RootCert(String),
    /// `ZN-S373`: the connection string's TLS settings cannot be read (given twice, a quote not
    /// closed, a broken URL escape).
    Malformed(&'static str),
    /// `ZN-S374`: the TLS client cannot be set up (no system root certificates, a provider fault).
    Setup(String),
    /// `ZN-S375`: TLS is on but a server is not named by a TCP host name: a Unix socket (Postgres
    /// has no TLS there) or only a `hostaddr` (no name to verify the certificate for).
    NoHostName,
}

impl TlsError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Plaintext => "ZN-S370",
            Self::Unsupported(_) => "ZN-S371",
            Self::RootCert(_) => "ZN-S372",
            Self::Malformed(_) => "ZN-S373",
            Self::Setup(_) => "ZN-S374",
            Self::NoHostName => "ZN-S375",
        }
    }
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::Plaintext => f.write_str(
                "sslmode=disable sends passwords and rows in clear text and is allowed only for a \
                 loopback host or a Unix socket; use sslmode=verify-full",
            ),
            Self::Unsupported(mode) => write!(
                f,
                "sslmode={mode:?} is not supported: use verify-full (or disable on a loopback host)"
            ),
            Self::RootCert(m) => write!(f, "the sslrootcert CA certificates cannot be used: {m}"),
            Self::Malformed(m) => write!(f, "the connection string's TLS settings: {m}"),
            Self::Setup(m) => write!(f, "the TLS client cannot be set up: {m}"),
            Self::NoHostName => f.write_str(
                "sslmode=verify-full needs every server named by a TCP host name (host=), not a Unix \
                 socket or only a hostaddr: the certificate is verified for that name",
            ),
        }
    }
}

impl std::error::Error for TlsError {}

impl From<TlsError> for DbError {
    fn from(e: TlsError) -> Self {
        Self::Tls(e)
    }
}

// ── ids generated always | docs/decisions.md 7.1 "Record ids are the framework's" (#754) ──

/// SQLSTATE `generated_always`: a statement gave a value to a column generated always.
pub const ID_GIVEN: &str = "428C9";
/// SQLSTATE `sequence_generator_limit_exceeded`: `nextval` past the sequence's `MAXVALUE`.
pub const IDS_SPENT: &str = "2200H";

/// The refusals of an id column generated always as their errors; `None` for any other SQLSTATE.
fn ids(sqlstate: &str) -> Option<DbError> {
    match sqlstate {
        ID_GIVEN => Some(DbError::IdGiven),
        IDS_SPENT => Some(DbError::IdsSpent),
        _ => None,
    }
}

impl DbError {
    /// The text of [`DbError::IdGiven`] and [`DbError::IdsSpent`] after their code.
    fn fmt_ids(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdGiven => f.write_str(
                "the database refused an id a statement gave (428C9): ids come from the table's \
                 counter; nothing was written",
            ),
            Self::IdsSpent => write!(
                f,
                "a table's id counter reached its end of {} (2200H); nothing was written",
                crate::ddl::ID_MAX
            ),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_render_error_has_its_code_in_the_message() {
        let all = [
            RenderError::LimitTooHigh { limit: 2, max: 1 },
            RenderError::Empty("columns"),
            RenderError::RowWidth {
                row: 1,
                expected: 2,
                got: 3,
            },
            RenderError::DuplicateName("a".into()),
            RenderError::SystemColumn("id".into()),
            RenderError::TooManyParams(70_000),
            RenderError::MeasureWithoutColumn(Agg::Sum),
            RenderError::MixedKinds("in list".into()),
            RenderError::UnknownAlias("x".into()),
            RenderError::DuplicateId(7),
            RenderError::ExprTooLarge {
                what: "nodes in one expression",
                max: 256,
            },
            RenderError::ComputedMisuse {
                column: "total".into(),
                why: "reads itself",
            },
            RenderError::MalformedDecimal,
        ];
        let mut codes: Vec<_> = all.iter().map(RenderError::code).collect();
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
        }
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }

    #[test]
    fn data_exception_messages_never_echo_values() {
        let echoed = r#"invalid input syntax for type numeric: "4111-1111""#;
        assert!(!safe_message("22P02", echoed).contains("4111"));
        assert!(!safe_message("22003", echoed).contains("4111"));
        assert_eq!(safe_message("23505", "duplicate key"), "duplicate key");
    }

    #[test]
    fn every_db_error_has_its_code_in_the_message() {
        let all = [
            DbError::Connect("refused".into()),
            DbError::Query {
                sqlstate: Some("23505".into()),
                constraint: Some("k".into()),
                message: "duplicate".into(),
            },
            DbError::Query {
                sqlstate: None,
                constraint: None,
                message: "closed".into(),
            },
            DbError::Decode("oid 1".into()),
            DbError::TenantMismatch {
                transaction: 1,
                statement: 2,
            },
            DbError::Runtime("io".into()),
            DbError::SessionTenant("7".into()),
            DbError::Render(RenderError::Empty("rows")),
            DbError::AnswerCells {
                asked: 250_001,
                max: 250_000,
            },
            DbError::Limits("x".into()),
            DbError::Busy {
                lane: Lane::Write,
                waited_ms: 1000,
            },
            DbError::Ended("gone".into()),
            DbError::OldServer("170004".into()),
            DbError::CommitUnknown("gone".into()),
            DbError::Listing {
                what: "scan",
                asked: 10_001,
                min: 1,
                max: 10_000,
            },
            DbError::ReadLocked {
                lane: Lane::Range,
                sqlstate: LOCK_NOT_AVAILABLE,
                message: "canceling statement due to lock timeout".into(),
            },
        ];
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
        }
        let read_locked = all.last().map(DbError::sqlstate);
        assert_eq!(
            read_locked,
            Some(Some("55P03")),
            "retries see it as a lock timeout"
        );
        // A read that lost a deadlock says so, in its text too.
        let lost = DbError::ReadLocked {
            lane: Lane::Point,
            sqlstate: DEADLOCK_DETECTED,
            message: "deadlock detected".into(),
        };
        assert_eq!(lost.sqlstate(), Some("40P01"));
        assert!(lost.to_string().contains("(40P01)"), "{lost}");
        let secs = |e: &DbError| e.retry_after().map(|d| d.as_secs());
        let failed = |s: &str| DbError::Query {
            sqlstate: Some(s.to_owned()),
            constraint: None,
            message: "x".into(),
        };
        assert_eq!(secs(&failed("57014")), Some(2));
        assert_eq!(secs(&failed("55P03")), Some(1));
        // A transaction lost to another is retried like a lock wait (#762).
        assert_eq!(secs(&failed("40P01")), Some(1));
        assert_eq!(secs(&failed("40001")), Some(1));
        assert_eq!(all.last().and_then(secs), Some(1));
        assert_eq!(
            secs(&DbError::Busy {
                lane: Lane::Write,
                waited_ms: 1
            }),
            Some(1)
        );
        for none in [
            DbError::CommitUnknown("gone".into()),
            failed("23505"),
            DbError::Connect("x".into()),
            DbError::Ended("x".into()),
        ] {
            assert_eq!(secs(&none), None, "{none}");
        }
        assert_eq!(all[1].sqlstate(), Some("23505"));
        assert_eq!(all[2].sqlstate(), None);
        assert_eq!(all[0].sqlstate(), None);
        assert_eq!(all[7].code(), "ZN-S302");
        assert_eq!(
            DbError::from(RenderError::DuplicateId(1)),
            DbError::Render(RenderError::DuplicateId(1))
        );
    }

    #[test]
    fn a_guard_raise_decodes_to_its_verdict_and_anything_else_stays_a_query_error() {
        // As `json_build_object(...)::text` writes it.
        let detail = r#"{"op" : 3, "rule" : 2, "ids" : [7, 9]}"#;
        assert_eq!(
            verdict("ZNV05", Some(detail)),
            Some(DbError::Verdict {
                verdict: Verdict::Check(2),
                op: 3,
                ids: vec![7, 9],
            })
        );
        assert_eq!(
            verdict("ZNV02", Some(detail)),
            Some(DbError::Verdict {
                verdict: Verdict::Version,
                op: 3,
                ids: vec![7, 9],
            })
        );
        let cap = verdict("ZNV06", Some(r#"{"op" : 0, "rule" : 50, "ids" : [51]}"#));
        assert_eq!(cap, Some(DbError::LockCap { cap: 50 }));
        assert_eq!(cap.as_ref().and_then(DbError::sqlstate), Some("ZNV06"));
        for (state, detail) in [
            ("23505", Some(detail)),
            ("ZNV01", None),
            ("ZNV01", Some("not json")),
            ("ZNV01", Some(r#"{"op" : -1, "rule" : 0, "ids" : []}"#)),
            ("ZNV01", Some(r#"{"op" : 1, "ids" : []}"#)),
            ("ZNV01", Some(r#"{"op" : 1, "rule" : 0, "ids" : ["x"]}"#)),
            ("ZNV09", Some(detail)),
        ] {
            assert_eq!(verdict(state, detail), None, "{state} {detail:?}");
        }
        let all = [
            DbError::Wave("empty".into()),
            DbError::Verdict {
                verdict: Verdict::Missing,
                op: 1,
                ids: vec![2],
            },
            DbError::LockCap { cap: 3 },
            DbError::LockCapSetting { asked: 5, max: 4 },
        ];
        let codes: Vec<&str> = all.iter().map(DbError::code).collect();
        assert_eq!(codes, ["ZN-S316", "ZN-S330", "ZN-S334", "ZN-S334"]);
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
            assert_eq!(e.retry_after(), None);
        }
        assert_eq!(all[1].sqlstate(), Some("ZNV01"));
        assert_eq!(RenderError::Guard("x").code(), "ZN-S317");
        assert!(RenderError::Guard("x").to_string().starts_with("ZN-S317"));
    }

    #[test]
    fn answer_memory_busy_is_retried_shortly_and_names_its_bound() {
        for (tenant_share, says) in [
            (true, "the tenant holds its share"),
            (false, "every permit is in use"),
        ] {
            let e = DbError::AnswerMemory {
                tenant_share,
                waited_ms: 1000,
            };
            assert_eq!(e.code(), "ZN-S335");
            assert_eq!(e.retry_after(), Some(Duration::from_secs(1)));
            let text = e.to_string();
            assert!(text.starts_with("ZN-S335") && text.contains(says), "{text}");
        }
    }

    // ── a delete's walk that did not settle | rows attached during a walk (#741) ──

    #[test]
    fn an_unsettled_walk_has_its_code_and_a_short_retry() {
        let e = DbError::Unsettled { tries: 3 };
        assert_eq!(e.code(), "ZN-S333");
        assert_eq!(
            e.to_string(),
            "ZN-S333: the rows below a delete kept changing while it locked them (3 walks); \
             nothing was deleted, retry shortly"
        );
        assert_eq!(e.sqlstate(), None);
        assert_eq!(e.retry_after(), Some(Duration::from_secs(1)));
    }

    // ── the aggregate share (#606) ──

    #[test]
    fn aggregate_busy_is_retried_shortly_and_names_its_bound() {
        for (tenant_share, says) in [
            (true, "the tenant holds its share"),
            (false, "every slot is in use"),
        ] {
            let e = DbError::AggregateBusy {
                tenant_share,
                waited_ms: 1000,
            };
            assert_eq!(e.code(), "ZN-S337");
            assert_eq!(e.sqlstate(), None);
            assert_eq!(e.retry_after(), Some(Duration::from_secs(1)));
            let text = e.to_string();
            assert!(
                text.starts_with("ZN-S337: no aggregate slot came within 1000 ms (")
                    && text.contains(says),
                "{text}"
            );
        }
    }

    // ── ids generated always (#754) ──

    #[test]
    fn the_refusals_of_ids_generated_always_have_their_codes() {
        assert_eq!(ids("428C9"), Some(DbError::IdGiven));
        assert_eq!(ids("2200H"), Some(DbError::IdsSpent));
        for other in ["23505", "22003", "428C8", ""] {
            assert_eq!(ids(other), None, "{other}");
        }
        let given = DbError::IdGiven;
        assert_eq!(
            given.code(),
            "ZN-S305",
            "the renderer's code for an id given"
        );
        assert_eq!(given.sqlstate(), Some("428C9"));
        assert_eq!(given.retry_after(), None);
        assert_eq!(
            given.to_string(),
            "ZN-S305: the database refused an id a statement gave (428C9): ids come from the \
             table's counter; nothing was written"
        );
        let spent = DbError::IdsSpent;
        assert_eq!(spent.code(), "ZN-S393");
        assert_eq!(spent.sqlstate(), Some("2200H"));
        assert_eq!(spent.retry_after(), None);
        assert_eq!(
            spent.to_string(),
            "ZN-S393: a table's id counter reached its end of 9007199254740991 (2200H); nothing \
             was written"
        );
    }
}
