//! A listed tenant whose due jobs are all of kinds the worker does not run (#598, docs/decisions.md
//! 2.3 "Leases"): its first visit leases nothing, and the rounds after it, however many a job's end
//! or a wake starts, skip it until the next poll, sending no statement; a due schedule is still
//! ticked at once, a visit that finds work clears the skip, and a tenant whose visit got no effect
//! slot is never skipped (rv659: its next effect job is leased on the round the first one's end
//! starts), nor is one whose lease timed out (rv659b), and a listing with more due jobs than its
//! barren visit saw (a job enqueued since) visits it at once (#718; the doubling of the skip is
//! proved in `src/serve/tests.rs`). Counted in the statements the loop sends, visits and skipped
//! visits, never in time.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use common::effect::{Plan, Units, add_units, keyer, units_table};
use common::{Act, Recorder, T1, database, nothing, quick, row};
use tokio::sync::Notify;
use zn_jobs::{Admit, Due, DuePage, DueTenant, Handlers, NewJob, RunAs, Worker, enqueue};
use zn_sql::DbError;
use zn_sql::admin::Admin;
use zn_testkit::{Counts, measure};

/// What one visit without a due schedule sends: its lease's transaction, the `BEGIN` with the
/// tenant setting and the lease in one round trip, then `COMMIT` (`tests/budget.rs`, `IDLE` less the
/// tick).
const LEASE_STATEMENTS: u32 = 4;

/// Lists T1 as due on every round (ten jobs and `more`, and a due schedule while `schedule` is set
/// or for the next `once` listings), and counts its listings.
#[derive(Default)]
struct Listed {
    listings: AtomicUsize,
    schedule: AtomicBool,
    once: AtomicUsize,
    /// Due jobs listed beyond the ten (#718: a job enqueued since the barren visit).
    more: AtomicU32,
}

impl Due for Listed {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        self.listings.fetch_add(1, Ordering::SeqCst);
        let once = self
            .once
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        let schedules = u32::from(self.schedule.load(Ordering::SeqCst) || once);
        std::future::ready(Ok(DuePage {
            tenants: vec![DueTenant {
                tenant: T1,
                admit: Admit::All,
                ready: 10 + self.more.load(Ordering::SeqCst),
                schedules,
            }],
            resume: zn_jobs::Resume::default(),
        }))
    }
}

/// The value of the series `name` (0 when absent).
fn sample(worker: &Worker, series: &str) -> f64 {
    let mut out = String::new();
    zn_obs::text::render(worker.registry(), &[], &mut out);
    out.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

/// Wakes the loop until `listed` has been listed at least `n` times; a hang guard of 2,000 tries.
async fn rounds(worker: &Worker, listed: &Listed, n: usize) -> common::Result {
    for _ in 0..2000 {
        if listed.listings.load(Ordering::SeqCst) >= n {
            return Ok(());
        }
        worker.wake();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(format!(
        "only {} listings of {n}",
        listed.listings.load(Ordering::SeqCst)
    )
    .into())
}

/// Serves `listed` with `worker`, counting what the loop's own task sends, while `drive` runs; then
/// stops.
async fn serve_while(
    worker: &Worker,
    listed: &Listed,
    drive: impl Future<Output = common::Result>,
) -> common::Result<Counts> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let driving = async {
        let driven = drive.await;
        let _ = stop.send(());
        driven
    };
    let serving = measure(worker.serve(listed, async {
        drop(stopped.await);
    }));
    let (driven, ((), sent)) = tokio::join!(driving, serving);
    driven.map(|()| sent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_with_only_unhandled_jobs_is_not_visited_in_a_loop() -> common::Result {
    let t = database().await?;
    // Ten due jobs of a kind no handler runs, inside the grace (a newer release's, say).
    let tx = t.db().begin(T1).await?;
    for _ in 0..10 {
        let job = NewJob::new("gone:kind", nothing(), RunAs::Role("test:worker".into()));
        enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    }
    tx.commit().await?;
    // A poll of an hour: only wakes start rounds here, as job ends do in production.
    let mut config = quick();
    config.poll = Duration::from_hours(1);
    let worker = Worker::new(t.db().clone(), Handlers::new(), vec![], config)?;
    let listed = Listed::default();
    let sent = serve_while(&worker, &listed, rounds(&worker, &listed, 22)).await?;
    let listings = listed.listings.load(Ordering::SeqCst);
    let skipped = sample(&worker, "zn_jobs_visits_skipped_total");
    assert!(listings >= 22, "{listings}");
    assert_eq!(
        f64::from(u32::try_from(listings)?) - skipped,
        1.0,
        "{listings} listings, {skipped} skipped: one visit"
    );
    // That one visit is its lease's transaction (BEGIN with the tenant, the lease, COMMIT;
    // `tests/budget.rs`), nothing more for the rounds after it.
    assert_eq!(sent.statements, LEASE_STATEMENTS, "{sent}");
    // A due schedule is ticked at once, skip or not: every round visits.
    listed.schedule.store(true, Ordering::SeqCst);
    let sent = serve_while(&worker, &listed, rounds(&worker, &listed, listings + 3)).await?;
    assert_eq!(
        sample(&worker, "zn_jobs_visits_skipped_total"),
        skipped,
        "a tenant with a due schedule was skipped"
    );
    assert!(sent.statements > LEASE_STATEMENTS, "{sent}");
    Ok(())
}

/// The visits `worker` made of `listed` so far: listings less skipped visits (one tenant listed).
fn visits(worker: &Worker, listed: &Listed) -> common::Result<f64> {
    let listings = f64::from(u32::try_from(listed.listings.load(Ordering::SeqCst))?);
    Ok(listings - sample(worker, "zn_jobs_visits_skipped_total"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_that_finds_work_clears_the_skip() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    for _ in 0..10 {
        let job = NewJob::new("gone:kind", nothing(), RunAs::Role("test:worker".into()));
        enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    }
    tx.commit().await?;
    let mut config = quick();
    config.poll = Duration::from_hours(1);
    let handlers = Handlers::new().with("work", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], config)?;
    let listed = Listed::default();
    let drive = async {
        // The first visit finds nothing it runs: skipped from then on.
        rounds(&worker, &listed, 5).await?;
        assert_eq!(visits(&worker, &listed)?, 1.0);
        // A job it runs, and one listing with a due schedule (always visited): that visit leases
        // the job and clears the skip, so the next round visits too; that one finds nothing and
        // the skip is back.
        let tx = t.db().begin(T1).await?;
        let work = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
        let id = enqueue(&tx, &work).await?.ok_or("the key was taken")?;
        tx.commit().await?;
        listed.once.store(1, Ordering::SeqCst);
        let before = listed.listings.load(Ordering::SeqCst);
        rounds(&worker, &listed, before + 12).await?;
        assert_eq!(listed.once.load(Ordering::SeqCst), 0);
        assert_eq!(
            visits(&worker, &listed)?,
            3.0,
            "the first visit, the schedule's, and the one after it"
        );
        for _ in 0..2000 {
            if row(t.db(), T1, id).await?.0 == "done" {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err("the job the schedule's visit leased never ran".into())
    };
    Box::pin(serve_while(&worker, &listed, Box::pin(drive))).await?;
    Ok(())
}

const SEND: &str = "test:send";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_short_of_an_effect_slot_is_never_skipped() -> common::Result {
    let t = database().await?;
    units_table(t.owner_url()).await?;
    let mut ids = Vec::new();
    for first in [1, 2] {
        let tx = t.db().begin(T1).await?;
        let job = NewJob::new(SEND, nothing(), RunAs::Role("test:sender".into()));
        let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
        tx.commit().await?;
        add_units(t.owner_url(), T1, id, first, 1).await?;
        ids.push(id);
    }
    // Every perform waits at the gate; one effect slot for the tenant; a poll of an hour, so only
    // wakes and job ends start rounds.
    let gate = Arc::new(Notify::new());
    let units = Units::new(Plan {
        gate: Some(gate.clone()),
        ..Plan::default()
    });
    let mut config = quick();
    config.poll = Duration::from_hours(1);
    config.lease = Duration::from_secs(30);
    config.visit = Duration::from_secs(10);
    config.effects_per_tenant = Some(1);
    let handlers = Handlers::new()
        .with_effect_keys(keyer())
        .with_effect(SEND, units.clone());
    let worker = Worker::new(t.db().clone(), handlers, vec![], config)?;
    let listed = Listed::default();
    let states = async || -> common::Result<Vec<String>> {
        let mut out = Vec::new();
        for id in &ids {
            out.push(row(t.db(), T1, *id).await?.0);
        }
        Ok(out)
    };
    let drive = async {
        // The first job holds the tenant's one effect slot at the gate.
        for _ in 0..2000 {
            if worker.effects().in_use == 1 {
                break;
            }
            worker.wake();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(worker.effects().in_use, 1, "the first job holds the slot");
        // Rounds meanwhile visit the tenant with no effect slot to give: their leases take
        // nothing, which must not mark it to skip.
        let before = listed.listings.load(Ordering::SeqCst);
        rounds(&worker, &listed, before + 5).await?;
        assert_eq!(sample(&worker, "zn_jobs_visits_skipped_total"), 0.0);
        // The first job ends: the round its end starts (no wake from here on) leases the second.
        let woke = listed.listings.load(Ordering::SeqCst);
        gate.notify_one();
        for _ in 0..2000 {
            let now = states().await?;
            if !now.iter().any(|s| s == "ready") {
                assert!(
                    listed.listings.load(Ordering::SeqCst) > woke,
                    "leased on a round after the first job's end"
                );
                gate.notify_one();
                assert_eq!(sample(&worker, "zn_jobs_visits_skipped_total"), 0.0);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(format!("the second job was never leased: {:?}", states().await?).into())
    };
    Box::pin(serve_while(&worker, &listed, Box::pin(drive))).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_whose_lease_timed_out_is_never_skipped() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    let work = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
    let id = enqueue(&tx, &work).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    // Every lease waits behind this lock until the visit's bound ends it: an empty lease that says
    // nothing about the tenant's jobs.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("BEGIN; LOCK TABLE zn_job IN ACCESS EXCLUSIVE MODE")
        .await?;
    let mut config = quick();
    // A short poll: a timed-out visit's lease may still be queued behind the lock on its dropped
    // connection, take the job when the lock goes and hold it until that connection closes, so the
    // visit right after can find nothing and skip the tenant for one poll, as designed.
    config.poll = Duration::from_millis(500);
    config.visit = Duration::from_millis(300);
    let handlers = Handlers::new().with("work", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], config)?;
    let listed = Listed::default();
    let drive = async {
        // Three rounds, each visit's lease timed out: none marks the tenant to skip.
        rounds(&worker, &listed, 3).await?;
        assert_eq!(sample(&worker, "zn_jobs_visits_skipped_total"), 0.0);
        owner.script("ROLLBACK").await?;
        // Once the lock is gone (and at most a poll later), a round leases and runs the job.
        for _ in 0..2000 {
            if row(t.db(), T1, id).await?.0 == "done" {
                return Ok(());
            }
            worker.wake();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let last = row(t.db(), T1, id).await?;
        Err(format!("the job never ran once the lock was gone: {last:?}").into())
    };
    Box::pin(serve_while(&worker, &listed, Box::pin(drive))).await?;
    Ok(())
}

// ── a listing with more due jobs ends the skip | back-off (#718) ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_enqueued_for_a_skipped_tenant_ends_its_skip() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    for _ in 0..10 {
        let job = NewJob::new("gone:kind", nothing(), RunAs::Role("test:worker".into()));
        enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    }
    tx.commit().await?;
    // A poll of an hour and a longest skip of an hour: without the listing's count the job below
    // would wait an hour.
    let mut config = quick();
    config.poll = Duration::from_hours(1);
    config.barren_max = zn_jobs::MAX_BARREN_SKIP;
    let handlers = Handlers::new().with("work", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], config)?;
    let listed = Listed::default();
    let drive = async {
        rounds(&worker, &listed, 5).await?;
        assert_eq!(
            visits(&worker, &listed)?,
            1.0,
            "skipped after its first visit"
        );
        // A job it runs is enqueued; the listing shows one due job more (no due schedule).
        let tx = t.db().begin(T1).await?;
        let work = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
        let id = enqueue(&tx, &work).await?.ok_or("the key was taken")?;
        tx.commit().await?;
        listed.more.store(1, Ordering::SeqCst);
        let before = listed.listings.load(Ordering::SeqCst);
        rounds(&worker, &listed, before + 12).await?;
        // That listing visits it and leases the job (the skip cleared), the next visits too and
        // finds nothing, and from then on it is skipped again.
        assert_eq!(
            visits(&worker, &listed)?,
            3.0,
            "the first visit, the one the count started, and the one after it"
        );
        for _ in 0..2000 {
            if row(t.db(), T1, id).await?.0 == "done" {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err("the job enqueued for the skipped tenant never ran".into())
    };
    Box::pin(serve_while(&worker, &listed, Box::pin(drive))).await?;
    Ok(())
}
