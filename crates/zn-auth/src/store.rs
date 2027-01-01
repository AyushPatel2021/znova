//! Reads and writes of the auth tables, built only from the `zn-sql` query model.
//!
//! Reads are single scoped statements; writes are short transactions that end in an explicit
//! `COMMIT` or `ROLLBACK`. Every update and delete keys on `id` and also filters on the table's key
//! columns, so it uses the key index and can never touch a row other than the one read.

mod failure;
mod held;
mod session;
mod sweep;
#[cfg(test)]
mod tests;

use zn_sql::audit;
use zn_sql::query::{
    Check, CmpOp, Col, Cond, Guard, Insert, Probe, Select, TableRef, TenantId, Update, Value,
    Verdict,
};
use zn_sql::{Db, DbError, End, Fixed, Ident, Item, Opening, Row, Tx, Wave, WaveError};

pub(crate) use failure::{
    Failure, NetworkFailures, Throttle, locked, network_failures, record_failure,
};
pub(crate) use held::AsRead;
use held::{CredentialWrite, Landed, commit, credential_holds};
pub(crate) use session::{
    NewSession, Session, end_session, session_by_token, session_row, session_select, session_user,
    start_session, touch_session,
};
pub use sweep::{SweptPage, sweep_failures, sweep_sessions};

use crate::error::AuthError;
use crate::schema::Names;
use crate::time::{self, Micros};

/// Attempts of a compare-and-swap update before giving up with `ZN-A515`.
pub(crate) const CAS_TRIES: usize = 8;
/// SQLSTATE of a unique violation.
const UNIQUE_VIOLATION: &str = "23505";
/// SQLSTATE of a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";

/// A credential as stored.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credential {
    pub id: i64,
    pub user: i64,
    pub login: String,
    pub password_hash: String,
    pub auth_epoch: i64,
    /// Failures from all networks since `failed_since` (the backstop window).
    pub failed_count: i64,
    pub failed_since: Option<Micros>,
    pub locked_until: Option<Micros>,
    /// The password is the operator's setup one (`zn tenant create`, `zn tenant token
    /// --reset-password`): the only one the user may replace through the record route.
    pub setup: bool,
}

/// Never prints the password hash (rules 11 and 19).
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("id", &self.id)
            .field("user", &self.user)
            .field("login", &self.login)
            .field("auth_epoch", &self.auth_epoch)
            .field("failed_count", &self.failed_count)
            .field("failed_since", &self.failed_since)
            .field("locked_until", &self.locked_until)
            .field("setup", &self.setup)
            .finish_non_exhaustive()
    }
}

fn col(alias: &Ident, column: &Ident) -> Col {
    Col {
        alias: alias.clone(),
        column: column.clone(),
    }
}

fn cmp(alias: &Ident, column: &Ident, op: CmpOp, value: Value) -> Cond {
    Cond::Cmp {
        col: col(alias, column),
        op,
        value,
    }
}

pub(crate) fn eq(alias: &Ident, column: &Ident, value: Value) -> Cond {
    cmp(alias, column, CmpOp::Eq, value)
}

pub(crate) fn ts(t: Micros) -> Value {
    Value::Timestamp(time::format(t))
}

fn int(row: &Row, i: usize, what: &'static str) -> Result<i64, AuthError> {
    match row.get(i) {
        Some(Some(Value::Int(v))) => Ok(*v),
        _ => Err(AuthError::Corrupt(what)),
    }
}

fn text(row: &Row, i: usize, what: &'static str) -> Result<String, AuthError> {
    match row.get(i) {
        Some(Some(Value::Text(v))) => Ok(v.clone()),
        _ => Err(AuthError::Corrupt(what)),
    }
}

fn instant(row: &Row, i: usize, what: &'static str) -> Result<Option<Micros>, AuthError> {
    match row.get(i) {
        Some(None) => Ok(None),
        Some(Some(Value::Timestamp(v))) => time::parse(v).map(Some).ok_or(AuthError::Corrupt(what)),
        _ => Err(AuthError::Corrupt(what)),
    }
}

fn has_sqlstate(e: &AuthError, wanted: &str) -> bool {
    matches!(e, AuthError::Database(DbError::Query { sqlstate: Some(code), .. }) if code == wanted)
}

pub(crate) fn is_unique_violation(e: &AuthError) -> bool {
    has_sqlstate(e, UNIQUE_VIOLATION)
}

fn is_foreign_key_violation(e: &AuthError) -> bool {
    has_sqlstate(e, FOREIGN_KEY_VIOLATION)
}

/// Commits after a successful statement; rolls back explicitly after a failed one and returns its
/// error, the cause. (A failed `ROLLBACK` closes the connection, which rolls back as well.)
async fn finish<T>(tx: Tx, result: Result<T, DbError>) -> Result<T, AuthError> {
    match result {
        Ok(v) => {
            tx.commit().await?;
            Ok(v)
        }
        Err(e) => {
            drop(tx.rollback().await);
            Err(e.into())
        }
    }
}

fn credentials(n: &Names) -> TableRef {
    TableRef {
        table: n.credential.clone(),
        alias: n.c.clone(),
    }
}

fn credential_select(n: &Names, tenant: TenantId, filter: Cond) -> Select {
    let c = &n.c;
    Select {
        tenant,
        from: credentials(n),
        columns: [
            &n.id,
            &n.user,
            &n.login,
            &n.password_hash,
            &n.auth_epoch,
            &n.failed_count,
            &n.failed_since,
            &n.locked_until,
            &n.setup,
        ]
        .into_iter()
        .map(|column| col(c, column))
        .collect(),
        filter,
        order: vec![],
        limit: Some(1),
        offset: None,
    }
}

fn credential_row(row: &Row) -> Result<Credential, AuthError> {
    Ok(Credential {
        id: int(row, 0, "zn_credential.id")?,
        user: int(row, 1, "zn_credential.user")?,
        login: text(row, 2, "zn_credential.login")?,
        password_hash: text(row, 3, "zn_credential.password_hash")?,
        auth_epoch: int(row, 4, "zn_credential.auth_epoch")?,
        failed_count: int(row, 5, "zn_credential.failed_count")?,
        failed_since: instant(row, 6, "zn_credential.failed_since")?,
        locked_until: instant(row, 7, "zn_credential.locked_until")?,
        setup: match row.get(8) {
            Some(Some(Value::Bool(b))) => *b,
            _ => return Err(AuthError::Corrupt("zn_credential.setup")),
        },
    })
}

/// The credential of `login` (already normalised).
pub(crate) async fn credential_by_login(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    login: &str,
) -> Result<Option<Credential>, AuthError> {
    let filter = eq(&n.c, &n.login, Value::Text(login.to_owned()));
    let rows = db.select(&credential_select(n, tenant, filter)).await?;
    rows.first().map(credential_row).transpose()
}

pub(crate) async fn credential_by_user(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
) -> Result<Option<Credential>, AuthError> {
    let filter = eq(&n.c, &n.user, Value::Int(user));
    let rows = db.select(&credential_select(n, tenant, filter)).await?;
    rows.first().map(credential_row).transpose()
}

/// `UPDATE zn_credential SET ... WHERE id = <id> AND <filter>`; returns rows changed.
async fn update_credential(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    id: i64,
    columns: Vec<(Ident, Option<Value>)>,
    filter: Cond,
) -> Result<u64, AuthError> {
    let (names, values): (Vec<Ident>, Vec<Option<Value>>) = columns.into_iter().unzip();
    let tx = db.begin(tenant).await?;
    let changed = tx
        .update(&Update {
            tenant,
            from: credentials(n),
            columns: names,
            computed: Vec::new(),
            rows: vec![(id, values)],
            filter,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await;
    finish(tx, changed).await
}

/// The next auth epoch: above the current one and never below the current time in microseconds, so
/// a value is never reused, even by a re-created credential.
fn next_epoch(current: i64, now: Micros) -> i64 {
    current.saturating_add(1).max(now)
}

/// Sets the login and password hash of `user` for `new.setter`, after reading the credential (the
/// tests' shortcut for the read and [`write_password`]).
#[cfg(test)]
pub(crate) async fn set_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    let cred = credential_by_user(db, n, tenant, new.user).await?;
    write_password(db, n, tenant, cred, new).await
}

/// The update half of [`write_password`], one round trip: the lock and the guard of the user's record
/// ([`AsRead::hold`]), the update, a guard that the credential now holds the new hash (`ZN-S330`
/// otherwise, which fails the rest of the wave), the audit record and `COMMIT`. So a credential gone
/// since `cred` was read, or for an own set one whose setup mark went (the update's filter names it),
/// changes nothing and leaves no record: `Ok(false)` for an own set, `ZN-A515` for any other. A record
/// changed since it was read does the same, `ZN-A515` for every setter.
pub(crate) async fn update_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: &Credential,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    let user = eq(&n.c, &n.user, Value::Int(cred.user));
    let filter = match new.setter {
        Setter::Own => Cond::And(vec![user, eq(&n.c, &n.setup, Value::Bool(true))]),
        Setter::Admin | Setter::Setup => user,
    };
    let update = Update {
        tenant,
        from: credentials(n),
        columns: vec![
            n.login.clone(),
            n.password_hash.clone(),
            n.auth_epoch.clone(),
            n.failed_count.clone(),
            n.failed_since.clone(),
            n.locked_until.clone(),
            n.updated_at.clone(),
            n.setup.clone(),
        ],
        computed: Vec::new(),
        rows: vec![(
            cred.id,
            vec![
                Some(Value::Text(new.login.to_owned())),
                Some(Value::Text(new.hash.clone())),
                Some(Value::Int(next_epoch(cred.auth_epoch, new.now))),
                Some(Value::Int(0)),
                None,
                None,
                Some(ts(new.now)),
                Some(Value::Bool(new.setter == Setter::Setup)),
            ],
        )],
        filter,
        old: Vec::new(),
        money: Vec::new(),
    };
    let write = CredentialWrite {
        held: new.record.map(|r| r.hold(n, tenant, cred.user)),
        writes: vec![Item::Update(update)],
        // The hash is salted, so no other write leaves this one in the row.
        checks: vec![credential_holds(
            n,
            cred.id,
            &n.password_hash,
            Value::Text(new.hash),
        )],
        record: new.replaced,
    };
    match commit(db, tenant, write).await? {
        Landed::Yes => Ok(true),
        Landed::Missed { .. } if new.setter == Setter::Own => Ok(false),
        Landed::UserMoved | Landed::Missed { .. } => Err(AuthError::Contention),
    }
}

/// The insert half of [`write_password`], one round trip: the lock and the guard of the user's record
/// ([`AsRead::hold`]), the credential (marked for the setup), the audit record and `COMMIT`. A record
/// gone or changed since it was read gets no credential: `ZN-A515`.
async fn insert_credential(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    new: NewPassword<'_>,
) -> Result<(), AuthError> {
    let insert = Insert {
        tenant,
        table: n.credential.clone(),
        alias: n.credential.clone(),
        columns: vec![
            n.user.clone(),
            n.login.clone(),
            n.password_hash.clone(),
            n.auth_epoch.clone(),
            n.updated_at.clone(),
            n.setup.clone(),
        ],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Int(new.user)),
            Some(Value::Text(new.login.to_owned())),
            Some(Value::Text(new.hash)),
            Some(Value::Int(new.now)),
            Some(ts(new.now)),
            Some(Value::Bool(new.setter == Setter::Setup)),
        ]],
        returning: vec![],
        money: Vec::new(),
    };
    let write = CredentialWrite {
        held: new.record.map(|r| r.hold(n, tenant, new.user)),
        writes: vec![Item::Insert(insert)],
        checks: Vec::new(),
        record: new.created,
    };
    match commit(db, tenant, write).await? {
        Landed::Yes => Ok(()),
        Landed::UserMoved | Landed::Missed { .. } => Err(AuthError::Contention),
    }
}

/// Bumps the auth epoch of `user`, ending every session, and appends its `session.revoke` record
/// (`record`) in the same commit: the credential read, then one round trip (the update, a guard
/// that the credential holds the new epoch, the record and `COMMIT`; decisions 7.7). `false`, with
/// nothing written, when the user has no credential or it went between the read and the write.
pub(crate) async fn revoke_sessions(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    now: Micros,
    record: Fixed,
) -> Result<bool, AuthError> {
    let Some(cred) = credential_by_user(db, n, tenant, user).await? else {
        return Ok(false);
    };
    let epoch = next_epoch(cred.auth_epoch, now);
    let update = Update {
        tenant,
        from: credentials(n),
        columns: vec![n.auth_epoch.clone(), n.updated_at.clone()],
        computed: Vec::new(),
        rows: vec![(cred.id, vec![Some(Value::Int(epoch)), Some(ts(now))])],
        filter: eq(&n.c, &n.user, Value::Int(user)),
        old: Vec::new(),
        money: Vec::new(),
    };
    // A credential deleted since the read matches no row: the guard rolls the record back with it.
    let landed = Guard {
        tenant,
        checks: vec![Check {
            verdict: Verdict::Missing,
            op: 0,
            rows: Probe::Absent {
                from: credentials(n),
                ids: vec![cred.id],
                ok: eq(&n.c, &n.auth_epoch, Value::Int(epoch)),
            },
        }],
    };
    let mut wave = Wave::new();
    wave.push(Item::Update(update));
    let guard = wave.push(Item::Guard(landed));
    let at = wave.push(Item::Fixed(record));
    match db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
    {
        Ok(answers) => {
            audit::appended(answers.get(at)).map_err(AuthError::Audit)?;
            Ok(true)
        }
        Err(e) if e.at == Some(guard) && matches!(e.error, DbError::Verdict { .. }) => Ok(false),
        Err(e) => Err(write_error(e)),
    }
}

// ── who sets a password | hardening ──

/// Who sets a password ([`write_password`]), which decides the credential's setup mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Setter {
    /// Someone for another user (the record route's administrator): the mark is cleared.
    Admin,
    /// The user for their own credential through the record route: only while it is marked setup,
    /// and the mark is cleared.
    Own,
    /// The operator's setup (`zn tenant create`, `zn tenant token --reset-password`): a random
    /// password nobody knows, so the credential is marked setup.
    Setup,
}

/// Whether an own set may replace `cred`: only a credential carrying the setup mark. A user without
/// a credential gets none this way (an API or MCP key acts as a user who may have no password).
pub(crate) fn own_may_set(cred: Option<&Credential>) -> bool {
    cred.is_some_and(|c| c.setup)
}

/// Writes `new` over `cred`, the credential of `new.user` as read before the hash, with its audit
/// record (docs/decisions.md 7.7), in one round trip either way. `Ok(false)` when an own set may not
/// ([`own_may_set`]; nothing changed, no statement sent, no record), or when the mark went since the
/// read. Any other setter creates a missing credential (not marked, unless the setup's). `ZN-A517`
/// for a login in use, `ZN-A515` for a credential gone since the read or a user's record gone or with
/// another login than `new.record` read, the audit error for a refused record (the change rolls back).
pub(crate) async fn write_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: Option<Credential>,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    if new.setter == Setter::Own && !own_may_set(cred.as_ref()) {
        return Ok(false);
    }
    match cred {
        None => insert_credential(db, n, tenant, new).await.map(|()| true),
        Some(cred) => update_password(db, n, tenant, &cred, new).await,
    }
}

// ── A password change with its audit record | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// A new login and password hash for `user`, who sets it, and the audit record to append for each
/// way the change can go, both built before anything is sent (a refused record sends nothing).
pub(crate) struct NewPassword<'a> {
    pub user: i64,
    pub login: &'a str,
    pub hash: String,
    pub now: Micros,
    pub setter: Setter,
    /// The user's record as the caller read it, which the write holds and compares; `None` when the
    /// principal source does not say where users live.
    pub record: Option<AsRead<'a>>,
    /// The append of the record when `user` has no credential yet.
    pub created: Fixed,
    /// The append of the record when an existing credential is replaced.
    pub replaced: Fixed,
}

/// A failed password write's error: the audit refusal when the record failed, `ZN-A517` for a login
/// in use, else the database error.
fn write_error(e: WaveError) -> AuthError {
    if let Some(refused) = audit::body_error(&e.error) {
        return AuthError::Audit(refused);
    }
    let e = AuthError::Database(e.error);
    if !is_unique_violation(&e) {
        return e;
    }
    // A credential of the user created since the read (one per user): the race, not the login.
    if matches!(&e, AuthError::Database(DbError::Query { constraint: Some(c), .. }) if c == USER_UNIQUE)
    {
        AuthError::Contention
    } else {
        AuthError::LoginTaken
    }
}

/// The index that keeps one credential per user (`auth-0001-credential`).
const USER_UNIQUE: &str = "zn_credential__user__uq";
