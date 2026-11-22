//! The data half of an install or upgrade, per tenant, as the application role (row-level security
//! on, `docs/decisions.md` section 5): role records, then per module whose manifest changed for the
//! tenant its stored computes, then its `zn_module` record. A module the tenant had and the target no
//! longer holds is forgotten (its tables and data stay, retired by the schema half).

use std::collections::HashMap;
use std::num::NonZeroU32;

use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_sql::Db;
use zn_sql::query::TenantId;

use crate::bundle::{Checked, sha256_hex};
use crate::error::InstallError;
use crate::recompute::{self, Job};
use crate::record;
use crate::roles::{self, Roles};

/// What the data half did for one tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantReport {
    pub tenant: TenantId,
    pub roles: Roles,
    /// Modules installed or upgraded for the tenant in this run.
    pub modules: Vec<String>,
    /// Modules the tenant no longer has.
    pub removed: Vec<String>,
    /// Rows whose stored computes changed.
    pub recomputed: u64,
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

/// Moves `tenant`'s data to `target`. Every stored compute that is due (its module changed, or it
/// reads a field another due compute writes) is recomputed in dependency order before any module is
/// recorded, so a run that stopped part way recomputes the same set again, resuming each step.
pub(crate) async fn sync(
    db: &Db,
    tenant: TenantId,
    registry: &Registry,
    target: &[Manifest],
    bundles: &HashMap<String, Checked>,
    rows: NonZeroU32,
) -> Result<TenantReport, InstallError> {
    let begin = || InstallError::db(format!("opening a transaction for tenant {}", tenant.0));
    let tx = db.begin(tenant).await.map_err(begin())?;
    let before = record::installed(&tx).await?;
    let roles = roles::sync(&tx, registry).await?;
    tx.commit()
        .await
        .map_err(InstallError::db("committing the role records"))?;
    let mut report = TenantReport {
        tenant,
        roles,
        modules: vec![],
        removed: vec![],
        recomputed: 0,
    };
    let order = |m: &&Manifest| {
        registry
            .modules()
            .iter()
            .position(|r| r.name == m.module.name)
            .unwrap_or(usize::MAX)
    };
    let mut ordered: Vec<&Manifest> = target.iter().collect();
    ordered.sort_by_key(order);
    let mut changed = Vec::new();
    let mut due = Vec::new();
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
        for group in recompute::groups(manifest, previous.map(|p| &p.manifest), logic_changed) {
            due.push((name.clone(), group));
        }
        changed.push((*manifest, previous, sha, logic_sha));
    }
    // Progress belongs to this whole target: a step resumed toward another one starts over.
    let run_key = sha256_hex(run_key.as_bytes());
    let scheduled = recompute::schedule(registry, &ordered, due);
    for (module, group) in &scheduled {
        let Some(bundle) = bundles.get(module) else {
            return Err(InstallError::Record(format!(
                "{module} has stored computes but no logic bundle"
            )));
        };
        let job = Job {
            db,
            tenant,
            registry,
            module,
            code: &bundle.code,
            target_sha256: &run_key,
            rows,
        };
        report.recomputed += recompute::run(&job, group).await?;
    }
    for (manifest, previous, sha, logic_sha) in changed {
        let name = &manifest.module.name;
        let kept: Vec<Manifest> = previous.map(|p| p.manifest.clone()).into_iter().collect();
        let record = zn_schema::installed_after(&kept, std::slice::from_ref(manifest));
        let Some(record) = record.first() else {
            return Err(InstallError::Record(format!("no record for {name}")));
        };
        let tx = db.begin(tenant).await.map_err(begin())?;
        record::record(&tx, previous, record, &sha, logic_sha).await?;
        tx.commit()
            .await
            .map_err(InstallError::db(format!("recording {name}")))?;
        report.modules.push(name.clone());
    }
    // Steps of modules that did not change themselves (a compute due through another module's field).
    for (module, _) in &scheduled {
        if !report.modules.contains(module) {
            let tx = db.begin(tenant).await.map_err(begin())?;
            record::clear_steps(&tx, module).await?;
            tx.commit()
                .await
                .map_err(InstallError::db(format!("clearing the steps of {module}")))?;
        }
    }
    for (name, previous) in &before {
        if target.iter().any(|m| &m.module.name == name) {
            continue;
        }
        let tx = db.begin(tenant).await.map_err(begin())?;
        record::forget(&tx, name, previous).await?;
        tx.commit()
            .await
            .map_err(InstallError::db(format!("forgetting {name}")))?;
        report.removed.push(name.clone());
    }
    Ok(report)
}
