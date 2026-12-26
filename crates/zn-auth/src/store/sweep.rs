//! What sessions and failed sign-ins leave behind, swept by the hourly framework job (docs/decisions.md
//! 2.3): sessions past their absolute expiry or idle limit, or whose epoch no longer matches their
//! credential's (a password change or `revoke_sessions` ended them), and failure rows whose window and
//! lock have both passed. Nothing swept could still sign anyone in or lock anyone out. Each call
//! deletes one page of at most `page` rows (selected, then deleted by id): the job that calls it
//! enqueues a follow-up while a page comes back full (`zn_jobs::Swept`), so a backlog never becomes
//! one long transaction.

use std::time::SystemTime;

use zn_sql::query::{CmpOp, Col, Cond, Delete, Exists, Select, TableRef, Value};
use zn_sql::{DbError, Ident, Tx};

use super::{cmp, col, credentials, ts};
use crate::config::AuthConfig;
use crate::error::AuthError;
use crate::schema::Names;
use crate::time::{micros, span};

/// What one page did: the rows deleted, and whether it read as many rows as it may, so more may be
/// left (a row read and then changed by another transaction is not deleted, so the two differ).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweptPage {
    /// Rows deleted.
    pub deleted: u64,
    /// Whether the page was full.
    pub full: bool,
}

/// Deletes one page, at most `page`, of the tenant's dead sessions in `tx` as of `now`.
///
/// # Errors
/// The database errors of the statements (`ZN-A` wrapping `ZN-S`).
pub async fn sweep_sessions(
    tx: &Tx,
    config: &AuthConfig,
    now: SystemTime,
    page: u32,
) -> Result<SweptPage, AuthError> {
    let n = Names::new().map_err(|_| AuthError::Config("table names"))?;
    let now = micros(now);
    let sessions = TableRef {
        table: n.session.clone(),
        alias: n.s.clone(),
    };
    let current = Exists {
        from: credentials(&n),
        join: vec![
            (col(&n.c, &n.user), col(&n.s, &n.user)),
            (col(&n.c, &n.auth_epoch), col(&n.s, &n.auth_epoch)),
        ],
        filter: Cond::True,
    };
    let dead = Cond::Or(vec![
        cmp(&n.s, &n.expires_at, CmpOp::Lt, ts(now)),
        cmp(
            &n.s,
            &n.last_seen,
            CmpOp::Lt,
            ts(now.saturating_sub(span(config.session_idle))),
        ),
        Cond::Not(Box::new(Cond::Exists(Box::new(current)))),
    ]);
    Ok(delete_page(tx, &sessions, &n.id, &dead, page).await?)
}

/// Deletes one page, at most `page`, of the tenant's spent failure rows in `tx` as of `now`.
///
/// # Errors
/// The database errors of the statements (`ZN-A` wrapping `ZN-S`).
pub async fn sweep_failures(
    tx: &Tx,
    config: &AuthConfig,
    now: SystemTime,
    page: u32,
) -> Result<SweptPage, AuthError> {
    let n = Names::new().map_err(|_| AuthError::Config("table names"))?;
    let now = micros(now);
    let failures = TableRef {
        table: n.login_failure.clone(),
        alias: n.f.clone(),
    };
    let spent = Cond::And(vec![
        cmp(
            &n.f,
            &n.window_start,
            CmpOp::Lt,
            ts(now.saturating_sub(span(config.lockout_window))),
        ),
        Cond::Or(vec![
            Cond::IsNull {
                col: col(&n.f, &n.locked_until),
                negated: false,
            },
            cmp(&n.f, &n.locked_until, CmpOp::Lt, ts(now)),
        ]),
    ]);
    Ok(delete_page(tx, &failures, &n.id, &spent, page).await?)
}

/// Deletes at most `page` rows of `from` matching `filter`: one statement selects their ids, and a
/// second, only when there are any, deletes them (the filter again, so a row that changed in between
/// stays). Full when the select read `page` rows.
async fn delete_page(
    tx: &Tx,
    from: &TableRef,
    id: &Ident,
    filter: &Cond,
    page: u32,
) -> Result<SweptPage, DbError> {
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: from.clone(),
            columns: vec![Col {
                alias: from.alias.clone(),
                column: id.clone(),
            }],
            filter: filter.clone(),
            order: vec![],
            limit: Some(page),
            offset: None,
        })
        .await?;
    let ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    let full = rows.len() >= usize::try_from(page).unwrap_or(usize::MAX);
    if ids.is_empty() {
        return Ok(SweptPage { deleted: 0, full });
    }
    let deleted = tx
        .delete(&Delete {
            tenant: tx.tenant(),
            from: from.clone(),
            ids,
            filter: filter.clone(),
        })
        .await?;
    Ok(SweptPage { deleted, full })
}
