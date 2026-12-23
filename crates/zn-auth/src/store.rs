//! Reads and writes of the auth tables, built only from the `zn-sql` query model.
//!
//! Reads are single scoped statements; writes are short transactions that end in an explicit
//! `COMMIT` or `ROLLBACK`. Every update and delete keys on `id` and also filters on the table's key
//! columns, so it uses the key index and can never touch a row other than the one read.

mod failure;
mod session;
mod sweep;
#[cfg(test)]
mod tests;

use zn_sql::query::{CmpOp, Col, Cond, Insert, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Db, DbError, Ident, Row, Tx};

pub(crate) use failure::{
    Failure, NetworkFailures, Throttle, locked, network_failures, record_failure,
};
pub(crate) use session::{
    NewSession, Session, end_session, session_by_token, session_row, session_select, session_user,
    start_session, touch_session,
};
pub use sweep::{SWEEP_PAGE, Swept, sweep};

use crate::error::AuthError;
use crate::schema::Names;
use crate::time::{self, Micros};

/// Attempts of a compare-and-swap update before giving up with `ZN-A515`.
const CAS_TRIES: usize = 8;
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
        })
        .await;
    finish(tx, changed).await
}

/// The next auth epoch: above the current one and never below the current time in microseconds, so
/// a value is never reused, even by a re-created credential.
fn next_epoch(current: i64, now: Micros) -> i64 {
    current.saturating_add(1).max(now)
}

/// Sets the login and password hash of `user`, creating the credential when there is none (its
/// epoch is the current time in microseconds). An existing credential also gets a new auth epoch
/// (every session ends) and a cleared backstop.
#[cfg(test)]
pub(crate) async fn set_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    login: &str,
    hash: String,
    now: Micros,
) -> Result<(), AuthError> {
    let new = NewPassword {
        login,
        hash,
        now,
        setter: Setter::Admin,
    };
    set_password_as(db, n, tenant, user, new).await.map(drop)
}

/// The update half of [`set_password`]: `ZN-A515` when the credential vanished since `cred` was read.
#[cfg(test)]
pub(crate) async fn update_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: &Credential,
    login: &str,
    hash: String,
    now: Micros,
) -> Result<(), AuthError> {
    let new = NewPassword {
        login,
        hash,
        now,
        setter: Setter::Admin,
    };
    update_password_as(db, n, tenant, cred, new).await.map(drop)
}

/// [`update_password`] for `setter`: `Ok(false)` when an own set met a credential whose mark went
/// since it was read (the update's filter names the mark).
async fn update_password_as(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: &Credential,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    let NewPassword {
        login,
        hash,
        now,
        setter,
    } = new;
    let user = eq(&n.c, &n.user, Value::Int(cred.user));
    let filter = match setter {
        Setter::Own => Cond::And(vec![user, eq(&n.c, &n.setup, Value::Bool(true))]),
        Setter::Admin | Setter::Setup => user,
    };
    let changed = update_credential(
        db,
        n,
        tenant,
        cred.id,
        vec![
            (n.login.clone(), Some(Value::Text(login.to_owned()))),
            (n.password_hash.clone(), Some(Value::Text(hash))),
            (
                n.auth_epoch.clone(),
                Some(Value::Int(next_epoch(cred.auth_epoch, now))),
            ),
            (n.failed_count.clone(), Some(Value::Int(0))),
            (n.failed_since.clone(), None),
            (n.locked_until.clone(), None),
            (n.updated_at.clone(), Some(ts(now))),
            (n.setup.clone(), Some(Value::Bool(setter == Setter::Setup))),
        ],
        filter,
    )
    .await?;
    match (changed, setter) {
        (1, _) => Ok(true),
        (0, Setter::Own) => Ok(false),
        _ => Err(AuthError::Contention),
    }
}

async fn insert_credential(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    new: NewPassword<'_>,
) -> Result<(), AuthError> {
    let NewPassword {
        login,
        hash,
        now,
        setter,
    } = new;
    let setup = setter == Setter::Setup;
    let tx = db.begin(tenant).await?;
    let inserted = tx
        .insert(&Insert {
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
                Some(Value::Int(user)),
                Some(Value::Text(login.to_owned())),
                Some(Value::Text(hash)),
                Some(Value::Int(now)),
                Some(ts(now)),
                Some(Value::Bool(setup)),
            ]],
            returning: vec![],
        })
        .await;
    finish(tx, inserted).await.map(drop)
}

/// Bumps the auth epoch of `user`, ending every session; `false` when the user has no credential.
pub(crate) async fn revoke_sessions(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    now: Micros,
) -> Result<bool, AuthError> {
    let Some(cred) = credential_by_user(db, n, tenant, user).await? else {
        return Ok(false);
    };
    let changed = update_credential(
        db,
        n,
        tenant,
        cred.id,
        vec![
            (
                n.auth_epoch.clone(),
                Some(Value::Int(next_epoch(cred.auth_epoch, now))),
            ),
            (n.updated_at.clone(), Some(ts(now))),
        ],
        eq(&n.c, &n.user, Value::Int(user)),
    )
    .await?;
    Ok(changed == 1)
}

// ── who sets a password | hardening ──

/// Who sets a password ([`set_password_as`]), which decides the credential's setup mark.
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

/// A password to store: the normalised login, the hash, the instant and who sets it.
pub(crate) struct NewPassword<'a> {
    pub login: &'a str,
    pub hash: String,
    pub now: Micros,
    pub setter: Setter,
}

/// [`write_password_as`] after reading the credential.
#[cfg(test)]
pub(crate) async fn set_password_as(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    let cred = credential_by_user(db, n, tenant, user).await?;
    write_password_as(db, n, tenant, user, cred, new).await
}

/// Whether an own set may replace `cred`: only a credential carrying the setup mark. A user without
/// a credential gets none this way (an API or MCP key acts as a user who may have no password).
pub(crate) fn own_may_set(cred: Option<&Credential>) -> bool {
    cred.is_some_and(|c| c.setup)
}

/// Writes `new` over `cred`, the credential of `user` as read before the hash: `Ok(false)` when an
/// own set may not ([`own_may_set`]; nothing changed, no statement sent), or when the mark went
/// since the read (the update's filter names it). Any other setter creates a missing credential
/// (not marked, unless the setup's).
pub(crate) async fn write_password_as(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    cred: Option<Credential>,
    new: NewPassword<'_>,
) -> Result<bool, AuthError> {
    if new.setter == Setter::Own && !own_may_set(cred.as_ref()) {
        return Ok(false);
    }
    let result = match cred {
        None => insert_credential(db, n, tenant, user, new)
            .await
            .map(|()| true),
        Some(cred) => update_password_as(db, n, tenant, &cred, new).await,
    };
    result.map_err(|e| {
        if is_unique_violation(&e) {
            AuthError::LoginTaken
        } else {
            e
        }
    })
}
