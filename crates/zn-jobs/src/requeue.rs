//! The requeue of dead jobs (docs/decisions.md 2.3 "Requeue of a dead job", #660): an operator makes
//! dead jobs `ready` again in place, by id or by kind, one keyset page per transaction with its own
//! audit record. The contract the CLI (`zn jobs requeue`) and the later admin route share: a tenant,
//! a scope, a cursor and a page size in; the taken ids, the left ids with their codes, the next cursor
//! and the record's `seq` out ([`requeue`]).
//!
//! A page is two waves: the pick locks the page's rows (waiting on a locked row, never skipping it),
//! Rust sorts them by [`Handlers::fits`] (the worker's own check), and the guarded update of exactly
//! the taken ids goes with the audit append and the `COMMIT`: 6 statements in 2 round trips whatever
//! the page's size, 4 in 2 when nothing is taken. A page that meets a lock wait or a deadlock is
//! rolled back whole and tried again at most [`REQUEUE_TRIES`] times with full jitter.

use std::fmt;
use std::ops::ControlFlow;
use std::time::Duration;

use zn_sql::audit::{
    AuditError, Body, BodyLimit, RequeuedBy, SUBJECT_CHARS_MAX, Via, append, appended,
};
use zn_sql::query::TenantId;
use zn_sql::queue::{Picked, RequeueScope, pick_item, picked_of, requeue_item};
use zn_sql::{Db, DbError, End, Item, Opening, Tx, Wave};

use crate::error::code;
use crate::handler::Handlers;
use crate::job::RunAs;

/// Rows a requeue page takes by default (`ZN_JOBS_REQUEUE_PAGE`), measured in docs/decisions.md 2.3.
pub const REQUEUE_PAGE: u32 = 500;
/// The smallest page.
pub const MIN_REQUEUE_PAGE: u32 = 1;
/// The largest page: its audit record and its locks stay small.
pub const MAX_REQUEUE_PAGE: u32 = 1_000;
/// The setting of the page size.
pub const REQUEUE_PAGE_VAR: &str = "ZN_JOBS_REQUEUE_PAGE";
/// How many times a page that met a lock wait or a deadlock is tried again before `ZN-J843`.
pub const REQUEUE_TRIES: u32 = 3;
/// The first retry's jitter window; it doubles for each try after.
const FIRST_WAIT: Duration = Duration::from_millis(100);
/// SQLSTATEs a page is tried again on: a lock wait past `lock_timeout`, and a deadlock.
const RETRIED: [&str; 2] = ["55P03", "40P01"];

/// The rows of one requeue page ([`REQUEUE_PAGE_VAR`]), [`MIN_REQUEUE_PAGE`] to [`MAX_REQUEUE_PAGE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequeuePage(u32);

impl RequeuePage {
    /// The default page.
    pub const DEFAULT: Self = Self(REQUEUE_PAGE);

    /// # Errors
    /// `ZN-J844` outside [`MIN_REQUEUE_PAGE`] to [`MAX_REQUEUE_PAGE`].
    pub fn new(rows: u32) -> Result<Self, RequeueError> {
        if (MIN_REQUEUE_PAGE..=MAX_REQUEUE_PAGE).contains(&rows) {
            Ok(Self(rows))
        } else {
            Err(RequeueError::Page(rows.to_string()))
        }
    }

    /// The page [`REQUEUE_PAGE_VAR`] sets, the default when it is unset.
    ///
    /// # Errors
    /// `ZN-J844` for a value that is no whole number in the range (never echoed past 32 characters).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, RequeueError> {
        let Some(text) = get(REQUEUE_PAGE_VAR) else {
            return Ok(Self::DEFAULT);
        };
        match text.trim().parse::<u32>() {
            Ok(rows) => Self::new(rows),
            Err(_) => Err(RequeueError::Page(text.chars().take(32).collect())),
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for RequeuePage {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// One page of a requeue.
#[derive(Debug, Clone)]
pub struct Requeue<'a> {
    pub tenant: TenantId,
    /// The job, or the kind whose dead jobs the run takes.
    pub scope: &'a RequeueScope,
    /// By kind: the page starts after this id (0 for the first page).
    pub after: i64,
    pub page: RequeuePage,
    /// How long dead jobs are kept (`ZN_JOBS_KEEP_DEAD_H`): older ones are the purge's.
    pub keep: Duration,
    /// The request writers' statement and lock bounds, sent in the `BEGIN`.
    pub bounds: Opening,
    /// Who acts: none from the command, the user from the route.
    pub actor: Option<i64>,
    pub via: &'a Via,
    /// `ZN_AUDIT_BODY_BYTES`.
    pub body_limit: BodyLimit,
    /// Pick, report and roll back: nothing changes and no record is written.
    pub dry_run: bool,
}

/// A dead job a page left dead, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    pub id: i64,
    /// `ZN-J842`.
    pub code: &'static str,
    /// The worker's reason, naming the kind and the principal's shape, never the payload.
    pub why: String,
}

/// What one page did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requeued {
    /// The ids made `ready` (with `dry_run`: the ones that would be).
    pub taken: Vec<i64>,
    pub left: Vec<Left>,
    /// The last id the page picked: the `after` of the next page.
    pub last: Option<i64>,
    /// Whether the page came back full, so a next page may find more (by kind only).
    pub more: bool,
    /// The `seq` of the page's `job.requeue` record; none when nothing was taken or for a dry run.
    pub record: Option<i64>,
    /// The kind of the page's jobs (by id: the job's).
    pub kind: Option<String>,
    /// How many times the page was tried again after a lock wait or a deadlock.
    pub retries: u32,
}

/// Why a requeue page refused or failed; nothing of the page changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequeueError {
    /// `ZN-J840`: no dead job with this id inside the keep period for this tenant.
    Missing(i64),
    /// `ZN-J841`: no handler of this release runs the kind.
    NoHandler(String),
    /// `ZN-J842`: the job's principal does not fit its kind.
    Shape { id: i64, why: String },
    /// `ZN-J843`: the page met a lock wait or a deadlock on each try; the cursor to resume from.
    Locked {
        after: i64,
        tries: u32,
        error: DbError,
    },
    /// `ZN-J844`: the page setting, out of range or not a number (as given, cut to 32 characters).
    Page(String),
    /// `ZN-J844`: the largest record of such a page is over `ZN_AUDIT_BODY_BYTES`.
    Body { bytes: usize, limit: u32, page: u32 },
    /// `ZN-J845`: the guarded update changed another number of rows than the page locked.
    Count { after: i64 },
    /// `ZN-J701`.
    Database(DbError),
    /// The audit record could not be built or appended (its own `ZN-A` code).
    Audit(AuditError),
}

impl RequeueError {
    /// The error's stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Missing(_) => code::REQUEUE_MISSING,
            Self::NoHandler(_) => code::REQUEUE_NO_HANDLER,
            Self::Shape { .. } => code::REQUEUE_SHAPE,
            Self::Locked { .. } => code::REQUEUE_LOCKED,
            Self::Page(_) | Self::Body { .. } => code::REQUEUE_PAGE,
            Self::Count { .. } => code::REQUEUE_COUNT,
            Self::Database(_) => code::DATABASE,
            Self::Audit(e) => e.code(),
        }
    }
}

impl fmt::Display for RequeueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = self.code();
        match self {
            Self::Missing(id) => write!(
                f,
                "{c}: no dead job {id} inside the keep period (ZN_JOBS_KEEP_DEAD_H) for this tenant"
            ),
            Self::NoHandler(kind) => write!(
                f,
                "{c}: no handler of this release runs kind {kind:?}, so a requeued job would only be \
                 buried again; nothing is requeued"
            ),
            Self::Shape { id, why } => write!(f, "{c}: job {id} stays dead: {why}"),
            Self::Locked {
                after,
                tries,
                error,
            } => write!(
                f,
                "{c}: the page after {after} met a lock wait or a deadlock on each of its {tries} \
                 tries and rolled back whole ({error}); run again with --after {after}"
            ),
            Self::Page(value) => write!(
                f,
                "{c}: {REQUEUE_PAGE_VAR} must be a whole number between {MIN_REQUEUE_PAGE} and \
                 {MAX_REQUEUE_PAGE}, not {value:?}"
            ),
            Self::Body { bytes, limit, page } => write!(
                f,
                "{c}: the largest audit record of a page of {page} jobs is {bytes} bytes, over \
                 ZN_AUDIT_BODY_BYTES ({limit}); lower {REQUEUE_PAGE_VAR} or raise ZN_AUDIT_BODY_BYTES"
            ),
            Self::Count { after } => write!(
                f,
                "{c}: the requeue of the page after {after} changed another number of jobs than it \
                 locked; the page rolled back"
            ),
            Self::Database(e) => write!(f, "{c}: the job queue is unavailable: {e}"),
            Self::Audit(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RequeueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Locked { error, .. } | Self::Database(error) => Some(error),
            Self::Audit(e) => Some(e),
            Self::Missing(_)
            | Self::NoHandler(_)
            | Self::Shape { .. }
            | Self::Page(_)
            | Self::Body { .. }
            | Self::Count { .. } => None,
        }
    }
}

/// `ZN-J844` unless the largest record of a page of `page` fits `limit`: every id the largest, the
/// kind given (by id: the longest a subject may be) and `via`. Checked before anything connects.
///
/// # Errors
/// `ZN-J844`; the audit code for a kind or `via` no record can hold.
pub fn requeue_body(
    via: &Via,
    scope: &RequeueScope,
    page: RequeuePage,
    limit: BodyLimit,
) -> Result<(), RequeueError> {
    let (kind, rows, by) = match scope {
        RequeueScope::Id(_) => ("k".repeat(SUBJECT_CHARS_MAX as usize), 1, RequeuedBy::Id),
        RequeueScope::Kind(kind) => (kind.clone(), page.get(), RequeuedBy::Kind),
    };
    let ids = vec![i64::MAX; rows as usize];
    let body =
        Body::job_requeue(None, via.clone(), &kind, &ids, by).map_err(RequeueError::Audit)?;
    let bytes = body.bytes().len();
    if bytes > limit.get() as usize {
        return Err(RequeueError::Body {
            bytes,
            limit: limit.get(),
            page: rows,
        });
    }
    Ok(())
}

/// One page of `ask`: picks its dead jobs, takes those whose principal fits their kind under
/// `handlers` and makes them `ready` again with the page's record, in one transaction; tried again
/// on a lock wait or a deadlock.
///
/// # Errors
/// `ZN-J840` for an id with no dead job inside the keep period (the same for another tenant's, a
/// missing one, one not dead and one past the keep period), `ZN-J841` for a kind no handler runs,
/// `ZN-J842` for a job by id whose principal does not fit, `ZN-J843` after the tries, `ZN-J845` when
/// the guarded update changed another count, `ZN-J701` and the audit codes.
pub async fn requeue(
    db: &Db,
    handlers: &Handlers,
    ask: &Requeue<'_>,
) -> Result<Requeued, RequeueError> {
    if let RequeueScope::Kind(kind) = ask.scope
        && handlers.entry(kind).is_none()
    {
        return Err(RequeueError::NoHandler(kind.clone()));
    }
    let mut retries = 0;
    loop {
        match page(db, handlers, ask).await {
            Ok(mut done) => {
                done.retries = retries;
                return Ok(done);
            }
            Err(Try::Again(error)) if retries < REQUEUE_TRIES => {
                retries += 1;
                let window = FIRST_WAIT.saturating_mul(1_u32 << (retries - 1));
                tracing::info!(
                    code = code::REQUEUE_LOCKED,
                    tenant = ask.tenant.0,
                    after = ask.after,
                    retry = retries,
                    error = %error,
                    "a requeue page met a lock wait or a deadlock; trying it again"
                );
                tokio::time::sleep(zn_sql::db::jitter(window)).await;
            }
            Err(Try::Again(error)) => {
                return Err(RequeueError::Locked {
                    after: ask.after,
                    tries: retries + 1,
                    error,
                });
            }
            Err(Try::Stop(e)) => return Err(e),
        }
    }
}

/// How one try of a page ended when it did not finish.
enum Try {
    /// A lock wait or a deadlock: the page rolled back and may be tried again.
    Again(DbError),
    Stop(RequeueError),
}

impl Try {
    /// A database error as a try's end: tried again for [`RETRIED`], `ZN-J845` for the update's
    /// own guard (`ZNV01`); any other verdict is a database error.
    fn of(error: DbError, after: i64) -> Self {
        if matches!(
            error,
            DbError::Verdict {
                verdict: zn_sql::query::Verdict::Missing,
                ..
            }
        ) {
            return Self::Stop(RequeueError::Count { after });
        }
        if error.sqlstate().is_some_and(|s| RETRIED.contains(&s)) {
            return Self::Again(error);
        }
        Self::Stop(RequeueError::Database(error))
    }
}

/// The principal a dead row names, as the worker reads it; why not when it names both.
fn run_as(row: &Picked) -> Result<RunAs, String> {
    match (row.run_as_user, &row.run_as_role) {
        (None, None) => Ok(RunAs::Framework),
        (Some(user), None) => Ok(RunAs::User(user)),
        (None, Some(role)) => Ok(RunAs::Role(role.clone())),
        (Some(_), Some(_)) => Err("the job names both a user and a role".to_owned()),
    }
}

/// What a whole run did, page after page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequeueTotals {
    pub pages: u32,
    pub taken: u64,
    pub left: u64,
}

/// Every page of `ask` from its cursor, page after page until one comes back short (by id: the one
/// page), each its own transaction and record; `on_page` sees each page as it ends, so a stopped run
/// resumes from the last cursor it printed, and stops the run before the next page with
/// [`ControlFlow::Break`] (the command, when its output fails).
///
/// # Errors
/// As [`requeue`], for the page that failed; the pages before it stay done.
pub async fn requeue_run(
    db: &Db,
    handlers: &Handlers,
    ask: &Requeue<'_>,
    on_page: &mut impl FnMut(&Requeued) -> ControlFlow<()>,
) -> Result<RequeueTotals, RequeueError> {
    let mut totals = RequeueTotals::default();
    let mut page = ask.clone();
    loop {
        let done = requeue(db, handlers, &page).await?;
        totals.pages += 1;
        totals.taken += done.taken.len() as u64;
        totals.left += done.left.len() as u64;
        if on_page(&done).is_break() {
            return Ok(totals);
        }
        match (done.more, done.last) {
            (true, Some(last)) => page.after = last,
            _ => return Ok(totals),
        }
    }
}

/// Ends a try that refuses: nothing was written, so a failed rollback only closes the connection.
async fn refuse(tx: Tx, e: RequeueError) -> Result<Requeued, Try> {
    let _ = tx.rollback().await;
    Err(Try::Stop(e))
}

/// One try of one page.
async fn page(db: &Db, handlers: &Handlers, ask: &Requeue<'_>) -> Result<Requeued, Try> {
    let keep = u32::try_from(ask.keep.as_secs()).unwrap_or(u32::MAX);
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(pick_item(
        ask.tenant,
        ask.scope,
        ask.after,
        keep,
        ask.page.get(),
    )));
    let (tx, answers) = db
        .open(ask.tenant, ask.bounds, wave)
        .await
        .map_err(|e| Try::of(e.error, ask.after))?;
    let picked = match picked_of(answers.get(at)) {
        Ok(picked) => picked,
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(Try::Stop(RequeueError::Database(e)));
        }
    };
    let mut done = Requeued {
        taken: Vec::with_capacity(picked.len()),
        left: Vec::new(),
        last: picked.last().map(|p| p.id),
        more: matches!(ask.scope, RequeueScope::Kind(_)) && picked.len() == ask.page.get() as usize,
        record: None,
        kind: picked.first().map(|p| p.kind.clone()),
        retries: 0,
    };
    for row in &picked {
        if handlers.entry(&row.kind).is_none() {
            return refuse(tx, RequeueError::NoHandler(row.kind.clone())).await;
        }
        match run_as(row).and_then(|r| handlers.fits(&row.kind, &r)) {
            Ok(()) => done.taken.push(row.id),
            Err(why) => {
                if let RequeueScope::Id(id) = ask.scope {
                    return refuse(tx, RequeueError::Shape { id: *id, why }).await;
                }
                done.left.push(Left {
                    id: row.id,
                    code: code::REQUEUE_SHAPE,
                    why,
                });
            }
        }
    }
    if let RequeueScope::Id(id) = ask.scope
        && picked.is_empty()
    {
        return refuse(tx, RequeueError::Missing(*id)).await;
    }
    let (Some(kind), Some(update)) = (&done.kind, requeue_item(ask.tenant, &done.taken)) else {
        // Nothing to take: the pick's locks go with the rollback.
        let _ = tx.rollback().await;
        return Ok(done);
    };
    if ask.dry_run {
        let _ = tx.rollback().await;
        return Ok(done);
    }
    let by = match ask.scope {
        RequeueScope::Id(_) => RequeuedBy::Id,
        RequeueScope::Kind(_) => RequeuedBy::Kind,
    };
    let record = Body::job_requeue(ask.actor, ask.via.clone(), kind, &done.taken, by)
        .and_then(|body| append(ask.tenant, &body, ask.body_limit));
    let record = match record {
        Ok(record) => record,
        Err(e) => return refuse(tx, RequeueError::Audit(e)).await,
    };
    let mut wave = Wave::new();
    wave.push(Item::Fixed(update));
    let audit = wave.push(Item::Fixed(record));
    let answers = tx
        .finish(wave, End::Commit)
        .await
        .map_err(|e| Try::of(e.error, ask.after))?;
    done.record =
        Some(appended(answers.get(audit)).map_err(|e| Try::Stop(RequeueError::Audit(e)))?);
    Ok(done)
}

#[cfg(test)]
mod tests;
