//! The job worker over the shop examples: the queue tables, a quick worker on its own pool, and
//! readers of jobs and orders as the application role.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::time::Duration;

use serde_json::Value as Json;
use zn_auth::AuthConfig;
use zn_jobs::{NewJob, Worker, enqueue};
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Value};
use zn_sql::{Db, DbConfig, Ident};

use super::shop::{ALICE, MIA, RICH, order, shop};
use super::{ACME, Result, Server, app_role};

pub const EXPIRE: &str = "sales:expire_quotations";

/// No retry wait, a 20 s lease, a short poll.
pub fn quick() -> zn_jobs::Config {
    zn_jobs::Config {
        poll: Duration::from_millis(50),
        lease: Duration::from_secs(20),
        first_retry: Duration::ZERO,
        max_retry: Duration::ZERO,
        grace: Duration::from_secs(5),
        per_tenant: Some(2),
        visit: Duration::from_secs(5),
        spread: Duration::ZERO,
        due_scan_max: zn_sql::across::MAX_DUE_SCAN,
        due_page: zn_jobs::DUE_PAGE,
        effects: zn_jobs::DEFAULT_EFFECTS,
        effects_per_tenant: None,
        metric_kinds: zn_jobs::DEFAULT_METRIC_KINDS,
        bury_page: zn_jobs::BURY_PAGE,
        sweep: zn_jobs::SweepConfig::default(),
        unhandled_grace: zn_jobs::UNHANDLED_GRACE,
        barren_max: zn_jobs::BARREN_SKIP,
        relist_max: zn_jobs::RELIST_MAX,
    }
}

/// The examples with the queue tables, and a quick worker on its own pool.
pub async fn setup() -> Result<(Server, Worker)> {
    let (s, _) = shop(false).await?;
    let worker = worker_of(&s, quick()).await?;
    Ok((s, worker))
}

/// The queue tables on `s`, and a worker of `config` on its own pool.
pub async fn worker_of(s: &Server, config: zn_jobs::Config) -> Result<Worker> {
    // The queue, and the cross-tenant listing the spawned worker finds due tenants through.
    let across = zn_sql::ddl::AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    zn_server::migrate::run(
        s.db.owner_url(),
        &[
            zn_jobs::framework_migrations(&app_role()?)?,
            zn_sql::across::framework_migrations(&app_role()?, &across)?,
        ],
    )
    .await?;
    // The job bounds, with a share of two writers so two jobs of one tenant run at once.
    let mut pool = DbConfig::jobs(s.db.app_url(), 3);
    pool.waits.per_tenant = 2;
    let db = Db::connect(&pool).await?;
    let worker = zn_server::jobs::worker(&s.state, db, AuthConfig::default(), config)?;
    Ok(worker)
}

/// `worker`'s pool under a worker of the sweep and [`EXPIRE`] alone, which fires once a month, so its next regular firing is
/// never within the hour a test looks at.
pub fn monthly(s: &Server, worker: &Worker) -> Result<Worker> {
    let cron = "0 3 1 * *";
    let mut schedules = zn_server::jobs::schedules(s.state.registry())?;
    schedules.retain(|x| x.name == EXPIRE || x.name == zn_jobs::SWEEP_SCHEDULE);
    for schedule in schedules.iter_mut().filter(|x| x.name == EXPIRE) {
        cron.clone_into(&mut schedule.cron_text);
        schedule.cron = zn_engine::cron::Cron::parse(cron).map_err(|e| e.to_string())?;
    }
    let config = quick();
    let handlers = zn_server::jobs::handlers(&s.state, AuthConfig::default(), config.sweep);
    Ok(Worker::new(
        worker.db().clone(),
        handlers,
        schedules,
        config,
    )?)
}

/// What the worker's due listing admits `tenant` for now (a sweep due now puts it in the listing).
pub async fn admission(
    state: &zn_server::state::AppState,
    worker: &Worker,
    tenant: TenantId,
) -> Result<zn_jobs::Admit> {
    use zn_jobs::Due;
    let due = zn_server::jobs::due_listing(state.clone(), worker.db().clone(), worker.due_scan());
    let page = due
        .due(zn_jobs::Resume::default(), zn_jobs::DUE_PAGE)
        .await?;
    page.tenants
        .iter()
        .find(|t| t.tenant == tenant)
        .map(|t| t.admit)
        .ok_or_else(|| format!("tenant {} is not listed", tenant.0).into())
}

/// Enqueues `job` in `tenant`.
pub async fn add_in(s: &Server, tenant: TenantId, job: &NewJob) -> Result<i64> {
    let tx = s.db.db().begin(tenant).await?;
    let id = enqueue(&tx, job).await?;
    tx.commit().await?;
    id.ok_or_else(|| "the key was taken".into())
}

/// Enqueues `job` in ACME.
pub async fn add(s: &Server, job: &NewJob) -> Result<i64> {
    add_in(s, s.acme, job).await
}

/// An order for Alice in ACME quoted `days_ago`.
pub async fn quotation(s: &Server, number: &str, days_ago: u32) -> Result<i64> {
    let id = s
        .create(
            ACME,
            ALICE,
            "sales:order",
            &order(number, RICH, &[("Pen", "1", "2")]),
        )
        .await?;
    s.owner(&format!(
        "UPDATE sales_order SET quoted_on = current_date - {days_ago} WHERE id = {id}"
    ))
    .await?;
    Ok(id)
}

/// Order `id` of ACME as Mia (the manager) reads it.
pub async fn record(s: &Server, id: i64) -> Result<Json> {
    let (_, read) = s.get(ACME, MIA, "sales:order", id).await?;
    Ok(read["record"].clone())
}

pub fn ident(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn col(alias: &str, c: &str) -> Col {
    Col {
        alias: ident(alias),
        column: ident(c),
    }
}

/// Two text columns of the row `id` of `table` in `tenant`, read as the application role; `None`
/// when the row is not there.
async fn texts(
    s: &Server,
    tenant: TenantId,
    table: &str,
    columns: [&str; 2],
    id: i64,
) -> Result<Option<(Option<String>, Option<String>)>> {
    let rows =
        s.db.db()
            .select(&Select {
                tenant,
                from: TableRef {
                    table: ident(table),
                    alias: ident("t"),
                },
                columns: columns.iter().map(|c| col("t", c)).collect(),
                filter: Cond::Cmp {
                    col: col("t", "id"),
                    op: CmpOp::Eq,
                    value: Value::Int(id),
                },
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
    let text = |v: Option<&Option<Value>>| match v {
        Some(Some(Value::Text(t))) => Some(t.clone()),
        _ => None,
    };
    Ok(rows.first().map(|r| (text(r.first()), text(r.get(1)))))
}

/// `state` and `last_error` of job `id` in ACME; `gone` when it was purged.
pub async fn job(s: &Server, id: i64) -> Result<(String, Option<String>)> {
    match texts(s, s.acme, "zn_job", ["state", "last_error"], id).await? {
        Some((Some(state), error)) => Ok((state, error)),
        Some((None, _)) => Err(format!("job {id} has no state").into()),
        None => Ok(("gone".to_owned(), None)),
    }
}

/// `state` of order `id` in `tenant`.
pub async fn order_state(s: &Server, tenant: TenantId, id: i64) -> Result<String> {
    texts(s, tenant, "sales_order", ["state", "number"], id)
        .await?
        .and_then(|(state, _)| state)
        .ok_or_else(|| format!("no order {id}").into())
}
