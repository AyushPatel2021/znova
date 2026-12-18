//! Tenants held after their data could not be moved (`docs/decisions.md` 5 "Shipped data" and
//! "Recompute pages"): a run records a tenant whose shipped records break a logic constraint
//! (`ZN-M089`) or that the database refuses (`ZN-M090`), whose recompute page of one row still
//! runs past the logic deadline or out of its memory limit (`ZN-M130`), or whose recomputed values
//! the database refuses (`ZN-M160`), in `zn_tenant_hold` (see
//! [`crate::schema`]) and carries on with the other tenants; the server refuses the held tenant's
//! requests until a later run moves it to the target, which deletes the row.
//!
//! An operator may release a hold ([`crate::Executor::release_hold`], `zn tenant release`;
//! decisions 5 "Releasing a hold"): the row stays, so every channel still refuses the tenant, but
//! it is marked released, so it no longer holds back the contract (`ZN-M091`) and a new target can
//! reach the tenant; the release writes an audit row (`zn_tenant_hold_release`) in the same
//! transaction. Every statement comes from the `zn-sql` query model, in a transaction for the one
//! tenant (row-level security scopes it), but the listing of the held tenants ([`held`]), which
//! goes through the reviewed cross-tenant listing `zn_held_tenants` (tenant ids only;
//! docs/decisions.md 7.1 "Held tenants listed across tenants").

use zn_sql::query::{
    CmpOp, Col, Cond, Delete, Dir, Insert, OrderBy, Select, TableRef, TenantId, Update, Value,
};
use zn_sql::{Db, Tx};

use crate::error::InstallError;
use crate::schema::{HoldNames, ReleaseNames};

/// A held tenant: the code and text of the install error that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub tenant: TenantId,
    pub code: String,
    pub message: String,
}

/// Whether `e`, failing one tenant's data steps, holds only that tenant: its shipped data or its
/// recomputed values meet the tenant's own records, or one of its rows alone takes a compute past
/// the logic deadline (a page of more rows is halved first, never held). Every other error stops
/// the run.
#[must_use]
pub fn holds(e: &InstallError) -> bool {
    matches!(
        e,
        InstallError::DataBroken { .. }
            | InstallError::DataRefused { .. }
            | InstallError::ComputeRefused(_)
    ) || matches!(e, InstallError::PageLimit(page) if page.rows <= 1)
}

fn names() -> Result<HoldNames, InstallError> {
    HoldNames::new().map_err(|e| InstallError::Record(e.to_string()))
}

fn from(n: &HoldNames) -> TableRef {
    TableRef {
        table: n.table.clone(),
        alias: n.h.clone(),
    }
}

fn col(n: &HoldNames, column: &zn_sql::Ident) -> Col {
    Col {
        alias: n.h.clone(),
        column: column.clone(),
    }
}

/// A tenant's hold row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: i64,
    code: String,
    message: String,
    held_at: String,
    /// When an operator released it; `None` while it holds back the contract.
    released_at: Option<String>,
}

/// The transaction's tenant's hold row; with `lock`, locked until the transaction ends (`FOR NO
/// KEY UPDATE`), so a release decides on the row it then writes.
async fn read(tx: &Tx, n: &HoldNames, lock: bool) -> Result<Option<Row>, InstallError> {
    let q = Select {
        tenant: tx.tenant(),
        from: from(n),
        columns: vec![
            col(n, &n.id),
            col(n, &n.code),
            col(n, &n.message),
            col(n, &n.held_at),
            col(n, &n.released_at),
        ],
        filter: Cond::Cmp {
            col: col(n, &n.tenant),
            op: CmpOp::Eq,
            value: Value::Int(tx.tenant().0),
        },
        order: vec![],
        limit: Some(1),
        offset: None,
    };
    let read = if lock {
        tx.select_for_update(&q).await
    } else {
        tx.select(&q).await
    };
    let rows = read.map_err(InstallError::db("reading the tenant's hold"))?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    match row.as_slice() {
        [
            Some(Value::Int(id)),
            Some(Value::Text(code)),
            Some(Value::Text(message)),
            Some(Value::Timestamp(held_at)),
            released_at,
        ] => Ok(Some(Row {
            id: *id,
            code: code.clone(),
            message: message.clone(),
            held_at: held_at.clone(),
            released_at: match released_at {
                Some(Value::Timestamp(at)) => Some(at.clone()),
                None => None,
                Some(_) => return Err(unknown_row()),
            },
        })),
        _ => Err(unknown_row()),
    }
}

fn unknown_row() -> InstallError {
    InstallError::Record("a zn_tenant_hold row this crate did not write".into())
}

/// Holds `tenant` for `error`, replacing an earlier hold.
///
/// # Errors
/// `ZN-M080` for a database error.
pub(crate) async fn hold(
    db: &Db,
    tenant: TenantId,
    error: &InstallError,
) -> Result<Hold, InstallError> {
    let n = names()?;
    let step = format!("holding tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let (code, message) = (error.code().to_owned(), error.to_string());
    let values = vec![
        Some(Value::Text(code.clone())),
        Some(Value::Text(message.clone())),
    ];
    if let Some(Row { id, .. }) = read(&tx, &n, false).await? {
        // A hold again: a new cause, so an operator's earlier release no longer applies.
        let mut values = values;
        values.push(Some(Value::Timestamp(crate::record::now()?)));
        values.push(None);
        tx.update(&Update {
            tenant,
            from: from(&n),
            columns: vec![
                n.code.clone(),
                n.message.clone(),
                n.held_at.clone(),
                n.released_at.clone(),
            ],
            computed: Vec::new(),
            rows: vec![(id, values)],
            filter: Cond::True,
        })
        .await
        .map_err(InstallError::db(&step))?;
    } else {
        tx.insert(&Insert {
            tenant,
            table: n.table.clone(),
            alias: n.table.clone(),
            columns: vec![n.code.clone(), n.message.clone()],
            computed: Vec::new(),
            rows: vec![values],
            returning: vec![],
        })
        .await
        .map_err(InstallError::db(&step))?;
    }
    tx.commit().await.map_err(InstallError::db(&step))?;
    Ok(Hold {
        tenant,
        code,
        message,
    })
}

/// Releases `tenant`'s hold, if it has one; returns whether it had. In the same transaction its job
/// schedules that missed a firing while it was held become due now, so the worker runs each once
/// (docs/decisions.md 2.3).
///
/// # Errors
/// `ZN-M080` for a database error.
pub(crate) async fn release(db: &Db, tenant: TenantId) -> Result<bool, InstallError> {
    let n = names()?;
    let step = format!("releasing the hold of tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let Some(Row { id, .. }) = read(&tx, &n, false).await? else {
        tx.rollback().await.map_err(InstallError::db(&step))?;
        return Ok(false);
    };
    tx.delete(&Delete {
        tenant,
        from: from(&n),
        ids: vec![id],
        filter: Cond::True,
    })
    .await
    .map_err(InstallError::db(&step))?;
    zn_sql::queue::wake_missed(&tx)
        .await
        .map_err(InstallError::db(&step))?;
    tx.commit().await.map_err(InstallError::db(&step))?;
    Ok(true)
}

/// The holds among `tenants`, in their order; released ones too, since a released tenant is still
/// refused until a run moves it.
///
/// Round trips (CLAUDE.md rule 17; docs/decisions.md 5 "Holds read once for every tenant"): none
/// for no tenant; one statement for each page of [`zn_sql::across::MAX_HELD_LIMIT`] held tenants of
/// the whole database (one while fewer are held), whatever the number of `tenants`; then three
/// (`BEGIN`, the read, `ROLLBACK`) for each of `tenants` that is held, to read its code and
/// message as that tenant. Needs `sql-0004-held-tenants` applied (the server's migration lists).
///
/// # Errors
/// `ZN-M080` for a database error (`42883` before `sql-0004-held-tenants` is applied), `ZN-M079`
/// for a row this crate did not write.
pub async fn held(db: &Db, tenants: &[TenantId]) -> Result<Vec<Hold>, InstallError> {
    Ok(holds_among(db, tenants)
        .await?
        .into_iter()
        .map(|(hold, _)| hold)
        .collect())
}

/// [`held`], each hold with whether an operator released it.
pub(crate) async fn holds_among(
    db: &Db,
    tenants: &[TenantId],
) -> Result<Vec<(Hold, bool)>, InstallError> {
    if tenants.is_empty() {
        return Ok(Vec::new());
    }
    let listed = listed_among(db, tenants).await?;
    let n = names()?;
    let mut found = Vec::new();
    for &tenant in tenants.iter().filter(|t| listed.contains(t)) {
        let step = "reading the tenant's hold";
        let tx = db.begin(tenant).await.map_err(InstallError::db(step))?;
        let row = read(&tx, &n, false).await?;
        tx.rollback().await.map_err(InstallError::db(step))?;
        if let Some(row) = row {
            found.push((
                Hold {
                    tenant,
                    code: row.code,
                    message: row.message,
                },
                row.released_at.is_some(),
            ));
        }
    }
    Ok(found)
}

// ── operator release (decisions 5 "Releasing a hold") ──

/// The most characters the reason and the operator of a hold release take (`ZN-M133`). Not an
/// operator setting: both are written by the operator on the command line for a human reader of
/// the audit record, so this only keeps a pasted log out of it.
pub const RELEASE_TEXT_MAX: usize = 2000;

/// Who releases a hold and why (`zn tenant release`): both trimmed, 1 to [`RELEASE_TEXT_MAX`]
/// characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    by: String,
    reason: String,
}

impl Release {
    /// # Errors
    /// `ZN-M133` for an empty or too long `by` or `reason`.
    pub fn new(by: &str, reason: &str) -> Result<Self, InstallError> {
        let text = |what: &'static str, given: &str| {
            let given = given.trim();
            let chars = given.chars().count();
            if chars == 0 || chars > RELEASE_TEXT_MAX {
                return Err(InstallError::ReleaseText { what, chars });
            }
            Ok(given.to_owned())
        };
        Ok(Self {
            by: text("operator", by)?,
            reason: text("reason", reason)?,
        })
    }

    #[must_use]
    pub fn by(&self) -> &str {
        &self.by
    }

    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// A hold an operator released: the hold as it was, when it was recorded, and the id of the audit
/// record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    pub hold: Hold,
    pub held_at: String,
    /// The database's time of the release.
    pub released_at: String,
    /// The database role the release logged in as (`session_user`).
    pub released_as: String,
    /// The `zn_tenant_hold_release` row.
    pub record: i64,
}

/// Releases `tenant`'s hold for `release`, in one transaction as the application role: the hold row
/// read and locked, the audit row written, and the hold marked released at the audit row's time (5
/// statements, decisions 5 "Releasing a hold"). The caller holds the migration lock.
///
/// # Errors
/// `ZN-M132` for a tenant not held or already released, `ZN-M080` for a database error,
/// `ZN-M079` for a row this crate did not write.
pub(crate) async fn release_by_operator(
    db: &Db,
    tenant: TenantId,
    release: &Release,
) -> Result<Released, InstallError> {
    let n = names()?;
    let a = ReleaseNames::new().map_err(|e| InstallError::Record(e.to_string()))?;
    let step = format!("releasing the hold of tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let row = match read(&tx, &n, true).await? {
        Some(row) if row.released_at.is_none() => row,
        found => {
            let released = match found.and_then(|row| row.released_at) {
                Some(at) => Some((last_release_by(&tx, &a).await?, at)),
                None => None,
            };
            tx.rollback().await.map_err(InstallError::db(&step))?;
            return Err(InstallError::NotHeld {
                tenant: tenant.0,
                released,
            });
        }
    };
    // The audit row first: its `released_at` (the database's `now()`) and `released_as`
    // (`session_user`) are its defaults, read back with its id, and the hold is marked with the same
    // time.
    let inserted = tx
        .insert(&Insert {
            tenant,
            table: a.table.clone(),
            alias: a.table.clone(),
            columns: vec![
                a.code.clone(),
                a.message.clone(),
                a.held_at.clone(),
                a.reason.clone(),
                a.released_by.clone(),
            ],
            computed: Vec::new(),
            rows: vec![vec![
                Some(Value::Text(row.code.clone())),
                Some(Value::Text(row.message.clone())),
                Some(Value::Timestamp(row.held_at.clone())),
                Some(Value::Text(release.reason.clone())),
                Some(Value::Text(release.by.clone())),
            ]],
            returning: vec![a.id.clone(), a.released_as.clone(), a.released_at.clone()],
        })
        .await
        .map_err(InstallError::db(&step))?;
    let Some((record, role, at)) = inserted.first().and_then(|r| match r.as_slice() {
        [
            Some(Value::Int(id)),
            Some(Value::Text(role)),
            Some(Value::Timestamp(at)),
        ] => Some((*id, role.clone(), at.clone())),
        _ => None,
    }) else {
        return Err(InstallError::Record(
            "the hold release's audit row came back without its id, role or time".into(),
        ));
    };
    tx.update(&Update {
        tenant,
        from: from(&n),
        columns: vec![n.released_at.clone()],
        computed: Vec::new(),
        rows: vec![(row.id, vec![Some(Value::Timestamp(at.clone()))])],
        filter: Cond::True,
    })
    .await
    .map_err(InstallError::db(&step))?;
    tx.commit().await.map_err(InstallError::db(&step))?;
    Ok(Released {
        hold: Hold {
            tenant,
            code: row.code,
            message: row.message,
        },
        held_at: row.held_at,
        released_at: at,
        released_as: role,
        record,
    })
}

/// Who released the transaction's tenant's last hold, from its newest audit row (the refusal of a
/// second release names them).
async fn last_release_by(tx: &Tx, a: &ReleaseNames) -> Result<String, InstallError> {
    let alias = a.table.clone();
    let c = |column: &zn_sql::Ident| Col {
        alias: alias.clone(),
        column: column.clone(),
    };
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: TableRef {
                table: a.table.clone(),
                alias: alias.clone(),
            },
            columns: vec![c(&a.released_by)],
            filter: Cond::Cmp {
                col: c(&a.tenant),
                op: CmpOp::Eq,
                value: Value::Int(tx.tenant().0),
            },
            order: vec![OrderBy {
                col: c(&a.id),
                dir: Dir::Desc,
                nulls_first: false,
            }],
            limit: Some(1),
            offset: None,
        })
        .await
        .map_err(InstallError::db("reading the last hold release"))?;
    Ok(match rows.first().and_then(|r| r.first()) {
        Some(Some(Value::Text(by))) => by.clone(),
        _ => "an unrecorded operator".to_owned(),
    })
}

// ── held tenants listed once (decisions 5 "Holds read once for every tenant") ──

/// Which of `tenants` are held, from the listing of every held tenant (`zn_held_tenants`, tenant
/// ids only) in keyset pages of [`zn_sql::across::MAX_HELD_LIMIT`]: one statement while fewer are
/// held, one more per full page. Only the held ones among `tenants` are kept, so the memory follows
/// `tenants`, never the number of holds.
async fn listed_among(
    db: &Db,
    tenants: &[TenantId],
) -> Result<std::collections::HashSet<TenantId>, InstallError> {
    const PAGE: u32 = zn_sql::across::MAX_HELD_LIMIT;
    let wanted: std::collections::HashSet<TenantId> = tenants.iter().copied().collect();
    let mut found = std::collections::HashSet::new();
    let mut after = None;
    loop {
        let page = db
            .held_tenants(after, PAGE)
            .await
            .map_err(InstallError::db("listing the held tenants"))?;
        let full = page.len() >= PAGE as usize;
        after = page.last().copied();
        found.extend(page.into_iter().filter(|t| wanted.contains(t)));
        if !full {
            return Ok(found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shipped_data_that_meets_the_tenants_records_or_one_row_past_the_deadline_holds() {
        let broken = InstallError::DataBroken {
            module: "atlas".into(),
            broken: vec![],
        };
        let refused = InstallError::DataRefused {
            model: "atlas:currency".into(),
            keys: vec![],
            error: zn_sql::DbError::Connect("x".into()),
        };
        let deadline = |rows| {
            InstallError::PageLimit(Box::new(crate::error::PastLimit {
                model: "atlas:currency".into(),
                module: "atlas".into(),
                function: "rate".into(),
                rows,
                first: 1,
                last: i64::from(rows),
                error: zn_runtime::LogicError::new(zn_runtime::LogicCode::Timeout, "x"),
            }))
        };
        let computed = InstallError::ComputeRefused(Box::new(crate::error::Refused {
            model: "atlas:currency".into(),
            rows: None,
            error: zn_sql::DbError::Connect("x".into()),
        }));
        assert!(holds(&broken));
        assert!(holds(&refused));
        assert!(
            holds(&computed),
            "recomputed values the database refuses hold"
        );
        assert!(holds(&deadline(1)), "one row past the deadline holds");
        assert!(
            !holds(&deadline(2)),
            "a page of more rows is halved, never held"
        );
        assert!(
            !holds(&InstallError::Data(vec![])),
            "checked before any tenant"
        );
        assert!(!holds(&InstallError::Record("x".into())));
        assert!(!holds(&InstallError::Db {
            step: "s".into(),
            error: zn_sql::DbError::Connect("x".into()),
        }));
    }

    #[test]
    fn a_release_needs_an_operator_and_a_reason_of_1_to_the_most_characters() {
        let at_most = "é".repeat(RELEASE_TEXT_MAX);
        let ok = Release::new("  ops on host  ", &at_most);
        assert_eq!(
            ok.as_ref().map(|r| (r.by(), r.reason().chars().count())),
            Ok(("ops on host", RELEASE_TEXT_MAX)),
            "trimmed, counted in characters, the most accepted"
        );
        let code = |r: Result<Release, InstallError>| r.err().map(|e| (e.code(), e.to_string()));
        let over = format!("{at_most}x");
        assert_eq!(
            code(Release::new("ops", &over)),
            Some((
                "ZN-M133",
                format!(
                    "ZN-M133: the reason of a hold release has {} characters: give 1 to \
                     {RELEASE_TEXT_MAX}",
                    RELEASE_TEXT_MAX + 1
                )
            ))
        );
        assert_eq!(
            code(Release::new("ops", " \t ")),
            Some((
                "ZN-M133",
                format!(
                    "ZN-M133: the reason of a hold release has 0 characters: give 1 to \
                     {RELEASE_TEXT_MAX}"
                )
            ))
        );
        assert_eq!(
            code(Release::new("", "fixed by the next release")).map(|(c, _)| c),
            Some("ZN-M133"),
            "an operator too"
        );
        assert!(Release::new(&over, "r").is_err());
    }
}
