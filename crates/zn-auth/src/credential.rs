//! Keeps `zn_credential` in step with the principal records (docs/decisions.md 7.1). The credential has
//! no foreign key to the module's user table (framework migrations run before any module exists), so
//! the record write path calls these inside its own transaction: a login change renames the
//! credential, a delete removes it (its sessions and failure rows cascade). A principal record created
//! without a password has no credential; [`crate::Auth::set_password`] creates one.

use std::time::SystemTime;

use zn_sql::Tx;
use zn_sql::query::{Col, Select, TableRef, Update, Value};

use crate::error::AuthError;
use crate::schema::Names;
use crate::service::normalize_login;
use crate::store::{eq, is_unique_violation, ts};
use crate::time;

fn names() -> Result<Names, AuthError> {
    Names::new().map_err(|_| AuthError::Config("table names"))
}

/// The id and login of `user`'s credential, read inside `tx`.
async fn of_user(tx: &Tx, n: &Names, user: i64) -> Result<Option<(i64, String)>, AuthError> {
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: TableRef {
                table: n.credential.clone(),
                alias: n.c.clone(),
            },
            columns: vec![
                Col {
                    alias: n.c.clone(),
                    column: n.id.clone(),
                },
                Col {
                    alias: n.c.clone(),
                    column: n.login.clone(),
                },
            ],
            filter: eq(&n.c, &n.user, Value::Int(user)),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    match rows.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([Some(Value::Int(id)), Some(Value::Text(login))]) => Ok(Some((*id, login.clone()))),
        Some(_) => Err(AuthError::Corrupt("zn_credential")),
    }
}

/// Gives `user`'s credential the login `raw` (normalised), inside `tx`. `false` when the user has no
/// credential (nothing to keep in step) or it already holds that login.
///
/// # Errors
/// `ZN-A510` the login cannot be normalised, `ZN-A517` another credential of the tenant holds it
/// (the transaction is then aborted: roll it back), `ZN-A512`, `ZN-A514`.
pub async fn rename(tx: &Tx, user: i64, raw: &str) -> Result<bool, AuthError> {
    let n = names()?;
    let login = normalize_login(raw)?;
    let Some((id, current)) = of_user(tx, &n, user).await? else {
        return Ok(false);
    };
    if current == login {
        return Ok(false);
    }
    let now = time::micros(SystemTime::now());
    let changed = tx
        .update(&Update {
            tenant: tx.tenant(),
            from: TableRef {
                table: n.credential.clone(),
                alias: n.c.clone(),
            },
            columns: vec![n.login.clone(), n.updated_at.clone()],
            computed: Vec::new(),
            rows: vec![(id, vec![Some(Value::Text(login)), Some(ts(now))])],
            filter: eq(&n.c, &n.user, Value::Int(user)),
            old: Vec::new(),
            money: Vec::new(),
        })
        .await
        .map_err(AuthError::from)
        .map_err(|e| {
            if is_unique_violation(&e) {
                AuthError::LoginTaken
            } else {
                e
            }
        })?;
    Ok(changed == 1)
}

// ── Ending sessions in the caller's commit | docs/decisions.md 7.7 "Ending sessions" ──

/// The statement that ends every session of each of `users` in `tenant`, for the caller's own
/// commit wave: their credentials' auth epoch raised in SQL to above its stored value and at least
/// `now` ([`zn_sql::query::Bump`]), so no session minted under an earlier epoch is valid again,
/// whatever the user's later state. No read comes first. A user with no credential matches no row.
/// `None` for no user. The caller writes each user's `session.revoke` record in the same commit.
///
/// # Errors
/// `ZN-A518` the framework's table names cannot be built; the database error of a statement that
/// cannot be rendered.
pub fn revoke_item(
    tenant: zn_sql::query::TenantId,
    users: &[i64],
    now: SystemTime,
) -> Result<Option<zn_sql::Fixed>, AuthError> {
    if users.is_empty() {
        return Ok(None);
    }
    let n = names()?;
    let now = time::micros(now);
    let bump = zn_sql::Fixed::bump(&zn_sql::query::Bump {
        tenant,
        from: TableRef {
            table: n.credential.clone(),
            alias: n.c.clone(),
        },
        column: n.auth_epoch.clone(),
        floor: now,
        set: vec![(n.updated_at.clone(), ts(now))],
        key: n.user.clone(),
        keys: users.to_vec(),
    })
    .map_err(|e| AuthError::Database(zn_sql::DbError::Render(e)))?;
    Ok(Some(bump))
}

// ── Removing users | docs/decisions.md 2.2 "Removing users", #833 step 3 ──

/// Deletes the credentials of `users` inside `tx`, with their sessions and failure rows (they
/// cascade), and answers the users whose credential went: a user without one is left out. One
/// statement whatever the number of users (`zn_sql::query::DeleteKeyed`), none for no user. The
/// caller writes `principals_changed` after its commit, as for any principal write.
///
/// # Errors
/// `ZN-A512` carrying `ZN-S334` for more users than the pool's lock cap (`ZN_LOCK_CAP`), refused
/// before anything is sent and never cut (a caller with more users hands them to a job); `ZN-A518`
/// the framework's table names cannot be built; `ZN-A512` for the database's errors.
pub async fn remove_users(tx: &Tx, users: &[i64]) -> Result<Vec<i64>, AuthError> {
    if users.is_empty() {
        return Ok(Vec::new());
    }
    let n = names()?;
    Ok(tx
        .delete_keyed(&zn_sql::query::DeleteKeyed {
            tenant: tx.tenant(),
            from: TableRef {
                table: n.credential.clone(),
                alias: n.c.clone(),
            },
            key: n.user.clone(),
            keys: users.to_vec(),
        })
        .await?)
}
