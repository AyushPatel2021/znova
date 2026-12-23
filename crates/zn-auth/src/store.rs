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

use zn_sql::audit;
use zn_sql::query::{CmpOp, Col, Cond, Insert, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Answer, Db, DbError, End, Fixed, Ident, Item, Opening, Row, Tx, Wave, WaveError};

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
/// (every session ends) and a cleared backstop. The change commits with its audit record
/// (docs/decisions.md 7.7): a credential created in one round trip with it, a replaced one in two
/// (the update's count is read before the record is sent, so a credential gone since the read
/// leaves no record). `ZN-A517` for a login in use, `ZN-A515` for a vanished credential, the audit
/// error for a refused record (the change rolls back).
pub(crate) async fn set_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    new: NewPassword<'_>,
) -> Result<(), AuthError> {
    match credential_by_user(db, n, tenant, new.user).await? {
        None => insert_credential(db, n, tenant, new).await,
        Some(cred) => update_password(db, n, tenant, &cred, new).await,
    }
}

/// The update half of [`set_password`]: `ZN-A515` when the credential vanished since `cred` was read.
pub(crate) async fn update_password(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: &Credential,
    new: NewPassword<'_>,
) -> Result<(), AuthError> {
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
        ],
        computed: Vec::new(),
        rows: vec![(
            cred.id,
            vec![
                Some(Value::Text(new.login.to_owned())),
                Some(Value::Text(new.hash)),
                Some(Value::Int(next_epoch(cred.auth_epoch, new.now))),
                Some(Value::Int(0)),
                None,
                None,
                Some(ts(new.now)),
            ],
        )],
        filter: eq(&n.c, &n.user, Value::Int(cred.user)),
        old: Vec::new(),
    };
    let mut wave = Wave::new();
    let at = wave.push(Item::Update(update));
    let (tx, answers) = db
        .open(tenant, Opening::default(), wave)
        .await
        .map_err(write_error)?;
    if answers.get(at) != Some(&Answer::Count(1)) {
        // The rollback's own failure closes the connection, which rolls back too.
        drop(tx.rollback().await);
        return Err(AuthError::Contention);
    }
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(new.replaced));
    let answers = tx.finish(wave, End::Commit).await.map_err(write_error)?;
    audit::appended(answers.get(at)).map_err(AuthError::Audit)?;
    Ok(())
}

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
        ],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Int(new.user)),
            Some(Value::Text(new.login.to_owned())),
            Some(Value::Text(new.hash)),
            Some(Value::Int(new.now)),
            Some(ts(new.now)),
        ]],
        returning: vec![],
    };
    let mut wave = Wave::new();
    wave.push(Item::Insert(insert));
    let at = wave.push(Item::Fixed(new.created));
    let answers = db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
        .map_err(write_error)?;
    audit::appended(answers.get(at)).map_err(AuthError::Audit)?;
    Ok(())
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

// ── A password change with its audit record | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// A new login and password hash for `user`, with the audit record to append for each way the
/// change can go, both built before anything is sent (a refused record sends nothing).
pub(crate) struct NewPassword<'a> {
    pub user: i64,
    pub login: &'a str,
    pub hash: String,
    pub now: Micros,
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
    if is_unique_violation(&e) {
        AuthError::LoginTaken
    } else {
        e
    }
}
