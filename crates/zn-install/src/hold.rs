//! Tenants held after their data could not be moved (`docs/decisions.md` 5 "Shipped data" and
//! "Recompute pages"): a run records a tenant whose shipped records break a logic constraint
//! (`ZN-M089`) or that the database refuses (`ZN-M090`), whose recompute page of one row still
//! runs past the logic deadline or out of its memory limit (`ZN-M130`), or whose recomputed values
//! the database refuses or a total mixes currencies (`ZN-M160`), in `zn_tenant_hold` (see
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
    CmpOp, Col, Cond, Delete, Dir, Insert, OrderBy, RowLock, Select, TableRef, TenantId, Update,
    Value,
};
use zn_sql::{Db, End, Item, Tx, Wave};

use crate::error::{InstallError, RefusedBy};
use crate::schema::{HoldNames, ReleaseNames};

/// A held tenant: the code and text of the install error that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub tenant: TenantId,
    pub code: String,
    pub message: String,
}

/// The code of a hold for repeated numbers ([`InstallError::NumbersHeld`], docs/decisions.md 7.17
/// part 4): it never holds back the contract, since the tenant's data moves like any other's, and a
/// move keeps it until the release serving builds the numbered fields' unique indexes.
pub(crate) const NUMBERS: &str = "ZN-H819";

/// Whether `e`, failing one tenant's data steps, holds only that tenant: its shipped data or its
/// recomputed values meet the tenant's own records (a new total over two currencies too), or one of
/// its rows alone takes a compute past the logic deadline (a page of more rows is halved first,
/// never held). Every other error stops the run.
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
    let q = row_select(n, tx.tenant());
    let read = if lock {
        tx.select_for_update(&q, RowLock::NoKeyUpdate).await
    } else {
        tx.select(&q).await
    };
    let rows = read.map_err(InstallError::db("reading the tenant's hold"))?;
    decode(rows.into_iter().next())
}

/// A hold row as [`row_select`] reads it, if there is one.
fn decode(row: Option<zn_sql::Row>) -> Result<Option<Row>, InstallError> {
    let Some(row) = row else {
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

/// Holds `tenant` for `error`, replacing an earlier hold. For a total over two currencies the
/// tenant's recompute progress goes in the same transaction: the passes that ended before it may
/// have kept older totals over the same rows, and once those are corrected the next run must read
/// them again ([`crate::record::clear_recomputes`]).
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
            old: Vec::new(),
            money: Vec::new(),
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
            money: Vec::new(),
        })
        .await
        .map_err(InstallError::db(&step))?;
    }
    if matches!(error, InstallError::ComputeRefused(r) if matches!(r.error, RefusedBy::Mixed(_))) {
        crate::record::clear_recomputes(&tx).await?;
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
/// (docs/decisions.md 2.3). It first waits for the tenant's running tick ([`zn_sql::queue::tick_wait`],
/// one statement, only when there is a hold; #994): a tick that read the hold commits its marks
/// before the wake reads them, and no tick starts until the hold is gone. One transaction, safe to
/// repeat: the walk runs it under [`crate::retrying::retrying`], as the role records.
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
    zn_sql::queue::tick_wait(&tx)
        .await
        .map_err(InstallError::db(&step))?;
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
/// the whole database (one while fewer are held), whatever the number of `tenants`; then one for
/// each of `tenants` that is held, which reads its code and message as that tenant and sets the
/// tenant itself ([`read_alone`], #698; a transaction of three round trips before). Needs
/// `sql-0004-held-tenants` applied (the server's migration lists).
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
        if let Some(row) = read_alone(db, &n, tenant).await? {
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
/// the audit record, so this only keeps a pasted log out of it, and the release's audit log record
/// fits the default `ZN_AUDIT_BODY_BYTES` whatever the characters
/// ([`zn_sql::audit::HOLD_RELEASE_TEXT_MAX`]).
pub const RELEASE_TEXT_MAX: usize = zn_sql::audit::HOLD_RELEASE_TEXT_MAX;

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
/// read and locked, the release row written, then the hold marked released at the release row's
/// time, the audit log record appended and the transaction committed in one wave (decisions 5
/// "Releasing a hold", 7.7 "What writes it": the record is pipelined last, one statement more and
/// one round trip fewer than before). The caller holds the migration lock.
///
/// # Errors
/// `ZN-M132` for a tenant not held or already released, `ZN-M080` for a database error,
/// `ZN-M079` for a row this crate did not write, `ZN-A561` to `ZN-A564` when the audit record is
/// refused (the release rolls back with it).
pub(crate) async fn release_by_operator(
    db: &Db,
    tenant: TenantId,
    release: &Release,
    audit_body: zn_sql::audit::BodyLimit,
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
            money: Vec::new(),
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
    let record_of = zn_sql::audit::Body::hold_release(
        &release.by,
        &row.code,
        &row.held_at,
        &release.reason,
        &role,
    )
    .and_then(|body| zn_sql::audit::append(tenant, &body, audit_body));
    let append = match record_of {
        Ok(append) => append,
        Err(e) => {
            tx.rollback().await.map_err(InstallError::db(&step))?;
            return Err(InstallError::Audit(e));
        }
    };
    let mut wave = Wave::new();
    wave.push(Item::Update(mark_released(&n, tenant, row.id, &at)));
    let appended = wave.push(Item::Fixed(append));
    let answers =
        tx.finish(wave, End::Commit).await.map_err(|e| {
            match zn_sql::audit::body_error(&e.error) {
                Some(audit) => InstallError::Audit(audit),
                None => InstallError::db(&step)(e.error),
            }
        })?;
    zn_sql::audit::appended(answers.get(appended)).map_err(InstallError::Audit)?;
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
/// ids only) through zn-sql's one pager ([`Db::held_pages`], pages of
/// [`zn_sql::across::MAX_HELD_LIMIT`]): one statement while fewer are held, and no page past the
/// highest of `tenants`. Only the held ones among `tenants` are kept, so the memory follows
/// `tenants`, never the number of holds.
async fn listed_among(
    db: &Db,
    tenants: &[TenantId],
) -> Result<std::collections::HashSet<TenantId>, InstallError> {
    let wanted: std::collections::HashSet<TenantId> = tenants.iter().copied().collect();
    let highest = tenants.iter().copied().max_by_key(|t| t.0);
    let held = db
        .held_pages(highest, zn_sql::across::MAX_HELD_LIMIT, |t| wanted.contains(&t))
        .await
        .map_err(InstallError::db(
            "listing the held tenants (zn_held_tenants, from sql-0004-held-tenants: run zn migrate)",
        ))?;
    Ok(held.into_iter().collect())
}

/// The update marking hold `id` released at `at` ([`release_by_operator`]'s wave).
fn mark_released(n: &HoldNames, tenant: TenantId, id: i64, at: &str) -> Update {
    Update {
        tenant,
        from: from(n),
        columns: vec![n.released_at.clone()],
        computed: Vec::new(),
        rows: vec![(id, vec![Some(Value::Timestamp(at.to_owned()))])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    }
}

// ── holds for repeated numbers | docs/decisions.md 7.17 part 4 ──

/// What [`hold_numbers`] did with a tenant whose numbers repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NumbersHold {
    /// Held for them now: no hold before, an earlier one for repeated numbers with another text,
    /// or one an operator released.
    Held(Hold),
    /// Already held for them with the same text: nothing written.
    Same(Hold),
    /// Held for another reason and not released: that hold is kept, since it still holds back
    /// the contract until the tenant's data steps finish (decisions 5 "A hold holds back the
    /// contract"); the walk holds it for its numbers once they have.
    Kept(Hold),
}

/// Holds `tenant` for its repeated numbers (`error`, [`InstallError::NumbersHeld`]), unless it is
/// held for another reason and not released, which keeps that hold, or already held with the same
/// text, which writes nothing. A read in one transaction of that tenant (`BEGIN`, the read,
/// `ROLLBACK`), then [`hold`] when it is held now. Runs under the migration lock, which every
/// writer of holds takes, so nothing changes the row between the two.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
pub(crate) async fn hold_numbers(
    db: &Db,
    tenant: TenantId,
    error: &InstallError,
) -> Result<NumbersHold, InstallError> {
    let n = names()?;
    let step = format!("reading the hold of tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let row = read(&tx, &n, false).await;
    tx.rollback().await.map_err(InstallError::db(&step))?;
    let (code, message) = (error.code(), error.to_string());
    match row? {
        Some(r) if r.released_at.is_none() && r.code != NUMBERS => Ok(NumbersHold::Kept(Hold {
            tenant,
            code: r.code,
            message: r.message,
        })),
        Some(r) if r.released_at.is_none() && r.code == code && r.message == message => {
            Ok(NumbersHold::Same(Hold {
                tenant,
                code: r.code,
                message: r.message,
            }))
        }
        _ => Ok(NumbersHold::Held(hold(db, tenant, error).await?)),
    }
}

/// The held tenants outside `known`, by id, in two sets: those held for repeated numbers
/// (`ZN-H819`, released or not), and those under an unreleased hold of any other code. Every held
/// tenant of the database is listed through the cross-tenant listing (tenant ids only, one
/// statement per page of [`zn_sql::across::MAX_HELD_LIMIT`]) and the hold of each one outside
/// `known` is read as that tenant in one statement that sets the tenant itself ([`read_alone`]),
/// so the cost follows the number of held tenants outside `known`, never the number of tenants.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
pub(crate) async fn held_beyond(db: &Db, known: &[TenantId]) -> Result<Beyond, InstallError> {
    let others = held_outside(db, known).await?;
    let n = names()?;
    let mut out = Beyond::default();
    for tenant in others {
        match read_alone(db, &n, tenant).await? {
            Some(r) if r.code == NUMBERS => out.numbers.push(tenant.0),
            Some(r) if r.released_at.is_none() => out.held.push(tenant.0),
            _ => {}
        }
    }
    Ok(out)
}

/// The held tenants outside a run ([`held_beyond`]), by id.
#[derive(Debug, Default)]
pub(crate) struct Beyond {
    /// Held for repeated numbers (`ZN-H819`), released or not.
    pub numbers: Vec<i64>,
    /// Under an unreleased hold of any other code.
    pub held: Vec<i64>,
}

// ── the holds that hold back a contract | docs/decisions.md 5 "A hold holds back the contract" (#672) ──

/// The select of `tenant`'s hold row (at most one: the table is keyed by its tenant).
fn row_select(n: &HoldNames, tenant: TenantId) -> Select {
    Select {
        tenant,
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
            value: Value::Int(tenant.0),
        },
        order: vec![],
        limit: Some(1),
        offset: None,
    }
}

/// `tenant`'s hold row in one statement that sets the tenant itself (row-level security scopes
/// it; one round trip, no transaction to open and end).
async fn read_alone(db: &Db, n: &HoldNames, tenant: TenantId) -> Result<Option<Row>, InstallError> {
    let rows = db
        .select(&row_select(n, tenant))
        .await
        .map_err(InstallError::db("reading the tenant's hold"))?;
    decode(rows.into_iter().next())
}

/// The tenants whose holds hold back a contract (docs/decisions.md 5 "A hold holds back the
/// contract"): every tenant under an unreleased hold of a code other than repeated numbers, the
/// run's own and every other one. The run's own are known when the run starts (its walk needs
/// them); the others only by a run that would contract, each at most once: up to the first that
/// holds the contract back ([`ContractHolds::any`]), or all of them when `ZN-M091` must name them
/// ([`ContractHolds::every`]; [`ContractHolds::when`] asks one or the other). So a run for a few
/// tenants (a tenant created) never contracts past a tenant held outside it, and a run that would
/// not contract reads nothing more.
pub(crate) struct ContractHolds<'a> {
    db: &'a Db,
    /// The run's tenants, whose holds are in `held` already.
    run: &'a [TenantId],
    /// The tenants known to hold back a contract, by id: the run's, then the others once read.
    held: Vec<i64>,
    /// Whether the tenants outside the run were read.
    outside: bool,
    /// Whether a tenant outside the run was found to hold back a contract by a read that stopped
    /// there ([`ContractHolds::any`]); `None` before such a read.
    any_outside: Option<bool>,
}

impl<'a> ContractHolds<'a> {
    /// From `found`, the holds of the run's tenants (`run`) with whether each was released, those
    /// that hold back a contract (unreleased, of a code other than repeated numbers); `outside`, the
    /// others when the run read them already (the numbered fields' indexes unbuilt,
    /// [`held_beyond`]).
    pub(crate) fn new(
        db: &'a Db,
        run: &'a [TenantId],
        found: &[(Hold, bool)],
        outside: Option<Vec<i64>>,
    ) -> Self {
        let read = outside.is_some();
        let mut held: Vec<i64> = found
            .iter()
            .filter(|(h, released)| !released && h.code != NUMBERS)
            .map(|(h, _)| h.tenant.0)
            .collect();
        held.extend(outside.unwrap_or_default());
        Self {
            db,
            run,
            held,
            outside: read,
            any_outside: None,
        }
    }

    /// The tenants known so far to hold back a contract, without a read: the run's own, and the
    /// others when they were read.
    pub(crate) fn known(&self) -> &[i64] {
        &self.held
    }

    /// The data connection the holds are read on: the schema half lists the delete jobs on it too.
    pub(crate) fn db(&self) -> &'a Db {
        self.db
    }

    /// Every tenant that holds back a contract, the ones outside the run read on the first call:
    /// one listing statement per page of [`zn_sql::across::MAX_HELD_LIMIT`] held tenants of the
    /// database, then one statement per held tenant outside the run ([`held_beyond`]).
    ///
    /// # Errors
    /// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
    pub(crate) async fn every(&mut self) -> Result<&[i64], InstallError> {
        if !self.outside {
            let beyond = held_beyond(self.db, self.run).await?;
            self.held.extend(beyond.held);
            self.outside = true;
        }
        Ok(&self.held)
    }

    /// Whether any tenant holds back a contract, for a run that only needs to know (a contract with
    /// nothing to name in `ZN-M091`, #698): no read when the run's own tenants or an earlier read
    /// answer it; else the listing, then one statement per held tenant outside the run until the
    /// first that holds back a contract ([`any_beyond`]). A read that finds none read them all, so
    /// [`ContractHolds::every`] reads nothing more after it.
    ///
    /// # Errors
    /// As [`ContractHolds::every`].
    pub(crate) async fn any(&mut self) -> Result<bool, InstallError> {
        if !self.held.is_empty() {
            return Ok(true);
        }
        if self.outside {
            return Ok(false);
        }
        if let Some(found) = self.any_outside {
            return Ok(found);
        }
        let found = any_beyond(self.db, self.run).await?;
        self.any_outside = Some(found);
        // Every held tenant outside the run was read and none holds the contract back.
        self.outside = !found;
        Ok(found)
    }

    /// What the schema half needs of the holds: the tenants that hold back a contract, every one
    /// when a run that would contract (`contracts`) must name them (`names`: a new release that
    /// would contract the pending one first, `ZN-M091`), else the known ones; and whether any holds
    /// it back, which a contract that names none reads only up to the first ([`ContractHolds::any`]).
    ///
    /// # Errors
    /// As [`ContractHolds::every`].
    pub(crate) async fn when(
        &mut self,
        contracts: bool,
        names: bool,
    ) -> Result<(Vec<i64>, bool), InstallError> {
        if contracts && names {
            let every = self.every().await?.to_vec();
            let blocked = !every.is_empty();
            return Ok((every, blocked));
        }
        let known = self.known().to_vec();
        let blocked = if contracts {
            self.any().await?
        } else {
            !known.is_empty()
        };
        Ok((known, blocked))
    }

    /// The run's tenants (the contract lock's check reads their delete jobs again).
    pub(crate) fn run(&self) -> &'a [TenantId] {
        self.run
    }
}

// ── the first hold outside a run | #698 ──

/// Whether a tenant outside `known` is under an unreleased hold of a code other than repeated
/// numbers: the listing of every held tenant (as [`held_beyond`]), then each one outside `known`
/// read as that tenant ([`read_alone`]) until the first such hold, so a run that only needs to know
/// whether one exists reads one hold where [`held_beyond`] reads them all.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
async fn any_beyond(db: &Db, known: &[TenantId]) -> Result<bool, InstallError> {
    let others = held_outside(db, known).await?;
    let n = names()?;
    for tenant in others {
        if let Some(r) = read_alone(db, &n, tenant).await?
            && r.code != NUMBERS
            && r.released_at.is_none()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Every held tenant of the database outside `known`, from the cross-tenant listing
/// (`zn_held_tenants`), one statement per page of [`zn_sql::across::MAX_HELD_LIMIT`]: what
/// [`held_beyond`] and [`any_beyond`] then read one by one.
///
/// # Errors
/// `ZN-M080` for a database error.
async fn held_outside(db: &Db, known: &[TenantId]) -> Result<Vec<TenantId>, InstallError> {
    let known: std::collections::HashSet<TenantId> = known.iter().copied().collect();
    db.held_pages(None, zn_sql::across::MAX_HELD_LIMIT, |t| {
        !known.contains(&t)
    })
    .await
    .map_err(InstallError::db(
        "listing the held tenants (zn_held_tenants, from sql-0004-held-tenants: run zn migrate)",
    ))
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
            error: crate::error::RefusedBy::Db(zn_sql::DbError::Connect("x".into())),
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
    #[test]
    fn a_hold_for_repeated_numbers_has_its_own_code() {
        let held = InstallError::NumbersHeld {
            field: "demo:item.number".to_owned(),
            count: 2,
        };
        assert_eq!(held.code(), NUMBERS);
        assert!(!holds(&held), "never from a tenant's data steps");
    }
}
