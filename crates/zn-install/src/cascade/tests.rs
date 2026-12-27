use zn_sql::Ident;
use zn_sql::ddl::{ForeignKey, OnDelete};

use super::{CascadeWait, EdgeHold, EdgeSteps, changes, edge_steps, letter};

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn fk(on_delete: OnDelete, replace: bool) -> ForeignKey {
    ForeignKey {
        table: id("zt_line"),
        name: id("zt_line__head__fk"),
        columns: vec![id("tenant_id"), id("head")],
        ref_table: id("zt_head"),
        ref_columns: vec![id("tenant_id"), id("id")],
        on_delete,
        replace,
    }
}

#[test]
fn the_wait_holds_from_none_to_a_day() {
    assert_eq!(CascadeWait::default(), CascadeWait::DEFAULT);
    assert_eq!(CascadeWait::DEFAULT.get().as_millis(), 900_000);
    assert_eq!(
        CascadeWait::parse(" 0 ").map(CascadeWait::get),
        Ok(std::time::Duration::ZERO)
    );
    assert_eq!(
        CascadeWait::parse("86400000").map(|w| w.get().as_millis()),
        Ok(86_400_000)
    );
    for refused in ["86400001", "-1", "1.5", "", "fifteen"] {
        assert_eq!(
            CascadeWait::parse(refused).map_err(|e| e.code()),
            Err("ZN-M102"),
            "{refused:?}"
        );
    }
    assert_eq!(
        CascadeWait::new(CascadeWait::MAX_MS + 1).map_err(|e| e.code()),
        Err("ZN-M102")
    );
    let long = "9".repeat(40);
    let quoted = CascadeWait::parse(&long).map_err(|e| e.to_string());
    assert!(
        quoted
            .as_ref()
            .is_err_and(|t| t.contains(&"9".repeat(32)) && !t.contains(&"9".repeat(33))),
        "{quoted:?}"
    );
    let read = |value: Option<&str>| {
        CascadeWait::from_vars(|name| {
            assert_eq!(name, CascadeWait::VAR);
            value.map(str::to_owned)
        })
    };
    assert_eq!(read(None), Ok(CascadeWait::DEFAULT));
    assert_eq!(read(Some("50")).map(|w| w.get().as_millis()), Ok(50));
    assert_eq!(read(Some("x")).map_err(|e| e.code()), Err("ZN-M102"));
}

#[test]
fn a_key_changes_the_edges_only_when_postgres_lacks_it_as_planned() {
    // Without replace: only an absent key is added.
    assert!(changes(&fk(OnDelete::Cascade, false), None));
    assert!(!changes(&fk(OnDelete::Cascade, false), Some('c')));
    assert!(!changes(&fk(OnDelete::Cascade, false), Some('r')));
    // With replace: absent, or held with another action.
    assert!(changes(&fk(OnDelete::Cascade, true), None));
    assert!(changes(&fk(OnDelete::Cascade, true), Some('r')));
    assert!(!changes(&fk(OnDelete::Cascade, true), Some('c')));
    assert!(!changes(&fk(OnDelete::Restrict, true), Some('r')));
    let null = OnDelete::SetNull(vec![id("head")]);
    assert_eq!(letter(&null), 'n');
    assert!(!changes(&fk(null.clone(), true), Some('n')));
    assert!(changes(&fk(null, true), Some('a')));
}

// ── the schema half against a database: its statements and the edge key on every path ──

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn role(var: &str, default: &str) -> Result<zn_sql::ddl::AppRole, Box<dyn std::error::Error>> {
    let name = std::env::var(var).unwrap_or_else(|_| default.to_owned());
    Ok(zn_sql::ddl::AppRole::new(Ident::new(&name)?)?)
}

/// A database with the install's tables, the delete jobs' and the held tenants' listings (the
/// breaker reads the latter), its owner connection holding
/// nothing, and a second one that probes the keys.
async fn database() -> Result<
    (
        zn_testkit::TestDb,
        zn_sql::control::Migrator,
        zn_sql::control::Migrator,
    ),
    Box<dyn std::error::Error>,
> {
    let t = zn_testkit::TestDb::new("install_edges", "SELECT 1").await?;
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    let app = role("ZN_TEST_PG_APP", "zn_app")?;
    let across = role("ZN_TEST_PG_ACROSS", zn_sql::across::DEFAULT_ACROSS_ROLE)?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in crate::framework_migrations(&app)?
        .into_iter()
        .chain(zn_sql::cascade::tenant_migrations(&app, &across)?)
        .chain(zn_sql::across::held_migrations(&app, &across)?)
    {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    let probe = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    Ok((t, m, probe))
}

/// Whether a session other than `probe`'s holds the edge key now.
async fn edge_held(probe: &zn_sql::control::Migrator) -> Result<bool, Box<dyn std::error::Error>> {
    let free = probe.try_edge_lock().await?;
    if free {
        assert!(probe.unlock_edge().await?);
    }
    Ok(!free)
}

fn steps() -> EdgeSteps {
    EdgeSteps {
        models: vec!["zt_head".to_owned()],
        names: vec!["zt_line__head__fk".to_owned()],
        runs: vec![(0, 0)],
    }
}

#[tokio::test]
async fn the_schema_half_sends_nothing_without_a_trigger_and_four_statements_with_one() -> TestResult
{
    let (t, m, probe) = database().await?;
    // No foreign key into an installed table: nothing read, nothing listed.
    let plan = zn_schema::Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    };
    let installed = crate::release::State::default();
    let (found, sent) = zn_testkit::measure(edge_steps(&m, &plan, &installed)).await;
    assert!(found?.is_none());
    zn_testkit::Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("a plan without a trigger", sent)?;
    // A trigger and no live job: the pre-check's listing, then the key's try, the listing again
    // and the unlock.
    let mut edges = EdgeHold::new(t.db(), steps(), std::time::Duration::from_secs(1));
    let (taken, sent) = zn_testkit::measure(async {
        edges.precheck(&m).await?;
        edges.take(&m).await?;
        let between = edge_held(&probe)
            .await
            .map_err(|e| crate::InstallError::Record(e.to_string()))?;
        edges.release(&m).await?;
        Ok::<_, crate::InstallError>(between)
    })
    .await;
    assert!(taken?, "the key is held between the take and the release");
    // The probe's own try runs on its connection inside the scope: one more (it fails, so the
    // probe has nothing to unlock).
    zn_testkit::Budget {
        statements: 4 + 1,
        round_trips: 4 + 1,
    }
    .check("a trigger with no live job", sent)?;
    assert!(!edge_held(&probe).await?, "released");
    assert_eq!(
        edges.waits(),
        super::CascadeWaits::default(),
        "no wait, no refusal"
    );
    Ok(())
}

#[tokio::test]
async fn a_step_that_fails_after_the_take_releases_the_edge_key() -> TestResult {
    let (t, m, probe) = database().await?;
    // One expand step adding a foreign key into a table that does not exist: it fails after the
    // run took the key for it.
    let fk = fk(OnDelete::Cascade, false);
    let plan = zn_schema::Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![zn_schema::Step {
            op: zn_sql::ddl::DdlOp::AddForeignKey(fk),
            stage: zn_schema::Stage::ForeignKey,
            phase: zn_schema::Phase::Expand,
            risk: zn_schema::Risk::R0,
            subject: "zt:line.head".to_owned(),
            reason: "a reference".to_owned(),
        }],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    };
    let gate = crate::apply::Gate {
        allowed: zn_schema::Risk::R3,
        approved: None,
        contract: false,
        downgrade: false,
        retry: crate::apply::Retry {
            attempts: 1,
            ..crate::apply::Retry::DEFAULT
        },
        numbers_held: vec![],
        relax_wait: std::time::Duration::ZERO,
        #[cfg(feature = "test-clock")]
        relax_sleep: crate::apply::RelaxSleep::Wall,
        statement: zn_sql::partition::StatementLimit::default(),
        cascade_wait: std::time::Duration::from_secs(1),
    };
    let mut hold = EdgeHold::new(t.db(), steps(), gate.cascade_wait);
    let ran = crate::apply::run(&m, &plan, zn_schema::Phase::Expand, &gate, Some(&mut hold)).await;
    assert!(ran.is_err(), "{ran:?}");
    assert!(
        !edge_held(&probe).await?,
        "the failed step released the key"
    );
    // The connection that ran it is alive and still holds nothing: a start is not refused.
    assert!(m.try_edge_lock().await?);
    assert!(m.unlock_edge().await?);
    Ok(())
}

// ── the phase key after each path of the data step | review of #768 ──

/// Whether no session holds `tenant`'s phase key now: the owner's exclusive try, released at
/// once.
async fn phase_free(
    owner: &zn_sql::admin::Admin,
    tenant: i64,
) -> Result<bool, Box<dyn std::error::Error>> {
    let key = format!("hashtextextended('zn_cascade:' || {tenant}::text, 0)");
    let tried = owner
        .script(&format!(
            "DO $$ BEGIN IF pg_try_advisory_lock({key}) THEN PERFORM pg_advisory_unlock({key}); \
             ELSE RAISE EXCEPTION 'zn phase key held'; END IF; END $$"
        ))
        .await;
    match tried {
        Ok(()) => Ok(true),
        Err(e) if e.to_string().contains("zn phase key held") => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// A delete job of `tenant` in `state`, as a start writes it.
async fn job(owner: &zn_sql::admin::Admin, tenant: i64, state: &str) -> TestResult {
    owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false); \
             INSERT INTO zn_cascade (tenant_id, model, state, edges) \
             VALUES ({tenant}, 'zt_head', '{state}', decode(repeat('ab', 32), 'hex'))"
        ))
        .await?;
    Ok(())
}

#[tokio::test]
async fn the_phase_key_is_free_after_a_moved_a_held_a_passed_over_and_a_failed_tenant() -> TestResult
{
    use zn_sql::query::TenantId;
    let (t, m, _probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let mut waits = super::CascadeWaits::default();
    // Moved: no job, so the key is held through the step and free after the leave.
    assert!(super::try_enter(&m, t.db(), TenantId(1), false, &mut waits).await?);
    assert!(!phase_free(&owner, 1).await?, "held through the step");
    super::leave(&m, TenantId(1)).await?;
    assert!(phase_free(&owner, 1).await?, "free after a moved tenant");
    // Passed over: a job deleting the tenant's records, so the try leaves at once.
    job(&owner, 2, "deleting").await?;
    assert!(!super::try_enter(&m, t.db(), TenantId(2), false, &mut waits).await?);
    assert!(
        phase_free(&owner, 2).await?,
        "free after a passed-over tenant"
    );
    assert_eq!(waits, super::CascadeWaits::default());
    // Held: its checking job is refused, the tenant enters and is free after the leave.
    job(&owner, 3, "checking").await?;
    assert!(super::try_enter(&m, t.db(), TenantId(3), true, &mut waits).await?);
    assert_eq!(
        waits.refused, 1,
        "the held tenant's checking job is refused"
    );
    assert!(!phase_free(&owner, 3).await?);
    super::leave(&m, TenantId(3)).await?;
    assert!(phase_free(&owner, 3).await?, "free after a held tenant");
    // A step that failed: the quiet leave frees the key; a second leave finds nothing held.
    assert!(super::try_enter(&m, t.db(), TenantId(4), false, &mut waits).await?);
    super::leave_quietly(&m, TenantId(4)).await;
    assert!(phase_free(&owner, 4).await?, "free after a failed step");
    assert!(
        super::leave(&m, TenantId(4)).await.is_err(),
        "nothing left to release"
    );
    Ok(())
}

#[tokio::test]
async fn a_contract_reads_one_listing_per_slice_and_a_tenant_listed_once_each() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, _m, _probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1), TenantId(2), TenantId(3)];
    let tables = |n: usize| -> Vec<String> {
        std::iter::once("zt_head".to_owned())
            .chain((1..n).map(|i| format!("zt_more_{i}")))
            .collect()
    };
    let count = |statements: u32| zn_testkit::Budget {
        statements,
        round_trips: statements,
    };
    // No installed table (a first install): nothing read.
    let (found, sent) = zn_testkit::measure(super::passed_over(t.db(), &[], &run)).await;
    assert_eq!(found?, []);
    count(0).check("no table", sent)?;
    // No job: one listing per slice of 1,000 tables.
    let (found, sent) = zn_testkit::measure(super::passed_over(t.db(), &tables(1), &run)).await;
    assert_eq!(found?, []);
    count(1).check("one slice, no job", sent)?;
    let (found, sent) = zn_testkit::measure(super::passed_over(t.db(), &tables(1_001), &run)).await;
    assert_eq!(found?, []);
    count(2).check("two slices, no job", sent)?;
    // A job in any live state refuses a contract asked for (a walking one holds records a reference
    // the tenant's logic sets may meet); a tenant outside the run is never named: the listing
    // alone, no read per tenant.
    job(&owner, 1, "walking").await?;
    job(&owner, 2, "deleting").await?;
    job(&owner, 4, "deleting").await?;
    let (found, sent) = zn_testkit::measure(super::passed_over(t.db(), &tables(1), &run)).await;
    assert_eq!(found?, [TenantId(1), TenantId(2)]);
    count(1).check("two tenants of the run listed", sent)?;
    Ok(())
}

// ── the contract lock | review of #768 ──

/// Whether a session other than `probe`'s holds the contract lock now.
async fn contract_held(
    probe: &zn_sql::control::Migrator,
) -> Result<bool, Box<dyn std::error::Error>> {
    let free = probe.try_contract_lock().await?;
    if free {
        assert!(probe.unlock_contract().await?);
    }
    Ok(!free)
}

#[tokio::test]
async fn the_contract_lock_checks_again_under_it_and_is_free_after_every_path() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1), TenantId(2)];
    let check = |wait_ms: u64| super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned()],
        run: &run,
        wait: std::time::Duration::from_millis(wait_ms),
        new_target: false,
        asked: true,
    };
    let mut waits = super::CascadeWaits::default();
    // No job: the try and the check again (one listing), then held until the release.
    let (taken, sent) =
        zn_testkit::measure(super::lock_contract(&m, &check(0), 5, &mut waits)).await;
    taken?;
    zn_testkit::Budget {
        statements: 2,
        round_trips: 2,
    }
    .check("the lock and its check", sent)?;
    assert!(contract_held(&probe).await?, "held for the contract");
    let (released, sent) = zn_testkit::measure(super::unlock_contract(&m)).await;
    released?;
    zn_testkit::Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the release", sent)?;
    assert!(!contract_held(&probe).await?, "free after the contract");
    assert!(super::unlock_contract(&m).await.is_err(), "held no more");
    // The run's first check found nothing; a job then enters checking: the check under the lock
    // sees it and refuses, the lock free.
    assert_eq!(
        super::passed_over(t.db(), &check(0).tables, &run).await?,
        []
    );
    job(&owner, 1, "checking").await?;
    let refused = super::lock_contract(&m, &check(0), 5, &mut waits).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: false, .. }) if tenants == &[1]),
        "{refused:?}"
    );
    assert!(!contract_held(&probe).await?, "free after the refusal");
    // The pending release's contract a new target runs first refuses the same way, saying so.
    let first = super::ContractCheck {
        new_target: true,
        asked: false,
        ..check(0)
    };
    let refused = super::lock_contract(&m, &first, 5, &mut waits).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: true, .. }) if tenants == &[1]),
        "{refused:?}"
    );
    assert!(!contract_held(&probe).await?, "free after that refusal too");
    // A move into checking in flight holds the lock shared: the try waits, then refuses naming
    // the release and no tenant, the time waited counted; the lock is free once the move ends.
    let key = zn_sql::cascade::CONTRACT_LOCK;
    owner
        .script(&format!("SELECT pg_advisory_lock_shared({key})"))
        .await?;
    let refused = super::lock_contract(&m, &check(200), 5, &mut waits).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: false, .. }) if tenants.is_empty()),
        "{refused:?}"
    );
    assert!(waits.waited_ms > 0, "{waits:?}");
    owner
        .script(&format!("SELECT pg_advisory_unlock_shared({key})"))
        .await?;
    assert!(!contract_held(&probe).await?, "free after the deadline");
    Ok(())
}

#[tokio::test]
async fn a_contract_step_that_fails_releases_the_contract_lock() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let run = [TenantId(1)];
    let check = super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned()],
        run: &run,
        wait: std::time::Duration::ZERO,
        new_target: false,
        asked: true,
    };
    // One contract step adding a foreign key into a table that does not exist: it fails under the
    // lock.
    let plan = zn_schema::Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![zn_schema::Step {
            op: zn_sql::ddl::DdlOp::AddForeignKey(fk(OnDelete::Cascade, false)),
            stage: zn_schema::Stage::ForeignKey,
            phase: zn_schema::Phase::Contract,
            risk: zn_schema::Risk::R0,
            subject: "zt:line.head".to_owned(),
            reason: "a reference".to_owned(),
        }],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    };
    let gate = crate::apply::Gate {
        allowed: zn_schema::Risk::R3,
        approved: None,
        contract: true,
        downgrade: false,
        retry: crate::apply::Retry {
            attempts: 1,
            ..crate::apply::Retry::DEFAULT
        },
        numbers_held: vec![],
        relax_wait: std::time::Duration::ZERO,
        #[cfg(feature = "test-clock")]
        relax_sleep: crate::apply::RelaxSleep::Wall,
        statement: zn_sql::partition::StatementLimit::default(),
        cascade_wait: std::time::Duration::ZERO,
    };
    let mut waits = super::CascadeWaits::default();
    let ran = crate::apply::locked(&m, &check, 5, &plan, &gate, &mut waits).await;
    assert!(ran.is_err(), "{ran:?}");
    assert!(!contract_held(&probe).await?, "free after a failed step");
    assert!(m.try_contract_lock().await?);
    assert!(m.unlock_contract().await?);
    Ok(())
}

// ── two waits of one run both reach the outcome | review of #768 ──

#[tokio::test]
async fn the_expand_adds_its_waits_to_the_contract_locks_wait_before_it() -> TestResult {
    let (t, m, _probe) = database().await?;
    let gate = crate::apply::Gate {
        allowed: zn_schema::Risk::R3,
        approved: None,
        contract: false,
        downgrade: false,
        retry: crate::apply::Retry::DEFAULT,
        numbers_held: vec![],
        relax_wait: std::time::Duration::ZERO,
        #[cfg(feature = "test-clock")]
        relax_sleep: crate::apply::RelaxSleep::Wall,
        statement: zn_sql::partition::StatementLimit::default(),
        cascade_wait: std::time::Duration::ZERO,
    };
    // The pending release's contract lock waited first in the run; then the expand's edge hold
    // drained and refused held tenants' jobs. A plan without steps: nothing is sent.
    let mut waits = super::CascadeWaits {
        waited_ms: 7,
        refused: 0,
    };
    let mut edges = EdgeHold::new(t.db(), steps(), gate.cascade_wait);
    edges.waits = super::CascadeWaits {
        waited_ms: 11,
        refused: 2,
    };
    let plan = zn_schema::Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    };
    let view = crate::apply::View::new(&gate, None);
    let (ran, sent) = zn_testkit::measure(crate::apply::expand(
        &m,
        &plan,
        (1, &view),
        &gate,
        Some(edges),
        &mut waits,
    ))
    .await;
    assert_eq!(ran?, 0);
    zn_testkit::Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("an expand without steps", sent)?;
    assert_eq!(
        waits,
        super::CascadeWaits {
            waited_ms: 7 + 11,
            refused: 2,
        },
        "both waits kept"
    );
    Ok(())
}

// ── the contract a new target runs first waits for the jobs it finds (#793) ──

#[tokio::test]
async fn a_new_targets_contract_waits_for_a_job_that_ends_and_an_asked_one_never_waits()
-> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1)];
    let check = |new_target: bool| super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned()],
        run: &run,
        wait: std::time::Duration::from_secs(60),
        new_target,
        asked: !new_target,
    };
    job(&owner, 1, "checking").await?;
    // Asked for: refused at the first check, however long the wait: the try, the listing (which
    // alone answers for a contract asked for) and the release, then no poll.
    let mut waits = super::CascadeWaits::default();
    let (refused, sent) =
        zn_testkit::measure(super::lock_contract(&m, &check(false), 5, &mut waits)).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: false, .. }) if tenants == &[1]),
        "{refused:?}"
    );
    zn_testkit::Budget {
        statements: 3,
        round_trips: 3,
    }
    .check("a contract asked for, one check", sent)?;
    assert!(!contract_held(&probe).await?, "free after the refusal");
    // A new target: the lock freed between polls, so the job's end commits; then taken, checked
    // and held for the contract, the time on the waits.
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        owner
            .script(
                "SELECT set_config('zn.tenant_id', '1', false); \
                 UPDATE zn_cascade SET state = 'done' WHERE tenant_id = 1",
            )
            .await
    };
    let mut waits = super::CascadeWaits::default();
    let first = check(true);
    let (held, finished) = tokio::join!(super::lock_contract(&m, &first, 5, &mut waits), finish);
    finished?;
    held?;
    assert!(contract_held(&probe).await?, "held for the contract");
    assert!(waits.waited_ms >= 300, "{waits:?}");
    super::unlock_contract(&m).await?;
    assert!(!contract_held(&probe).await?, "free after the contract");
    Ok(())
}

#[tokio::test]
async fn a_new_targets_contract_refuses_a_job_outliving_the_wait_with_the_lock_free() -> TestResult
{
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1)];
    let check = super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned()],
        run: &run,
        wait: std::time::Duration::from_millis(300),
        new_target: true,
        asked: false,
    };
    job(&owner, 1, "deleting").await?;
    let mut waits = super::CascadeWaits::default();
    let (refused, sent) =
        zn_testkit::measure(super::lock_contract(&m, &check, 5, &mut waits)).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: true, .. }) if tenants == &[1]),
        "{refused:?}"
    );
    assert!(waits.waited_ms >= 300, "{waits:?}");
    // Each poll: the try, the listing, the tenant's read and the release; at least the first and
    // the one at the deadline, and the backoff (50 ms doubling) gives at most five in 300 ms.
    assert!(
        (8..=20).contains(&sent.statements) && sent.statements % 4 == 0,
        "{} statements",
        sent.statements
    );
    assert!(!contract_held(&probe).await?, "free after the refusal");
    Ok(())
}

// ── a contract waits only while a job it finds is checking or deleting (review of #796) ──

/// A job of `tenant` on `model` in `state`.
async fn job_on(owner: &zn_sql::admin::Admin, tenant: i64, model: &str, state: &str) -> TestResult {
    owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false); \
             INSERT INTO zn_cascade (tenant_id, model, state, edges) \
             VALUES ({tenant}, '{model}', '{state}', decode(repeat('ab', 32), 'hex'))"
        ))
        .await?;
    Ok(())
}

#[test]
fn blocked_sorts_below_every_other_phase_state() {
    // phase_state reads a tenant's states in descending order and judges the first, of the phase
    // states or of every live one.
    use zn_sql::cascade::{LIVE, PHASE};
    assert!(PHASE.contains(&super::BLOCKED));
    assert!(PHASE.iter().all(|s| LIVE.contains(s)));
    for state in LIVE.iter().filter(|s| **s != super::BLOCKED) {
        assert!(*state > super::BLOCKED, "{state}");
        assert!(state.bytes().all(|b| b.is_ascii_lowercase()), "{state}");
    }
}

#[tokio::test]
async fn a_new_targets_contract_refuses_at_once_when_every_job_found_is_blocked() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1), TenantId(2)];
    let check = super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned(), "zt_more_1".to_owned()],
        run: &run,
        wait: std::time::Duration::from_secs(60),
        new_target: true,
        asked: false,
    };
    job_on(&owner, 1, "zt_head", "blocked").await?;
    job_on(&owner, 2, "zt_head", "blocked").await?;
    job_on(&owner, 2, "zt_more_1", "blocked").await?;
    let mut waits = super::CascadeWaits::default();
    let (refused, sent) =
        zn_testkit::measure(super::lock_contract(&m, &check, 5, &mut waits)).await;
    assert!(
        matches!(&refused, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: true, .. }) if tenants == &[1, 2]),
        "{refused:?}"
    );
    // One check and no poll, whatever the wait: the try, the listing, each tenant's read and the
    // release.
    zn_testkit::Budget {
        statements: 5,
        round_trips: 5,
    }
    .check("every job found blocked, one check", sent)?;
    assert!(!contract_held(&probe).await?, "free after the refusal");
    Ok(())
}

#[tokio::test]
async fn a_new_targets_contract_waits_while_one_job_found_is_checking() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1), TenantId(2)];
    let check = super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned(), "zt_more_1".to_owned()],
        run: &run,
        wait: std::time::Duration::from_secs(60),
        new_target: true,
        asked: false,
    };
    // Tenant 1: a blocked job beside a checking one, which its read finds first; tenant 2: blocked.
    job_on(&owner, 1, "zt_head", "blocked").await?;
    job_on(&owner, 1, "zt_more_1", "checking").await?;
    job_on(&owner, 2, "zt_head", "blocked").await?;
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        owner
            .script(
                "SELECT set_config('zn.tenant_id', '1', false); \
                 UPDATE zn_cascade SET state = 'done' WHERE tenant_id = 1",
            )
            .await
    };
    let mut waits = super::CascadeWaits::default();
    let ((held, sent), finished) = tokio::join!(
        zn_testkit::measure(super::lock_contract(&m, &check, 5, &mut waits)),
        finish
    );
    finished?;
    // Waited while tenant 1's job was checking; once only blocked jobs are left, refused at the next
    // check, long before the minute's wait: each poll is five statements at most (the try, the
    // listing, two reads, the release), and the backoff from 50 ms gives a handful in that time,
    // where a minute's wait takes about sixty polls at the 1 s cap, at least 240 statements. The bound
    // leaves room for the job's update landing seconds late on a loaded runner (polls at the cap add
    // five statements each), so it proves the early refusal without timing the runner.
    assert!(
        matches!(&held, Err(crate::InstallError::ContractJobs { release: Some(5), tenants, new_target: true, .. }) if tenants == &[2]),
        "{held:?}"
    );
    assert!(waits.waited_ms >= 300, "{waits:?}");
    assert!(
        (9..=200).contains(&sent.statements),
        "{} statements",
        sent.statements
    );
    assert!(!contract_held(&probe).await?, "free after the refusal");
    Ok(())
}

// ── a tenant passed over for its own references | review of #832 ──

#[tokio::test]
async fn a_frozen_tenants_probe_is_one_statement_each_poll_until_its_targets_go() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, _m, _probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    // Tenant 1: a fencing job holding record 7 of zt_head.
    owner
        .script(
            "SELECT set_config('zn.tenant_id', '1', false); \
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges) \
               VALUES (1, 'zt_head', 'fencing', decode(repeat('ab', 32), 'hex')) RETURNING id) \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
             SELECT 1, 'zt_head', 7, id FROM job",
        )
        .await?;
    let checked = |table: &str, ids: &[i64]| -> Result<_, Box<dyn std::error::Error>> {
        Ok(vec![zn_logic::effects::Checked {
            target: "demo:head".to_owned(),
            table: zn_sql::Ident::new(table)?,
            ids: ids.to_vec(),
        }])
    };
    let met = checked("zt_head", &[5, 7, 9])?;
    let one = zn_testkit::Budget {
        statements: 1,
        round_trips: 1,
    };
    // The job unchanged: every poll is the probe alone, and it still finds the record.
    for poll in 1..=2 {
        let (frozen, sent) =
            zn_testkit::measure(super::still_frozen(t.db(), TenantId(1), &met)).await;
        assert!(frozen?, "poll {poll}");
        one.check(&format!("poll {poll}"), sent)?;
    }
    // Other ids, another table, another tenant: nothing being deleted.
    assert!(!super::still_frozen(t.db(), TenantId(1), &checked("zt_head", &[5, 9])?).await?);
    assert!(!super::still_frozen(t.db(), TenantId(1), &checked("zt_more_1", &[7])?).await?);
    assert!(!super::still_frozen(t.db(), TenantId(2), &met).await?);
    // No ids: nothing to probe, nothing sent.
    let (frozen, sent) = zn_testkit::measure(super::still_frozen(
        t.db(),
        TenantId(1),
        &checked("zt_head", &[])?,
    ))
    .await;
    assert!(!frozen?);
    zn_testkit::Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("no ids", sent)?;
    // The job goes, its work rows with it: the probe lets the tenant be visited again.
    owner
        .script(
            "SELECT set_config('zn.tenant_id', '1', false); \
             DELETE FROM zn_cascade WHERE tenant_id = 1",
        )
        .await?;
    let (frozen, sent) = zn_testkit::measure(super::still_frozen(t.db(), TenantId(1), &met)).await;
    assert!(!frozen?, "the job went");
    one.check("after the job", sent)?;
    Ok(())
}

// ── the edge key per run of trigger steps | cascade part 3b step 1b ──

#[test]
fn adjacent_trigger_steps_make_one_run_and_any_step_between_splits_them() {
    assert_eq!(super::runs([]), []);
    assert_eq!(super::runs([4]), [(4, 4)]);
    assert_eq!(super::runs([0, 1, 2]), [(0, 2)]);
    assert_eq!(super::runs([0, 1, 3]), [(0, 1), (3, 3)]);
    assert_eq!(super::runs([1, 3, 5, 6]), [(1, 1), (3, 3), (5, 6)]);
    assert_eq!(
        super::runs([usize::MAX - 1, usize::MAX]),
        [(usize::MAX - 1, usize::MAX)]
    );
}

/// A database whose tables `zt_head`, `zt_mid` and, for each of `sets`, `zt_line{set}` and
/// `zt_note{set}` pointing at heads (no key yet) exist, owned by the test's owner.
async fn tables(owner: &zn_sql::admin::Admin, sets: &[&str]) -> TestResult {
    use std::fmt::Write as _;
    let mut sql = String::from(
        "CREATE TABLE zt_head (tenant_id bigint, id bigint, PRIMARY KEY (tenant_id, id)); \
         CREATE TABLE zt_mid (tenant_id bigint, id bigint, v bigint, PRIMARY KEY (tenant_id, id));",
    );
    for set in sets {
        for t in ["line", "note"] {
            write!(
                sql,
                " CREATE TABLE zt_{t}{set} (tenant_id bigint, id bigint, head bigint, \
                 PRIMARY KEY (tenant_id, id));"
            )?;
        }
    }
    owner.script(&sql).await?;
    Ok(())
}

fn key_into_heads(table: &str) -> ForeignKey {
    ForeignKey {
        table: id(table),
        name: id(&format!("{table}__head__fk")),
        columns: vec![id("tenant_id"), id("head")],
        ref_table: id("zt_head"),
        ref_columns: vec![id("tenant_id"), id("id")],
        on_delete: OnDelete::Cascade,
        replace: false,
    }
}

fn step(op: zn_sql::ddl::DdlOp, stage: zn_schema::Stage) -> zn_schema::Step {
    zn_schema::Step {
        op,
        stage,
        phase: zn_schema::Phase::Expand,
        risk: zn_schema::Risk::R0,
        subject: "zt".to_owned(),
        reason: "a test step".to_owned(),
    }
}

/// An expand phase of a key into heads from `zt_line{set}`, a concurrent index on `zt_mid`
/// (named for `set`), and a key into heads from `zt_note{set}`: two runs of trigger steps.
fn split_plan(set: &str) -> zn_schema::Plan {
    let index = zn_sql::ddl::Index {
        name: id(&format!("zt_mid__v{set}__idx")),
        table: id("zt_mid"),
        columns: vec![id("tenant_id"), id("v")],
        unique: false,
        desc_nulls_last: vec![],
    };
    zn_schema::Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![
            step(
                zn_sql::ddl::DdlOp::AddForeignKey(key_into_heads(&format!("zt_line{set}"))),
                zn_schema::Stage::ForeignKey,
            ),
            step(
                zn_sql::ddl::DdlOp::CreateIndex(index),
                zn_schema::Stage::Index,
            ),
            step(
                zn_sql::ddl::DdlOp::AddForeignKey(key_into_heads(&format!("zt_note{set}"))),
                zn_schema::Stage::ForeignKey,
            ),
        ],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    }
}

fn split_steps(set: &str) -> EdgeSteps {
    EdgeSteps {
        models: vec!["zt_head".to_owned()],
        names: vec![
            format!("zt_line{set}__head__fk"),
            format!("zt_note{set}__head__fk"),
        ],
        // As `edge_steps` makes them from the positions of the trigger steps.
        runs: super::runs([0, 2]),
    }
}

fn split_gate() -> crate::apply::Gate {
    crate::apply::Gate {
        allowed: zn_schema::Risk::R3,
        approved: None,
        contract: false,
        downgrade: false,
        retry: crate::apply::Retry::DEFAULT,
        numbers_held: vec![],
        relax_wait: std::time::Duration::ZERO,
        #[cfg(feature = "test-clock")]
        relax_sleep: crate::apply::RelaxSleep::Wall,
        statement: zn_sql::partition::StatementLimit::default(),
        cascade_wait: std::time::Duration::from_secs(600),
    }
}

#[tokio::test]
async fn each_run_of_trigger_steps_after_the_first_costs_three_statements() -> TestResult {
    let (t, m, _probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    tables(&owner, &["_a", "_b"]).await?;
    let gate = split_gate();
    // The same steps over tables of the same shape, without and with the hold.
    let (ran, without) = zn_testkit::measure(crate::apply::run(
        &m,
        &split_plan("_a"),
        zn_schema::Phase::Expand,
        &gate,
        None,
    ))
    .await;
    assert_eq!(ran?, 3);
    let mut hold = EdgeHold::new(t.db(), split_steps("_b"), gate.cascade_wait);
    assert!(hold.starts(0) && hold.ends(0) && hold.starts(2) && hold.ends(2));
    assert!(!hold.starts(1) && !hold.ends(1));
    let (ran, with) = zn_testkit::measure(crate::apply::run(
        &m,
        &split_plan("_b"),
        zn_schema::Phase::Expand,
        &gate,
        Some(&mut hold),
    ))
    .await;
    assert_eq!(ran?, 3);
    // Per run: the key's try, the listing, the unlock, so each run after the first costs three more.
    assert_eq!(
        (
            with.statements - without.statements,
            with.round_trips - without.round_trips
        ),
        (2 * 3, 2 * 3),
        "{without:?} then {with:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_edge_key_is_free_between_runs_and_a_job_started_then_is_drained_first() -> TestResult {
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    tables(&owner, &[""]).await?;
    // The index step between the runs waits for this lock, so the run stays between its runs
    // until the test lets it go.
    let blocker = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    blocker
        .script("BEGIN; LOCK TABLE zt_mid IN ACCESS EXCLUSIVE MODE")
        .await?;
    let gate = split_gate();
    let plan = split_plan("");
    let mut hold = EdgeHold::new(t.db(), split_steps(""), gate.cascade_wait);
    let line = (id("zt_line"), id("zt_line__head__fk"));
    let note = (id("zt_note"), id("zt_note__head__fk"));
    let ran = crate::apply::run(&m, &plan, zn_schema::Phase::Expand, &gate, Some(&mut hold));
    let watched = async {
        // The first run's key is in place and the index step waits for its lock.
        while probe.fk_action(&line.0, &line.1).await?.is_none() || !index_waits(&owner).await? {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The edge key is free meanwhile: the probe takes it exclusive, so a start between the runs
        // would take it shared and go on.
        let between = edge_held(&probe).await?;
        if between {
            return Err("the edge key is held between the runs".into());
        }
        // A job started now; then the index step goes on.
        job(&owner, 1, "walking").await?;
        blocker.script("COMMIT").await?;
        // The second run holds the key and drains the job before its step.
        while !edge_held(&probe).await? {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let before = probe.fk_action(&note.0, &note.1).await?;
        owner
            .script(
                "SELECT set_config('zn.tenant_id', '1', false); \
                 UPDATE zn_cascade SET state = 'done' WHERE tenant_id = 1",
            )
            .await?;
        Ok::<_, Box<dyn std::error::Error>>(before)
    };
    let watch = async {
        let watched = watched.await;
        if watched.is_err() {
            // The run must not wait on the lock for ever behind a failed watch.
            blocker.script("ROLLBACK").await?;
        }
        watched
    };
    let (ran, before) = {
        tokio::pin!(ran);
        // A run that ends before the watch did (refused) is reported, never waited on.
        let before = tokio::select! {
            before = watch => before?,
            early = &mut ran => return Err(format!("the run ended first: {early:?}").into()),
        };
        (ran.await, before)
    };
    assert_eq!(ran?, 3);
    assert_eq!(before, None, "the second run's key waited for the job");
    assert_eq!(probe.fk_action(&note.0, &note.1).await?, Some('c'));
    assert!(!edge_held(&probe).await?, "released after the last run");
    assert!(
        hold.waits().waited_ms > 0,
        "the drain before run 2 is a wait"
    );
    Ok(())
}

/// Whether a session waits for a lock on `zt_mid` now (the index step behind the test's lock).
async fn index_waits(owner: &zn_sql::admin::Admin) -> Result<bool, Box<dyn std::error::Error>> {
    let tried = owner
        .script(
            "DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_locks WHERE relation = 'zt_mid'::regclass \
             AND NOT granted) THEN RAISE EXCEPTION 'zn no wait'; END IF; END $$",
        )
        .await;
    match tried {
        Ok(()) => Ok(true),
        Err(e) if e.to_string().contains("zn no wait") => Ok(false),
        Err(e) => Err(e.into()),
    }
}

// ── a contract asked for on a new target waits for any live job that moves | review of #832 ──

#[tokio::test]
async fn an_asked_contract_on_a_new_target_waits_for_a_walking_job_that_ends() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, m, probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let run = [TenantId(1)];
    let check = |asked: bool| super::ContractCheck {
        db: t.db(),
        tables: vec!["zt_head".to_owned()],
        run: &run,
        wait: std::time::Duration::from_secs(60),
        new_target: true,
        asked,
    };
    job(&owner, 1, "walking").await?;
    // Not asked for: a walking job relies on no data, so the first check finds nothing and the
    // lock is held at once: the try, the listing (which lists the tenant) and its read of the
    // states that rely on data, no poll.
    let mut waits = super::CascadeWaits::default();
    let (held, sent) =
        zn_testkit::measure(super::lock_contract(&m, &check(false), 5, &mut waits)).await;
    held?;
    zn_testkit::Budget {
        statements: 3,
        round_trips: 3,
    }
    .check("a new target's contract, no job relying on data", sent)?;
    assert!(contract_held(&probe).await?);
    super::unlock_contract(&m).await?;
    let mut waits = super::CascadeWaits::default();
    // Asked for on a new target (every live state, a walking job moving): the run polls with the
    // lock free between polls, so the job's end commits; then the lock is taken and held.
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        owner
            .script(
                "SELECT set_config('zn.tenant_id', '1', false); \
                 UPDATE zn_cascade SET state = 'done' WHERE tenant_id = 1",
            )
            .await
    };
    let asked = check(true);
    let (held, finished) = tokio::join!(super::lock_contract(&m, &asked, 5, &mut waits), finish);
    finished?;
    held?;
    assert!(contract_held(&probe).await?, "held for the contract");
    assert!(waits.waited_ms >= 300, "{waits:?}");
    super::unlock_contract(&m).await?;
    assert!(!contract_held(&probe).await?, "free after the contract");
    Ok(())
}

// ── one poll of the walk: frozen tenants are probed only | review of #832 ──

#[tokio::test]
async fn a_poll_probes_each_frozen_tenant_once_and_visits_only_the_others() -> TestResult {
    use zn_sql::query::TenantId;
    let (t, _m, _probe) = database().await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    // Tenant 1: a fencing job holding record 7 of zt_head.
    owner
        .script(
            "SELECT set_config('zn.tenant_id', '1', false); \
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges) \
               VALUES (1, 'zt_head', 'fencing', decode(repeat('ab', 32), 'hex')) RETURNING id) \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
             SELECT 1, 'zt_head', 7, id FROM job",
        )
        .await?;
    let met = vec![zn_logic::effects::Checked {
        target: "demo:head".to_owned(),
        table: zn_sql::Ident::new("zt_head")?,
        ids: vec![7],
    }];
    // Tenant 1 frozen on record 7, tenant 2 waiting for its own job (not frozen), tenant 3
    // frozen on the same record of its own tenant, which no job of tenant 3 deletes.
    let waiting = || {
        vec![
            (TenantId(1), Some(met.clone())),
            (TenantId(2), None),
            (TenantId(3), Some(met.clone())),
        ]
    };
    let count = |statements: u32| zn_testkit::Budget {
        statements,
        round_trips: statements,
    };
    // Each poll while the job lasts: one probe per frozen tenant, none for the other; tenant 1
    // stays waiting without a visit, the others are visited.
    for poll in 1..=2 {
        let (split, sent) = zn_testkit::measure(super::revisit(t.db(), waiting())).await;
        let (still, visit) = split?;
        count(2).check(&format!("poll {poll}"), sent)?;
        assert_eq!(
            still.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            [TenantId(1)]
        );
        assert_eq!(visit, [TenantId(2), TenantId(3)]);
    }
    // No frozen tenant: nothing sent.
    let (split, sent) =
        zn_testkit::measure(super::revisit(t.db(), vec![(TenantId(2), None)])).await;
    assert_eq!(split?.1, [TenantId(2)]);
    count(0).check("none frozen", sent)?;
    // The job goes: the same probes, and tenant 1 is visited again.
    owner
        .script(
            "SELECT set_config('zn.tenant_id', '1', false); \
             DELETE FROM zn_cascade WHERE tenant_id = 1",
        )
        .await?;
    let (split, sent) = zn_testkit::measure(super::revisit(t.db(), waiting())).await;
    let (still, visit) = split?;
    count(2).check("after the job", sent)?;
    assert_eq!(still.len(), 0, "nothing still frozen");
    assert_eq!(visit, [TenantId(1), TenantId(2), TenantId(3)]);
    Ok(())
}
