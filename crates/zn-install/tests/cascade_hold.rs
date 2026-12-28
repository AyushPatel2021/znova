//! The install waits for delete jobs too big for one request (docs/decisions.md 5 "The install waits
//! for delete jobs"), against Postgres 18 as `zn_app`:
//!
//! 1. a plan adding a foreign key into an installed table waits for every live job (each live state)
//!    of a root whose reach holds that table, and with no wait left refuses with `ZN-M096` naming the
//!    tenant and the key, recording nothing of the release; a job of a root that cannot reach the
//!    table, a finished or refused job, or a plan with no such key holds nothing;
//! 2. the breaker: a held tenant's job that deleted nothing yet is refused, and the run goes on; a
//!    held tenant's job past its point of no return refuses the run at once, whatever the wait;
//! 3. the drain holds the edge key, so a start meanwhile is refused (`ZNV01`), and ends when the job
//!    does; no key is left behind after success or a refusal;
//! 4. the data half: a tenant with a job checking or deleting its records waits (with no wait left,
//!    `ZN-M096` and nothing of the tenant changed); a held tenant never waits: its job in `deleting`
//!    stays and the tenant moves, its job in `checking` is refused; a session holding the tenant's
//!    phase key keeps the step out until the wait ends, with no hang and no lock error; a waiting
//!    tenant is passed over and the walk goes on, with one wait for the run;
//! 5. a tenant the walk would pass over refuses a contract asked for (`zn migrate --contract`) with
//!    `ZN-M091` naming it, before anything changes; without `--contract` the run moves the others
//!    and ends with `ZN-M096` naming it; a move into checking in flight (the contract lock held
//!    shared) makes the contract wait and then refuse with `ZN-M091` naming the release, which stays
//!    expanded and is contracted by a later run; no key is left behind;
//! 6. the pending release's contract a new target runs first, without `--contract`, is checked
//!    under the contract lock too: a tenant with a job checking its records refuses the whole run
//!    with `ZN-M091` naming the release and the tenant once `ZN_INSTALL_CASCADE_WAIT_MS` ran out,
//!    with the time waited, nothing changed, the release still expanded and newest; a job that
//!    ends within the wait lets the same run contract it and install the new target (#793);
//! 7. a tenant the walk left unmoved refuses the pending release's contract on every path once its
//!    job ended, until a run of the installed release moves it; a tenant moved on a later visit does
//!    not; a run for some tenants refuses it for a tenant outside the run that is behind (one
//!    created after the release and never moved); a held tenant behind is named exactly once: by
//!    the holds while its hold holds back the contract (unreleased, not `ZN-H819`), else as behind
//!    (#849).
mod common;

use std::time::Duration;

use common::{Result, T1, T2, database, empty_lock, people, rows};
use serde_json::{Value as Json, json};
use zn_install::{CascadeWait, Executor, InstallError, Module, Options, Outcome, Tenants};
use zn_sql::DbError;
use zn_sql::admin::Admin;
use zn_sql::cascade::LIVE;
use zn_sql::control::Migrator;
use zn_sql::query::{TenantId, Value, Verdict};
use zn_testkit::TestDb;

/// The fixture's tenants.
const BOTH: [TenantId; 2] = [T1, T2];
/// A tenant outside the fixture's runs (#849).
const T3: TenantId = TenantId(3);

fn text(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
           "type": {"kind": "string", "max": 200}, "required": true, "pii": false})
}

fn reference(name: &str, id: u32, target: &str, on_delete: &str) -> Json {
    json!({"name": name, "stable_id": id, "label": "Reference", "help": "A reference",
           "type": {"kind": "ref", "target": target, "on_delete": on_delete}})
}

/// Module `store`: heads with lines that go with them (`cascade`), and an unrelated `other`; `note`
/// adds notes pointing at heads: a foreign key into the installed head table.
fn store(note: bool) -> Json {
    let mut models = vec![
        json!({"id": "store:head", "stable_id": 1, "label": "Head", "help": "A head",
               "fields": [text("name", 1)]}),
        json!({"id": "store:line", "stable_id": 2, "label": "Line", "help": "A line",
               "fields": [text("name", 1), reference("head", 2, "store:head", "cascade")]}),
        json!({"id": "store:other", "stable_id": 3, "label": "Other", "help": "Unrelated",
               "fields": [text("name", 1)]}),
    ];
    if note {
        models.push(
            json!({"id": "store:note", "stable_id": 4, "label": "Note", "help": "A note",
                   "fields": [text("name", 1), reference("head", 2, "store:head", "restrict")]}),
        );
    }
    let version = if note { "1.1.0" } else { "1.0.0" };
    json!({"format": 1,
        "module": {"name": "store", "version": version, "framework": "^0.1", "label": "Store",
                   "summary": "Heads and lines", "depends": ["people"]},
        "models": models})
}

/// Writes `people` and `store` (with notes when `note`) and loads them.
fn modules(path: &common::ModulePath, note: bool) -> Result<Vec<Module>> {
    path.write(&people(), None, Some(&empty_lock()))?;
    path.write(&store(note), None, Some(&empty_lock()))?;
    path.load()
}

fn waiting(ms: u64) -> Result<Options> {
    Ok(Options {
        cascade_wait: CascadeWait::new(ms)?,
        ..Options::default()
    })
}

fn table(outcome: &Outcome, model: &str) -> Result<String> {
    Ok(outcome
        .registry
        .model(model)
        .ok_or("no model")?
        .table
        .as_str()
        .to_owned())
}

/// The database with `store` installed without notes for both tenants, its head and other tables.
struct Fixture {
    t: TestDb,
    executor: Executor,
    path: common::ModulePath,
    head: String,
    other: String,
    owner: Admin,
    /// A second owner connection that tries the keys the run holds.
    probe: Migrator,
}

async fn fixture() -> Result<Fixture> {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &modules(&path, false)?,
            &BOTH,
            &Options {
                // Contracted, so a held tenant holds back no contract of the release before.
                contract: true,
                ..Options::default()
            },
        )
        .await?;
    let owner = Admin::connect(t.owner_url()).await?;
    // Listed behind a release across the database only once registered, as a real tenant is (#849).
    common::register(&owner, &BOTH).await?;
    let probe = Migrator::connect(t.owner_url(), 2000).await?;
    Ok(Fixture {
        probe,
        head: table(&outcome, "store:head")?,
        other: table(&outcome, "store:other")?,
        t,
        executor,
        path,
        owner,
    })
}

impl Fixture {
    /// A delete job of `tenant` on root table `model` in `state`, as a start writes it.
    async fn job(&self, tenant: TenantId, model: &str, state: &str) -> Result<i64> {
        self.owner
            .script(&format!(
                "SELECT set_config('zn.tenant_id', '{t}', false); \
                 INSERT INTO zn_cascade (tenant_id, model, state, edges) \
                 VALUES ({t}, '{model}', '{state}', decode(repeat('ab', 32), 'hex'))",
                t = tenant.0
            ))
            .await?;
        let found = rows(self.t.db(), tenant, "zn_cascade", &["id"]).await?;
        match found.last().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(*id),
            other => Err(format!("no job: {other:?}").into()),
        }
    }

    /// `tenant`'s job `id`'s state and code.
    async fn state(&self, tenant: TenantId, id: i64) -> Result<(String, Option<String>)> {
        let found = rows(self.t.db(), tenant, "zn_cascade", &["id", "state", "code"]).await?;
        for row in found {
            if let [Some(Value::Int(i)), Some(Value::Text(state)), code] = row.as_slice()
                && *i == id
            {
                let code = match code {
                    Some(Value::Text(c)) => Some(c.clone()),
                    _ => None,
                };
                return Ok((state.clone(), code));
            }
        }
        Err(format!("no job {id}").into())
    }

    async fn set_state(&self, tenant: TenantId, id: i64, state: &str) -> Result {
        self.owner
            .script(&format!(
                "SELECT set_config('zn.tenant_id', '{t}', false); \
                 UPDATE zn_cascade SET state = '{state}' WHERE tenant_id = {t} AND id = {id}",
                t = tenant.0
            ))
            .await?;
        Ok(())
    }

    /// `tenant` held, as the install holds a tenant whose shipped data failed.
    async fn hold(&self, tenant: TenantId) -> Result {
        self.owner
            .script(&format!(
                "SELECT set_config('zn.tenant_id', '{t}', false); \
                 INSERT INTO zn_tenant_hold (tenant_id, code, message) \
                 VALUES ({t}, 'ZN-M090', 'a record broke a check')",
                t = tenant.0
            ))
            .await?;
        Ok(())
    }

    /// The upgrade to notes with `options`.
    async fn upgrade(&self, options: &Options) -> std::result::Result<Outcome, InstallError> {
        let modules = modules(&self.path, true).map_err(|e| InstallError::Record(e.to_string()))?;
        self.executor.run(&modules, &BOTH, options).await
    }

    /// Whether another session holds the edge key now: this probe's own try, released at once.
    async fn edge_held(&self) -> Result<bool> {
        let free = self.probe.try_edge_lock().await?;
        if free {
            assert!(self.probe.unlock_edge().await?);
        }
        Ok(!free)
    }
}

/// `result` is `ZN-M096` naming `tenants` (and `stuck`), with the notes' key as its step when
/// `schema`.
fn refused(
    result: &std::result::Result<Outcome, InstallError>,
    tenants: &[i64],
    stuck: &[i64],
    schema: bool,
) -> bool {
    match result {
        Err(InstallError::DeleteJobs {
            tenants: t,
            stuck: s,
            steps,
            ..
        }) => {
            t == tenants
                && s == stuck
                && steps.is_empty() != schema
                && steps.iter().all(|n| n.contains("note"))
        }
        _ => false,
    }
}

#[tokio::test]
async fn a_new_key_into_a_table_a_live_job_deletes_from_waits_and_refuses_with_no_wait_left()
-> Result {
    let f = fixture().await?;
    let job = f.job(T1, &f.head, "walking").await?;
    let result = f.upgrade(&waiting(0)?).await;
    assert!(refused(&result, &[1], &[], true), "{result:?}");
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(
        text.starts_with("ZN-M096: tenant(s) 1 have live delete jobs"),
        "{text}"
    );
    assert!(
        text.contains("nothing of the release was applied"),
        "{text}"
    );
    assert!(!text.contains("abab"), "never a value: {text}");
    // Nothing of the release: the installed state is the one before, no key was added.
    let (state, _) = f.executor.installed().await?;
    assert!(
        state.target.iter().any(|m| m.module.version == "1.0.0"),
        "still the release before"
    );
    assert!(!f.edge_held().await?, "no key left after a refusal");
    // Each live state holds; a finished or refused job does not.
    for state in LIVE {
        f.set_state(T1, job, state).await?;
        let result = f.upgrade(&waiting(0)?).await;
        assert!(refused(&result, &[1], &[], true), "{state}: {result:?}");
    }
    f.set_state(T1, job, "done").await?;
    let other = f.job(T2, &f.head, "refused").await?;
    let outcome = f.upgrade(&waiting(0)?).await?;
    assert!(outcome.release.is_some());
    assert!(!f.edge_held().await?, "no key left after success");
    assert_eq!(f.state(T2, other).await?.0, "refused");
    Ok(())
}

#[tokio::test]
async fn a_job_that_cannot_reach_the_table_and_a_plan_without_such_a_key_hold_nothing() -> Result {
    let f = fixture().await?;
    // A root whose delete cannot reach heads (walking: the data half waits for none).
    f.job(T1, &f.other, "walking").await?;
    let outcome = f.upgrade(&waiting(0)?).await?;
    assert!(outcome.release.is_some());
    // The same target again with a live job of heads: no key to add, nothing waited for.
    f.job(T2, &f.head, "walking").await?;
    let again = f.upgrade(&waiting(0)?).await?;
    assert_eq!(again.ran, 0, "{again:?}");
    Ok(())
}

#[tokio::test]
async fn a_held_tenants_job_that_deleted_nothing_is_refused_and_one_past_that_point_stops_the_run()
-> Result {
    let f = fixture().await?;
    f.hold(T1).await?;
    let checking = f.job(T1, &f.head, "checking").await?;
    let deleting = f.job(T1, &f.head, "deleting").await?;
    // Past its point of no return: refused at once, even with the default wait.
    let result = f.upgrade(&Options::default()).await;
    assert!(refused(&result, &[1], &[1], true), "{result:?}");
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(
        text.contains("held tenant(s) 1 have a job past its point"),
        "{text}"
    );
    // The breaker refused the job that deleted nothing yet, with the install's code.
    assert_eq!(
        f.state(T1, checking).await?,
        ("refused".to_owned(), Some("ZN-M096".to_owned()))
    );
    assert_eq!(f.state(T1, deleting).await?.0, "deleting");
    assert!(!f.edge_held().await?);
    // Once the job past that point ends, the run goes on.
    f.set_state(T1, deleting, "done").await?;
    let fencing = f.job(T1, &f.head, "fencing").await?;
    let outcome = f.upgrade(&waiting(0)?).await?;
    assert!(outcome.release.is_some());
    assert_eq!(f.state(T1, fencing).await?.0, "refused");
    Ok(())
}

#[tokio::test]
async fn the_drain_holds_the_edge_key_and_ends_when_the_job_does() -> Result {
    let f = fixture().await?;
    let job = f.job(T1, &f.head, "deleting").await?;
    let options = waiting(CascadeWait::MAX_MS)?;
    let upgrade = f.upgrade(&options);
    let watch = async {
        // The barrier: the run holds the edge key while it waits.
        while !f.edge_held().await? {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A start meanwhile is refused at its first statement.
        let start = f.t.db().begin(T2).await?;
        let guarded = start.edge_guard(3).await;
        start.rollback().await?;
        let refused = matches!(
            guarded,
            Err(DbError::Verdict {
                verdict: Verdict::Missing,
                op: 3,
                ..
            })
        );
        f.set_state(T1, job, "done").await?;
        Result::Ok(refused)
    };
    let (outcome, start_refused) = tokio::join!(upgrade, watch);
    assert!(start_refused?, "a start during the drain is refused");
    assert!(outcome?.release.is_some());
    assert!(!f.edge_held().await?);
    Ok(())
}

#[tokio::test]
async fn a_tenants_data_step_waits_for_its_jobs_and_a_held_tenant_never_does() -> Result {
    let f = fixture().await?;
    let all = |ms| -> Result<Options> {
        Ok(Options {
            tenants: Tenants::All,
            ..waiting(ms)?
        })
    };
    let modules = modules(&f.path, false)?;
    // A job checking T2's records: T2's step waits; with no wait left, ZN-M096 for T2 alone.
    let checking = f.job(T2, &f.other, "checking").await?;
    let result = f.executor.run(&modules, &BOTH, &all(0)?).await;
    assert!(refused(&result, &[2], &[], false), "{result:?}");
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(text.contains("nothing of theirs was changed"), "{text}");
    // In `deleting` or `blocked` too; a walking job relies on nothing yet.
    for state in ["deleting", "blocked"] {
        f.set_state(T2, checking, state).await?;
        let result = f.executor.run(&modules, &BOTH, &all(0)?).await;
        assert!(refused(&result, &[2], &[], false), "{state}: {result:?}");
    }
    f.set_state(T2, checking, "walking").await?;
    f.executor.run(&modules, &BOTH, &all(0)?).await?;
    // Held: its job past its point of no return stays and the tenant moves; its checking job
    // is refused.
    f.set_state(T2, checking, "deleting").await?;
    f.hold(T2).await?;
    let second = f.job(T2, &f.other, "checking").await?;
    let outcome = f.executor.run(&modules, &BOTH, &all(0)?).await?;
    assert!(outcome.held.is_empty(), "{outcome:?}");
    assert_eq!(f.state(T2, checking).await?.0, "deleting");
    assert_eq!(
        f.state(T2, second).await?,
        ("refused".to_owned(), Some("ZN-M096".to_owned()))
    );
    assert!(
        outcome.tenants.iter().any(|r| r.tenant == T2),
        "the held tenant moved"
    );
    Ok(())
}

#[tokio::test]
async fn a_session_holding_the_phase_key_keeps_the_step_out_until_the_wait_ends() -> Result {
    let f = fixture().await?;
    let modules = modules(&f.path, false)?;
    // The owner's one connection holds tenant 1's phase key, as a job moving into the phase.
    f.owner
        .script(&format!(
            "SELECT pg_advisory_lock(hashtextextended('zn_cascade:' || {}::text, 0))",
            T1.0
        ))
        .await?;
    let options = Options {
        tenants: Tenants::All,
        ..waiting(50)?
    };
    let result = f.executor.run(&modules, &BOTH, &options).await;
    assert!(refused(&result, &[1], &[], false), "{result:?}");
    f.owner
        .script(&format!(
            "SELECT pg_advisory_unlock(hashtextextended('zn_cascade:' || {}::text, 0))",
            T1.0
        ))
        .await?;
    // Tenant 2 moved past tenant 1 in the refused run: only tenant 1 is left to move.
    let outcome = f.executor.run(&modules, &BOTH, &waiting(50)?).await?;
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T1], "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_waiting_tenant_is_passed_over_and_the_walk_goes_on() -> Result {
    let f = fixture().await?;
    let modules = modules(&f.path, false)?;
    let all = |ms| -> Result<Options> {
        Ok(Options {
            tenants: Tenants::All,
            ..waiting(ms)?
        })
    };
    // Tenant 1 has a job deleting its records: passed over, while tenant 2, after it, moves.
    let job = f.job(T1, &f.other, "deleting").await?;
    let result = f.executor.run(&modules, &BOTH, &all(0)?).await;
    assert!(refused(&result, &[1], &[], false), "{result:?}");
    f.set_state(T1, job, "walking").await?;
    let outcome = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(
        moved,
        [T1],
        "tenant 2 moved in the refused run: {outcome:?}"
    );
    // Both waiting: one wait for the run. The job of tenant 1 ends inside it, so it moves after
    // the walk's first pass; tenant 2's never does, so the run names tenant 2 alone.
    f.set_state(T1, job, "deleting").await?;
    let other = f.job(T2, &f.other, "blocked").await?;
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        f.set_state(T1, job, "done").await
    };
    let options = all(1_500)?;
    let (result, finished) = tokio::join!(f.executor.run(&modules, &BOTH, &options), finish);
    finished?;
    assert!(refused(&result, &[2], &[], false), "{result:?}");
    f.set_state(T2, other, "done").await?;
    let outcome = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T2], "tenant 1 moved inside the wait: {outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_contract_asked_for_is_refused_while_a_tenant_would_be_passed_over() -> Result {
    let f = fixture().await?;
    let job = f.job(T1, &f.other, "deleting").await?;
    // A walking job of tenant 2 relies on nothing yet, but its records may meet a reference the
    // tenant's logic sets, which would pass the tenant over too: it refuses as well
    // (docs/decisions.md 2.2 "The install's own references").
    let walking = f.job(T2, &f.other, "walking").await?;
    let contract = Options {
        contract: true,
        ..waiting(0)?
    };
    let result = f.upgrade(&contract).await;
    assert!(
        matches!(&result, Err(InstallError::ContractJobs { release: None, tenants, new_target: false, .. }) if tenants == &[1, 2]),
        "{result:?}"
    );
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(
        text.starts_with("ZN-M091: the contract cannot run while tenant(s) 1, 2 have"),
        "{text}"
    );
    // Nothing changed: the release before is still installed, nothing recorded or contracted.
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.0.0"));
    // Without --contract the same run moves tenant 2 and ends with ZN-M096 naming tenant 1.
    let result = f.upgrade(&waiting(0)?).await;
    assert!(refused(&result, &[1], &[], false), "{result:?}");
    f.set_state(T1, job, "done").await?;
    f.set_state(T2, walking, "done").await?;
    // Tenant 1 has not run the notes release's data steps: no contract past it (#849) until a run
    // without --contract moves it.
    let result = f.upgrade(&contract).await;
    assert!(
        matches!(&result, Err(InstallError::ContractBehind { tenants, new_target: false, .. }) if tenants == &[1]),
        "{result:?}"
    );
    let outcome = f.upgrade(&waiting(0)?).await?;
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T1], "tenant 2 moved in the run before: {outcome:?}");
    let outcome = f.upgrade(&contract).await?;
    assert!(outcome.contracted.is_some(), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_move_into_checking_in_flight_makes_the_contract_wait_then_refuse() -> Result {
    let f = fixture().await?;
    let key = zn_sql::cascade::CONTRACT_LOCK;
    f.owner
        .script(&format!("SELECT pg_advisory_lock_shared({key})"))
        .await?;
    let contract = |ms| -> Result<Options> {
        Ok(Options {
            contract: true,
            ..waiting(ms)?
        })
    };
    let result = f.upgrade(&contract(300)?).await;
    let release = match &result {
        Err(InstallError::ContractJobs {
            release: Some(release),
            tenants,
            new_target: false,
            ..
        }) if tenants.is_empty() => *release,
        other => return Err(format!("{other:?}").into()),
    };
    f.owner
        .script(&format!("SELECT pg_advisory_unlock_shared({key})"))
        .await?;
    assert!(f.probe.try_contract_lock().await?, "free after the refusal");
    assert!(f.probe.unlock_contract().await?);
    // Its expand steps ran and it stays expanded, as a contract not asked for. The refused run
    // moved no tenant, so the next run asked to contract is refused for both (#849); a run
    // without --contract moves them, and the one after contracts it.
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.1.0"));
    let result = f.upgrade(&contract(0)?).await;
    assert!(
        matches!(&result, Err(InstallError::ContractBehind { release: r, tenants, new_target: false }) if *r == release && tenants == &[1, 2]),
        "{result:?}"
    );
    let moved = f.upgrade(&waiting(0)?).await?;
    assert_eq!(moved.tenants.len(), 2, "{moved:?}");
    let outcome = f.upgrade(&contract(0)?).await?;
    assert_eq!(outcome.contracted, Some(release), "{outcome:?}");
    assert!(
        f.probe.try_contract_lock().await?,
        "free after the contract"
    );
    assert!(f.probe.unlock_contract().await?);
    Ok(())
}

/// `store` with notes at `version`: a new target on the notes release, nothing else changed.
fn later(path: &common::ModulePath, version: &str) -> Result<Vec<Module>> {
    let mut store = store(true);
    store["module"]["version"] = json!(version);
    path.write(&people(), None, Some(&empty_lock()))?;
    path.write(&store, None, Some(&empty_lock()))?;
    path.load()
}

#[tokio::test]
async fn a_new_target_runs_the_pending_contract_under_the_lock_and_a_live_job_refuses_it() -> Result
{
    let f = fixture().await?;
    // The notes release, not contracted: it stays pending.
    let notes = f.upgrade(&waiting(0)?).await?;
    let pending = notes.release.ok_or("no release")?;
    assert_eq!(notes.contracted, None, "{notes:?}");
    // Tenant 1's job enters checking; a new target without --contract would contract the notes
    // release first: refused, naming the release and the tenant.
    let job = f.job(T1, &f.other, "checking").await?;
    let modules = later(&f.path, "1.2.0")?;
    let result = f.executor.run(&modules, &BOTH, &waiting(0)?).await;
    assert!(
        matches!(&result, Err(InstallError::ContractJobs { release: Some(r), tenants, new_target: true, .. }) if *r == pending && tenants == &[1]),
        "{result:?}"
    );
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(
        text.starts_with(&format!(
            "ZN-M091: a new target first runs the contract of release {pending}, which cannot \
             run while tenant(s) 1 have"
        )),
        "{text}"
    );
    assert!(f.probe.try_contract_lock().await?, "free after the refusal");
    assert!(f.probe.unlock_contract().await?);
    // Nothing changed: the notes release is still the installed target, still expanded, and no
    // release of the new target was recorded (#793).
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.1.0"));
    assert!(
        expanded_newest(&f.probe, pending).await?,
        "the notes release expanded and newest"
    );
    // A job that outlives the wait refuses after it, with the time waited in the refusal (#793).
    let result = f.executor.run(&modules, &BOTH, &waiting(300)?).await;
    match &result {
        Err(InstallError::ContractJobs {
            release: Some(r),
            tenants,
            new_target: true,
            waited_ms,
        }) if *r == pending && tenants == &[1] && *waited_ms >= 300 => {}
        other => return Err(format!("{other:?}").into()),
    }
    let text = result.err().map_or_default(|e| e.to_string());
    assert!(text.contains("(the run waited "), "{text}");
    assert!(
        expanded_newest(&f.probe, pending).await?,
        "still expanded after the wait"
    );
    // A job that ends within the wait lets the deploy through: the same run waits, then contracts
    // the notes release (still expanded: only an expanded release is contracted) and installs the
    // new target.
    let finish = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        f.set_state(T1, job, "done").await
    };
    let options = waiting(60_000)?;
    let (outcome, finished) = tokio::join!(f.executor.run(&modules, &BOTH, &options), finish);
    finished?;
    let outcome = outcome?;
    assert_eq!(outcome.contracted, Some(pending), "{outcome:?}");
    assert!(outcome.release.is_some_and(|r| r != pending), "{outcome:?}");
    assert_eq!(outcome.tenants.len(), 2, "{outcome:?}");
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.2.0"));
    assert!(
        f.probe.try_contract_lock().await?,
        "free after the contract"
    );
    assert!(f.probe.unlock_contract().await?);
    Ok(())
}

/// Whether release `id` is the newest recorded (no expanding release after it) and expanded.
async fn expanded_newest(probe: &Migrator, id: i64) -> Result<bool> {
    let latest = probe.latest_releases(3).await?;
    let newest = latest.first().ok_or("no release")?;
    Ok(newest.id == id && newest.phase == zn_sql::control::ReleasePhase::Expanded)
}

// ── a contract waits for every tenant of its release | #849 ──

/// The newest release's id.
async fn newest(probe: &Migrator) -> Result<i64> {
    let latest = probe.latest_releases(1).await?;
    Ok(latest.first().ok_or("no release")?.id)
}

/// `tenant`'s hold released, as an operator's release marks it.
async fn released(f: &Fixture, tenant: TenantId) -> Result {
    f.owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             UPDATE zn_tenant_hold SET released_at = now() WHERE tenant_id = {t}",
            t = tenant.0
        ))
        .await?;
    Ok(())
}

/// A tenant the notes release's run left unmoved (`ZN-M096`) refuses the notes release's
/// contract once its job ended, when nothing live is left to find: a new target, with or without
/// `--contract`, and `--contract` on the installed target are refused with `ZN-M091` naming it
/// and the release, nothing changed, the release still expanded and newest, the contract lock
/// free; a tenant under a released hold that is behind too is not named (the operator released it
/// so the others go on, and the walk moves it later). The installed release run again moves both,
/// and the new target then contracts the release and installs.
#[tokio::test]
async fn a_tenant_left_behind_refuses_the_pending_contract_on_every_path_until_it_moves() -> Result
{
    let f = fixture().await?;
    let job = f.job(T1, &f.other, "deleting").await?;
    let result = f.upgrade(&waiting(0)?).await;
    assert!(refused(&result, &[1], &[], false), "{result:?}");
    let pending = newest(&f.probe).await?;
    assert!(expanded_newest(&f.probe, pending).await?);
    f.set_state(T1, job, "done").await?;
    // Tenant 2 moved, then its hold released and its finished target forgotten: behind, but under
    // a released hold, so not waited for.
    f.hold(T2).await?;
    released(&f, T2).await?;
    f.probe.forget_synced(&[T2]).await?;
    let modules = later(&f.path, "1.2.0")?;
    let contract = |ms| -> Result<Options> {
        Ok(Options {
            contract: true,
            ..waiting(ms)?
        })
    };
    let behind = |result: &std::result::Result<Outcome, InstallError>, first: bool| {
        matches!(result, Err(InstallError::ContractBehind { release, tenants, new_target })
            if *release == pending && tenants == &[1] && *new_target == first)
    };
    for options in [waiting(0)?, contract(0)?] {
        let result = f.executor.run(&modules, &BOTH, &options).await;
        assert!(behind(&result, true), "{result:?}");
        let text = result.err().map_or_default(|e| e.to_string());
        assert!(
            text.starts_with(&format!(
                "ZN-M091: a new target first runs the contract of release {pending}, which \
                 cannot run while tenant(s) 1 have not finished its data steps"
            )),
            "{text}"
        );
    }
    let result = f.upgrade(&contract(0)?).await;
    assert!(behind(&result, false), "{result:?}");
    // Nothing changed: the notes release installed, expanded and newest, the lock free.
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.1.0"));
    assert!(expanded_newest(&f.probe, pending).await?);
    assert!(f.probe.try_contract_lock().await?, "free after the refusal");
    assert!(f.probe.unlock_contract().await?);
    // The installed release run again moves tenant 1 (and tenant 2, released); the new target then
    // contracts the notes release and installs.
    let again = f.upgrade(&waiting(0)?).await?;
    let moved: Vec<TenantId> = again.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, BOTH, "{again:?}");
    assert_eq!(again.contracted, None, "{again:?}");
    let outcome = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
    assert_eq!(outcome.contracted, Some(pending), "{outcome:?}");
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.2.0"));
    Ok(())
}

/// A tenant passed over on the walk's first pass and moved on a later visit of the same run is
/// recorded like the others: the next target contracts the release.
#[tokio::test]
async fn a_tenant_moved_on_a_later_visit_lets_the_pending_contract_through() -> Result {
    let f = fixture().await?;
    let job = f.job(T1, &f.other, "deleting").await?;
    let finish = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        f.set_state(T1, job, "done").await
    };
    let options = waiting(60_000)?;
    let (notes, finished) = tokio::join!(f.upgrade(&options), finish);
    finished?;
    let notes = notes?;
    let mut moved: Vec<TenantId> = notes.tenants.iter().map(|r| r.tenant).collect();
    moved.sort_by_key(|t| t.0);
    assert_eq!(moved, BOTH, "{notes:?}");
    let pending = notes.release.ok_or("no release")?;
    let outcome = f
        .executor
        .run(&later(&f.path, "1.2.0")?, &BOTH, &waiting(0)?)
        .await?;
    assert_eq!(outcome.contracted, Some(pending), "{outcome:?}");
    Ok(())
}

/// A tenant of the database outside the run, created after the pending release and never moved
/// (no finished target): a run for the others, or for one of them, asked to install a new target
/// or to contract, is refused with `ZN-M091` naming it alone, nothing changed; once a run moves
/// it, the new target contracts the release.
#[tokio::test]
async fn a_run_for_some_tenants_is_refused_for_a_tenant_outside_it_that_is_behind() -> Result {
    let f = fixture().await?;
    let notes = f.upgrade(&waiting(0)?).await?;
    let pending = notes.release.ok_or("no release")?;
    assert!(expanded_newest(&f.probe, pending).await?);
    common::register(&f.owner, &[T3]).await?;
    let modules = later(&f.path, "1.2.0")?;
    let contract = Options {
        contract: true,
        ..waiting(0)?
    };
    for (tenants, options, new_target) in [
        (&BOTH[..], waiting(0)?, true),
        (&[T1][..], waiting(0)?, true),
        (&[T2][..], contract.clone(), true),
    ] {
        let result = f.executor.run(&modules, tenants, &options).await;
        assert!(
            matches!(&result, Err(InstallError::ContractBehind { release, tenants, new_target: n })
                if *release == pending && tenants == &[3] && *n == new_target),
            "{tenants:?}: {result:?}"
        );
    }
    // The installed release asked to contract, for tenant 1 only: refused too.
    let result = f
        .executor
        .run(&modules_notes(&f.path)?, &[T1], &contract)
        .await;
    assert!(
        matches!(&result, Err(InstallError::ContractBehind { tenants, new_target: false, .. })
            if tenants == &[3]),
        "{result:?}"
    );
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.1.0"));
    assert!(expanded_newest(&f.probe, pending).await?);
    assert!(
        f.probe.try_contract_lock().await?,
        "free after the refusals"
    );
    assert!(f.probe.unlock_contract().await?);
    // A run of the installed release for tenant 3 moves it; the new target then contracts.
    let moved = f
        .executor
        .run(&modules_notes(&f.path)?, &[T3], &waiting(0)?)
        .await?;
    assert_eq!(moved.tenants.len(), 1, "{moved:?}");
    let outcome = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
    assert_eq!(outcome.contracted, Some(pending), "{outcome:?}");
    Ok(())
}

/// The notes release's modules (the installed target after [`Fixture::upgrade`]).
fn modules_notes(path: &common::ModulePath) -> Result<Vec<Module>> {
    modules(path, true)
}

// ── a held tenant behind is named once | #849 ──

/// The outcome of a held tenant behind: the contract was refused by the holds, or as behind, or
/// ran (the tenant is left out of both rules).
#[derive(Debug, PartialEq, Eq)]
enum Named {
    Held,
    Behind,
    Neither,
}

/// Tenant 3, registered after the notes release and never moved (so behind it), under a hold with
/// `code`, released when `release`: a new target for the fixture's tenants is refused naming tenant
/// 3 exactly once, by the rule `named` says, nothing changed; the notes release asked to contract
/// is refused as behind the same way, or, while the hold holds the contract back, runs without
/// contracting (the holds keep it, naming no tenant). Then, unless the hold still holds the
/// tenant back, a run of the installed release for tenant 3 moves it and the new target contracts
/// the release. When `named` is neither, the notes release asked to contract contracts at once,
/// and the new target then installs.
async fn held_behind(code: &str, release: bool, named: &Named) -> Result {
    let f = fixture().await?;
    let notes = f.upgrade(&waiting(0)?).await?;
    let pending = notes.release.ok_or("no release")?;
    common::register(&f.owner, &[T3]).await?;
    f.owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '3', false); \
             INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES (3, '{code}', 'held')"
        ))
        .await?;
    if release {
        released(&f, T3).await?;
    }
    let modules = later(&f.path, "1.2.0")?;
    let contract = Options {
        contract: true,
        ..waiting(0)?
    };
    if *named == Named::Neither {
        let asked = f
            .executor
            .run(&modules_notes(&f.path)?, &BOTH, &contract)
            .await?;
        assert_eq!(asked.contracted, Some(pending), "{asked:?}");
        let next = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
        assert!(next.release.is_some(), "{next:?}");
        return Ok(());
    }
    for (run, new_target) in [(modules.clone(), true), (modules_notes(&f.path)?, false)] {
        let options = if new_target {
            waiting(0)?
        } else {
            contract.clone()
        };
        let result = f.executor.run(&run, &BOTH, &options).await;
        if !new_target && *named == Named::Held {
            let kept = result?;
            assert_eq!(kept.contracted, None, "held back: {kept:?}");
            continue;
        }
        let found = match &result {
            Err(InstallError::ContractHeld { release, tenants })
                if *release == pending && tenants == &[3] =>
            {
                Named::Held
            }
            Err(InstallError::ContractBehind {
                release,
                tenants,
                new_target: n,
            }) if *release == pending && tenants == &[3] && *n == new_target => Named::Behind,
            other => return Err(format!("{code} released {release}: {other:?}").into()),
        };
        assert_eq!(&found, named, "{code} released {release}: {result:?}");
        let text = result.err().map_or_default(|e| e.to_string());
        assert_eq!(
            text.matches("tenant(s) 3 ").count(),
            1,
            "named once: {text}"
        );
    }
    let (state, _) = f.executor.installed().await?;
    assert!(state.target.iter().any(|m| m.module.version == "1.1.0"));
    assert!(expanded_newest(&f.probe, pending).await?);
    if *named == Named::Behind {
        f.executor
            .run(&modules_notes(&f.path)?, &[T3], &waiting(0)?)
            .await?;
        let outcome = f.executor.run(&modules, &BOTH, &waiting(0)?).await?;
        assert_eq!(outcome.contracted, Some(pending), "{outcome:?}");
    }
    Ok(())
}

/// An unreleased hold holds back the contract: the holds name the tenant (`ContractHeld`), never
/// the behind rule as well.
#[tokio::test]
async fn a_held_tenant_behind_under_an_unreleased_hold_is_named_by_the_holds_alone() -> Result {
    held_behind("ZN-M090", false, &Named::Held).await
}

/// A released hold holds back nothing, and its tenant is not waited for as behind either: the
/// operator released it so the others go on, and the walk moves it on a later visit.
#[tokio::test]
async fn a_held_tenant_behind_under_a_released_hold_lets_the_contract_through() -> Result {
    held_behind("ZN-M090", true, &Named::Neither).await
}

/// A hold for repeated numbers (`ZN-H819`) never holds back the contract, released or not: the
/// tenant is named as behind, once.
#[tokio::test]
async fn a_held_tenant_behind_under_an_unreleased_numbers_hold_is_named_as_behind_once() -> Result {
    held_behind("ZN-H819", false, &Named::Behind).await
}

#[tokio::test]
async fn a_held_tenant_behind_under_a_released_numbers_hold_is_named_as_behind_once() -> Result {
    held_behind("ZN-H819", true, &Named::Behind).await
}
