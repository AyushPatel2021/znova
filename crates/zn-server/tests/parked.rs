//! A suspended tenant's jobs parked and made due again in the serving process (#753,
//! docs/decisions.md 2.3 "Parked jobs of a suspended tenant"), against Postgres 18:
//!
//! 1. the due listing admits a tenant as suspended (its other jobs parked) only on a fresh
//!    suspended view; a stale view and a held tenant get framework work only and park nothing;
//! 2. made active again, the next read of the suspended tenants unparks its jobs (the edge, no
//!    listing) and they run in `run_at` order; on a stale view nothing is unparked or sent;
//! 3. the spawned rounds follow each fresh read on their own.

mod common;

use std::time::Duration;

use common::jobs::{EXPIRE, add, setup};
use common::{Result, Server};
use serde_json::json;
use zn_jobs::{Admit, DUE_PAGE, Due, NewJob, Outcome, Resume, RunAs, UnparkConfig, Unparker};
use zn_server::jobs::Unparking;
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);

/// The suspended tenants' index and the parked jobs' listing, then the view read once, as a start
/// does.
async fn with_parking(s: &Server) -> Result {
    let app = common::app_role()?;
    let across =
        zn_sql::ddl::AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    zn_server::migrate::run(
        s.db.owner_url(),
        &[
            zn_server::migrate::suspended_index()?,
            zn_sql::across::parked_migrations(&app, &across)?,
        ],
    )
    .await?;
    zn_server::suspended::start(&s.state, DEADLINE).await?;
    Ok(())
}

async fn set_status(s: &Server, status: &str) -> Result {
    s.owner(&format!(
        "UPDATE zn_tenant SET status = '{status}' WHERE id = {}",
        s.acme.0
    ))
    .await
}

/// The admissions the worker's due listing answers now.
async fn admits(s: &Server, worker: &zn_jobs::Worker) -> Result<Vec<(TenantId, Admit)>> {
    let due = zn_server::jobs::due_listing(s.state.clone(), worker.db().clone(), worker.due_scan());
    let page = due.due(Resume::default(), DUE_PAGE).await?;
    Ok(page.tenants.iter().map(|t| (t.tenant, t.admit)).collect())
}

/// A module job of the schedule kind, due `ago` in the past; its id.
async fn module_job(s: &Server, ago: &str) -> Result<i64> {
    let id = add(
        s,
        &NewJob::new(EXPIRE, json!({}), RunAs::Role("sales:manager".into())),
    )
    .await?;
    s.owner(&format!(
        "UPDATE zn_job SET run_at = now() - interval '{ago}' WHERE id = {id}"
    ))
    .await?;
    Ok(id)
}

/// Fails with `what` unless `condition` (SQL, read as the owner) holds.
async fn holds(s: &Server, condition: &str, what: &str) -> Result {
    s.owner(&format!(
        "DO $$ BEGIN IF NOT ({condition}) THEN RAISE EXCEPTION 'not so'; END IF; END $$"
    ))
    .await
    .map_err(|e| format!("{what}: {e}").into())
}

/// The number of ACME's jobs in `state`, as SQL.
fn count(s: &Server, state: &str) -> String {
    format!(
        "(SELECT count(*) FROM zn_job WHERE tenant_id = {} AND state = '{state}')",
        s.acme.0
    )
}

/// Makes the suspended view stale: its refreshes fail (the control role can no longer read the
/// tenants) for longer than their intervals.
async fn stale(s: &Server) -> Result<String> {
    let control = common::control_role()?;
    let control = control.ident().as_str().to_owned();
    s.owner(&format!("REVOKE SELECT ON zn_tenant FROM \"{control}\""))
        .await?;
    assert!(
        zn_server::suspended::refresh(&s.state, DEADLINE)
            .await
            .is_err()
    );
    s.state
        .suspended_watch()
        .set_interval(Duration::from_millis(1));
    tokio::time::sleep(Duration::from_millis(
        3 * u64::from(zn_server::holds::STALE_INTERVALS),
    ))
    .await;
    assert!(s.state.suspended_watch().stale());
    Ok(control)
}

#[test]
fn only_a_fresh_suspended_refusal_parks() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        with_parking(&s).await?;
        let job = module_job(&s, "1 minute").await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::All)]);
        set_status(&s, "suspended").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::Suspended)]);
        // A stale view: every tenant framework work only, nothing parked.
        let control = stale(&s).await?;
        assert_eq!(
            admits(&s, &worker).await?,
            [(s.acme, Admit::Unknown)],
            "no outage of the control connection parks anything"
        );
        assert_eq!(
            worker.pass_admitted(s.acme, Admit::Unknown).await?.parked,
            0
        );
        holds(&s, &format!("{} = 1", count(&s, "ready")), "still ready").await?;
        s.owner(&format!("GRANT SELECT ON zn_tenant TO \"{control}\""))
            .await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::Suspended)]);
        let pass = worker.pass_admitted(s.acme, Admit::Suspended).await?;
        assert_eq!(pass.parked, 1);
        holds(
            &s,
            &format!("(SELECT state FROM zn_job WHERE id = {job}) = 'parked'"),
            "parked",
        )
        .await?;
        // Parked, the tenant leaves the listing.
        assert_eq!(admits(&s, &worker).await?, []);
        Ok(())
    })?
}

#[test]
fn a_held_tenant_is_not_parked() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        with_parking(&s).await?;
        let app = common::app_role()?;
        let across =
            zn_sql::ddl::AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
        zn_server::migrate::run(
            s.db.owner_url(),
            &[
                zn_install::framework_migrations(&app)?,
                zn_sql::across::held_migrations(&app, &across)?,
            ],
        )
        .await?;
        module_job(&s, "1 minute").await?;
        s.owner(&format!(
            "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({}, 'ZN-M090', 'held')",
            s.acme.0
        ))
        .await?;
        zn_server::holds::refresh(&s.state, DEADLINE).await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::Held)]);
        // Held and suspended: refused as suspended first, so parked.
        set_status(&s, "suspended").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::Suspended)]);
        Ok(())
    })?
}

#[test]
fn reactivate_unparks_jobs_and_they_run_in_run_at_order() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        with_parking(&s).await?;
        let newer = module_job(&s, "1 minute").await?;
        let older = module_job(&s, "1 hour").await?;
        let unparker = Unparker::new(worker.clone(), UnparkConfig::default())?;
        let mut unparking = Unparking::new(unparker, &s.state);
        // The start's round: its pass lists nothing.
        let first = unparking.round(&s.state).await.ok_or("fresh")??;
        assert_eq!((first.listed, first.jobs), (Some(0), 0));
        set_status(&s, "suspended").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        let (round, sent) = measure(unparking.round(&s.state)).await;
        assert_eq!(
            round.ok_or("fresh")??.jobs,
            0,
            "suspended: nothing to unpark"
        );
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a read that suspended a tenant", sent)?;
        assert_eq!(
            worker.pass_admitted(s.acme, Admit::Suspended).await?.parked,
            2
        );
        // A stale view unparks nothing and sends nothing, even with the tenant active again.
        set_status(&s, "active").await?;
        let control = stale(&s).await?;
        let (round, sent) = measure(unparking.round(&s.state)).await;
        assert!(round.is_none());
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a round on a stale view", sent)?;
        holds(&s, &format!("{} = 2", count(&s, "parked")), "still parked").await?;
        s.owner(&format!("GRANT SELECT ON zn_tenant TO \"{control}\""))
            .await?;
        // The next fresh read: the edge unparks without a listing, one page in one round trip
        // (`BEGIN` with the tenant, the wait for its tick, the page, the wake of its missed schedules,
        // `COMMIT`); it is not full, so no second one follows (#825).
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        let (round, sent) = measure(unparking.round(&s.state)).await;
        let round = round.ok_or("fresh")??;
        assert_eq!(
            (round.listed, round.pages, round.jobs, round.pending),
            (None, 1, 2, 0)
        );
        Budget {
            statements: 6,
            round_trips: 1,
        }
        .check("an edge round", sent)?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(
            pass.outcomes,
            [(older, Outcome::Done), (newer, Outcome::Done)],
            "in run_at order"
        );
        Ok(())
    })?
}

#[test]
fn the_spawned_rounds_follow_each_fresh_read() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        with_parking(&s).await?;
        module_job(&s, "1 minute").await?;
        set_status(&s, "suspended").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        assert_eq!(
            worker.pass_admitted(s.acme, Admit::Suspended).await?.parked,
            1
        );
        let unparker = Unparker::new(worker.clone(), UnparkConfig::default())?;
        let task = zn_server::jobs::unpark(Unparking::new(unparker, &s.state), s.state.clone());
        set_status(&s, "active").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        let mut ready = false;
        // A hang guard of 2,000 tries.
        for _ in 0..2000 {
            if holds(&s, &format!("{} = 1", count(&s, "ready")), "ready")
                .await
                .is_ok()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        task.abort();
        assert!(ready, "the round after the read unparked the job");
        Ok(())
    })?
}

// ── a reactivated tenant's missed firing | #994 ──

/// A firing missed during a suspension is due again with the first unpark page after it, instead of
/// waiting for the schedule's next regular time (a month here).
#[test]
fn a_reactivated_tenants_missed_firing_is_due_again() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        with_parking(&s).await?;
        let worker = common::jobs::monthly(&s, &worker)?;
        worker.pass(s.acme).await?;
        let unparker = Unparker::new(worker.clone(), UnparkConfig::default())?;
        let mut unparking = Unparking::new(unparker, &s.state);
        unparking.round(&s.state).await.ok_or("fresh")??;
        set_status(&s, "suspended").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        unparking.round(&s.state).await.ok_or("fresh")??;
        s.owner(&format!(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE tenant_id = {}",
            s.acme.0
        ))
        .await?;
        let pass = worker.pass_admitted(s.acme, Admit::Suspended).await?;
        assert_eq!(pass.ticked.skipped, [EXPIRE]);
        let expire = |what: &str| {
            format!(
                "(SELECT {what} FROM zn_job_schedule WHERE tenant_id = {} AND name = '{EXPIRE}')",
                s.acme.0
            )
        };
        holds(
            &s,
            &expire("missed AND next_at > now() + interval '1 hour'"),
            "missed while suspended",
        )
        .await?;
        set_status(&s, "active").await?;
        zn_server::suspended::refresh(&s.state, DEADLINE).await?;
        unparking.round(&s.state).await.ok_or("fresh")??;
        holds(&s, &expire("missed AND next_at <= now()"), "due again").await?;
        assert_eq!(admits(&s, &worker).await?, [(s.acme, Admit::All)]);
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.ticked.enqueued.len(), 1, "{pass:?}");
        holds(&s, &expire("NOT missed"), "the mark cleared").await
    })?
}
