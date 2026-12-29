//! The delete job, part 1 (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b): the
//! start behind the edge guard, the gate and the live job cap; the handler walking a job's reach,
//! fencing it and moving it into `checking` one job per tenant; the adoption of another release's
//! job; a refused job's clean-up and retention; the jobs route. Jobs run through the server's own
//! worker (`zn_server::jobs::worker`), one pass at a time; a job that waits is made due again by
//! hand, so no test waits on a clock.

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::jobs::{job, quick, worker_of};
use common::{ACME, BETA, OTHER, Result, Server, USER};
use serde_json::{Value as Json, json};
use zn_jobs::Worker;
use zn_server::cascade::edges::relied;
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

/// Starts a delete job of items `ids` in ACME for user `starter`, committed when it started.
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
    let answer = zn_server::cascade::start::start(&s.state, &tx, root, ids, Some(starter)).await;
    if answer.is_ok() {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(answer)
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
        let id = id.map_err(|e| e.message)?;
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
        let relied = relied(registry, s.state.plan(), model.handle()).ok_or("relied")?;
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
        // Its queue job is buried before its point of no return.
        let queue = checking.queue_job.ok_or("queue job")?;
        let t = s.acme.0;
        s.owner(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             UPDATE zn_job SET state = 'dead' WHERE tenant_id = {t} AND id = {queue};"
        ))
        .await?;
        let second = started(&s, &[b], 7).await?;
        drive(&s, &worker, second, in_state(JobState::Checking)).await?;
        // The dead one was refused and its queue job made ready for the clean-up.
        let gone = live_row(&s, first).await?;
        assert_eq!(gone.state, JobState::Refused);
        assert_ne!(job(&s, queue).await?.0, "dead");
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
        let (status, elsewhere, _) = read(&s, BETA, USER, &id.to_string()).await?;
        assert_eq!((status, &elsewhere), (StatusCode::NOT_FOUND, &missing));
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
