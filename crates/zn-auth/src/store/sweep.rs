//! What sessions and failed sign-ins leave behind, swept by the hourly framework job (docs/decisions.md
//! 2.3): sessions past their absolute expiry or idle limit, or whose epoch no longer matches their
//! credential's (a password change or `revoke_sessions` ended them), and failure rows whose window and
//! lock have both passed. Nothing swept could still sign anyone in or lock anyone out.

use std::time::SystemTime;

use zn_sql::query::{CmpOp, Col, Cond, Delete, Exists, Select, TableRef, Value};
use zn_sql::{DbError, Ident, Tx};

use super::{cmp, col, credentials, ts};
use crate::config::AuthConfig;
use crate::error::AuthError;
use crate::schema::Names;
use crate::time::{micros, span};

/// Rows deleted per statement.
pub const SWEEP_PAGE: u32 = 1000;

/// How many rows a sweep deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Swept {
    pub sessions: u64,
    pub failures: u64,
}

/// Deletes the tenant's dead sessions and spent failure rows in `tx`, a page at a time, as of `now`.
///
/// # Errors
/// The database errors of the statements (`ZN-A` wrapping `ZN-S`).
pub async fn sweep(tx: &Tx, config: &AuthConfig, now: SystemTime) -> Result<Swept, AuthError> {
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
    Ok(Swept {
        sessions: delete_pages(tx, &sessions, &n.id, &dead).await?,
        failures: delete_pages(tx, &failures, &n.id, &spent).await?,
    })
}

/// Deletes the rows of `from` matching `filter`, [`SWEEP_PAGE`] at a time; how many.
async fn delete_pages(tx: &Tx, from: &TableRef, id: &Ident, filter: &Cond) -> Result<u64, DbError> {
    let mut total = 0;
    loop {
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
                limit: Some(SWEEP_PAGE),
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
        if ids.is_empty() {
            return Ok(total);
        }
        let full = ids.len() >= usize::try_from(SWEEP_PAGE).unwrap_or(usize::MAX);
        let deleted = tx
            .delete(&Delete {
                tenant: tx.tenant(),
                from: from.clone(),
                ids,
                filter: filter.clone(),
            })
            .await?;
        total += deleted;
        if !full || deleted == 0 {
            return Ok(total);
        }
    }
}
