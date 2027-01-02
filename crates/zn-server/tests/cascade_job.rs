//! The delete job, part 1 (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b): the
//! start behind the edge guard, the gate and the live job cap; the handler walking a job's reach,
//! fencing it and moving it into `checking` one job per tenant; the adoption of another release's
//! job; a refused job's clean-up and retention, resumed by a new worker after a stop; a start
//! refused by the cap or the gate rolling the caller's writes back and keeping the dead jobs it
//! refused in a fresh transaction (#954); the gate after a renamed
//! table; the jobs route. Jobs run through the server's own
//! worker (`zn_server::jobs::worker`), one pass at a time; a job that waits is made due again by
//! hand, so no test waits on a clock.

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::jobs::{job, job as job_state, quick, worker_of};
use common::{ACME, BETA, OTHER, Result, Server, USER};
use serde_json::{Value as Json, json};
use zn_jobs::Worker;
use zn_server::cascade::edges::relied;
use zn_server::cascade::start::Answer;
use zn_server::error::ApiError;
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::cascade::{Clean, Cursor, JobRow, JobState};
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Value};
use zn_testkit::{Budget, measure};

/// The demo fixture with the queue, the walk's migration and the planner's schema, and the
/// server's worker on its own pool.
async fn setup() -> Result<(Server, Worker)> {
    let s = Server::new().await?;
    let worker = worker_of(&s, quick()).await?;
    zn_server::migrate::run(s.db.owner_url(), &[zn_sql::cascade::walk_migrations()?]).await?;
    s.state.set_cascade_schema("public".to_owned());
    Ok((s, worker))
}

fn ident(name: &str) -> Result<Ident> {
    Ok(Ident::new(name)?)
}

/// An item of ACME with `notes` notes: its id and theirs.
async fn item_with_notes(s: &Server, title: &str, notes: usize) -> Result<(i64, Vec<i64>)> {
    let item = s
        .create(ACME, USER, "demo:item", &json!({ "title": title }))
        .await?;
    let mut ids = Vec::new();
    for n in 0..notes {
        ids.push(
            s.create(
                ACME,
                USER,
                "demo:note",
                &json!({ "item": item, "text": format!("note {n}") }),
            )
            .await?,
        );
    }
    Ok((item, ids))
}

/// Starts a delete job of items `ids` in ACME for user `starter`: committed when it started,
/// settled when the gate or the cap refused it (rolled back, the dead jobs its statement refused
/// refused again alone), rolled back on an error.
async fn start(
    s: &Server,
    ids: &[i64],
    starter: i64,
) -> Result<std::result::Result<i64, ApiError>> {
    let root = s
        .state
        .registry()
        .model("demo:item")
        .ok_or("demo:item")?
        .handle();
    let tx = s.db.db().begin(s.acme).await?;
    match zn_server::cascade::start::start(&s.state, &tx, root, ids, Some(starter)).await {
        Ok(Answer::Started(id)) => {
            tx.commit().await?;
            Ok(Ok(id))
        }
        Ok(Answer::Refused(r)) => Ok(Err(r.settle(&s.state, tx).await)),
        Err(e) => {
            tx.rollback().await?;
            Ok(Err(e))
        }
    }
}

async fn started(s: &Server, ids: &[i64], starter: i64) -> Result<i64> {
    start(s, ids, starter)
        .await?
        .map_err(|e| format!("{} {}", e.code, e.message).into())
}

/// Job `id` of ACME, or `None` once its row went.
async fn row(s: &Server, id: i64) -> Result<Option<JobRow>> {
    let tx = s.db.db().begin(s.acme).await?;
    let row = tx.cascade_job(id).await?;
    tx.rollback().await?;
    Ok(row)
}

async fn live_row(s: &Server, id: i64) -> Result<JobRow> {
    row(s, id)
        .await?
        .ok_or_else(|| format!("job {id} is gone").into())
}

/// Runs the worker over ACME until job `id` satisfies `done` (its row, `None` once gone), making
/// its queue job due again after every pass that left it waiting. At most 100 passes (a hang
/// guard; nothing is timed).
async fn drive(
    s: &Server,
    worker: &Worker,
    id: i64,
    done: impl Fn(Option<&JobRow>) -> bool,
) -> Result<Option<JobRow>> {
    for _ in 0..100 {
        let now = row(s, id).await?;
        if done(now.as_ref()) {
            return Ok(now);
        }
        if let Some(q) = now.as_ref().and_then(|r| r.queue_job) {
            due(s, q).await?;
        }
        worker.pass(s.acme).await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(format!("job {id} never got there: {:?}", row(s, id).await?).into())
}

fn in_state(state: JobState) -> impl Fn(Option<&JobRow>) -> bool {
    move |r| r.is_some_and(|r| r.state == state)
}

/// Queue job `q` of ACME due now, when it waits.
async fn due(s: &Server, q: i64) -> Result {
    let t = s.acme.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false); \
         UPDATE zn_job SET run_at = now() WHERE tenant_id = {t} AND id = {q} AND state = 'ready';"
    ))
    .await
}

/// Runs `sql` on job `id`'s row of ACME as the owner.
async fn set_job(s: &Server, id: i64, set: &str) -> Result {
    let t = s.acme.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false); \
         UPDATE zn_cascade SET {set} WHERE tenant_id = {t} AND id = {id};"
    ))
    .await
}

fn col(alias: &str, c: &str) -> Result<Col> {
    Ok(Col {
        alias: ident(alias)?,
        column: ident(c)?,
    })
}

/// The work rows of job `id` in `tenant` as `(model, id, round)`, read as the application role.
async fn work(s: &Server, tenant: TenantId, id: i64) -> Result<Vec<(String, i64, i64)>> {
    let rows =
        s.db.db()
            .select(&Select {
                tenant,
                from: TableRef {
                    table: ident("zn_cascade_work")?,
                    alias: ident("w")?,
                },
                columns: vec![col("w", "model")?, col("w", "id")?, col("w", "round")?],
                filter: Cond::Cmp {
                    col: col("w", "job")?,
                    op: CmpOp::Eq,
                    value: Value::Int(id),
                },
                order: vec![],
                limit: Some(10_000),
                offset: None,
            })
            .await?;
    let mut out: Vec<(String, i64, i64)> = rows
        .iter()
        .map(|r| match r.as_slice() {
            [
                Some(Value::Text(m)),
                Some(Value::Int(i)),
                Some(Value::Int(round)),
            ] => Ok((m.clone(), *i, *round)),
            other => Err(format!("a work row {other:?}")),
        })
        .collect::<std::result::Result<_, _>>()?;
    out.sort();
    Ok(out)
}

/// How many rows of `table` ACME holds, read as the application role.
async fn count(s: &Server, table: &str) -> Result<usize> {
    let rows =
        s.db.db()
            .select(&Select {
                tenant: s.acme,
                from: TableRef {
                    table: ident(table)?,
                    alias: ident("t")?,
                },
                columns: vec![col("t", "tenant_id")?],
                filter: Cond::True,
                order: vec![],
                limit: Some(10_000),
                offset: None,
            })
            .await?;
    Ok(rows.len())
}

fn refused(answer: std::result::Result<i64, ApiError>, code: &str) {
    match answer {
        Ok(id) => panic!("job {id} started, {code} expected"),
        Err(e) => {
            assert_eq!(
                (e.status, e.code),
                (StatusCode::SERVICE_UNAVAILABLE, code),
                "{}",
                e.message
            );
            assert_eq!(e.retry_after, Some(Duration::from_secs(1)));
        }
    }
}

// ── the start ──

#[test]
fn a_started_job_walks_its_reach_and_waits_in_checking() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, notes) = item_with_notes(&s, "Lamp", 2).await?;
        let (other, _) = item_with_notes(&s, "Desk", 1).await?;
        // The guard and the gated insert: two statements in one round trip, then the commit.
        let root = s
            .state
            .registry()
            .model("demo:item")
            .ok_or("demo:item")?
            .handle();
        let tx = s.db.db().begin(s.acme).await?;
        let (id, sent) = measure(zn_server::cascade::start::start(
            &s.state,
            &tx,
            root,
            &[item],
            Some(7),
        ))
        .await;
        Budget {
            statements: 2,
            round_trips: 1,
        }
        .check("the start", sent)?;
        let Answer::Started(id) = id.map_err(|e| e.message)? else {
            return Err("the start was refused".into());
        };
        tx.commit().await?;
        let row = live_row(&s, id).await?;
        assert_eq!(row.state, JobState::Walking);
        assert_eq!(job(&s, row.queue_job.ok_or("queue job")?).await?.0, "ready");
        let before = s.state.cascade_jobs().cascade_jobs();
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        assert_eq!(checking.cursor, Some(Cursor::Zero));
        // Two generations: the roots at round 0, the notes restamped by the second one (round 2).
        let mut want = vec![("demo_item".to_owned(), item, 0)];
        want.extend(notes.iter().map(|n| ("demo_note".to_owned(), *n, 2)));
        want.sort();
        assert_eq!(work(&s, s.acme, id).await?, want);
        assert!(
            work(&s, s.acme, id)
                .await?
                .iter()
                .all(|(m, i, _)| (m.as_str(), *i) != ("demo_item", other)),
            "another item is out of reach"
        );
        let after = s.state.cascade_jobs().cascade_jobs();
        assert!(after.generations >= before.generations + 2, "{after:?}");
        assert!(
            after.walk > before.walk && after.fence > before.fence,
            "{after:?}"
        );
        assert!(after.phase > before.phase, "{after:?}");
        // Waiting for step 6: its queue job is ready later, not done.
        assert_eq!(
            job(&s, checking.queue_job.ok_or("queue job")?).await?.0,
            "ready"
        );
        Ok(())
    })?
}

#[test]
fn start_while_edge_lock_held_h445_retry_after_1() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        // The install's foreign key stage holds the edge lock exclusive for its whole run.
        let install = Admin::connect(s.db.owner_url()).await?;
        install
            .script(&format!(
                "SELECT pg_advisory_lock({})",
                zn_sql::cascade::EDGE_LOCK
            ))
            .await?;
        refused(start(&s, &[item], 7).await?, "ZN-H445");
        assert_eq!(count(&s, "zn_cascade").await?, 0);
        assert_eq!(count(&s, "zn_job").await?, 0);
        // Released and awaited before the next start: dropping the connection does not wait for
        // Postgres to end its session, so the next start could still see the lock (#946).
        install
            .script(&format!(
                "SELECT pg_advisory_unlock({})",
                zn_sql::cascade::EDGE_LOCK
            ))
            .await?;
        drop(install);
        // Once it ends, the start goes through.
        started(&s, &[item], 7).await?;
        Ok(())
    })?
}

#[test]
fn start_fk_by_owner_sql_h445_writes_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        // A foreign key this release's planner never made, into a table the job reaches.
        s.owner(
            "ALTER TABLE demo_note ADD CONSTRAINT demo_note__extra__fk \
             FOREIGN KEY (tenant_id, item) REFERENCES demo_item (tenant_id, id) NOT VALID",
        )
        .await?;
        refused(start(&s, &[item], 7).await?, "ZN-H445");
        assert_eq!(count(&s, "zn_cascade").await?, 0);
        assert_eq!(count(&s, "zn_cascade_work").await?, 0);
        assert_eq!(count(&s, "zn_job").await?, 0);
        s.owner("ALTER TABLE demo_note DROP CONSTRAINT demo_note__extra__fk")
            .await?;
        started(&s, &[item], 7).await?;
        Ok(())
    })?
}

#[test]
fn the_live_job_cap_refuses_with_h528() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        s.state.set_cascade_live_jobs(1);
        let (a, _) = item_with_notes(&s, "Lamp", 0).await?;
        let (b, _) = item_with_notes(&s, "Desk", 0).await?;
        started(&s, &[a], 7).await?;
        refused(start(&s, &[b], 7).await?, "ZN-H528");
        assert_eq!(count(&s, "zn_cascade").await?, 1);
        assert_eq!(count(&s, "zn_job").await?, 1);
        Ok(())
    })?
}

/// What every model of `s`'s registry relies on matches the foreign keys Postgres holds.
async fn edges_match_every_model(s: &Server, schema: &str) -> Result<usize> {
    let registry = s.state.registry();
    let tx = s.db.db().begin(s.acme).await?;
    let mut checked = 0;
    for model in registry.models() {
        let relied = relied(registry, s.state.plan(), &[], model.handle()).ok_or("relied")?;
        assert!(
            tx.cascade_edges_match(&relied.reach(schema)).await?,
            "{}: {:?}",
            model.id,
            relied.expected
        );
        checked += 1;
    }
    tx.rollback().await?;
    Ok(checked)
}

#[test]
fn expected_edges_equal_pg_constraint_full_fixture() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        assert!(edges_match_every_model(&s, "public").await? >= 8);
        let (shop, _) = common::shop::shop(false).await?;
        assert!(edges_match_every_model(&shop, "public").await? >= 5);
        Ok(())
    })?
}

// ── the handler ──

#[test]
fn a_refused_job_is_cleared_kept_then_forgotten() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 2).await?;
        let id = started(&s, &[item], 7).await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        // The install's breaker refuses it before its point of no return (its cursor left as it
        // was).
        set_job(&s, id, "state = 'refused', code = 'ZN-M091'").await?;
        let kept = drive(&s, &worker, id, |r| {
            r.is_some_and(|r| {
                matches!(
                    r.cursor,
                    Some(Cursor::Refused {
                        clean: Clean::Kept,
                        ..
                    })
                )
            })
        })
        .await?
        .ok_or("gone")?;
        assert_eq!(kept.state, JobState::Refused);
        assert_eq!(work(&s, s.acme, id).await?, []);
        // Its records are writable again.
        let (status, read) = s.get(ACME, USER, "demo:item", item).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                item,
                &json!({ "version": read["record"]["version"], "values": { "title": "Lit" } }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        // Kept until its retention ends (moved back on the database clock), then its row goes.
        let queue = kept.queue_job.ok_or("queue job")?;
        let before = s.state.cascade_jobs().cascade_jobs().refused_cleared;
        set_job(&s, id, "updated_at = now() - interval '9000 hours'").await?;
        drive(&s, &worker, id, |r| r.is_none()).await?;
        assert_eq!(job(&s, queue).await?.0, "done");
        assert_eq!(
            s.state.cascade_jobs().cascade_jobs().refused_cleared,
            before + 1
        );
        Ok(())
    })?
}

#[test]
fn a_dead_job_in_checking_lets_the_next_delete_through() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (a, _) = item_with_notes(&s, "Lamp", 1).await?;
        let (b, _) = item_with_notes(&s, "Desk", 1).await?;
        let first = started(&s, &[a], 7).await?;
        let checking = drive(&s, &worker, first, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        // Its queue job is buried before its point of no return, after the second start, so the
        // start's own refusal cannot see it: the second job's phase move refuses it (#936).
        let queue = checking.queue_job.ok_or("queue job")?;
        let second = started(&s, &[b], 7).await?;
        let t = s.acme.0;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             UPDATE zn_job SET state = 'dead' WHERE tenant_id = {t} AND id = {queue};"
        ))
        .await?;
        drive(&s, &worker, second, in_state(JobState::Checking)).await?;
        // The dead one was refused and its queue job made ready for the clean-up.
        let gone = live_row(&s, first).await?;
        assert_eq!(gone.state, JobState::Refused);
        assert_ne!(job(&s, queue).await?.0, "dead");
        // Its clean-up runs, and its records are writable again.
        drive(&s, &worker, first, |r| {
            r.is_some_and(|r| {
                matches!(
                    r.cursor,
                    Some(Cursor::Refused {
                        clean: Clean::Kept,
                        ..
                    })
                )
            })
        })
        .await?;
        let (status, read) = s.get(ACME, USER, "demo:item", a).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                a,
                &json!({ "version": read["record"]["version"], "values": { "title": "Lit" } }),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    })?
}

#[test]
fn the_phase_waits_behind_another_job_and_behind_the_install() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (a, _) = item_with_notes(&s, "Lamp", 1).await?;
        let (b, _) = item_with_notes(&s, "Desk", 1).await?;
        let first = started(&s, &[a], 7).await?;
        drive(&s, &worker, first, in_state(JobState::Checking)).await?;
        let second = started(&s, &[b], 7).await?;
        let ahead_before = s.state.cascade_jobs().cascade_jobs().ahead_waits;
        // One job per tenant in the phase: the second waits behind the first.
        drive(&s, &worker, second, |r| {
            r.is_some_and(|r| r.cursor == Some(Cursor::Await))
        })
        .await?;
        let mut waited = false;
        for _ in 0..20 {
            due(&s, live_row(&s, second).await?.queue_job.ok_or("queue")?).await?;
            worker.pass(s.acme).await?;
            if s.state.cascade_jobs().cascade_jobs().ahead_waits > ahead_before {
                waited = true;
                break;
            }
        }
        assert!(waited, "the second job waited behind the first");
        assert_eq!(live_row(&s, second).await?.state, JobState::Fencing);
        // The first is let go; the install now holds the contract lock: the move waits again.
        set_job(&s, first, "state = 'refused'").await?;
        let install = Admin::connect(s.db.owner_url()).await?;
        install
            .script(&format!(
                "SELECT pg_advisory_lock({})",
                zn_sql::cascade::CONTRACT_LOCK
            ))
            .await?;
        let install_before = s.state.cascade_jobs().cascade_jobs().install_waits;
        due(&s, live_row(&s, second).await?.queue_job.ok_or("queue")?).await?;
        worker.pass(s.acme).await?;
        assert!(s.state.cascade_jobs().cascade_jobs().install_waits > install_before);
        assert_eq!(live_row(&s, second).await?.state, JobState::Fencing);
        // Released and awaited before the next move (#946).
        install
            .script(&format!(
                "SELECT pg_advisory_unlock({})",
                zn_sql::cascade::CONTRACT_LOCK
            ))
            .await?;
        drop(install);
        drive(&s, &worker, second, in_state(JobState::Checking)).await?;
        Ok(())
    })?
}

#[test]
fn another_releases_edges_are_adopted_and_a_wrong_catalog_waits() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        let zeros = format!("'\\x{}'::bytea", "00".repeat(32));
        // Another release started it: this one adopts it and walks it again from its roots.
        let before = s.state.cascade_jobs().cascade_jobs();
        set_job(&s, id, &format!("edges = {zeros}")).await?;
        let adopted = drive(&s, &worker, id, |r| {
            r.is_some_and(|r| r.edges != [0; 32] && r.state == JobState::Checking)
        })
        .await?
        .ok_or("gone")?;
        assert!(adopted.round > 2, "walked again: round {}", adopted.round);
        assert!(s.state.cascade_jobs().cascade_jobs().adoptions > before.adoptions);
        // While Postgres holds a key neither release expects, nobody adopts it: it waits, counted.
        set_job(&s, id, &format!("edges = {zeros}")).await?;
        s.owner(
            "ALTER TABLE demo_note ADD CONSTRAINT demo_note__extra__fk \
             FOREIGN KEY (tenant_id, item) REFERENCES demo_item (tenant_id, id) NOT VALID",
        )
        .await?;
        due(&s, adopted.queue_job.ok_or("queue")?).await?;
        worker.pass(s.acme).await?;
        let after = s.state.cascade_jobs().cascade_jobs();
        assert!(after.wrong_release > before.wrong_release, "{after:?}");
        let waiting = live_row(&s, id).await?;
        assert_eq!(
            (waiting.edges, waiting.state),
            ([0; 32], JobState::Checking)
        );
        Ok(())
    })?
}

// ── the jobs route ──

/// `GET /api/v1/jobs/{id}` on `host` as `user`, with what it sent.
async fn read(
    s: &Server,
    host: &str,
    user: &str,
    id: &str,
) -> Result<(StatusCode, Json, zn_testkit::Counts)> {
    let path = format!("/api/v1/jobs/{id}");
    let (answer, sent) = measure(s.call(Method::GET, host, &path, Some(user), None)).await;
    let (status, mut body) = answer?;
    // Each answer's own request id is no part of what it says about the job.
    if let Some(m) = body.as_object_mut() {
        m.remove("request");
    }
    Ok((status, body, sent))
}

#[test]
fn jobs_route_reads_only_the_starters_job_in_one_statement() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        // The warm-up: fills the host and time-zone caches.
        s.get(ACME, USER, "demo:item", item).await?;
        let one = Budget {
            statements: 1,
            round_trips: 1,
        };
        let (status, body, sent) = read(&s, ACME, USER, &id.to_string()).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({ "kind": "delete", "state": "walking", "done": 0 })
        );
        one.check("the starter's read", sent)?;
        // No record value ever: ids, states and codes only.
        assert!(!body.to_string().contains("Lamp"));
        // Another user's job, a missing id and another tenant's id: the same answer, the same
        // one statement.
        let (status, missing, sent) = read(&s, ACME, USER, "987654321").await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(missing["code"], "ZN-H518", "{missing}");
        one.check("a missing job", sent)?;
        let (status, theirs, sent) = read(&s, ACME, OTHER, &id.to_string()).await?;
        assert_eq!((status, &theirs), (StatusCode::NOT_FOUND, &missing));
        one.check("another user's job", sent)?;
        // Its own warm-up first: the other host's and its user's caches.
        s.get(BETA, USER, "demo:item", item).await?;
        let (status, elsewhere, sent) = read(&s, BETA, USER, &id.to_string()).await?;
        assert_eq!((status, &elsewhere), (StatusCode::NOT_FOUND, &missing));
        one.check("another tenant's id", sent)?;
        // A malformed id sends nothing.
        for bad in ["0", "-3", "x", "1.5"] {
            let (status, body, sent) = read(&s, ACME, USER, bad).await?;
            assert_eq!((status, &body), (StatusCode::NOT_FOUND, &missing), "{bad}");
            Budget {
                statements: 0,
                round_trips: 0,
            }
            .check("a malformed id", sent)?;
        }
        Ok(())
    })?
}

#[test]
fn jobs_route_names_the_job_ahead_only_to_its_starter() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let mut items = Vec::new();
        for title in ["Lamp", "Desk", "Shelf"] {
            items.push(item_with_notes(&s, title, 0).await?.0);
        }
        let mine = started(&s, &items[..1], 7).await?;
        let also_mine = started(&s, &items[1..2], 7).await?;
        let theirs = started(&s, &items[2..], 8).await?;
        let path = mine.to_string();
        // Behind the caller's own job in the phase: named, with its state.
        set_job(&s, also_mine, "state = 'checking'").await?;
        set_job(&s, mine, &format!("state = 'fencing', ahead = {also_mine}")).await?;
        let (_, body, _) = read(&s, ACME, USER, &path).await?;
        assert_eq!(
            body["waiting"],
            json!({ "job": also_mine, "state": "checking" })
        );
        // Behind another user's job: named by nothing.
        set_job(&s, theirs, "state = 'checking', code = 'ZN-J732'").await?;
        set_job(&s, mine, &format!("ahead = {theirs}")).await?;
        let (_, body, _) = read(&s, ACME, USER, &path).await?;
        assert_eq!(
            body["waiting"],
            json!({ "detail": "behind another delete job of this tenant" })
        );
        assert!(!body.to_string().contains(&theirs.to_string()));
        assert!(!body.to_string().contains("ZN-J732"));
        // A mark the next move retries: the job ahead no longer holds it back.
        set_job(&s, theirs, "state = 'refused'").await?;
        let (_, body, _) = read(&s, ACME, USER, &path).await?;
        assert_eq!(body["waiting"], json!({ "retrying": true }));
        Ok(())
    })?
}

// ── the jobs route refuses a held tenant (rule 19) ──

/// The lists the holds need beside the queue: the install executor's tables, the across role's
/// listings and the held tenants' listing.
fn hold_lists() -> Result<Vec<Vec<zn_sql::ddl::FrameworkMigration>>> {
    let app = common::app_role()?;
    let across = zn_sql::ddl::AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    Ok(vec![
        zn_install::framework_migrations(&app)?,
        zn_jobs::framework_migrations(&app)?,
        zn_sql::across::framework_migrations(&app, &across)?,
        zn_sql::across::held_migrations(&app, &across)?,
    ])
}

/// A held tenant's jobs route answers `503 ZN-H426` and sends nothing, even to the job's own
/// starter; once the hold goes the same read answers the job again.
#[test]
fn jobs_route_refuses_a_held_tenant_and_sends_nothing() -> Result {
    zn_sql::block_on(held_tenant())?
}

async fn held_tenant() -> Result {
    let (s, _worker) = setup().await?;
    zn_server::migrate::run(s.db.owner_url(), &hold_lists()?).await?;
    let (item, _) = item_with_notes(&s, "held", 1).await?;
    let job = started(&s, &[item], 7).await?;
    // The warm-up: fills the host and time-zone caches.
    s.get(ACME, USER, "demo:item", item).await?;
    let deadline = Duration::from_secs(10);
    s.owner(&format!(
        "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({}, 'ZN-M090', \
         'a shipped record broke a check')",
        s.acme.0
    ))
    .await?;
    zn_server::holds::refresh(&s.state, deadline)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let (status, body, sent) = read(&s, ACME, USER, &job.to_string()).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("ZN-H426"))
    );
    assert_eq!(sent.statements, 0, "nothing sent for a held tenant");
    s.owner(&format!(
        "DELETE FROM zn_tenant_hold WHERE tenant_id = {}",
        s.acme.0
    ))
    .await?;
    zn_server::holds::refresh(&s.state, deadline)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let (status, body, _) = read(&s, ACME, USER, &job.to_string()).await?;
    assert_eq!(
        (status, body["kind"].as_str()),
        (StatusCode::OK, Some("delete"))
    );
    Ok(())
}

// ── re-walks behind a writer in flight, the job's role, the log canary (rules 8 and 19) ──

/// Writes `values` over note `id` of ACME as `USER`: the answer's status and body.
async fn write_note(s: &Server, id: i64, values: &Json) -> Result<(StatusCode, Json)> {
    let (status, read) = s.get(ACME, USER, "demo:note", id).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    s.patch(
        ACME,
        USER,
        "demo:note",
        id,
        &json!({ "version": read["record"]["version"], "values": values }),
    )
    .await
}

/// Runs `check`, a `DO` block raising when its condition does not hold yet, until it holds: one
/// check a round trip, at most 100,000 (a hang guard; nothing is timed).
async fn until_holds(watcher: &Admin, check: &str) -> Result {
    for _ in 0..100_000 {
        if watcher.script(check).await.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err(format!("never held: {check}").into())
}

/// A writer whose transaction took its id before the job started moves one note of the walked
/// item to another item and one note of that item under it. The fence waits for it (a pass while
/// it runs leaves the job fencing, holding no transaction between pages); once it commits, the
/// re-walk joins the note that came in and lets the one that left go in an escapee page, then
/// fences again (it found a joiner), walks a third time finding nothing new, and moves into
/// `checking`. The joiner is frozen; the escapee is writable again.
#[test]
fn rewalk_joins_and_lets_go_what_a_writer_in_flight_moved() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (lamp, lamps) = item_with_notes(&s, "Lamp", 2).await?;
        let (desk, desks) = item_with_notes(&s, "Desk", 1).await?;
        let [leaves, stays] = lamps[..] else {
            return Err("two notes".into());
        };
        let [comes] = desks[..] else {
            return Err("one note".into());
        };
        let t = s.acme.0;
        let writer = Admin::connect(s.db.owner_url()).await?;
        writer
            .script(&format!(
                "SET application_name = 'zn_writer'; BEGIN; \
                 SELECT set_config('zn.tenant_id', '{t}', true); \
                 UPDATE demo_note SET item = {desk}, text = 'left' WHERE tenant_id = {t} AND id = {leaves}; \
                 UPDATE demo_note SET item = {lamp}, text = 'came' WHERE tenant_id = {t} AND id = {comes};"
            ))
            .await?;
        let id = started(&s, &[lamp], 7).await?;
        let before = s.state.cascade_jobs().cascade_jobs();
        let fencing = |r: Option<&JobRow>| {
            r.is_some_and(|r| r.state == JobState::Fencing && r.cursor == Some(Cursor::Fence))
        };
        let first = drive(&s, &worker, id, fencing).await?.ok_or("gone")?;
        // The first generation read the notes as they were before the writer.
        let walked = vec![
            ("demo_item".to_owned(), lamp, 0),
            ("demo_note".to_owned(), leaves, 1),
            ("demo_note".to_owned(), stays, 1),
        ];
        assert_eq!(work(&s, s.acme, id).await?, walked);
        // The fence waits for the writer: another pass leaves it fencing, nothing walked again.
        due(&s, first.queue_job.ok_or("queue job")?).await?;
        worker.pass(s.acme).await?;
        let waiting = live_row(&s, id).await?;
        assert!(fencing(Some(&waiting)), "{waiting:?}");
        assert!(!waiting.fenced);
        assert_eq!(waiting.round, first.round);
        assert_eq!(work(&s, s.acme, id).await?, walked);
        // Between pages the job holds no transaction open: only the writer is idle in one.
        let watcher = Admin::connect(s.db.owner_url()).await?;
        watcher
            .script(
                "DO $$ BEGIN IF EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND state LIKE 'idle in transaction%' \
                 AND application_name <> 'zn_writer') THEN RAISE EXCEPTION 'a transaction is \
                 held between pages'; END IF; \
                 IF NOT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND state LIKE 'idle in transaction%' AND application_name = 'zn_writer') \
                 THEN RAISE EXCEPTION 'the writer is not in its transaction'; END IF; END $$",
            )
            .await?;
        writer.script("COMMIT").await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        let members: Vec<(String, i64)> = work(&s, s.acme, id)
            .await?
            .into_iter()
            .map(|(m, i, _)| (m, i))
            .collect();
        let mut want = vec![
            ("demo_item".to_owned(), lamp),
            ("demo_note".to_owned(), stays),
            ("demo_note".to_owned(), comes),
        ];
        want.sort();
        assert_eq!(members, want);
        let after = s.state.cascade_jobs().cascade_jobs();
        assert_eq!(
            (
                after.generations - before.generations,
                after.joiners - before.joiners,
                after.escapees - before.escapees,
            ),
            (3, 1, 1),
            "{after:?}"
        );
        assert!(after.escape > before.escape, "{after:?}");
        assert!(after.fence_wait > before.fence_wait, "{after:?}");
        // The escapee is writable again; the joiner is frozen.
        let (status, body) = write_note(&s, leaves, &json!({ "text": "moved" })).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = write_note(&s, comes, &json!({ "text": "moved" })).await?;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some("ZN-H444")),
            "{body}"
        );
        Ok(())
    })?
}

/// The job runs as the framework on the job pool's role: a page waiting on a lock is a backend of
/// the application role, neither a superuser nor a role that bypasses row-level security, and no
/// other role waits for it.
#[test]
fn current_user_is_app_role() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (lamp, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[lamp], 7).await?;
        let app = common::app_role()?.ident().as_str().to_owned();
        let locker = Admin::connect(s.db.owner_url()).await?;
        locker
            .script(
                "SET application_name = 'zn_locker'; BEGIN; \
                 LOCK TABLE zn_cascade_work IN EXCLUSIVE MODE",
            )
            .await?;
        let watcher = Admin::connect(s.db.owner_url()).await?;
        let waiting = |cond: &str| {
            format!(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stat_activity w \
                 JOIN pg_stat_activity b ON b.pid = ANY (pg_blocking_pids(w.pid)) \
                 JOIN pg_roles r ON r.rolname = w.usename \
                 WHERE w.datname = current_database() AND b.application_name = 'zn_locker' \
                 AND {cond}) THEN RAISE EXCEPTION 'no such waiter'; END IF; END $$"
            )
        };
        let (passed, checked) = tokio::join!(worker.pass(s.acme), async {
            until_holds(&watcher, &waiting("TRUE")).await?;
            watcher
                .script(&waiting(&format!(
                    "w.usename = '{app}' AND NOT r.rolsuper AND NOT r.rolbypassrls"
                )))
                .await?;
            assert!(
                watcher
                    .script(&waiting(&format!("w.usename <> '{app}'")))
                    .await
                    .is_err(),
                "a backend of another role waits on the lock"
            );
            locker.script("COMMIT").await?;
            Result::Ok(())
        });
        checked?;
        passed?;
        // The page went on once the lock was let go.
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        Ok(())
    })?
}

/// The log lines of this test binary at debug, captured once: every test of the binary writes
/// into them, and the canary test reads them.
fn capture() -> &'static (zn_obs::queue::Memory, Option<zn_server::logging::Logs>) {
    static LOGS: std::sync::OnceLock<(zn_obs::queue::Memory, Option<zn_server::logging::Logs>)> =
        std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let memory = zn_obs::queue::Memory::default();
        let started = zn_server::logging::start(
            Some("debug"),
            tracing::Level::DEBUG,
            zn_server::logging::Format::Json,
            1 << 16,
            64 << 20,
            Box::new(memory.clone()),
        );
        assert!(started.is_ok(), "{started:?}");
        (memory, started.ok())
    })
}

/// Every line written so far, flushed first.
fn log_text() -> String {
    let (memory, logs) = capture();
    if let Some(l) = logs {
        assert!(
            l.flush(Duration::from_secs(5)),
            "the log queue did not drain"
        );
    }
    memory.text()
}

/// No record value reaches the delete job's log lines (at debug), the jobs route's answers or the
/// errors of the start, of a write the job refuses and of its pages (rule 19): an item titled
/// with a canary, and a note holding it, go through the start refused at the cap, the walk, the
/// fence, the move into `checking`, the route, a frozen write, another release's wait, the refused
/// clean-up, the retention and the forgetting. The happy path is asserted beside it: the record
/// holds the canary, and each step's line was written, so a run that never got there fails.
#[test]
fn canary_no_values_in_status_or_logs() -> Result {
    capture();
    zn_sql::block_on(async {
        let canary = ["canary", "job", "3f9a1c"].join("-");
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, &canary, 1).await?;
        s.create(
            ACME,
            USER,
            "demo:note",
            &json!({ "item": item, "text": canary }),
        )
        .await?;
        let (other, _) = item_with_notes(&s, &format!("{canary}-2"), 0).await?;
        // The cap is fixed before the first start reads it.
        s.state.set_cascade_live_jobs(1);
        let id = started(&s, &[item], 7).await?;
        let mut said = Vec::new();
        // A start refused at the live job cap: a code, no value.
        let capped = start(&s, &[other], 7)
            .await?
            .err()
            .ok_or("a start past the cap")?;
        assert_eq!(capped.code, "ZN-H528");
        said.push(format!("{} {capped:?}", capped.message));
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        let queue = checking.queue_job.ok_or("queue job")?;
        // The route's answer.
        let (status, body, _) = read(&s, ACME, USER, &id.to_string()).await?;
        assert_eq!(
            (status, body["state"].as_str()),
            (StatusCode::OK, Some("checking")),
            "{body}"
        );
        said.push(body.to_string());
        // A write of the frozen item: refused, naming no value.
        let (status, record) = s.get(ACME, USER, "demo:item", item).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(record.to_string().contains(&canary), "the record holds it");
        let (status, refused) = s
            .patch(
                ACME,
                USER,
                "demo:item",
                item,
                &json!({
                    "version": record["record"]["version"],
                    "values": { "title": format!("{canary}-3") }
                }),
            )
            .await?;
        assert_eq!(
            (status, refused["code"].as_str()),
            (StatusCode::CONFLICT, Some("ZN-H444")),
            "{refused}"
        );
        said.push(refused.to_string());
        wrong_release_then_forgotten(&s, &worker, id, queue).await?;
        let log = log_text();
        for answer in &said {
            assert!(!answer.contains(&canary), "{answer}");
        }
        assert!(!log.contains(&canary), "a line holds the canary");
        assert_eq!(zn_server::logging::dropped(), 0, "a line was dropped");
        job_lines_written(&log, id, queue);
        Ok(())
    })?
}

/// The canary's later steps: job `id` (queue job `queue`) of another release waits while Postgres
/// holds a key neither release expects (the warning), then is refused, cleared, kept and forgotten.
async fn wrong_release_then_forgotten(s: &Server, worker: &Worker, id: i64, queue: i64) -> Result {
    // Another release's job while Postgres holds a key neither release expects: the warning.
    let before = s.state.cascade_jobs().cascade_jobs();
    set_job(s, id, &format!("edges = '\\x{}'::bytea", "00".repeat(32))).await?;
    s.owner(
        "ALTER TABLE demo_note ADD CONSTRAINT demo_note__extra__fk \
         FOREIGN KEY (tenant_id, item) REFERENCES demo_item (tenant_id, id) NOT VALID",
    )
    .await?;
    due(s, queue).await?;
    worker.pass(s.acme).await?;
    assert!(s.state.cascade_jobs().cascade_jobs().wrong_release > before.wrong_release);
    s.owner("ALTER TABLE demo_note DROP CONSTRAINT demo_note__extra__fk")
        .await?;
    // Refused, cleared, kept, then forgotten.
    set_job(s, id, "state = 'refused', code = 'ZN-M091'").await?;
    drive(s, worker, id, |r| {
        r.is_some_and(|r| {
            matches!(
                r.cursor,
                Some(Cursor::Refused {
                    clean: Clean::Kept,
                    ..
                })
            )
        })
    })
    .await?;
    set_job(s, id, "updated_at = now() - interval '9000 hours'").await?;
    drive(s, worker, id, |r| r.is_none()).await?;
    Ok(())
}

/// The canary's happy path: each step of job `id` (queue job `queue`) wrote its line in `log`.
fn job_lines_written(log: &str, id: i64, queue: i64) {
    let lines: Vec<Json> = log
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let said_of_job = |text: &str| {
        lines
            .iter()
            .any(|l| l["job"] == id && l["msg"].as_str().is_some_and(|m| m.contains(text)))
    };
    assert!(said_of_job("other foreign keys"), "the wrong release");
    assert!(said_of_job("a step this release does not run"), "checking");
    assert!(
        lines.iter().any(|l| l["msg"] == "job waits"
            && l["kind"] == zn_sql::cascade::JOB_KIND
            && l["job"] == queue),
        "the queue job's waits"
    );
    assert!(
        lines
            .iter()
            .any(|l| l["msg"] == "request" && l["route"] == "GET /api/v1/jobs/{id}"),
        "the route's request line"
    );
}

// ── a refused start commits, a stopped clean-up resumes, a renamed table (#833 step 5b-2) ──

/// A delete job `id` of ACME walking, written by the owner, its queue job `queue` buried (`Some`)
/// or purged (`None`): one its start's statement refuses.
async fn dead_job(s: &Server, id: i64, queue: Option<i64>) -> Result {
    let t = s.acme.0;
    let buried = queue.map_or(String::new(), |q| {
        format!(
            "INSERT INTO zn_job (id, tenant_id, kind, payload, max_attempts, run_at) \
             OVERRIDING SYSTEM VALUE VALUES ({q}, {t}, '{kind}', '{{}}', 3, now()); \
             UPDATE zn_job SET state = 'dead' WHERE tenant_id = {t} AND id = {q};",
            kind = zn_sql::cascade::JOB_KIND
        )
    });
    let queue = queue.map_or("NULL".to_owned(), |q| q.to_string());
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false); {buried} \
         INSERT INTO zn_cascade (id, tenant_id, model, state, edges, queue_job) \
         OVERRIDING SYSTEM VALUE VALUES ({id}, {t}, 'demo_item', 'walking', \
         decode(repeat('00', 32), 'hex'), {queue});"
    ))
    .await
}

/// A start the live job cap or the gate refuses still refused the tenant's dead jobs in its
/// statement. Settled, the caller's transaction is rolled back, so an earlier write of it (an item
/// it created) is not kept (#954), and the dead jobs are refused again alone in a fresh
/// transaction: those refusals stand and are counted once, so a cap filled with dead jobs frees
/// itself. A refusal with no dead job sends the rollback alone.
#[test]
fn a_refused_start_keeps_its_dead_refusals_but_not_the_callers_writes() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        s.state.set_cascade_live_jobs(1);
        let mut items = Vec::new();
        for title in ["Lamp", "Desk", "Shelf"] {
            items.push(item_with_notes(&s, title, 0).await?.0);
        }
        started(&s, &items[..1], 7).await?;
        // The cap of 1 is full with the started job once the purged one is refused.
        let (purged, buried) = (1_000_001, 1_000_002);
        dead_job(&s, purged, None).await?;
        let dead = s.db.db().cascade_refusals().dead;
        let kept = count(&s, "demo_item").await?;
        // An earlier write of the transaction, then the start the cap refuses.
        let tx = s.db.db().begin(s.acme).await?;
        tx.insert(&unkept_item(&s)?).await?;
        let refusal = refused_in(&s, &tx, &items[1..2]).await?;
        assert_eq!(
            refusal.dead(),
            1,
            "the purged job, in the caller's transaction"
        );
        // The rollback, then the fresh transaction: its opening (two statements), the refusal, the
        // commit, each its own round trip.
        let (e, sent) = measure(refusal.settle(&s.state, tx)).await;
        Budget {
            statements: 5,
            round_trips: 4,
        }
        .check("a refusal settled with a dead job", sent)?;
        refused(Err(e), "ZN-H528");
        assert_eq!(
            count(&s, "demo_item").await?,
            kept,
            "the earlier write is gone"
        );
        assert_eq!(live_row(&s, purged).await?.state, JobState::Refused);
        assert_eq!(s.db.db().cascade_refusals().dead, dead + 1, "counted once");
        // Nothing dead left: the rollback alone, and still nothing of the transaction kept.
        let tx = s.db.db().begin(s.acme).await?;
        tx.insert(&unkept_item(&s)?).await?;
        let refusal = refused_in(&s, &tx, &items[1..2]).await?;
        assert_eq!(refusal.dead(), 0);
        let (e, sent) = measure(refusal.settle(&s.state, tx)).await;
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("a refusal settled with no dead job", sent)?;
        refused(Err(e), "ZN-H528");
        assert_eq!(count(&s, "demo_item").await?, kept);
        assert_eq!(s.db.db().cascade_refusals().dead, dead + 1);
        // A failed gate settles the same way.
        dead_job(&s, buried, Some(1_000_003)).await?;
        s.owner(
            "ALTER TABLE demo_note ADD CONSTRAINT demo_note__extra__fk \
             FOREIGN KEY (tenant_id, item) REFERENCES demo_item (tenant_id, id) NOT VALID",
        )
        .await?;
        refused(start(&s, &items[2..], 7).await?, "ZN-H445");
        assert_eq!(live_row(&s, buried).await?.state, JobState::Refused);
        assert_eq!(
            job(&s, 1_000_003).await?.0,
            "ready",
            "made ready for its clean-up"
        );
        assert_eq!(s.db.db().cascade_refusals().dead, dead + 2);
        assert_eq!(count(&s, "zn_cascade").await?, 3, "no job written");
        Ok(())
    })?
}

/// A worker stopping part way through a refused job's clean-up (its first page committed, the
/// next not) loses nothing: once the lease it held runs out, a new worker takes the job and goes
/// on from the cursor, clears what is left, keeps it, then forgets it.
#[test]
fn refused_cleanup_crash_resume() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, notes) = item_with_notes(&s, "Lamp", 2).await?;
        let id = started(&s, &[item], 7).await?;
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        let queue = checking.queue_job.ok_or("queue job")?;
        // The breaker refused it, a first page of its clean-up went (the root's work row), values
        // are left, and the worker stopped: its queue job running behind a lease that ran out.
        let work_step = Cursor::Refused {
            refusal: None,
            clean: Clean::Work,
        }
        .encode()?;
        set_job(
            &s,
            id,
            &format!("state = 'refused', code = 'ZN-M091', cursor = '{work_step}'::jsonb"),
        )
        .await?;
        let t = s.acme.0;
        let note = notes.first().ok_or("a note")?;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             DELETE FROM zn_cascade_work WHERE tenant_id = {t} AND job = {id} \
             AND model = 'demo_item'; \
             INSERT INTO zn_cascade_value (tenant_id, job, model, id) \
             VALUES ({t}, {id}, 'demo_note', {note}); \
             UPDATE zn_job SET state = 'running', attempts = 1, lease_token = 'stopped', \
             lease_until = now() - interval '1 minute' WHERE tenant_id = {t} AND id = {queue};"
        ))
        .await?;
        assert_eq!(work(&s, s.acme, id).await?.len(), 2, "the notes' rows left");
        let next = worker_of(&s, quick()).await?;
        let kept = drive(&s, &next, id, |r| {
            r.is_some_and(|r| {
                matches!(
                    r.cursor,
                    Some(Cursor::Refused {
                        clean: Clean::Kept,
                        ..
                    })
                )
            })
        })
        .await?
        .ok_or("gone")?;
        assert_eq!(kept.state, JobState::Refused);
        assert_eq!(kept.queue_job, Some(queue), "the same queue job");
        assert_eq!(work(&s, s.acme, id).await?, []);
        assert_eq!(count(&s, "zn_cascade_value").await?, 0);
        // Its records are writable again.
        let (status, body) = write_note(&s, *note, &json!({ "text": "kept" })).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        set_job(&s, id, "updated_at = now() - interval '9000 hours'").await?;
        drive(&s, &next, id, |r| r.is_none()).await?;
        assert_eq!(job(&s, queue).await?.0, "done");
        Ok(())
    })?
}

/// Whether the gate of a job of `model` passes against what Postgres holds now.
async fn gate_passes(s: &Server, model: &str) -> Result<bool> {
    let handle = s.state.registry().model(model).ok_or("model")?.handle();
    let relied = relied(s.state.registry(), s.state.plan(), &[], handle).ok_or("relied")?;
    let tx = s.db.db().begin(s.acme).await?;
    let ok = tx.cascade_edges_match(&relied.reach("public")).await?;
    tx.rollback().await?;
    Ok(ok)
}

/// A table a job reaches renamed outside the planner (a renamed model keeps its table, so the
/// planner never does): the expected edges no longer match, a leaf no key points into included,
/// and a start answers `503 ZN-H445` with nothing written; renamed back, every model matches and
/// the start goes through.
#[test]
fn expected_edges_after_a_renamed_table() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        assert!(gate_passes(&s, "demo:item").await?);
        for (table, to) in [
            ("demo_note", "demo_note_old"),
            ("demo_item", "demo_item_old"),
        ] {
            s.owner(&format!("ALTER TABLE {table} RENAME TO {to}"))
                .await?;
            assert!(!gate_passes(&s, "demo:item").await?, "{table} renamed");
            refused(start(&s, &[item], 7).await?, "ZN-H445");
            s.owner(&format!("ALTER TABLE {to} RENAME TO {table}"))
                .await?;
        }
        assert_eq!(count(&s, "zn_cascade").await?, 0, "nothing written");
        assert!(edges_match_every_model(&s, "public").await? >= 8);
        started(&s, &[item], 7).await?;
        Ok(())
    })?
}

/// A caller with no user (a schedule run as its role, a tool's operator) reads no job: the same
/// `404 ZN-H518` as a missing id, before any statement, even for a job that exists.
#[test]
fn jobs_route_no_user_404_sends_nothing() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 0).await?;
        let id = started(&s, &[item], 7).await?;
        let principal = zn_auth::Principal {
            tenant: s.acme,
            user: 7,
            roles: vec!["demo:user".to_owned()],
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        };
        let mut caller = zn_server::caller::Caller::new(
            s.state.registry(),
            principal,
            std::time::SystemTime::now(),
            None,
        )
        .ok_or("a caller")?;
        caller.user = None;
        let (answer, sent) = measure(zn_server::cascade::route::read(
            axum::extract::State(s.state.clone()),
            caller,
            axum::extract::Path(id.to_string()),
        ))
        .await;
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a caller with no user", sent)?;
        let Err(e) = answer else {
            return Err("a caller with no user read the job".into());
        };
        assert_eq!(
            (e.status, e.code),
            (StatusCode::NOT_FOUND, zn_server::cascade::route::NO_JOB)
        );
        Ok(())
    })?
}

// ── the settings the delete job reads (review mr-srv29a) ──

/// [`setup`] with the bulk pace `pace`, set before the worker reads it.
async fn setup_paced(pace: zn_jobs::Pace) -> Result<(Server, Worker)> {
    let s = Server::new().await?;
    s.state.set_bulk_pace(pace);
    let worker = worker_of(&s, quick()).await?;
    zn_server::migrate::run(s.db.owner_url(), &[zn_sql::cascade::walk_migrations()?]).await?;
    s.state.set_cascade_schema("public".to_owned());
    Ok((s, worker))
}

/// Pages the delete jobs of `s` ran, every step.
fn pages(s: &Server) -> u64 {
    let c = s.state.cascade_jobs().cascade_jobs();
    c.walk + c.escape + c.fence + c.phase + c.clean
}

/// `ZN_BULK_PAUSE_MS` (`AppState::bulk_pace`) paces the delete job: at the default 50 ms one pass
/// runs page after page; at 1,000 ms or more each page gives the job back for the pause, so a
/// pass runs one page and the job is not due again at once.
#[test]
fn the_bulk_pace_setting_paces_the_delete_job() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 2).await?;
        started(&s, &[item], 7).await?;
        worker.pass(s.acme).await?;
        assert!(pages(&s) >= 2, "the default pace: {}", pages(&s));
        let slow = zn_jobs::Pace::new(zn_jobs::Pace::default().run(), Duration::from_secs(1));
        let (s, worker) = setup_paced(slow).await?;
        let (item, _) = item_with_notes(&s, "Lamp", 2).await?;
        let id = started(&s, &[item], 7).await?;
        worker.pass(s.acme).await?;
        assert_eq!(
            pages(&s),
            1,
            "a pause of 1 s gives the job back after each page"
        );
        let queue = live_row(&s, id).await?.queue_job.ok_or("queue job")?;
        assert_eq!(job(&s, queue).await?.0, "ready");
        worker.pass(s.acme).await?;
        assert_eq!(pages(&s), 1, "not due again before the pause ends");
        Ok(())
    })?
}

/// `ZN_CASCADE_LIVE_JOBS` (`AppState::cascade_live_jobs`) is the number the start counts to: at 2,
/// two jobs start and the third answers `503 ZN-H528` (at 1, the second does:
/// `the_live_job_cap_refuses_with_h528`).
#[test]
fn the_live_job_cap_follows_its_setting() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        s.state.set_cascade_live_jobs(2);
        let mut items = Vec::new();
        for title in ["Lamp", "Desk", "Shelf"] {
            items.push(item_with_notes(&s, title, 0).await?.0);
        }
        started(&s, &items[..1], 7).await?;
        started(&s, &items[1..2], 7).await?;
        refused(start(&s, &items[2..], 7).await?, "ZN-H528");
        assert_eq!(count(&s, "zn_cascade").await?, 2);
        Ok(())
    })?
}

// ── the first generation and the page bound | #933, #935 ──

/// Starts a delete job of the `model` records `ids` in ACME for user `starter`, committed: its id.
async fn start_of(s: &Server, model: &str, ids: &[i64], starter: i64) -> Result<i64> {
    let root = s.state.registry().model(model).ok_or("model")?.handle();
    let tx = s.db.db().begin(s.acme).await?;
    match zn_server::cascade::start::start(&s.state, &tx, root, ids, Some(starter)).await {
        Ok(Answer::Started(id)) => {
            tx.commit().await?;
            Ok(id)
        }
        Ok(Answer::Refused(r)) => {
            let e = r.settle(&s.state, tx).await;
            Err(format!("{} {}", e.code, e.message).into())
        }
        Err(e) => {
            tx.rollback().await?;
            Err(format!("{} {}", e.code, e.message).into())
        }
    }
}

/// An item with no notes: its first walk stamps nothing, so the job's round stays 0. Its first
/// fence passes, the next generation walks from round 1, and as the last fence passed that
/// generation ends the job's walk (it no longer fences again for ever, #933).
#[test]
fn a_childless_root_reaches_checking() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Bare", 0).await?;
        let id = started(&s, &[item], 7).await?;
        let before = s.state.cascade_jobs().cascade_jobs();
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        assert_eq!(checking.cursor, Some(Cursor::Zero));
        assert_eq!(
            work(&s, s.acme, id).await?,
            [("demo_item".to_owned(), item, 0)]
        );
        let after = s.state.cascade_jobs().cascade_jobs();
        assert!(after.generations >= before.generations + 2, "{after:?}");
        Ok(())
    })?
}

/// A root model no reference walks from: its walk has no edges, so every generation ends at once
/// and the job still reaches `checking` once its fence passed (#933).
#[test]
fn a_model_without_edges_reaches_checking() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (_, notes) = item_with_notes(&s, "Lamp", 1).await?;
        let [note] = notes[..] else {
            return Err("one note".into());
        };
        let handle = s
            .state
            .registry()
            .model("demo:note")
            .ok_or("demo:note")?
            .handle();
        let relied = relied(s.state.registry(), s.state.plan(), &[], handle).ok_or("relied")?;
        assert!(relied.edges().is_empty(), "demo:note has no walk edges");
        let id = start_of(&s, "demo:note", &[note], 7).await?;
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        assert_eq!(checking.cursor, Some(Cursor::Zero));
        assert_eq!(
            work(&s, s.acme, id).await?,
            [("demo_note".to_owned(), note, 0)]
        );
        Ok(())
    })?
}

/// A job adopted while its fence has not passed walks again from its roots and, as that fence is
/// still open, fences again (a writer that began before the first walk may still add a child the
/// walk did not see): it stays `fencing` while the writer runs, and reaches `checking` once the
/// writer commits (#933).
#[test]
fn an_adopted_job_fences_again_when_its_fence_had_not_passed() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (lamp, _) = item_with_notes(&s, "Lamp", 2).await?;
        let (_, desks) = item_with_notes(&s, "Desk", 1).await?;
        let [other] = desks[..] else {
            return Err("one note".into());
        };
        let t = s.acme.0;
        let writer = Admin::connect(s.db.owner_url()).await?;
        writer
            .script(&format!(
                "BEGIN; SELECT set_config('zn.tenant_id', '{t}', true); \
                 UPDATE demo_note SET text = 'held' WHERE tenant_id = {t} AND id = {other};"
            ))
            .await?;
        let id = started(&s, &[lamp], 7).await?;
        let fencing = |r: Option<&JobRow>| {
            r.is_some_and(|r| r.state == JobState::Fencing && r.cursor == Some(Cursor::Fence))
        };
        let first = drive(&s, &worker, id, fencing).await?.ok_or("gone")?;
        assert!(!first.fenced, "the writer holds the fence");
        let zeros = format!("'\\x{}'::bytea", "00".repeat(32));
        set_job(&s, id, &format!("edges = {zeros}")).await?;
        let queue = first.queue_job.ok_or("queue job")?;
        let mut adopted = None;
        for _ in 0..20 {
            due(&s, queue).await?;
            worker.pass(s.acme).await?;
            let now = live_row(&s, id).await?;
            assert!(
                !matches!(now.cursor, Some(Cursor::Await)) && now.state != JobState::Checking,
                "it left its fence while the writer runs: {now:?}"
            );
            if now.edges != [0; 32] && fencing(Some(&now)) && now.fence_xid != first.fence_xid {
                adopted = Some(now);
                break;
            }
        }
        let adopted = adopted.ok_or("it never fenced again")?;
        assert!(adopted.round > first.round, "walked again: {adopted:?}");
        // While the writer runs it stays at its fence.
        due(&s, queue).await?;
        worker.pass(s.acme).await?;
        assert!(fencing(Some(&live_row(&s, id).await?)));
        writer.script("COMMIT").await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        Ok(())
    })?
}

/// A job `fencing` with an escapee cursor (a passed fence's page with no edges, cut after the lock
/// cap of escapees) resumes its escapee pages, then moves into `checking` (#933).
#[test]
fn a_fencing_job_resumes_its_escapee_pages() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, notes) = item_with_notes(&s, "Lamp", 1).await?;
        let (_, others) = item_with_notes(&s, "Desk", 1).await?;
        let ([note], [escapee]) = (&notes[..], &others[..]) else {
            return Err("one note each".into());
        };
        let id = started(&s, &[item], 7).await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        // A row of the first generation (round 1) the re-walk from round 2 did not reach.
        let escape = Cursor::Escape {
            s0: 2,
            joined: 0,
            escapees: 0,
        }
        .encode()?;
        let t = s.acme.0;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job, round) \
             VALUES ({t}, 'demo_note', {escapee}, {id}, 1);"
        ))
        .await?;
        set_job(
            &s,
            id,
            &format!("state = 'fencing', cursor = '{escape}'::jsonb"),
        )
        .await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        let mut want = vec![
            ("demo_item".to_owned(), item, 0),
            ("demo_note".to_owned(), *note, 2),
        ];
        want.sort();
        assert_eq!(work(&s, s.acme, id).await?, want);
        Ok(())
    })?
}

/// A walk page counts the sources it read against its rows, so childless sources end it as
/// children do: behind an item whose notes nearly fill the page, three lock caps of childless
/// items cost one walk statement a page, never one per childless source (#935, rule 17).
#[test]
fn a_walk_page_counts_childless_sources_against_its_cap() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let mut pool = zn_sql::DbConfig::jobs(s.db.app_url(), 2);
        pool.lock_cap = 4;
        let db = zn_sql::Db::connect(&pool).await?;
        let handler =
            zn_server::cascade::job::Delete::new(s.state.clone(), Duration::from_hours(1));
        let (first, notes) = item_with_notes(&s, "Lamp", 3).await?;
        let mut roots = vec![first];
        for n in 0..12 {
            roots.push(item_with_notes(&s, &format!("Bare {n}"), 0).await?.0);
        }
        let id = started(&s, &roots, 7).await?;
        // The statements of each walk page, in order.
        let mut pages: Vec<zn_testkit::Counts> = Vec::new();
        // A hang guard, never a clock bound: a fence waits for every older transaction of the
        // cluster, so its polls may take many pages beside parallel tests.
        for _ in 0..2_000 {
            let before = live_row(&s, id).await?;
            if before.state == JobState::Checking {
                break;
            }
            let tx = db.begin(s.acme).await?;
            let (step, sent) = measure(handler.page_for(s.acme, id, &tx)).await;
            match step {
                Ok(step) => {
                    tx.commit().await?;
                    if matches!(step, zn_jobs::Step::Wait(_))
                        || before.cursor == Some(Cursor::Fence)
                    {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                Err(e) => {
                    tx.rollback().await?;
                    return Err(format!("{e:?}").into());
                }
            }
            assert!(sent.statements <= 3, "a page sent {sent}");
            // Classified by what the page did, read after it: a walking job's page, or a fence's
            // page that walked (the fence passed in the page's own read: the job left `fencing`
            // with the fence cursor).
            let after = live_row(&s, id).await?;
            let fence_held =
                after.state == JobState::Fencing && after.cursor == Some(Cursor::Fence);
            if before.state == JobState::Walking
                || (before.cursor == Some(Cursor::Fence) && !fence_held)
            {
                pages.push(sent);
            }
        }
        assert_eq!(live_row(&s, id).await?.state, JobState::Checking);
        // Generation 1: four pages of sources, the empty level 1, its end (the fence). Generation
        // 2: the passed fence's page, three more of sources, level 1, then the escapee page with
        // the move.
        let mut want = vec![2; 11];
        want.push(3);
        assert_eq!(pages.iter().map(|c| c.statements).collect::<Vec<_>>(), want);
        for (sent, n) in pages.into_iter().zip(want) {
            Budget {
                statements: n,
                round_trips: n,
            }
            .check("a walk page", sent)?;
        }
        let mut rows: Vec<(String, i64, i64)> = roots
            .iter()
            .map(|r| ("demo_item".to_owned(), *r, 0))
            .collect();
        rows.extend(notes.iter().map(|n| ("demo_note".to_owned(), *n, 2)));
        rows.sort();
        assert_eq!(work(&s, s.acme, id).await?, rows);
        Ok(())
    })?
}

// ── the hourly sweep revisits dead delete jobs | #934 ──

/// Buries queue job `q` of ACME (five failed leases, or given up) two hours ago: past the sweep's
/// first revival backoff (one period).
async fn bury(s: &Server, q: i64) -> Result {
    let t = s.acme.0;
    s.owner(&format!(
        "SELECT set_config('zn.tenant_id', '{t}', false); \
         UPDATE zn_job SET state = 'dead', attempts = 5, finished_at = now() - interval '2 hours' \
         WHERE tenant_id = {t} AND id = {q};"
    ))
    .await
}

/// Enqueues a sweep of ACME naming its delete-job part (this fixture holds no session tables; the
/// scheduled run's parts are counted in `tests/jobs.rs`) and runs one pass.
async fn sweep(s: &Server, worker: &Worker) -> Result {
    let job = zn_jobs::NewJob::new(
        zn_jobs::SWEEP_KIND,
        json!({ zn_jobs::PARTS_KEY: [zn_jobs::SWEEP_CASCADE] }),
        zn_jobs::RunAs::Framework,
    );
    let id = common::jobs::add(s, &job).await?;
    worker.pass(s.acme).await?;
    let (state, error) = job_state(s, id).await?;
    assert_eq!(state, "done", "the sweep ran: {error:?}");
    Ok(())
}

/// Item `id` of ACME takes a write.
async fn writable(s: &Server, id: i64) -> Result {
    let (status, read) = s.get(ACME, USER, "demo:item", id).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    let (status, body) = s
        .patch(
            ACME,
            USER,
            "demo:item",
            id,
            &json!({ "version": read["record"]["version"], "values": { "title": "Lit" } }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

fn kept(r: Option<&JobRow>) -> bool {
    r.is_some_and(|r| {
        matches!(
            r.cursor,
            Some(Cursor::Refused {
                clean: Clean::Kept,
                ..
            })
        )
    })
}

/// A job the install's breaker refused whose queue job then died: no start or phase move of the
/// tenant would look at it again, so its records stayed frozen. The hourly sweep makes its queue
/// job ready again, and its clean-up runs to its end.
#[test]
fn the_sweep_requeues_a_refused_jobs_dead_queue_job() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        set_job(&s, id, "state = 'refused', code = 'ZN-M096'").await?;
        let queue = checking.queue_job.ok_or("queue job")?;
        bury(&s, queue).await?;
        let before = worker.db().cascade_refusals();
        sweep(&s, &worker).await?;
        assert_ne!(job(&s, queue).await?.0, "dead");
        let after = worker.db().cascade_refusals();
        assert_eq!(
            (after.resumed - before.resumed, after.dead - before.dead),
            (1, 0)
        );
        drive(&s, &worker, id, kept).await?;
        assert_eq!(work(&s, s.acme, id).await?, []);
        writable(&s, item).await
    })?
}

/// A job in `checking` whose queue job died, with no later start or phase move in its tenant:
/// the sweep refuses it and makes its queue job ready, so its clean-up lets its records go.
#[test]
fn the_sweep_refuses_a_dead_job_in_checking() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        let queue = checking.queue_job.ok_or("queue job")?;
        bury(&s, queue).await?;
        let before = worker.db().cascade_refusals();
        sweep(&s, &worker).await?;
        assert_eq!(live_row(&s, id).await?.state, JobState::Refused);
        assert_ne!(job(&s, queue).await?.0, "dead");
        let after = worker.db().cascade_refusals();
        assert_eq!(
            (after.dead - before.dead, after.requeued - before.requeued),
            (1, 1)
        );
        drive(&s, &worker, id, kept).await?;
        writable(&s, item).await
    })?
}

/// A job past its point of no return keeps its dead queue job: an operator's requeue resumes it.
#[test]
fn the_sweep_leaves_a_blocked_job_with_a_dead_queue_job() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        let checking = drive(&s, &worker, id, in_state(JobState::Checking))
            .await?
            .ok_or("gone")?;
        set_job(&s, id, "state = 'blocked'").await?;
        let queue = checking.queue_job.ok_or("queue job")?;
        bury(&s, queue).await?;
        sweep(&s, &worker).await?;
        assert_eq!(live_row(&s, id).await?.state, JobState::Blocked);
        assert_eq!(job(&s, queue).await?.0, "dead");
        Ok(())
    })?
}

/// A fence start that finds the job no longer `walking` fails as an impossible state, never a
/// silent no-op: hand-set `fencing` with an escapee cursor that counted a joiner (a state no page
/// writes: a passed fence's page with no edges joins nothing), its escapee page wants to fence
/// again, and FENCE matches nothing (#933).
#[test]
fn a_fence_start_on_a_job_no_longer_walking_fails_never() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let (item, _) = item_with_notes(&s, "Lamp", 1).await?;
        let id = started(&s, &[item], 7).await?;
        drive(&s, &worker, id, in_state(JobState::Checking)).await?;
        let escape = Cursor::Escape {
            s0: 2,
            joined: 1,
            escapees: 0,
        }
        .encode()?;
        set_job(
            &s,
            id,
            &format!("state = 'fencing', cursor = '{escape}'::jsonb"),
        )
        .await?;
        let handler =
            zn_server::cascade::job::Delete::new(s.state.clone(), Duration::from_hours(1));
        let tx = s.db.db().begin(s.acme).await?;
        let got = handler.page_for(s.acme, id, &tx).await;
        tx.rollback().await?;
        assert!(
            matches!(&got, Err(zn_jobs::Failure::Never(m)) if m.contains("could not start its fence")),
            "{got:?}"
        );
        Ok(())
    })?
}

// ── a refused start leaves none of the caller's writes | #954 ──

/// An item of ACME as a raw insert of the caller's transaction (the write a refused start must not
/// let stand).
fn unkept_item(s: &Server) -> Result<zn_sql::query::Insert> {
    Ok(zn_sql::query::Insert {
        tenant: s.acme,
        table: ident("demo_item")?,
        alias: ident("demo_item")?,
        columns: vec![ident("title")?, ident("created_by")?],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Text("Unkept".into())),
            Some(Value::Int(7)),
        ]],
        returning: Vec::new(),
        money: Vec::new(),
    })
}

/// The start of a delete job of items `ids` in `tx`, which must be refused: its refusal.
async fn refused_in(
    s: &Server,
    tx: &zn_sql::Tx,
    ids: &[i64],
) -> Result<zn_server::cascade::start::Refused> {
    let root = s
        .state
        .registry()
        .model("demo:item")
        .ok_or("demo:item")?
        .handle();
    match zn_server::cascade::start::start(&s.state, tx, root, ids, Some(7)).await {
        Ok(Answer::Refused(r)) => Ok(r),
        Ok(Answer::Started(id)) => Err(format!("job {id} started").into()),
        Err(e) => Err(format!("{} {}", e.code, e.message).into()),
    }
}

/// A fresh dead refusal that fails changes nothing in the answer (`ZN-H528`, the 503 of the cap)
/// and logs its code alone (rule 19): a trigger refuses every move of ACME's jobs to `refused` once
/// a marker row exists, written after the start's own statement and before the settle, so only the
/// fresh transaction meets it; its message holds a canary no answer or line may carry. The happy
/// path is asserted beside it: the line was written, and the dead job is still left to the sweep.
#[test]
fn a_failed_fresh_dead_refusal_still_answers_the_cap_and_logs_only_its_code() -> Result {
    capture();
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        s.state.set_cascade_live_jobs(1);
        let mut items = Vec::new();
        for title in ["Lamp", "Desk"] {
            items.push(item_with_notes(&s, title, 0).await?.0);
        }
        started(&s, &items[..1], 7).await?;
        let purged = 1_000_011;
        dead_job(&s, purged, None).await?;
        let dead = s.db.db().cascade_refusals().dead;
        let canary = ["canary", "refuse", "8d41e7"].join("-");
        s.owner(&format!(
            "CREATE TABLE zn_t_fail_refusal (tenant_id bigint PRIMARY KEY); \
             CREATE FUNCTION zn_t_fail_refusal() RETURNS trigger LANGUAGE plpgsql \
             SECURITY DEFINER SET search_path = public AS $f$ BEGIN \
             IF EXISTS (SELECT 1 FROM zn_t_fail_refusal WHERE tenant_id = NEW.tenant_id) THEN \
             RAISE EXCEPTION '{canary}'; END IF; RETURN NEW; END $f$; \
             CREATE TRIGGER zn_t_fail_refusal BEFORE UPDATE ON zn_cascade FOR EACH ROW \
             WHEN (NEW.state = 'refused') EXECUTE FUNCTION zn_t_fail_refusal();"
        ))
        .await?;
        let tx = s.db.db().begin(s.acme).await?;
        let refusal = refused_in(&s, &tx, &items[1..2]).await?;
        assert_eq!(refusal.dead(), 1, "refused in the caller's transaction");
        s.owner(&format!(
            "INSERT INTO zn_t_fail_refusal VALUES ({})",
            s.acme.0
        ))
        .await?;
        let e = refusal.settle(&s.state, tx).await;
        assert_eq!(e.code, "ZN-H528", "{}", e.message);
        assert!(!e.message.contains(&canary), "{}", e.message);
        assert_eq!(
            live_row(&s, purged).await?.state,
            JobState::Walking,
            "left to the sweep"
        );
        assert_eq!(s.db.db().cascade_refusals().dead, dead, "nothing counted");
        let text = log_text();
        let line = text
            .lines()
            .find(|l| l.contains("dead refusals were not kept"))
            .ok_or("the failed refusal was not logged")?;
        assert!(line.contains("\"code\""), "{line}");
        assert!(
            !text.contains(&canary),
            "the database's message reached a log line"
        );
        Ok(())
    })?
}
