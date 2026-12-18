//! Fairness across tenants (audit2 F1-F3, docs/decisions.md 2.3): jobs run on one slot per writer
//! with a share per tenant, so a tenant's slow jobs never delay another tenant's, the writers' worth
//! of jobs run at once across tenants, one tenant never holds more than its share while another
//! waits, the loop never waits for a batch, and jobs cut at shutdown are `ready` again at once.
//!
//! The due listing is a stand-in (`Listed`): the tenants a test enqueued into, as the cross-tenant
//! function lists tenants with ready jobs.

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use common::{T1, T2, database, nothing, quick, row};
use zn_jobs::{
    Admit, Config, Due, DuePage, DueTenant, Handler, Handlers, Job, NewJob, RunAs, Running,
    Tenants, Worker, enqueue,
};
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError, Tx};

const T3: TenantId = TenantId(3);

/// Lists its tenants as due on every round, and to the seed walk.
struct Listed(Vec<TenantId>);

impl Due for Listed {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let tenants = self
            .0
            .iter()
            .map(|&tenant| DueTenant {
                tenant,
                admit: Admit::All,
                ready: 10,
                schedules: 0,
            })
            .collect();
        std::future::ready(Ok(DuePage {
            tenants,
            resume: zn_jobs::Resume::default(),
        }))
    }
}

impl Tenants for Listed {
    fn tenants(&self) -> impl Future<Output = Result<Vec<(TenantId, Admit)>, DbError>> + Send {
        std::future::ready(Ok(self.0.iter().map(|&t| (t, Admit::All)).collect()))
    }
}

/// Runs per tenant: how many at once now and at most, and when each job ended.
#[derive(Debug, Clone, Default)]
struct PerTenant {
    hold: HashMap<i64, Duration>,
    /// Holds of single jobs, before their tenant's.
    by_job: HashMap<i64, Duration>,
    state: Arc<Mutex<Counts>>,
    /// Tenants and jobs whose runs wait until [`PerTenant::open`], before their hold.
    gated_tenants: HashSet<i64>,
    gated_jobs: HashSet<i64>,
    gate: Arc<tokio::sync::watch::Sender<bool>>,
}

#[derive(Debug, Default)]
struct Counts {
    now: HashMap<i64, usize>,
    most: HashMap<i64, usize>,
    total_now: usize,
    total_most: usize,
    ended: HashMap<i64, Vec<Instant>>,
    /// Every run that ended, `(tenant, job)`, in the order they ended.
    order: Vec<(i64, i64)>,
}

impl PerTenant {
    fn new(hold: &[(TenantId, Duration)]) -> Self {
        Self {
            hold: hold.iter().map(|(t, d)| (t.0, *d)).collect(),
            by_job: HashMap::new(),
            state: Arc::default(),
            gated_tenants: HashSet::new(),
            gated_jobs: HashSet::new(),
            gate: Arc::new(tokio::sync::watch::Sender::new(false)),
        }
    }

    /// Lets the gated runs go on, now and from now on.
    fn open(&self) {
        self.gate.send_replace(true);
    }

    fn counts<T>(&self, f: impl FnOnce(&Counts) -> T) -> T {
        f(&self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Counts a run down when it ends, also when it is cut: its tenant and its job.
struct Leaving(Arc<Mutex<Counts>>, i64, i64);

impl Drop for Leaving {
    fn drop(&mut self) {
        let mut c = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = c.now.get_mut(&self.1) {
            *n -= 1;
        }
        c.total_now -= 1;
        c.ended.entry(self.1).or_default().push(Instant::now());
        c.order.push((self.1, self.2));
    }
}

impl Handler for PerTenant {
    fn run<'a>(&'a self, job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async move {
            let t = job.tenant.0;
            {
                let mut c = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let now = {
                    let n = c.now.entry(t).or_default();
                    *n += 1;
                    *n
                };
                let most = c.most.entry(t).or_default();
                *most = (*most).max(now);
                c.total_now += 1;
                c.total_most = c.total_most.max(c.total_now);
            }
            let _leaving = Leaving(self.state.clone(), t, job.id);
            if self.gated_tenants.contains(&t) || self.gated_jobs.contains(&job.id) {
                let mut open = self.gate.subscribe();
                drop(open.wait_for(|o| *o).await);
            }
            let hold = self
                .by_job
                .get(&job.id)
                .or_else(|| self.hold.get(&t))
                .copied()
                .unwrap_or_default();
            tokio::time::sleep(hold).await;
            Ok(())
        })
    }
}

async fn enqueue_in(db: &Db, tenant: TenantId, n: usize) -> common::Result<Vec<i64>> {
    let mut ids = Vec::new();
    for _ in 0..n {
        let tx = db.begin(tenant).await?;
        let job = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
        ids.push(enqueue(&tx, &job).await?.ok_or("the key was taken")?);
        tx.commit().await?;
    }
    Ok(ids)
}

fn config() -> Config {
    Config {
        lease: Duration::from_secs(30),
        ..quick()
    }
}

/// Serves `listed` with `worker` until `done` returns true or `within` passes; then stops.
async fn serve_until(
    worker: &Worker,
    listed: &impl Due,
    within: Duration,
    done: impl AsyncFnMut() -> bool,
) -> common::Result<bool> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut done = done;
    let watch = async {
        let until = Instant::now() + within;
        let mut met = false;
        while Instant::now() < until {
            if done().await {
                met = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = stop.send(());
        met
    };
    let serving = worker.serve(listed, async {
        drop(stopped.await);
    });
    let (met, ()) = tokio::join!(watch, serving);
    Ok(met)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_tenant_never_delays_another() -> common::Result {
    let t = database().await?;
    // Three writers: three slots, a share of two per tenant.
    let slow = enqueue_in(t.db(), T1, 5).await?;
    // T1's jobs hold their slots until T2's job ended: if T2 could not run while T1 holds its
    // share, the condition is never met (no duration is measured, rule of fairness.rs).
    let mut handler = PerTenant::new(&[(T1, Duration::ZERO), (T2, Duration::from_millis(10))]);
    handler.gated_tenants.insert(T1.0);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", handler.clone()),
        vec![],
        config(),
    )?;
    let listed = Listed(vec![T1, T2]);
    let mut quick_ids = Vec::new();
    let db = t.db().clone();
    let met = serve_until(&worker, &listed, Duration::from_secs(10), async || {
        // Once T1's slow jobs hold its share, T2 enqueues one job.
        if quick_ids.is_empty() && handler.counts(|c| c.now.get(&T1.0).copied()) == Some(2) {
            quick_ids = enqueue_in(&db, T2, 1).await.unwrap_or_default();
        }
        let t2_ended = !quick_ids.is_empty() && handler.counts(|c| c.ended.contains_key(&T2.0));
        if t2_ended {
            handler.open();
        }
        t2_ended
    })
    .await?;
    assert!(met, "T2's job ran while T1's slow jobs held their share");
    // By order, not by time: T2's job ended before any of T1's.
    let order = handler.counts(|c| c.order.clone());
    let t2_at = order.iter().position(|(t, _)| *t == T2.0);
    let t1_first = order.iter().position(|(t, _)| *t == T1.0);
    assert!(
        t2_at.is_some_and(|t2| t1_first.is_none_or(|t1| t2 < t1)),
        "T2 finished before T1's first slow job: {order:?}"
    );
    let (most_t1, total_most) = handler.counts(|c| (c.most.get(&T1.0).copied(), c.total_most));
    assert_eq!(most_t1, Some(2), "T1 never above its share of two");
    assert!(total_most <= 3, "never above the writers");
    assert_eq!(slow.len(), 5);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_writers_worth_of_jobs_run_at_once_across_tenants() -> common::Result {
    let t = database().await?;
    for tenant in [T1, T2, T3] {
        enqueue_in(t.db(), tenant, 1).await?;
    }
    // Each run holds its slot until all three run at once (no duration is measured: without room
    // for three, the condition is never met).
    let mut handler = PerTenant::new(&[
        (T1, Duration::ZERO),
        (T2, Duration::ZERO),
        (T3, Duration::ZERO),
    ]);
    handler.gated_tenants.extend([T1.0, T2.0, T3.0]);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", handler.clone()),
        vec![],
        config(),
    )?;
    let listed = Listed(vec![T1, T2, T3]);
    let met = serve_until(&worker, &listed, Duration::from_secs(10), async || {
        if handler.counts(|c| c.total_now) == 3 {
            handler.open();
        }
        handler.counts(|c| c.ended.len() == 3)
    })
    .await?;
    assert!(met, "all three ran");
    // Counted overlap, not durations: all three were running at one moment.
    assert_eq!(handler.counts(|c| c.total_most), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_alone_uses_its_whole_share_and_no_batch_is_awaited() -> common::Result {
    let t = database().await?;
    // One slow job and four quick ones of T1, with a share of two: the quick ones go through the
    // second slot one after another while the slow one holds the first (no wait for a batch).
    let ids = enqueue_in(t.db(), T1, 5).await?;
    let mut handler = PerTenant::new(&[(T1, Duration::from_millis(50))]);
    // The slow job holds its slot until the four quick ones ended: a batch wait would never meet
    // the condition (no duration is measured).
    handler.gated_jobs.insert(ids[0]);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", handler.clone()),
        vec![],
        config(),
    )?;
    let listed = Listed(vec![T1]);
    let met = serve_until(&worker, &listed, Duration::from_secs(10), async || {
        let four = handler.counts(|c| c.ended.get(&T1.0).is_some_and(|e| e.len() >= 4));
        if four {
            handler.open();
        }
        four
    })
    .await?;
    assert!(met, "the quick jobs ran");
    let order: Vec<i64> = handler.counts(|c| c.order.iter().map(|(_, job)| *job).collect());
    assert_eq!(
        order.iter().take(4).copied().collect::<HashSet<_>>(),
        ids[1..].iter().copied().collect::<HashSet<_>>(),
        "the four quick jobs ended before the slow one: {order:?}"
    );
    assert_eq!(
        handler.counts(|c| c.most.get(&T1.0).copied()),
        Some(2),
        "alone, it uses its whole share and no more"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_cut_at_shutdown_is_ready_again_once_the_worker_stopped() -> common::Result {
    let t = database().await?;
    let [id] = enqueue_in(t.db(), T1, 1).await?[..] else {
        return Err("one job".into());
    };
    let handler = PerTenant::new(&[(T1, Duration::from_secs(30))]);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", handler.clone()),
        vec![],
        Config {
            grace: Duration::from_millis(100),
            ..config()
        },
    )?;
    let listed = Listed(vec![T1]);
    let met = serve_until(&worker, &listed, Duration::from_secs(10), async || {
        handler.counts(|c| c.now.get(&T1.0).copied()) == Some(1)
    })
    .await?;
    assert!(met, "the job started");
    // `serve` returns after the stop released the cut jobs: read once, no wait measured.
    let state = row(t.db(), T1, id).await?.0;
    assert_eq!(
        state, "ready",
        "released at shutdown, not left to its 30 s lease"
    );
    let error = row(t.db(), T1, id).await?.2.unwrap_or_default();
    assert!(error.starts_with("ZN-J705: "), "{error}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_above_the_pools_is_refused() -> common::Result {
    {
        let t = database().await?;
        // The test pool: three writers, a share of two per tenant.
        let at = |per_tenant| {
            Worker::new(
                t.db().clone(),
                Handlers::new(),
                vec![],
                Config {
                    per_tenant: Some(per_tenant),
                    ..config()
                },
            )
            .map(|w| w.slots().per_key)
            .map_err(|e| e.to_string())
        };
        assert_eq!(at(2), Ok(2), "at the pool's share");
        assert!(
            at(3).is_err_and(|e| e.starts_with("ZN-J708: ")),
            "one above"
        );
        assert!(at(0).is_err_and(|e| e.starts_with("ZN-J708: ")));
        let spread = Worker::new(
            t.db().clone(),
            Handlers::new(),
            vec![],
            Config {
                spread: zn_jobs::MAX_SPREAD + Duration::from_secs(1),
                ..config()
            },
        )
        .map_err(|e| e.to_string());
        assert!(spread.is_err_and(|e| e.starts_with("ZN-J719: ")));
        let default = Worker::new(t.db().clone(), Handlers::new(), vec![], config())?;
        let s = default.slots();
        assert_eq!((s.total, s.per_key, s.in_use), (3, 2, 0));
    }
    Ok(())
}

/// A walk over a fixed set of tenants with their ready jobs, like the listing's ready half: at most
/// `limit` tenants after `after.ready`, wrapping round, and where it stopped. Each tenant reports
/// its own ready count, as the listing does: the worker takes that many slots on a visit (up to the
/// share), so a count of one for a tenant with two jobs would leave its second slot to the next lap
/// of the walk and race the test's wait (it flaked in CI, review 2026-12-19).
struct Walk(Vec<(TenantId, u32)>);

impl Due for Walk {
    fn due(
        &self,
        after: zn_jobs::Resume,
        limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let start = after
            .ready
            .map_or(0, |a| self.0.partition_point(|(t, _)| t.0 <= a.0));
        let take = usize::try_from(limit).unwrap_or(usize::MAX);
        let page: Vec<(TenantId, u32)> = self
            .0
            .iter()
            .skip(start)
            .chain(self.0.iter().take(start))
            .take(take)
            .copied()
            .collect();
        let resume = zn_jobs::Resume {
            ready: page.last().map(|(t, _)| *t),
            ..zn_jobs::Resume::default()
        };
        let tenants = page
            .into_iter()
            .map(|(tenant, ready)| DueTenant {
                tenant,
                admit: Admit::All,
                ready,
                schedules: 0,
            })
            .collect();
        std::future::ready(Ok(DuePage { tenants, resume }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_at_its_share_never_pins_the_tenants_past_the_page() -> common::Result {
    let t = database().await?;
    // T1 holds its share (two of three slots) with slow jobs; 150 other tenants, more than a page
    // (`DUE_PAGE`, 100), have one quick job each and share the last slot.
    enqueue_in(t.db(), T1, 2).await?;
    let others: Vec<TenantId> = (2..=151).map(TenantId).collect();
    for &tenant in &others {
        enqueue_in(t.db(), tenant, 1).await?;
    }
    let handler = PerTenant::new(&[(T1, Duration::from_secs(30))]);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", handler.clone()),
        vec![],
        config(),
    )?;
    let mut all = vec![(T1, 2)];
    all.extend(others.iter().map(|&o| (o, 1)));
    let walk = Walk(all);
    let met = serve_until(&worker, &walk, Duration::from_secs(25), async || {
        handler.counts(|c| others.iter().all(|o| c.ended.contains_key(&o.0)))
    })
    .await?;
    assert!(
        met,
        "every tenant past the first page ran while T1 held its share"
    );
    assert_eq!(handler.counts(|c| c.most.get(&T1.0).copied()), Some(2));
    Ok(())
}

/// Holds each job until opened, then ends it, or panics when `panic`.
#[derive(Clone)]
struct Gate {
    open: Arc<tokio::sync::Notify>,
    started: Arc<std::sync::atomic::AtomicBool>,
    panic: bool,
}

impl Handler for Gate {
    fn run<'a>(&'a self, job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async move {
            self.started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.open.notified().await;
            assert!(!self.panic, "job {} panicked", job.id);
            Ok(())
        })
    }
}

/// Lists T1 by phase: 0 with one ready job, 1 with a due schedule only, 2 not at all.
struct Phased(Arc<std::sync::atomic::AtomicU8>);

impl Due for Phased {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let (ready, schedules) = match self.0.load(std::sync::atomic::Ordering::SeqCst) {
            0 => (1, 0),
            1 => (0, 1),
            _ => (0, 0),
        };
        let tenants = if ready + schedules == 0 {
            Vec::new()
        } else {
            vec![DueTenant {
                tenant: T1,
                admit: Admit::All,
                ready,
                schedules,
            }]
        };
        std::future::ready(Ok(DuePage {
            tenants,
            resume: zn_jobs::Resume::default(),
        }))
    }
}

/// T1's schedule states, read as `zn_app`.
async fn states(db: &Db) -> common::Result<Vec<zn_sql::queue::ScheduleState>> {
    let tx = db.begin(T1).await?;
    let states = zn_sql::queue::schedules(&tx).await?;
    tx.rollback().await?;
    Ok(states)
}

fn epoch_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// T1 runs one job on its whole share (one slot); meanwhile its schedule falls due, so the listing
/// finds it at its share and owes it the tick. Then the listing stops naming T1 at all: only the
/// job's end can tick it, on the slot it frees, whether the job ends or panics.
async fn an_owed_tick_runs_when_the_job_ends(panic: bool) -> common::Result {
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    let t = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let schedules = vec![zn_jobs::Schedule {
        name: "sales:nightly".into(),
        cron_text: "* * * * *".into(),
        cron: zn_engine::cron::Cron::parse("* * * * *")?,
        job: NewJob::new(
            "sales:nightly",
            nothing(),
            RunAs::Role("sales:manager".into()),
        ),
    }];
    // The schedule's state exists, its first firing ahead.
    zn_jobs::tick(t.db(), T1, &schedules).await?;
    enqueue_in(t.db(), T1, 1).await?;
    let gate = Gate {
        open: Arc::new(tokio::sync::Notify::new()),
        started: Arc::new(AtomicBool::new(false)),
        panic,
    };
    let mut c = config();
    c.per_tenant = Some(1);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", gate.clone()),
        schedules,
        c,
    )?;
    let phase = Arc::new(AtomicU8::new(0));
    let listing = Phased(phase.clone());
    let mut stage = 0;
    let mut owed_while_running = false;
    let met = serve_until(&worker, &listing, Duration::from_secs(20), async || {
        match stage {
            // The job runs on T1's only slot: its schedule falls due.
            0 if gate.started.load(Ordering::SeqCst) => {
                let overdue = owner
                    .script(&format!(
                        "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' \
                         WHERE tenant_id = {}",
                        T1.0
                    ))
                    .await;
                if overdue.is_ok() {
                    phase.store(1, Ordering::SeqCst);
                    stage = 1;
                }
                false
            }
            // Listed at its share: the tick is owed, and nothing ticked it yet.
            1 if worker.owed_ticks() == 1 => {
                owed_while_running = states(t.db())
                    .await
                    .is_ok_and(|s| s.iter().all(|st| st.next_at < epoch_now() - 30));
                phase.store(2, Ordering::SeqCst);
                stage = 2;
                gate.open.notify_one();
                false
            }
            // The job ended: its tick ran and nothing is owed.
            2 => {
                worker.owed_ticks() == 0
                    && states(t.db())
                        .await
                        .is_ok_and(|s| s.iter().all(|st| st.next_at > epoch_now() - 30))
            }
            _ => false,
        }
    })
    .await?;
    assert!(owed_while_running, "the tick waited for the job");
    assert!(met, "the job's end ran the owed tick (stage {stage})");
    assert_eq!(worker.owed_ticks(), 0);
    // The firing was enqueued by that tick, and no firing was marked missed.
    let tx = t.db().begin(T1).await?;
    let busy = zn_sql::queue::busy_kinds(&tx, &["sales:nightly".to_owned()]).await?;
    tx.rollback().await?;
    assert_eq!(busy, ["sales:nightly"]);
    assert!(states(t.db()).await?.iter().all(|st| !st.missed));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owed_tick_runs_when_the_tenants_job_ends() -> common::Result {
    an_owed_tick_runs_when_the_job_ends(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owed_tick_runs_when_the_tenants_job_panics() -> common::Result {
    an_owed_tick_runs_when_the_job_ends(true).await
}
