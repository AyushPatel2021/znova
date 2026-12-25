//! What the worker logs (rule 19, audit2 F4 and F5), captured by a subscriber of this test binary:
//! a module's error text never reaches the log (its code and a digest do), a visit stuck behind a
//! lock ends with `ZN-J709` while the loop goes on, and a burial of jobs no worker ran names their
//! kinds with `ZN-J820` (#598). One test, since the subscriber is process-wide.

mod common;

use std::fmt::{Debug, Write as _};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use common::{T1, database, nothing, quick, row};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use zn_jobs::{
    Admit, Config, Due, DuePage, DueTenant, Failure, Handler, Handlers, Job, NewJob, Outcome,
    RunAs, Running, Tenants, Worker, enqueue,
};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError, Tx};

const CANARY: &str = "canary-91c2-module-text";

/// Every event and span of the process, as `name=value` text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl Capture {
    fn push(&self, line: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
    }

    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        let mut f = Fields(format!("span {}", attrs.metadata().name()));
        attrs.record(&mut f);
        self.push(f.0);
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        let mut f = Fields("record".to_owned());
        values.record(&mut f);
        self.push(f.0);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut f = Fields(format!("event {}", event.metadata().level()));
        event.record(&mut f);
        self.push(f.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| {
        let c = Capture::default();
        // Only this binary installs one.
        let _ = tracing::subscriber::set_global_default(c.clone());
        c
    })
}

/// Fails with the module's own words.
struct Talks;

impl Handler for Talks {
    fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async { Err(Failure::Retry(format!("the logic said: {CANARY}"))) })
    }
}

struct Listed(TenantId);

impl Due for Listed {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        std::future::ready(Ok(DuePage {
            tenants: vec![DueTenant {
                tenant: self.0,
                admit: Admit::All,
                ready: 1,
                schedules: 0,
            }],
            resume: zn_jobs::Resume::default(),
        }))
    }
}

impl Tenants for Listed {
    fn tenants(&self) -> impl Future<Output = Result<Vec<(TenantId, Admit)>, DbError>> + Send {
        std::future::ready(Ok(vec![(self.0, Admit::All)]))
    }
}

async fn add(db: &Db, kind: &str) -> common::Result<i64> {
    let tx = db.begin(T1).await?;
    let job = NewJob::new(kind, nothing(), RunAs::Role("test:worker".into()));
    let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn module_text_stays_out_of_the_log_and_a_stuck_visit_ends_with_its_code() -> common::Result {
    let logs = capture();
    let t = database().await?;

    // A module's error text: in the job's `last_error` (its tenant's administrators read it), never
    // in the log.
    let id = add(t.db(), "talks").await?;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("talks", Talks),
        vec![],
        quick(),
    )?;
    assert_eq!(worker.pass(T1).await?.outcomes, [(id, Outcome::Retried)]);
    let error = row(t.db(), T1, id).await?.2.unwrap_or_default();
    assert!(
        error.contains(CANARY),
        "the text was there to leak: {error}"
    );
    let lines = logs.lines();
    let failed: Vec<&String> = lines.iter().filter(|l| l.contains("job failed")).collect();
    assert_eq!(failed.len(), 1, "the failure was logged: {lines:?}");
    assert!(failed[0].contains("ZN-J703"), "{}", failed[0]);
    assert!(failed[0].contains("error="), "with a digest: {}", failed[0]);
    assert!(
        lines.iter().all(|l| !l.contains(CANARY)),
        "module text in the log: {lines:?}"
    );

    // A visit stuck behind a lock on the queue ends at its bound with `ZN-J709`; once the lock goes,
    // the same loop runs the job.
    let waiting = add(t.db(), "work").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("BEGIN; LOCK TABLE zn_job IN ACCESS EXCLUSIVE MODE")
        .await?;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", common::Recorder::new(common::Act::Succeed)),
        vec![],
        Config {
            visit: Duration::from_millis(300),
            ..quick()
        },
    )?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let listed = Listed(T1);
    let watch = async {
        let started = Instant::now();
        let mut stuck = false;
        while started.elapsed() < Duration::from_secs(5) {
            if logs.lines().iter().any(|l| l.contains("ZN-J709")) {
                stuck = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let released = owner.script("ROLLBACK").await;
        let mut state = String::new();
        while started.elapsed() < Duration::from_secs(10) {
            state = row(t.db(), T1, waiting)
                .await
                .map_or_else(|_| String::new(), |r| r.0);
            if state == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = stop.send(());
        (stuck, released, state)
    };
    let serving = worker.serve(&listed, async {
        drop(stopped.await);
    });
    let ((stuck, released, state), ()) = tokio::join!(watch, serving);
    released?;
    assert!(stuck, "the stuck visit was logged with ZN-J709");
    assert_eq!(
        state, "done",
        "the loop went on and ran the job once the lock was gone"
    );

    // Jobs of two kinds no worker runs, past the grace: the burial's line names both kinds.
    for kind in ["gone:b", "gone:a", "gone:a"] {
        add(t.db(), kind).await?;
    }
    owner
        .script(
            "UPDATE zn_job SET run_at = now() - interval '2 hours' \
             WHERE kind LIKE 'gone:%'",
        )
        .await?;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", common::Recorder::new(common::Act::Succeed)),
        vec![],
        quick(),
    )?;
    assert_eq!(worker.pass(T1).await?.outcomes, [] as [(i64, Outcome); 0]);
    let lines = logs.lines();
    let buried: Vec<&String> = lines.iter().filter(|l| l.contains("ZN-J820")).collect();
    assert_eq!(buried.len(), 1, "{lines:?}");
    assert!(
        buried[0].contains("jobs=3") && buried[0].contains("kinds=gone:a, gone:b"),
        "{}",
        buried[0]
    );
    Ok(())
}
