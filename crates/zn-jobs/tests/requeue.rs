//! The requeue of dead jobs against Postgres 18 (docs/decisions.md 2.3 "Requeue of a dead job",
//! #660), as `zn_app` under FORCE row-level security: what a page takes and leaves, the statements it
//! sends (counted, never timed), one `job.requeue` record per page that takes something, the refusals
//! that answer alike, a lock held past the wait, the cursor of a resumed run, the idempotency key held
//! in every instant, a requeued job's next runs through the worker, and a requeued effect job's
//! units keeping their keys.

mod common;

use std::ops::ControlFlow;
use std::time::Duration;

use common::{T1, T2, quick, row, with_audit};
use zn_jobs::{
    Failure, Handler, Handlers, Job, Requeue, RequeueError, RequeuePage, Requeued, Running, Worker,
    requeue, requeue_run,
};
use zn_sql::admin::Admin;
use zn_sql::audit::{BodyLimit, Filter, Kind, Via};
use zn_sql::query::TenantId;
use zn_sql::queue::RequeueScope;
use zn_sql::{Db, Opening, Tx};
use zn_testkit::{Counts, TestDb, measure};

use common::Result;

/// A month: the keep period of dead jobs in these tests.
const KEEP: Duration = Duration::from_hours(30 * 24);

/// The payload and last error every dead job carries: neither may reach a record or an answer.
const CANARY: &str = "canary-7f3a-secret";

/// Plain jobs that do nothing.
struct Nothing;

impl Handler for Nothing {
    fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Plain jobs that always fail, worth another try.
struct Failing;

impl Handler for Failing {
    fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async { Err(Failure::Retry("still broken".into())) })
    }
}

fn handlers() -> Handlers {
    Handlers::new()
        .with("work", Nothing)
        .with("zn.tidy", Nothing)
}

fn via() -> Result<Via> {
    Ok(Via::cli("ops on host")?)
}

fn ask<'a>(
    tenant: TenantId,
    scope: &'a RequeueScope,
    page: u32,
    via: &'a Via,
) -> Result<Requeue<'a>> {
    Ok(Requeue {
        tenant,
        scope,
        after: 0,
        page: RequeuePage::new(page)?,
        keep: KEEP,
        bounds: Opening {
            statement: Some(Duration::from_secs(5)),
            lock: Some(Duration::from_millis(200)),
            ..Opening::default()
        },
        actor: None,
        via,
        body_limit: BodyLimit::DEFAULT,
        dry_run: false,
    })
}

/// Adds `n` dead jobs of `kind` to `tenant`, buried `age_h` hours ago, run as `principal` (a SQL
/// fragment: `NULL, 'sales:manager'` or `NULL, NULL`), each with the canary in its payload and last
/// error and a key of its own (`<kind>:<n>` from `first`).
async fn dead(
    owner: &Admin,
    tenant: TenantId,
    kind: &str,
    n: u32,
    age_h: u32,
    principal: &str,
    first: u32,
) -> Result {
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_user, run_as_role, max_attempts, \
             attempts, state, finished_at, last_error, idempotency_key) \
             SELECT {}, '{kind}', jsonb_build_object('note', '{CANARY}'), {principal}, 2, 2, \
             'dead', now() - make_interval(hours => {age_h}), 'ZN-J703: {CANARY}', \
             '{kind}:' || g FROM generate_series({first}, {}) AS g",
            tenant.0,
            first + n - 1
        ))
        .await?;
    Ok(())
}

/// The ids of `tenant`'s jobs of `kind` in `state`, sorted, read as `zn_app`.
async fn ids(t: &TestDb, tenant: TenantId, kind: &str, state: &str) -> Result<Vec<i64>> {
    let rows = t
        .db()
        .select(&zn_sql::query::Select {
            tenant,
            from: zn_sql::query::TableRef {
                table: zn_sql::Ident::new("zn_job")?,
                alias: zn_sql::Ident::new("j")?,
            },
            columns: vec![col("id")?],
            filter: zn_sql::query::Cond::And(vec![
                zn_sql::query::Cond::Cmp {
                    col: col("kind")?,
                    op: zn_sql::query::CmpOp::Eq,
                    value: zn_sql::query::Value::Text(kind.to_owned()),
                },
                zn_sql::query::Cond::Cmp {
                    col: col("state")?,
                    op: zn_sql::query::CmpOp::Eq,
                    value: zn_sql::query::Value::Text(state.to_owned()),
                },
            ]),
            order: vec![zn_sql::query::OrderBy {
                col: col("id")?,
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(zn_sql::query::Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect())
}

fn col(name: &str) -> Result<zn_sql::query::Col> {
    Ok(zn_sql::query::Col {
        alias: zn_sql::Ident::new("j")?,
        column: zn_sql::Ident::new(name)?,
    })
}

/// The `job.requeue` records of `tenant`, oldest first: subject and detail.
async fn records(db: &Db, tenant: TenantId) -> Result<Vec<(Option<String>, serde_json::Value)>> {
    let filter = Filter {
        kind: Some(Kind::JobRequeue),
        ..Filter::default()
    };
    let page = db.audit_page(tenant, &filter, None, 100, None).await?;
    let mut all: Vec<_> = page
        .records
        .into_iter()
        .map(|r| (r.subject, r.detail.unwrap_or_default()))
        .collect();
    all.reverse();
    Ok(all)
}

fn sent(c: Counts) -> (u32, u32) {
    (c.statements, c.round_trips)
}

#[tokio::test]
async fn a_page_by_id_takes_one_job_in_two_round_trips_with_its_record() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 1, 5, "NULL, 'sales:manager'", 1).await?;
        let id = ids(t, T1, "work", "dead").await?[0];
        let via = via()?;
        let scope = RequeueScope::Id(id);
        let (done, counts) =
            measure(requeue(t.db(), &handlers(), &ask(T1, &scope, 500, &via)?)).await;
        let done = done?;
        assert_eq!(sent(counts), (6, 2), "{counts}");
        assert_eq!(done.taken, [id]);
        assert!(done.left.is_empty() && !done.more && done.retries == 0);
        assert_eq!(done.kind.as_deref(), Some("work"));
        assert!(done.record.is_some());
        // Ready again in place: attempts restart; the last error stays until its next end.
        let (state, attempts, error) = row(t.db(), T1, id).await?;
        assert_eq!((state.as_str(), attempts), ("ready", 0));
        assert!(error.is_some_and(|e| e.starts_with("ZN-J703")));
        let recs = records(t.db(), T1).await?;
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0.as_deref(), Some("work"));
        assert_eq!(recs[0].1, serde_json::json!({"ids": [id], "scope": "id"}));
        // Ids only: never the payload or the last error, in the record or the answer.
        assert!(!recs[0].1.to_string().contains(CANARY));
        assert!(!format!("{done:?}").contains(CANARY));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pages_by_kind_cost_the_same_whatever_their_size_and_resume_from_the_cursor() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 250, 5, "NULL, 'sales:manager'", 1).await?;
        dead(&owner, T1, "zn.tidy", 200, 5, "NULL, NULL", 1).await?;
        // Another tenant's dead jobs of the kind are never seen.
        dead(&owner, T2, "work", 3, 5, "NULL, 'sales:manager'", 1).await?;
        let via = via()?;
        let work = RequeueScope::Kind("work".into());
        let mut pages: Vec<Requeued> = Vec::new();
        let (totals, counts) = measure(requeue_run(
            t.db(),
            &handlers(),
            &ask(T1, &work, 100, &via)?,
            &mut |p| {
                pages.push(p.clone());
                ControlFlow::Continue(())
            },
        ))
        .await;
        let totals = totals?;
        // 250 at a page of 100: three pages of 6 in 2, the last one short.
        assert_eq!(sent(counts), (18, 6), "{counts}");
        assert_eq!((totals.pages, totals.taken, totals.left), (3, 250, 0));
        assert_eq!(
            pages.iter().map(|p| p.taken.len()).collect::<Vec<_>>(),
            [100, 100, 50]
        );
        assert!(pages[0].more && pages[1].more && !pages[2].more);
        // 200 at a page of 100: two full pages and an empty third, 4 in 2 with no record.
        let tidy = RequeueScope::Kind("zn.tidy".into());
        let mut tidied = Vec::new();
        let (totals, counts) = measure(requeue_run(
            t.db(),
            &handlers(),
            &ask(T1, &tidy, 100, &via)?,
            &mut |p| {
                tidied.push(p.record);
                ControlFlow::Continue(())
            },
        ))
        .await;
        assert_eq!(sent(counts), (16, 6), "{counts}");
        assert_eq!(totals?.taken, 200);
        assert_eq!(tidied.len(), 3);
        assert!(tidied[0].is_some() && tidied[1].is_some() && tidied[2].is_none());
        // One record per page that took something, naming exactly its ids.
        let recs = records(t.db(), T1).await?;
        assert_eq!(recs.len(), 5);
        let work_ids = ids(t, T1, "work", "ready").await?;
        let named: Vec<i64> = recs[..3]
            .iter()
            .flat_map(|(_, d)| d["ids"].as_array().cloned().unwrap_or_default())
            .filter_map(|v| v.as_i64())
            .collect();
        assert_eq!(named, work_ids);
        assert_eq!(ids(t, T2, "work", "dead").await?.len(), 3);
        // A resumed run takes the rest exactly once: bury them again, resume after the first page.
        owner
            .script("UPDATE zn_job SET state = 'dead', finished_at = now() WHERE tenant_id = 1 AND kind = 'work'")
            .await?;
        let mut resumed = ask(T1, &work, 100, &via)?;
        resumed.after = pages[0].last.ok_or("a cursor")?;
        let totals = requeue_run(t.db(), &handlers(), &resumed, &mut |_| ControlFlow::Continue(())).await?;
        assert_eq!(totals.taken, 150);
        assert_eq!(ids(t, T1, "work", "dead").await?, work_ids[..100]);
        // A run told to stop after its first page takes no second one.
        owner
            .script("UPDATE zn_job SET state = 'dead', finished_at = now() WHERE tenant_id = 1 AND kind = 'work'")
            .await?;
        let mut seen = 0_u32;
        let totals = requeue_run(t.db(), &handlers(), &ask(T1, &work, 100, &via)?, &mut |_| {
            seen += 1;
            ControlFlow::Break(())
        })
        .await?;
        assert_eq!((seen, totals.pages, totals.taken), (1, 1, 100));
        assert_eq!(ids(t, T1, "work", "dead").await?, work_ids[100..]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refusals_answer_alike_and_leave_everything_as_it_was() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 1, 5, "NULL, 'sales:manager'", 1).await?;
        dead(&owner, T1, "work", 1, 24 * 40, "NULL, 'sales:manager'", 2).await?;
        dead(&owner, T2, "work", 1, 5, "NULL, 'sales:manager'", 1).await?;
        let mine = ids(t, T1, "work", "dead").await?;
        let (inside, past) = (mine[0], mine[1]);
        let theirs = ids(t, T2, "work", "dead").await?[0];
        owner
            .script(
                "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts) \
                 VALUES (1, 'work', '{}', 'sales:manager', 2)",
            )
            .await?;
        let ready = ids(t, T1, "work", "ready").await?[0];
        let via = via()?;
        // A missing id, another tenant's, a ready one and one past the keep period: ZN-J840 from
        // the same statement, with the same count.
        for id in [inside + 1_000, theirs, ready, past] {
            let scope = RequeueScope::Id(id);
            let (done, counts) =
                measure(requeue(t.db(), &handlers(), &ask(T1, &scope, 500, &via)?)).await;
            assert_eq!(done, Err(RequeueError::Missing(id)), "{id}");
            assert_eq!(sent(counts), (4, 2), "{id}: {counts}");
        }
        // A dry run picks and rolls back: what it would take, nothing changed, no record.
        let scope = RequeueScope::Id(inside);
        let mut dry = ask(T1, &scope, 500, &via)?;
        dry.dry_run = true;
        let (done, counts) = measure(requeue(t.db(), &handlers(), &dry)).await;
        assert_eq!(done?.taken, [inside]);
        assert_eq!(sent(counts), (4, 2), "{counts}");
        // A kind no handler runs: refused before anything is sent.
        let unknown = RequeueScope::Kind("sales:gone".into());
        let (done, counts) =
            measure(requeue(t.db(), &handlers(), &ask(T1, &unknown, 500, &via)?)).await;
        assert_eq!(done, Err(RequeueError::NoHandler("sales:gone".into())));
        assert_eq!(sent(counts), (0, 0), "{counts}");
        // By id, a kind no handler runs: refused after the pick, nothing taken.
        let few = Handlers::new().with("zn.tidy", Nothing);
        let (done, counts) = measure(requeue(t.db(), &few, &ask(T1, &scope, 500, &via)?)).await;
        assert_eq!(done, Err(RequeueError::NoHandler("work".into())));
        assert_eq!(sent(counts), (4, 2), "{counts}");
        assert_eq!(ids(t, T1, "work", "dead").await?, mine);
        assert_eq!(records(t.db(), T1).await?, []);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_job_whose_principal_does_not_fit_stays_dead_and_the_rest_of_its_page_is_taken() -> Result
{
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 3, 5, "NULL, 'sales:manager'", 1).await?;
        // A module kind run as the framework: the shape the worker buries with ZN-J707.
        dead(&owner, T1, "work", 1, 5, "NULL, NULL", 4).await?;
        let all = ids(t, T1, "work", "dead").await?;
        let wrong = all[3];
        let via = via()?;
        let work = RequeueScope::Kind("work".into());
        let done = requeue(t.db(), &handlers(), &ask(T1, &work, 500, &via)?).await?;
        assert_eq!(done.taken, all[..3]);
        assert_eq!(done.left.len(), 1);
        assert_eq!((done.left[0].id, done.left[0].code), (wrong, "ZN-J842"));
        assert_eq!(ids(t, T1, "work", "dead").await?, [wrong]);
        // By id, the same row is refused.
        let scope = RequeueScope::Id(wrong);
        let refused = requeue(t.db(), &handlers(), &ask(T1, &scope, 500, &via)?).await;
        assert!(matches!(refused, Err(RequeueError::Shape { id, .. }) if id == wrong));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_page_holding_a_row_locked_past_the_wait_is_tried_again_then_refused_whole() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 3, 5, "NULL, 'sales:manager'", 1).await?;
        let all = ids(t, T1, "work", "dead").await?;
        // As the purge would hold it: a lock on the second row past every try's lock wait.
        let holder = Admin::connect(t.owner_url()).await?;
        holder
            .script(&format!(
                "BEGIN; SELECT 1 FROM zn_job WHERE tenant_id = 1 AND id = {} FOR UPDATE",
                all[1]
            ))
            .await?;
        let via = via()?;
        let work = RequeueScope::Kind("work".into());
        let refused = requeue(t.db(), &handlers(), &ask(T1, &work, 500, &via)?).await;
        holder.script("ROLLBACK").await?;
        assert!(
            matches!(
                &refused,
                Err(RequeueError::Locked {
                    after: 0,
                    tries: 4,
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(refused.is_err_and(|e| e.code() == "ZN-J843"));
        // Nothing of the page changed, and no record was written.
        assert_eq!(ids(t, T1, "work", "dead").await?, all);
        assert_eq!(records(t.db(), T1).await?, []);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_enqueue_of_the_same_key_adds_nothing_before_during_or_after_the_requeue() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 1, 5, "NULL, 'sales:manager'", 1).await?;
        let id = ids(t, T1, "work", "dead").await?[0];
        let job = || {
            let mut job = zn_jobs::NewJob::new(
                "work",
                serde_json::json!({}),
                zn_jobs::RunAs::Role("sales:manager".into()),
            );
            job.idempotency_key = Some("work:1".into());
            job
        };
        let enqueue = |db: Db| async move {
            let tx = db.begin(T1).await?;
            let added = zn_jobs::enqueue(&tx, &job()).await?;
            tx.commit().await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(added)
        };
        // Before: the dead row holds the key.
        assert_eq!(
            enqueue(t.db().clone()).await.map_err(|e| e.to_string())?,
            None
        );
        // During: the requeue's transaction holds the row; the enqueue's key check waits for it and
        // then meets the ready row.
        let mut wave = zn_sql::Wave::new();
        let at = wave.push(zn_sql::Item::Fixed(zn_sql::queue::pick_item(
            T1,
            &RequeueScope::Id(id),
            0,
            u32::try_from(KEEP.as_secs())?,
            1,
        )));
        let (tx, answers) = t
            .db()
            .open(T1, Opening::default(), wave)
            .await
            .map_err(|e| e.error)?;
        assert_eq!(zn_sql::queue::picked_of(answers.get(at))?.len(), 1);
        let mut update = zn_sql::Wave::new();
        update.push(zn_sql::Item::Fixed(
            zn_sql::queue::requeue_item(T1, &[id]).ok_or("an update")?,
        ));
        let racing = tokio::spawn(enqueue(t.db().clone()));
        // Let the enqueue reach the row the requeue holds (nothing is timed: it waits either way).
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.finish(update, zn_sql::End::Commit)
            .await
            .map_err(|e| e.error)?;
        assert_eq!(racing.await?.map_err(|e| e.to_string())?, None);
        // After: the ready row holds it.
        assert_eq!(
            enqueue(t.db().clone()).await.map_err(|e| e.to_string())?,
            None
        );
        assert_eq!(ids(t, T1, "work", "ready").await?, [id]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_requeued_job_runs_again_is_buried_again_and_can_be_requeued_again() -> Result {
    with_audit(async |t| {
        let owner = Admin::connect(t.owner_url()).await?;
        dead(&owner, T1, "work", 1, 5, "NULL, 'sales:manager'", 1).await?;
        let id = ids(t, T1, "work", "dead").await?[0];
        let failing = Handlers::new().with("work", Failing);
        let worker = Worker::new(t.db().clone(), failing.clone(), vec![], quick())?;
        let via = via()?;
        let scope = RequeueScope::Id(id);
        for round in 0..2 {
            let done = requeue(t.db(), &failing, &ask(T1, &scope, 500, &via)?).await?;
            assert_eq!(done.taken, [id], "round {round}");
            // Leased (attempt 1), failed and released; leased again (attempt 2), failed and
            // buried: the same id, a fresh `finished_at`, inside the keep period again.
            for _ in 0..2 {
                worker.pass(T1).await?;
            }
            let (state, attempts, error) = row(t.db(), T1, id).await?;
            assert_eq!((state.as_str(), attempts), ("dead", 2), "round {round}");
            assert!(error.is_some_and(|e| e.contains("still broken")));
        }
        assert_eq!(records(t.db(), T1).await?.len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_requeued_effect_job_hands_its_units_the_same_keys() -> Result {
    use common::effect::{Phase, Plan, Units, add_units, done_units, keyer, units_table};
    use zn_jobs::{NewJob, Outcome, RunAs, enqueue};
    const SEND: &str = "test:send";
    with_audit(async |t| {
        units_table(t.owner_url()).await?;
        let effect = |units: &Units| {
            Handlers::new()
                .with_effect_keys(keyer())
                .with_effect(SEND, units.clone())
        };
        // One attempt: the process dies after the perform, before the record, and the lease runs
        // out on that last attempt, so the job is buried with its units performed but not recorded.
        let tx = t.db().begin(T1).await?;
        let mut job = NewJob::new(SEND, common::nothing(), RunAs::Role("test:sender".into()));
        job.max_attempts = 1;
        let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
        tx.commit().await?;
        add_units(t.owner_url(), T1, id, 1, 3).await?;
        let crashing = Units::new(Plan {
            hang: true,
            ..Plan::default()
        });
        let w = Worker::new(t.db().clone(), effect(&crashing), vec![], quick())?;
        let run = tokio::spawn({
            let w = w.clone();
            async move { w.pass(T1).await }
        });
        crashing.reached(Phase::Performed).await?;
        run.abort();
        let _ = run.await;
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(w.pass(T1).await?.expired, 1);
        assert_eq!(row(t.db(), T1, id).await?.0, "dead");
        // Requeued in place: the same id, so the rerun's units get the keys the first run sent.
        let rerun = Units::new(Plan::default());
        let handlers = effect(&rerun);
        let via = via()?;
        let scope = RequeueScope::Id(id);
        let done = requeue(t.db(), &handlers, &ask(T1, &scope, 500, &via)?).await?;
        assert_eq!(done.taken, [id]);
        let w = Worker::new(t.db().clone(), handlers, vec![], quick())?;
        assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
        let keys = |u: &Units| -> Vec<(i64, String)> {
            u.sent().into_iter().map(|s| (s.unit, s.key)).collect()
        };
        assert_eq!(keys(&rerun).len(), 3);
        assert_eq!(keys(&crashing), keys(&rerun));
        assert_eq!(done_units(t.db(), T1).await?, [1, 2, 3]);
        Ok(())
    })
    .await
}
