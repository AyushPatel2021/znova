//! The data half of an install or upgrade, per tenant, as the application role (row-level security
//! on, `docs/decisions.md` section 5): role records and the schedule states, then shipped data
//! (`data/`, and `demo/` when asked), then per module whose manifest changed for the tenant its stored
//! computes, then its `zn_module` record with its `module.install` audit record in the same
//! transaction (docs/decisions.md 7.7). Schedule states are written here, where a schedule is born
//! for a tenant (a new tenant, a module installed or upgraded), so the job worker's cross-tenant due
//! listing finds the tenant without ever walking every tenant (docs/decisions.md 2.3). A module the tenant had and the target no longer holds is forgotten (its tables
//! and data stay, retired by the schema half), with its record too.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_logic::{Plan, Runtime};
use zn_sql::Db;
use zn_sql::query::TenantId;

use crate::apply::Retry;
use crate::bundle::sha256_hex;
use crate::error::InstallError;
use crate::recompute::{self, Job};
use crate::record;
use crate::retrying::retrying;
use crate::roles::{self, Roles};
use crate::shipped::{self, Loaded};

/// What the data half did for one tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantReport {
    pub tenant: TenantId,
    pub roles: Roles,
    /// Shipped records created, updated, kept and retired.
    pub data: Loaded,
    /// Modules installed or upgraded for the tenant in this run.
    pub modules: Vec<String>,
    /// Modules the tenant no longer has.
    pub removed: Vec<String>,
    /// Rows whose stored computes changed.
    pub recomputed: u64,
    /// What the recompute pages did: how many, the longest, the longest compute call, lock retries.
    pub paging: recompute::Paging,
    /// The totals left as stored because their rows mix currencies (`ZN-H871`), with their records.
    pub mixed: zn_logic::mixed::KeptTotals,
    /// The records left as stored because a required field their computes or constraints read holds
    /// no value (docs/decisions.md 5 "A held bridge").
    pub empty: zn_logic::empty::Totals,
}

/// The SHA-256 of a manifest as installed: of its JSON text (struct fields in declaration order, maps
/// sorted), so the same manifest always hashes the same.
///
/// # Errors
/// `ZN-M079` in the unlikely case a manifest does not serialise.
pub fn manifest_sha256(manifest: &Manifest) -> Result<String, InstallError> {
    serde_json::to_string(manifest)
        .map(|text| sha256_hex(text.as_bytes()))
        .map_err(|e| InstallError::Record(e.to_string()))
}

/// What every tenant's data half shares.
pub(crate) struct Context<'a> {
    pub db: &'a Db,
    pub registry: &'a Registry,
    pub plan: &'a Plan,
    pub runtime: &'a Arc<Runtime>,
    pub target: &'a [Manifest],
    /// The checked shipped-data files to load, in load order.
    pub files: &'a [shipped::File],
    /// Whether `demo/` files load (and so may retire demo keys).
    pub demo: bool,
    pub rows: NonZeroU32,
    /// The page transactions' `lock_timeout`.
    pub page_lock: std::time::Duration,
    /// How long each page's compute call may run ([`crate::ComputeDeadline`]).
    pub compute: std::time::Duration,
    /// The most rows per write statement of a page (`None`: as many as the bind parameters allow).
    pub write_rows: Option<std::num::NonZeroUsize>,
    /// How often a transaction that lost a deadlock or found its locks busy is tried again.
    pub retry: Retry,
    /// How long a page may hold its rows before the next is halved ([`crate::PageBudget`]).
    pub page_budget: std::time::Duration,
    /// The `statement_timeout` of a page of more than one row
    /// ([`recompute::statement_ceiling`]).
    pub page_statement: std::time::Duration,
    /// What times a page's hold.
    pub clock: recompute::Clock,
    /// `ZN_AUDIT_BODY_BYTES`, for each module's `module.install` record.
    pub audit_body: zn_sql::audit::BodyLimit,
    /// How long a tenant's data step waits for its delete jobs ([`crate::CascadeWait`]).
    pub cascade_wait: std::time::Duration,
}

/// Moves `tenant`'s data to the target. Every stored compute that is due (its module changed, or it
/// reads a field another due compute writes) is recomputed in dependency order before any module is
/// recorded, so a run that stopped part way recomputes the same set again, resuming each step.
/// The recompute pages add to `paging` as they go, so a caller still reads them when the steps
/// fail (the executor logs them with a hold); the report holds them too. Unless the tenant is
/// `held`, a reference its logic sets that would point at a record a delete job is deleting ends
/// the steps with [`InstallError::Frozen`], the page or load that met it rolled back.
pub(crate) async fn sync(
    c: &Context<'_>,
    tenant: TenantId,
    held: bool,
    paging: &mut recompute::Paging,
) -> Result<TenantReport, InstallError> {
    let begin = || InstallError::db(format!("opening a transaction for tenant {}", tenant.0));
    let timetable = schedule_list(c.registry)?;
    let (before, roles) = retrying(c.retry, "the role records", async || {
        let tx = c.db.begin(tenant).await.map_err(begin())?;
        let before = record::installed(&tx).await?;
        let roles = roles::sync(&tx, c.registry).await?;
        zn_sql::queue::schedule_state(&tx, &timetable)
            .await
            .map_err(InstallError::db("writing the schedule states"))?;
        tx.commit()
            .await
            .map_err(InstallError::db("committing the role records"))?;
        Ok((before, roles))
    })
    .await?;
    let had = recompute::had_before(c.target, &before);
    let (data, mixed, empty) = Box::pin(shipped::load::run(c, tenant, !held, &had)).await?;
    recompute::log_kept(tenant, &mixed);
    recompute::log_empty(tenant, "compute", &empty.computes);
    recompute::log_empty(tenant, "constraint", &empty.constraints);
    let mut report = TenantReport {
        tenant,
        roles,
        data,
        modules: vec![],
        removed: vec![],
        recomputed: 0,
        paging: recompute::Paging::default(),
        mixed,
        empty,
    };
    let ordered = in_order(c);
    let mut changed = Vec::new();
    let mut due = BTreeSet::new();
    let mut run_key = String::new();
    for manifest in &ordered {
        let name = &manifest.module.name;
        let previous = before.get(name);
        let sha = manifest_sha256(manifest)?;
        run_key.extend([name.as_str(), ":", sha.as_str(), "\n"]);
        if previous.is_some_and(|p| p.manifest_sha256 == sha) {
            continue;
        }
        let logic_sha = manifest.logic.as_ref().map(|l| l.sha256.as_str());
        let logic_changed = previous.is_some_and(|p| p.logic_sha256.as_deref() != logic_sha);
        due.extend(recompute::due_fields(
            manifest,
            previous.map(|p| &p.manifest),
            logic_changed,
        ));
        changed.push((*manifest, previous, sha, logic_sha));
    }
    // Progress belongs to this whole target: a step resumed toward another one starts over.
    let run_key = sha256_hex(run_key.as_bytes());
    let scheduled = recompute::schedule(c.registry, c.plan, &due);
    let job = Job {
        db: c.db,
        tenant,
        registry: c.registry,
        plan: c.plan,
        runtime: c.runtime,
        target_sha256: &run_key,
        rows: c.rows,
        page_lock: c.page_lock,
        compute: c.compute,
        write_rows: c.write_rows,
        retry: c.retry,
        page_budget: c.page_budget,
        page_statement: c.page_statement,
        clock: &c.clock,
        frozen_refs: !held,
        had: &had,
    };
    for (i, &call) in scheduled.iter().enumerate() {
        let later = scheduled.get(i + 1..).unwrap_or_default();
        let left = (&mut report.mixed, &mut report.empty.computes);
        report.recomputed += recompute::run(&job, call, later, paging, left).await?;
    }
    report.paging = *paging;
    // Money stored before the fit check, once the recomputes wrote theirs (7.20 part 15).
    let step = crate::money::Step {
        db: c.db,
        registry: c.registry,
        rows: c.rows,
        page_lock: c.page_lock,
        page_statement: c.page_statement,
        retry: c.retry,
    };
    crate::money::recut(&step, tenant).await?;
    for (manifest, previous, sha, logic_sha) in changed {
        record_module(c, tenant, manifest, previous, &sha, logic_sha).await?;
        report.modules.push(manifest.module.name.clone());
    }
    let stepped: BTreeSet<&str> = scheduled
        .iter()
        .filter_map(|d| d.group(c.plan))
        .map(|g| g.module.as_str())
        .collect();
    finish(c, tenant, &before, &stepped, &mut report).await?;
    Ok(report)
}

/// Clears the steps of modules that did not change themselves (a compute due through another
/// module's field) and forgets the modules the target no longer holds.
async fn finish(
    c: &Context<'_>,
    tenant: TenantId,
    before: &BTreeMap<String, record::Installed>,
    stepped: &BTreeSet<&str>,
    report: &mut TenantReport,
) -> Result<(), InstallError> {
    let begin = || InstallError::db(format!("opening a transaction for tenant {}", tenant.0));
    for &module in stepped {
        if !report.modules.iter().any(|m| m == module) {
            let tx = c.db.begin(tenant).await.map_err(begin())?;
            record::clear_steps(&tx, module).await?;
            tx.commit()
                .await
                .map_err(InstallError::db(format!("clearing the steps of {module}")))?;
        }
    }
    for (name, previous) in before {
        if c.target.iter().any(|m| &m.module.name == name) {
            continue;
        }
        let tx = c.db.begin(tenant).await.map_err(begin())?;
        record::forget(&tx, name, previous).await?;
        let body = zn_sql::audit::Body::module_install(name, Some(&previous.version), None, None);
        commit_recorded(c, tx, body, format!("forgetting {name}")).await?;
        report.removed.push(name.clone());
    }
    Ok(())
}

/// Every schedule a tenant has under `registry`, as `(name, cron)`: the framework's sweep and each
/// installed module schedule.
fn schedule_list(registry: &Registry) -> Result<Vec<(String, String)>, InstallError> {
    let sweep = zn_jobs::sweep_schedule().map_err(|e| InstallError::Record(e.to_string()))?;
    let mut list = vec![(sweep.name, sweep.cron_text)];
    list.extend(
        registry
            .schedules()
            .iter()
            .map(|s| (s.id.clone(), s.cron_text.clone())),
    );
    Ok(list)
}

// ── A module's record in its own transaction | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// Commits a module's install, upgrade or removal with its `module.install` audit record pushed
/// last: the record and `COMMIT` in the round trip the commit took alone, so the module change and
/// its record commit together or not at all. A refused record rolls the change back.
async fn commit_recorded(
    c: &Context<'_>,
    tx: zn_sql::Tx,
    body: Result<zn_sql::audit::Body, zn_sql::audit::AuditError>,
    step: String,
) -> Result<(), InstallError> {
    let tenant = tx.tenant();
    let append = match body.and_then(|b| zn_sql::audit::append(tenant, &b, c.audit_body)) {
        Ok(append) => append,
        Err(e) => {
            tx.rollback().await.map_err(InstallError::db(&step))?;
            return Err(InstallError::Audit(e));
        }
    };
    let mut wave = zn_sql::Wave::new();
    let appended = wave.push(zn_sql::Item::Fixed(append));
    let answers =
        tx.finish(wave, zn_sql::End::Commit)
            .await
            .map_err(|e| match zn_sql::audit::body_error(&e.error) {
                Some(audit) => InstallError::Audit(audit),
                None => InstallError::db(&step)(e.error),
            })?;
    zn_sql::audit::appended(answers.get(appended)).map_err(InstallError::Audit)?;
    Ok(())
}

/// Records `manifest` as installed for `tenant` (from `previous`), with its `module.install`
/// record in the same transaction.
async fn record_module(
    c: &Context<'_>,
    tenant: TenantId,
    manifest: &Manifest,
    previous: Option<&record::Installed>,
    sha: &str,
    logic_sha: Option<&str>,
) -> Result<(), InstallError> {
    let name = &manifest.module.name;
    let kept: Vec<Manifest> = previous.map(|p| p.manifest.clone()).into_iter().collect();
    let record = zn_schema::installed_after(&kept, std::slice::from_ref(manifest));
    let Some(record) = record.first() else {
        return Err(InstallError::Record(format!("no record for {name}")));
    };
    let tx = c.db.begin(tenant).await.map_err(InstallError::db(format!(
        "opening a transaction for tenant {}",
        tenant.0
    )))?;
    record::record(&tx, previous, record, sha, logic_sha).await?;
    let body = zn_sql::audit::Body::module_install(
        name,
        previous.map(|p| p.version.as_str()),
        Some(&manifest.module.version),
        Some(sha),
    );
    commit_recorded(c, tx, body, format!("recording {name}")).await
}

/// The target's manifests in the registry's module order.
fn in_order<'a>(c: &Context<'a>) -> Vec<&'a Manifest> {
    let order = |m: &&Manifest| {
        c.registry
            .modules()
            .iter()
            .position(|r| r.name == m.module.name)
            .unwrap_or(usize::MAX)
    };
    let mut ordered: Vec<&Manifest> = c.target.iter().collect();
    ordered.sort_by_key(order);
    ordered
}
