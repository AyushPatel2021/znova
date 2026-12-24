//! The job worker with the spec examples (docs/decisions.md 2.3): `sales:expire_quotations` fires
//! from the tick and cancels old quotations as `sales:manager` with no user, a long schedule runs a
//! page per job, a schedule job not run as its own role is buried, and the framework sweep purges
//! old jobs; the spawned worker stops on the shutdown signal.
mod common;

use std::time::Duration;

use common::jobs::{EXPIRE, add, job, quick, quotation, record, setup, worker_of};
use common::shop::MIA;
use common::{ACME, Result};
use serde_json::{Value as Json, json};
use zn_jobs::{DUE_PAGE, Due, NewJob, Outcome, Resume, RunAs, SWEEP_KIND};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

#[test]
fn the_tick_fires_the_schedule_and_it_cancels_old_quotations_as_its_role() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let old = quotation(&s, "Q1", 40).await?;
        let recent = quotation(&s, "Q2", 3).await?;
        let confirmed = quotation(&s, "Q3", 40).await?;
        s.owner(&format!(
            "UPDATE sales_order SET state = 'confirmed' WHERE id = {confirmed}"
        ))
        .await?;
        // The first pass computes the next firings and fires nothing.
        let first = worker.pass(s.acme).await?;
        assert!(first.ticked.ran && first.ticked.enqueued.is_empty());
        assert_eq!(record(&s, old).await?["state"], json!("draft"));
        // Make the nightly firing due, as if 02:00 had passed.
        s.owner(&format!(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE name = '{EXPIRE}'"
        ))
        .await?;
        let pass = worker.pass(s.acme).await?;
        let [fired] = pass.ticked.enqueued.as_slice() else {
            return Err(format!("one firing expected: {pass:?}").into());
        };
        assert_eq!(pass.outcomes, [(*fired, Outcome::Done)]);
        let cancelled = record(&s, old).await?;
        assert_eq!(
            (&cancelled["state"], &cancelled["cancel_reason"]),
            (
                &json!("cancelled"),
                &json!("Expired: quoted more than 30 days ago")
            )
        );
        assert_eq!(
            cancelled["updated_by"],
            Json::Null,
            "a role run has no user"
        );
        assert_eq!(cancelled["created_by"], json!(1));
        assert_eq!(record(&s, recent).await?["state"], json!("draft"));
        assert_eq!(record(&s, confirmed).await?["state"], json!("confirmed"));
        // The firing's key is taken: the same slot never fires twice.
        let again = worker.pass(s.acme).await?;
        assert!(again.ticked.enqueued.is_empty() && again.outcomes.is_empty());
        Ok(())
    })?
}

#[test]
fn a_full_page_enqueues_the_next_page() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state, quoted_on)
             SELECT {t}, 'P' || g, 1, 1, 1, 'draft', current_date - 40 FROM generate_series(1, 1001) g"
        ))
        .await?;
        let first = add(
            &s,
            &NewJob::new(EXPIRE, json!({}), RunAs::Role("sales:manager".into())),
        )
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes, [(first, Outcome::Done)]);
        let pass = worker.pass(s.acme).await?;
        let [(second, Outcome::Done)] = pass.outcomes.as_slice() else {
            return Err(format!("the next page should run: {pass:?}").into());
        };
        assert_ne!(*second, first);
        let (_, count) = s
            .post(
                ACME,
                MIA,
                "sales:order",
                "count",
                &json!({ "filter": ["state", "=", "draft"], "exact": true }),
            )
            .await?;
        assert_eq!(count["count"], json!(0), "{count}");
        assert!(
            worker.pass(s.acme).await?.outcomes.is_empty(),
            "a short page ends the run"
        );
        Ok(())
    })?
}

#[test]
fn a_schedule_job_runs_only_as_its_own_role() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let old = quotation(&s, "Q1", 40).await?;
        let as_user = add(
            &s,
            &NewJob::new(EXPIRE, json!({}), RunAs::Role("sales:user".into())),
        )
        .await?;
        let as_alice = add(&s, &NewJob::new(EXPIRE, json!({}), RunAs::User(1))).await?;
        let bad_page = add(
            &s,
            &NewJob::new(
                EXPIRE,
                json!({ "after": "x" }),
                RunAs::Role("sales:manager".into()),
            ),
        )
        .await?;
        // Two jobs of one tenant at once (its share): two passes. (The old lease took all three
        // with a limit of two when the planner ran its subquery again: decisions 2.3 "Leases".)
        let mut outcomes = worker.pass(s.acme).await?.outcomes;
        outcomes.extend(worker.pass(s.acme).await?.outcomes);
        assert_eq!(
            outcomes,
            [
                (as_user, Outcome::Buried),
                (as_alice, Outcome::Buried),
                (bad_page, Outcome::Buried)
            ]
        );
        let (state, error) = job(&s, as_user).await?;
        assert_eq!(state, "dead");
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.starts_with("ZN-J703: ") && e.contains("sales:manager")),
            "{error:?}"
        );
        assert_eq!(
            record(&s, old).await?["state"],
            json!("draft"),
            "nothing ran"
        );
        Ok(())
    })?
}

#[test]
fn the_sweep_purges_old_jobs_and_runs_as_the_framework_only() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let done = add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        assert_eq!(worker.pass(s.acme).await?.outcomes, [(done, Outcome::Done)]);
        s.owner(&format!(
            "UPDATE zn_job SET finished_at = now() - interval '8 days' WHERE id = {done}"
        ))
        .await?;
        let sweep = add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        // Framework work never runs as a role: refused before it reaches the queue.
        let as_role = add(
            &s,
            &NewJob::new(SWEEP_KIND, json!({}), RunAs::Role("sales:manager".into())),
        )
        .await
        .map_err(|e| e.to_string());
        assert!(
            as_role.as_ref().is_err_and(|e| e.starts_with("ZN-J707: ")),
            "{as_role:?}"
        );
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes, [(sweep, Outcome::Done)]);
        assert_eq!(job(&s, done).await?.0, "gone", "purged after its retention");
        assert_eq!(job(&s, sweep).await?.0, "done");
        Ok(())
    })?
}

#[test]
fn the_key_sweep_commits_one_batch_per_job_and_follows_up_while_full() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let t = s.acme.0;
        // 2,500 expired keys (the batch is 1,000) and one live key.
        s.owner(&format!(
            "INSERT INTO zn_request_key (tenant_id, principal, key, salt, fingerprint, claim, \
             status, answer, expires_at) SELECT {t}, 1, 'k' || g, decode(repeat('00', 16), 'hex'), \
             decode(repeat('00', 32), 'hex'), decode(repeat('00', 16), 'hex'), 201, '{{}}', \
             now() - interval '1 minute' FROM generate_series(1, 2501) g; \
             UPDATE zn_request_key SET expires_at = now() + interval '1 day' \
             WHERE tenant_id = {t} AND key = 'k2501'"
        ))
        .await?;
        add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let mut done = Vec::new();
        for _ in 0..6 {
            let pass = worker.pass(s.acme).await?;
            done.extend(pass.outcomes);
            if done.len() >= 3 {
                break;
            }
        }
        // 1,000 and 1,000 (each full, each enqueuing the next) then 500: three jobs, three commits.
        assert_eq!(done.len(), 3, "{done:?}");
        assert!(done.iter().all(|(_, o)| *o == Outcome::Done), "{done:?}");
        s.owner(&format!(
            "DO $$ BEGIN \
               IF (SELECT count(*) FROM zn_request_key WHERE tenant_id = {t}) <> 1 THEN \
                 RAISE EXCEPTION 'expired keys left or the live key swept'; END IF; \
               IF (SELECT count(*) FROM zn_job WHERE tenant_id = {t} AND kind = 'zn.sweep' \
                   AND payload = '{{\"keys\": true}}'::jsonb) <> 2 THEN \
                 RAISE EXCEPTION 'not two follow-ups'; END IF; \
             END $$"
        ))
        .await?;
        // The last batch was not full: nothing more is due.
        let after = worker.pass(s.acme).await?;
        assert!(after.outcomes.is_empty(), "{after:?}");
        Ok(())
    })?
}

#[test]
fn the_spawned_worker_runs_jobs_until_the_stop_signal() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let id = add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let running = zn_server::jobs::spawn(worker, s.state.clone(), stopping);
        let mut state = String::new();
        for _ in 0..100 {
            state = job(&s, id).await?.0;
            if state == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(state, "done");
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), running).await??;
        // A dropped sender stops a worker too.
        let (s2, worker) = setup().await?;
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let running = zn_server::jobs::spawn(worker, s2.state.clone(), stopping);
        drop(stop);
        tokio::time::timeout(Duration::from_secs(5), running).await??;
        Ok(())
    })?
}

/// Rule 17: a poll of the due listing sends one statement when nothing is due, at one tenant and
/// with 1,000 more tenants holding work that is not due yet, and one when tenants are due: the
/// admission check (suspended and held tenants) reads memory, so a suspended tenant costs no
/// statement either and gets framework work only.
#[test]
fn a_poll_sends_one_statement_idle_or_with_due_tenants() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        // The first tick computes every schedule's next firing: nothing is due after it.
        worker.pass(s.acme).await?;
        worker.pass(s.beta).await?;
        let due =
            zn_server::jobs::due_listing(s.state.clone(), worker.db().clone(), worker.due_scan());
        let one = Budget {
            statements: 1,
            round_trips: 1,
        };
        let (page, sent) = measure(due.due(Resume::default(), DUE_PAGE)).await;
        assert_eq!(page?.tenants.len(), 0);
        one.check("an idle poll", sent)?;
        let owner = Admin::connect(s.db.owner_url()).await?;
        owner
            .script(
                "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
                 SELECT g, 'probe', '{}', 3, now() + interval '1 hour' \
                 FROM generate_series(1001::int8, 2000::int8) AS g",
            )
            .await?;
        let (page, sent) = measure(due.due(Resume::default(), DUE_PAGE)).await;
        assert_eq!(page?.tenants.len(), 0);
        one.check("an idle poll among 1,000 tenants", sent)?;
        add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let (page, sent) = measure(due.due(Resume::default(), DUE_PAGE)).await;
        let page = page?;
        let listed: Vec<TenantId> = page.tenants.iter().map(|t| t.tenant).collect();
        assert_eq!(listed, vec![s.acme]);
        assert_eq!(page.tenants[0].admit, zn_jobs::Admit::All);
        one.check("a poll with a due tenant", sent)?;
        // Suspended in the view a refresh swapped in: framework work only, still one statement.
        s.state
            .replace_suspended(zn_server::suspended::Suspended::new([s.acme]));
        let (page, sent) = measure(due.due(Resume::default(), DUE_PAGE)).await;
        let page = page?;
        assert_eq!(page.tenants.len(), 1);
        assert_eq!(page.tenants[0].admit, zn_jobs::Admit::FrameworkOnly);
        one.check("a poll with a suspended due tenant", sent)?;
        Ok(())
    })?
}

// ── Effect jobs and caller-carrying kinds (mail M0-C1) ──

/// The statement budget of every effect kind the server registers (rule 17, mail design 7.1): none
/// yet; mail's `zn.mail.*` kinds add theirs here with a counting test.
const EFFECT_BUDGETS: &[(&str, Budget)] = &[];

#[test]
fn every_effect_kind_of_the_server_has_a_statement_budget() -> Result {
    zn_sql::block_on(async {
        let (s, _worker) = setup().await?;
        let handlers = zn_server::jobs::handlers(&s.state, zn_auth::AuthConfig::default());
        for kind in handlers.effect_kinds() {
            assert!(
                EFFECT_BUDGETS.iter().any(|(k, _)| *k == kind),
                "the effect kind {kind:?} has no statement budget"
            );
        }
        Ok(())
    })?
}

/// Records the principal each run carried.
#[derive(Clone, Default)]
struct WhoAmI(std::sync::Arc<std::sync::Mutex<Vec<Option<i64>>>>);

impl zn_jobs::Handler for WhoAmI {
    fn run<'a>(&'a self, job: &'a zn_jobs::Job, _tx: &'a zn_sql::Tx) -> zn_jobs::Running<'a> {
        let user = job.caller::<zn_auth::Principal>().map(|p| p.user);
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(user);
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn a_caller_carrying_job_runs_as_its_reloaded_user_and_an_inactive_one_is_buried() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let seen = WhoAmI::default();
        let handlers = zn_server::jobs::handlers(&s.state, zn_auth::AuthConfig::default())
            .with_caller("zn.test.whoami", seen.clone());
        let caller_worker =
            zn_jobs::Worker::new(worker.db().clone(), handlers, vec![], common::jobs::quick())?;
        // Bob can no longer sign in.
        s.owner("UPDATE base_user SET active = false WHERE id = 2")
            .await?;
        let tx = s.db.db().begin(s.acme).await?;
        // The module path refuses a caller-carrying job.
        let refused = zn_jobs::enqueue(
            &tx,
            &NewJob::new("zn.test.whoami", json!({}), RunAs::User(1)),
        )
        .await
        .map_err(|e| e.code());
        assert_eq!(refused, Err("ZN-J716"));
        let alice =
            zn_server::jobs::enqueue_for(&tx, "zn.test.whoami", json!({}), 1, Some("a".into()))
                .await?
                .ok_or("key")?;
        let bob = zn_server::jobs::enqueue_for(&tx, "zn.test.whoami", json!({}), 2, None)
            .await?
            .ok_or("key")?;
        let again =
            zn_server::jobs::enqueue_for(&tx, "zn.test.whoami", json!({}), 1, Some("a".into()))
                .await?;
        assert_eq!(again, None, "the key is taken");
        tx.commit().await?;
        let mut outcomes = caller_worker.pass(s.acme).await?.outcomes;
        outcomes.sort_unstable_by_key(|o| o.0);
        assert_eq!(outcomes, [(alice, Outcome::Done), (bob, Outcome::Buried)]);
        let (state, error) = job(&s, bob).await?;
        assert_eq!(state, "dead");
        assert!(
            error.as_deref().is_some_and(|e| e.starts_with("ZN-J717: ")),
            "{error:?}"
        );
        // The handler read Alice's principal as the sign-in path loads it; Bob's never ran.
        let users = seen
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(users, [Some(1)]);
        Ok(())
    })?
}

/// Rule 17: reloading a caller-carrying job's user (`Principals::load`, the sign-in path's reader)
/// adds this to the job's own statements: the user row, its companies and its roles in one
/// statement (SV-2; three sent together before).
const RELOAD: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

#[test]
fn reloading_a_callers_user_keeps_its_statement_budget() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        let seen = WhoAmI::default();
        let handlers = zn_server::jobs::handlers(&s.state, zn_auth::AuthConfig::default())
            .with_caller("zn.test.whoami", seen.clone())
            .with("test:plain", seen.clone());
        let w = zn_jobs::Worker::new(worker.db().clone(), handlers, vec![], common::jobs::quick())?;
        let run = async |kind: &str| -> Result<zn_testkit::Counts> {
            let tx = s.db.db().begin(s.acme).await?;
            if kind == "test:plain" {
                let job = NewJob::new(kind, json!({}), RunAs::Role("test:worker".into()));
                zn_jobs::enqueue(&tx, &job).await?.ok_or("key")?;
            } else {
                zn_server::jobs::enqueue_for(&tx, kind, json!({}), 1, None)
                    .await?
                    .ok_or("key")?;
            }
            tx.commit().await?;
            let (pass, sent) = measure(w.pass(s.acme)).await;
            let outcomes: Vec<Outcome> = pass?.outcomes.into_iter().map(|o| o.1).collect();
            assert_eq!(outcomes, [Outcome::Done], "{kind}");
            Ok(sent)
        };
        // Warm the statement caches of both paths.
        run("test:plain").await?;
        run("zn.test.whoami").await?;
        let plain = run("test:plain").await?;
        let caller = run("zn.test.whoami").await?;
        let reload = zn_testkit::Counts {
            statements: caller.statements.saturating_sub(plain.statements),
            round_trips: caller.round_trips.saturating_sub(plain.round_trips),
            ..caller
        };
        RELOAD.check("a caller-carrying job's reload", reload)?;
        Ok(())
    })?
}

/// A stale suspended view fails closed for jobs: while the refreshes have failed for longer than
/// their intervals, every tenant gets framework work only (a tenant suspended since could not be
/// seen), and the first refresh that reads again gives module work back.
#[test]
fn a_stale_suspended_view_runs_framework_work_only_for_every_tenant() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        worker.pass(s.acme).await?;
        add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let due =
            zn_server::jobs::due_listing(s.state.clone(), worker.db().clone(), worker.due_scan());
        let admits = |page: zn_jobs::DuePage| -> Vec<(TenantId, zn_jobs::Admit)> {
            page.tenants.iter().map(|t| (t.tenant, t.admit)).collect()
        };
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::All)]
        );
        // The control role can no longer read the tenants: the refreshes fail.
        let control = common::control_role()?;
        let control = control.ident().as_str();
        s.owner(&format!("REVOKE SELECT ON zn_tenant FROM \"{control}\""))
            .await?;
        let deadline = Duration::from_secs(10);
        assert!(
            zn_server::suspended::refresh(&s.state, deadline)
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
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::FrameworkOnly)],
            "nobody gets module work on a stale view"
        );
        s.owner(&format!("GRANT SELECT ON zn_tenant TO \"{control}\""))
            .await?;
        zn_server::suspended::refresh(&s.state, deadline).await?;
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::All)]
        );
        Ok(())
    })?
}

// ── A stale held view fails closed for jobs | review 2026-12-19 ──

/// A stale held view fails closed for jobs like a stale suspended one: while the hold refreshes
/// have failed for longer than their intervals, every tenant gets framework work only (a tenant
/// held since could not be seen), and the first refresh that reads again gives module work back.
#[test]
fn a_stale_held_view_runs_framework_work_only_for_every_tenant() -> Result {
    zn_sql::block_on(async {
        let (s, worker) = setup().await?;
        // The hold table and the held listing the hold refresh reads.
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
        let deadline = Duration::from_secs(10);
        zn_server::holds::refresh(&s.state, deadline).await?;
        worker.pass(s.acme).await?;
        add(&s, &NewJob::new(SWEEP_KIND, json!({}), RunAs::Framework)).await?;
        let due =
            zn_server::jobs::due_listing(s.state.clone(), worker.db().clone(), worker.due_scan());
        let admits = |page: zn_jobs::DuePage| -> Vec<(TenantId, zn_jobs::Admit)> {
            page.tenants.iter().map(|t| (t.tenant, t.admit)).collect()
        };
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::All)]
        );
        // The application role can no longer list the held tenants: the refreshes fail.
        let app = app.ident().as_str();
        let function = "FUNCTION zn_held_tenants(int8, int4)";
        s.owner(&format!("REVOKE EXECUTE ON {function} FROM \"{app}\""))
            .await?;
        assert!(zn_server::holds::refresh(&s.state, deadline).await.is_err());
        s.state.hold_watch().set_interval(Duration::from_millis(1));
        tokio::time::sleep(Duration::from_millis(
            3 * u64::from(zn_server::holds::STALE_INTERVALS),
        ))
        .await;
        assert!(s.state.hold_watch().stale());
        assert!(!s.state.suspended_watch().stale(), "only the held view");
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::FrameworkOnly)],
            "nobody gets module work on a stale held view"
        );
        s.owner(&format!("GRANT EXECUTE ON {function} TO \"{app}\""))
            .await?;
        zn_server::holds::refresh(&s.state, deadline).await?;
        assert_eq!(
            admits(due.due(Resume::default(), DUE_PAGE).await?),
            [(s.acme, zn_jobs::Admit::All)]
        );
        Ok(())
    })?
}

// ── Logic calls keep the job's deadline (decisions 2.3, #472) ──

/// A schedule whose logic never returns, with a call limit of ten minutes: its call ends with the
/// job's deadline, so the engine's one thread is free again instead of spinning on.
#[test]
fn a_schedules_logic_call_ends_at_its_jobs_deadline() -> Result {
    zn_sql::block_on(async {
        let long = Duration::from_secs(600);
        let config = zn_runtime::PoolConfig {
            threads: 1,
            call_deadline: long,
            limits: zn_runtime::Limits {
                cpu: long,
                max_cpu: long,
                ..zn_runtime::Limits::default()
            },
            ..zn_runtime::PoolConfig::default()
        };
        let s = common::shop::shop_logic(config, &|sales| {
            sales["schedules"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|s| s["name"] == "expire_quotations"))
                .ok_or("no expire_quotations")?["function"] = json!("spinSchedule");
            let exports = sales["logic"]["exports"]
                .as_array_mut()
                .ok_or("no exports")?;
            exports.push(json!("spinSchedule"));
            exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            Ok(())
        })
        .await?;
        let lease = zn_jobs::Config {
            lease: Duration::from_secs(3),
            ..quick()
        };
        let worker = worker_of(&s, lease).await?;
        quotation(&s, "Q1", 40).await?;
        let id = add(
            &s,
            &NewJob::new(
                "sales:expire_quotations",
                json!({}),
                RunAs::Role("sales:manager".into()),
            ),
        )
        .await?;
        let pass = worker.pass(s.acme).await?;
        assert_eq!(pass.outcomes, [(id, Outcome::Retried)]);
        // The next call for the one engine thread runs at once. Without the job's deadline it would
        // wait behind the spin for ten minutes, past this bound (generous for a slow runner).
        tokio::time::timeout(Duration::from_secs(120), quotation(&s, "Q2", 1)).await??;
        Ok(())
    })?
}

/// The host's path for a caller-carrying job is bounded like every enqueue: one byte over the
/// default payload limit is refused and writes no row, at the limit it is queued.
#[test]
fn enqueue_for_bounds_its_payload() -> Result {
    zn_sql::block_on(async {
        let (s, _) = setup().await?;
        // A JSON string of n characters is n + 2 bytes.
        let payload = |bytes: usize| json!("x".repeat(bytes - 2));
        let tx = s.db.db().begin(s.acme).await?;
        let over = zn_server::jobs::enqueue_for(
            &tx,
            "zn.mail.send",
            payload(zn_jobs::PAYLOAD_BYTES + 1),
            1,
            None,
        )
        .await;
        assert_eq!(over.map_err(|e| e.code()), Err("ZN-J712"));
        let at = zn_server::jobs::enqueue_for(
            &tx,
            "zn.mail.send",
            payload(zn_jobs::PAYLOAD_BYTES),
            1,
            None,
        )
        .await?;
        assert!(at.is_some());
        tx.commit().await?;
        let t = s.acme.0;
        s.owner(&format!(
            "DO $$ BEGIN IF (SELECT count(*) FROM zn_job WHERE tenant_id = {t} \
             AND kind = 'zn.mail.send') <> 1 THEN \
             RAISE EXCEPTION 'only the job at the limit is queued'; END IF; END $$"
        ))
        .await
    })?
}
