//! The stored-values step of a tenant's data half (docs/decisions.md 7.20 part 15 "Stored values
//! from before the fit check"): money stored before the write check fitted it is read page by page,
//! a value whose digits past its currency's decimals are all zeros is re-cut to them (no value
//! changes, so neither `version` nor `updated_at` moves), and any other value is counted, logged as
//! `ZN-H870` with its count and kept until it is next written.
//!
//! - Cost: one statement per page per model holding money ([`zn_sql::query::RecutPage`], keyset by
//!   id, at most the install's page rows each), none for a registry without money.
//! - Each page is its own transaction under the page lock wait, tried again after a lost deadlock or
//!   a busy row like a recompute page. The page reads without a lock and locks only the rows it
//!   re-cuts, each re-tested on its committed value ([`zn_sql::query::RecutPage`], #939), so a busy
//!   row that needs no re-cut never stops it. A step that stopped part way starts over on the next
//!   run: the pages it re-cut already fit, so they are read again and change nothing.
//! - It runs on every data-half run of a tenant (the sync key decides when), not once: the sync
//!   record keeps only the key's hash, so running it once would need a framework migration (7.20
//!   part 15). A busy row past the page's retries stops the tenant's data half for that run
//!   (`ZN-M080`); the next run starts the step over. A follow-up (#876) removes it once every
//!   installation has run it: no tenant writes money that does not fit now.

use std::num::NonZeroU32;
use std::time::Duration;

use zn_engine::manifest::FieldKind;
use zn_engine::money::Refusal;
use zn_engine::registry::{Field, Model, Registry};
use zn_sql::query::{Fit, Recut, RecutPage, TenantId};
use zn_sql::{Db, Opening};

use crate::apply::Retry;
use crate::error::InstallError;
use crate::retrying::retrying;

/// What the step did for one tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recuts {
    /// The page statements sent: one per page per model holding money.
    pub pages: u64,
    /// The rows read.
    pub rows: u64,
    /// The rows whose values were re-cut.
    pub recut: u64,
    /// The values that do not fit their currency and were kept, by `(model, field)`, only those
    /// with any.
    pub unfit: Vec<(String, String, u64)>,
}

/// What the step needs of the data half's settings.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub db: &'a Db,
    pub registry: &'a Registry,
    /// The rows per page ([`crate::PageRows`]).
    pub rows: NonZeroU32,
    /// Each page transaction's `lock_timeout` ([`crate::PageLock`]).
    pub page_lock: Duration,
    /// Each page transaction's `statement_timeout`.
    pub page_statement: Duration,
    pub retry: Retry,
}

/// Re-cuts `tenant`'s stored money that only carries zeros past its currency's decimals, and logs
/// the values that do not fit (`ZN-H870`).
///
/// # Errors
/// `ZN-M080` a page the database refused after its retries, `ZN-M083` a money field whose
/// currency is not a column (`zn check` refuses it first).
pub async fn recut(step: &Step<'_>, tenant: TenantId) -> Result<Recuts, InstallError> {
    let mut done = Recuts::default();
    if step.registry.currency().is_none() {
        return Ok(done);
    }
    for model in step.registry.models() {
        let fits = stored(step.registry, model)?;
        if fits.is_empty() {
            continue;
        }
        let mut unfit = vec![0_u64; fits.len()];
        let mut after = 0;
        loop {
            let page = RecutPage {
                tenant,
                table: model.table.clone(),
                fits: fits.clone(),
                after,
                rows: step.rows.get(),
            };
            let what = format!("re-cutting the stored money of {}", model.id);
            let retry = crate::recompute::page_retry(step.retry, step.page_lock);
            let r = retrying(retry, &what, async || run_page(step, &page, &what).await).await?;
            done.pages += 1;
            done.rows += r.rows;
            done.recut += r.recut;
            for (sum, n) in unfit.iter_mut().zip(&r.unfit) {
                *sum += n;
            }
            match r.last {
                Some(last) if r.rows >= u64::from(step.rows.get()) => after = last,
                _ => break,
            }
        }
        for (fit, n) in fits.iter().zip(unfit) {
            if n == 0 {
                continue;
            }
            let field = zn_engine::money::fitted(model, fit.at).map_or("", |f| f.name.as_str());
            tracing::warn!(
                code = "ZN-H870",
                tenant = tenant.0,
                model = %model.id,
                field,
                count = n,
                "stored amounts carry digits past their currency's decimals; kept until next written"
            );
            done.unfit.push((model.id.clone(), field.to_owned(), n));
        }
    }
    if done.recut > 0 {
        tracing::info!(
            tenant = tenant.0,
            pages = done.pages,
            rows = done.rows,
            recut = done.recut,
            "stored amounts re-cut to their currency's decimals"
        );
    }
    Ok(done)
}

/// Every stored money column of `model` with its currency column, in field order.
fn stored(reg: &Registry, model: &Model) -> Result<Vec<Fit>, InstallError> {
    let columns: Vec<_> = model
        .fields()
        .iter()
        .filter(|f| matches!(f.kind, FieldKind::Money { .. }))
        .filter_map(Field::column)
        .cloned()
        .collect();
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    zn_engine::money::fits(reg, model, &columns).map_err(|e| InstallError::Value {
        model: model.id.clone(),
        field: match &e {
            Refusal::Decimals { field } => field.clone(),
            Refusal::Internal(_) => String::new(),
        },
        message: format!("{}: the stored amounts cannot be fitted", e.code()),
    })
}

/// One page in its own transaction.
async fn run_page(step: &Step<'_>, page: &RecutPage, what: &str) -> Result<Recut, InstallError> {
    let opening = Opening {
        statement: Some(step.page_statement),
        lock: Some(step.page_lock),
        ..Opening::default()
    };
    let tx = step
        .db
        .begin_with(page.tenant, opening)
        .await
        .map_err(InstallError::db("opening a transaction"))?;
    let r = tx.recut(page).await.map_err(InstallError::db(what))?;
    tx.commit().await.map_err(InstallError::db(what))?;
    Ok(r)
}
