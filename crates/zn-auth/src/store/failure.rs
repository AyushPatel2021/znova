//! Failed sign-ins: the lock per `(login, client network)` and the per-login backstop.
//!
//! - **Per network** (`zn_login_failure`): `threshold` failures from one /32 or /64 within `window`
//!   lock the login for that network for `window`. The count restarts once the window or the lock has
//!   passed, so one attempt every window can never keep anyone locked, and an attacker's network being
//!   locked leaves the user's own network alone.
//! - **Backstop** (`zn_credential.failed_count`, `failed_since`, `locked_until`): failures from every
//!   network within `backstop_window`. From `backstop` on, each failure locks for 1 s, 2 s, 4 s, ...
//!   up to `backoff_max`: a distributed attack slows down, but no lock is ever permanent.
//!
//! Attempts while locked are refused without verifying or counting. Both counters are updated with
//! compare-and-swap, so concurrent failures are all counted.

use zn_sql::Db;
use zn_sql::query::{Cond, Insert, Select, TableRef, TenantId, Update, Value};

use super::{
    Credential, col, credential_by_login, eq, finish, instant, int, is_foreign_key_violation,
    is_unique_violation, ts, update_credential,
};
use crate::error::AuthError;
use crate::schema::Names;
use crate::time::Micros;

/// The first backoff of the backstop.
const BACKOFF_BASE: Micros = 1_000_000;

/// The lockout settings, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Throttle {
    pub threshold: i64,
    pub window: Micros,
    pub backstop: i64,
    pub backstop_window: Micros,
    pub backoff_max: Micros,
}

/// One failed sign-in to count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Failure<'a> {
    pub tenant: TenantId,
    pub prefix: &'a str,
    pub now: Micros,
    pub throttle: Throttle,
}

/// The failure row of one login and client network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NetworkFailures {
    pub id: i64,
    pub failed_count: i64,
    pub window_start: Micros,
    pub locked_until: Option<Micros>,
}

fn failures(n: &Names) -> TableRef {
    TableRef {
        table: n.login_failure.clone(),
        alias: n.f.clone(),
    }
}

fn key(n: &Names, user: i64, prefix: &str) -> Vec<Cond> {
    vec![
        eq(&n.f, &n.user, Value::Int(user)),
        eq(&n.f, &n.prefix, Value::Text(prefix.to_owned())),
    ]
}

/// The failure row of `user` for `prefix`, if any.
pub(crate) async fn network_failures(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    user: i64,
    prefix: &str,
) -> Result<Option<NetworkFailures>, AuthError> {
    let rows = db
        .select(&Select {
            tenant,
            from: failures(n),
            columns: [&n.id, &n.failed_count, &n.window_start, &n.locked_until]
                .into_iter()
                .map(|column| col(&n.f, column))
                .collect(),
            filter: Cond::And(key(n, user, prefix)),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(NetworkFailures {
        id: int(row, 0, "zn_login_failure.id")?,
        failed_count: int(row, 1, "zn_login_failure.failed_count")?,
        window_start: instant(row, 2, "zn_login_failure.window_start")?
            .ok_or(AuthError::Corrupt("zn_login_failure.window_start"))?,
        locked_until: instant(row, 3, "zn_login_failure.locked_until")?,
    }))
}

/// `true` while the backstop or the network lock is running.
pub(crate) fn locked(cred: &Credential, network: Option<&NetworkFailures>, now: Micros) -> bool {
    let running = |t: Option<Micros>| t.is_some_and(|t| t > now);
    running(cred.locked_until) || running(network.and_then(|f| f.locked_until))
}

/// `(failed_count, window_start, locked_until)` after one more failure from this network.
pub(crate) fn next_network(
    current: Option<&NetworkFailures>,
    now: Micros,
    t: Throttle,
) -> (i64, Micros, Option<Micros>) {
    let (count, start) = match current {
        Some(f)
            if f.window_start.saturating_add(t.window) > now
                && f.locked_until.is_none_or(|l| l > now) =>
        {
            (f.failed_count.saturating_add(1), f.window_start)
        }
        _ => (1, now),
    };
    let lock = (count >= t.threshold).then(|| now.saturating_add(t.window));
    (count, start, lock)
}

/// `(failed_count, failed_since, locked_until)` of the backstop after one more failure.
pub(crate) fn next_backstop(
    cred: &Credential,
    now: Micros,
    t: Throttle,
) -> (i64, Micros, Option<Micros>) {
    let (count, since) = match cred.failed_since {
        Some(since) if since.saturating_add(t.backstop_window) > now => {
            (cred.failed_count.saturating_add(1), since)
        }
        _ => (1, now),
    };
    let lock = (count >= t.backstop).then(|| {
        let doublings = u32::try_from(count - t.backstop)
            .unwrap_or(u32::MAX)
            .min(40);
        let backoff = BACKOFF_BASE
            .saturating_mul(1_i64 << doublings)
            .min(t.backoff_max);
        now.saturating_add(backoff)
    });
    (count, since, lock)
}

/// Counts one failed sign-in of `cred` from `prefix` against both counters, each compare-and-swap
/// given up after `tries` rounds ([`super::CAS_TRIES`] outside tests).
pub(crate) async fn record_failure(
    db: &Db,
    n: &Names,
    cred: &Credential,
    failure: Failure<'_>,
    tries: usize,
) -> Result<(), AuthError> {
    record_network(db, n, cred.user, failure, tries).await?;
    record_backstop(db, n, cred, failure, tries).await
}

/// The per-network counter: insert the first failure, compare-and-swap the next ones.
pub(crate) async fn record_network(
    db: &Db,
    n: &Names,
    user: i64,
    failure: Failure<'_>,
    tries: usize,
) -> Result<(), AuthError> {
    let Failure {
        tenant,
        prefix,
        now,
        throttle: t,
    } = failure;
    for _ in 0..tries {
        let current = network_failures(db, n, tenant, user, prefix).await?;
        if current.is_some_and(|f| f.locked_until.is_some_and(|l| l > now)) {
            return Ok(());
        }
        let (count, start, lock) = next_network(current.as_ref(), now, t);
        let tx = db.begin(tenant).await?;
        let Some(f) = current else {
            let inserted = tx
                .insert(&Insert {
                    tenant,
                    table: n.login_failure.clone(),
                    alias: n.login_failure.clone(),
                    columns: vec![
                        n.user.clone(),
                        n.prefix.clone(),
                        n.failed_count.clone(),
                        n.window_start.clone(),
                        n.locked_until.clone(),
                    ],
                    computed: Vec::new(),
                    rows: vec![vec![
                        Some(Value::Int(user)),
                        Some(Value::Text(prefix.to_owned())),
                        Some(Value::Int(count)),
                        Some(ts(start)),
                        lock.map(ts),
                    ]],
                    returning: vec![],
                    money: Vec::new(),
                })
                .await;
            match finish(tx, inserted).await {
                Ok(_) => return Ok(()),
                // A concurrent first failure inserted the row: count against it.
                Err(e) if is_unique_violation(&e) => continue,
                // The credential was deleted meanwhile: nothing left to count against.
                Err(e) if is_foreign_key_violation(&e) => return Ok(()),
                Err(e) => return Err(e),
            }
        };
        let mut filter = key(n, user, prefix);
        filter.push(eq(&n.f, &n.failed_count, Value::Int(f.failed_count)));
        filter.push(eq(&n.f, &n.window_start, ts(f.window_start)));
        let changed = tx
            .update(&Update {
                tenant,
                from: failures(n),
                columns: vec![
                    n.failed_count.clone(),
                    n.window_start.clone(),
                    n.locked_until.clone(),
                ],
                computed: Vec::new(),
                rows: vec![(
                    f.id,
                    vec![Some(Value::Int(count)), Some(ts(start)), lock.map(ts)],
                )],
                filter: Cond::And(filter),
                old: Vec::new(),
                money: Vec::new(),
            })
            .await;
        if finish(tx, changed).await? == 1 {
            return Ok(());
        }
    }
    Err(AuthError::Contention)
}

/// The backstop counter on the credential, by compare-and-swap on `failed_count`.
pub(crate) async fn record_backstop(
    db: &Db,
    n: &Names,
    cred: &Credential,
    failure: Failure<'_>,
    tries: usize,
) -> Result<(), AuthError> {
    let Failure {
        tenant,
        now,
        throttle: t,
        ..
    } = failure;
    let mut current = cred.clone();
    for _ in 0..tries {
        if current.locked_until.is_some_and(|l| l > now) {
            return Ok(());
        }
        let (count, since, lock) = next_backstop(&current, now, t);
        let changed = update_credential(
            db,
            n,
            tenant,
            current.id,
            vec![
                (n.failed_count.clone(), Some(Value::Int(count))),
                (n.failed_since.clone(), Some(ts(since))),
                (n.locked_until.clone(), lock.map(ts)),
                (n.updated_at.clone(), Some(ts(now))),
            ],
            Cond::And(vec![
                eq(&n.c, &n.login, Value::Text(current.login.clone())),
                eq(&n.c, &n.failed_count, Value::Int(current.failed_count)),
            ]),
        )
        .await?;
        if changed == 1 {
            return Ok(());
        }
        match credential_by_login(db, n, tenant, &current.login).await? {
            Some(fresh) if fresh.id == current.id => current = fresh,
            // Deleted or replaced meanwhile: nothing left to count against.
            _ => return Ok(()),
        }
    }
    Err(AuthError::Contention)
}
