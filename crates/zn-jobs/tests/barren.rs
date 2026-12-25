//! A listed tenant whose due jobs are all of kinds the worker does not run (#598, docs/decisions.md
//! 2.3 "Leases"): its first visit leases nothing, and the rounds after it, however many a job's end
//! or a wake starts, skip it until the next poll, sending no statement; a due schedule is still
//! ticked at once. Counted in the statements the loop sends and in skipped visits, never in time.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{T1, database, nothing, quick};
use zn_jobs::{Admit, Due, DuePage, DueTenant, Handlers, NewJob, RunAs, Worker, enqueue};
use zn_sql::DbError;
use zn_testkit::{Counts, measure};

/// What one visit without a due schedule sends: its lease's transaction, the `BEGIN` with the
/// tenant setting and the lease in one round trip, then `COMMIT` (`tests/budget.rs`, `IDLE` less the
/// tick).
const LEASE_STATEMENTS: u32 = 4;

/// Lists T1 as due on every round (ten jobs, and a due schedule once `schedule` is set), and counts
/// its listings.
#[derive(Default)]
struct Listed {
    listings: AtomicUsize,
    schedule: AtomicBool,
}

impl Due for Listed {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        self.listings.fetch_add(1, Ordering::SeqCst);
        let schedules = u32::from(self.schedule.load(Ordering::SeqCst));
        std::future::ready(Ok(DuePage {
            tenants: vec![DueTenant {
                tenant: T1,
                admit: Admit::All,
                ready: 10,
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
