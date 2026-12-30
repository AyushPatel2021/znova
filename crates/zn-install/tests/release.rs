//! An operator's release of a tenant's install hold (`Executor::release_hold`, `zn tenant release`;
//! docs/decisions.md section 5 "Releasing a hold"): a tenant held while a release is still to be
//! contracted refuses every new target (`ZN-M091`), so a fixed module could not reach it. After the
//! release the tenant is still held, so every channel (which reads the holds through
//! `zn_install::held`) still refuses it, but the next run with the fixed module moves it, contracts
//! the pending release first, and deletes the hold. The release writes its audit record in the same
//! transaction, refuses a tenant that is not held or already released (`ZN-M132`), runs only
//! between install runs (`ZN-M134`), and a run that holds the tenant again clears it. Rule 17: a release
//! sends exactly [`RELEASE`].
//!
//! The fixture's compute loops forever on a price of `99.99` (`common::LOGIC`).

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{ComputeDeadline, Hold, InstallError, Options, PageRows, Release};
use zn_sql::control::Migrator;
use zn_sql::query::{TenantId, Value};

/// One row per page and a compute deadline of 200 ms, as in `deadline.rs`.
fn paged() -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(1)?,
        compute: ComputeDeadline::new(200)?,
        ..Options::default()
    })
}

/// `(tenant, code)` of each hold.
fn codes(holds: &[Hold]) -> Vec<(TenantId, &str)> {
    holds.iter().map(|h| (h.tenant, h.code.as_str())).collect()
}

/// `shop` at V2 with a bundle that no longer loops on `99.99`: the fixed module, a new target.
fn fixed(path: &common::ModulePath) -> Result<Vec<zn_install::Module>> {
    let slow = "    if (price[i] === \"99.99\") for (;;) {} // runs into the call's deadline\n";
    assert!(common::LOGIC.contains(slow), "the fixture's slow row");
    let bundle = common::LOGIC.replace(slow, "");
    let mut manifest = common::shop(Shop::V2);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&manifest, Some(&bundle), Some(&common::shop_lock(Shop::V2)))?;
    path.load()
}

/// T1 held with `ZN-M130` by a run to V2 that left its release to contract (no `--contract`), T2
/// moved: the situation the release is for. Returns the module path and T1's item ids.
async fn held_with_a_release_pending(
    executor: &zn_install::Executor,
    db: &zn_sql::Db,
) -> Result<(common::ModulePath, Vec<i64>)> {
    let path = common::ModulePath::new()?;
    common::run(executor, &path.shop(Shop::V1)?).await?;
    let item = |price: &str| vec![Some(txt("thing")), Some(dec(price)), Some(int(1))];
    let ids = insert(
        db,
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("99.99"), item("2.00")],
    )
    .await?;
    insert(
        db,
        T2,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("5.00")],
    )
    .await?;
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &paged()?)
        .await?;
    assert_eq!(codes(&outcome.held), [(T1, "ZN-M130")]);
    // V1's release was contracted first; V2's stays to contract.
    assert!(outcome.release.is_some() && outcome.contracted != outcome.release);
    Ok((path, ids))
}

/// A release whose reason holds DEL (0x7F): the record escapes it, so the writer takes it and the
/// chain verifies.
fn release() -> Result<Release> {
    Ok(Release::new(
        "ops on test-host",
        "only the fixed module moves it\u{7f}",
    )?)
}

#[tokio::test]
async fn a_released_tenant_stays_refused_until_the_fixed_target_moves_it() -> Result {
    let (t, executor) = database().await?;
    let (path, ids) = held_with_a_release_pending(&executor, t.db()).await?;

    // Before the release: the fixed module is a new target, and the pending release cannot be
    // contracted while T1 is held.
    let refused = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await;
    let Err(InstallError::ContractHeld { tenants, .. }) = &refused else {
        panic!("expected ZN-M091: {refused:?}");
    };
    assert_eq!(tenants, &[T1.0]);
    let text = refused.err().map_or_default(|e| e.to_string());
    assert!(
        text.contains("release each hold first (zn tenant release <host> --reason <text>)"),
        "{text}"
    );
    // Every channel reads the holds through `held` (the server's start, the CLI, the jobs).
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M130")]
    );

    // T2 is not held.
    let not_held = executor.release_hold(T2, &release()?).await.err();
    assert_eq!(
        not_held.as_ref().map(ToString::to_string).as_deref(),
        Some("ZN-M132: tenant 2 is not held: there is no hold to release")
    );

    // The release, counted (rule 17).
    let (released, counts) =
        zn_testkit::measure(Box::pin(executor.release_hold(T1, &release()?))).await;
    let released = released?;
    assert_eq!(counts, RELEASE, "{counts}");
    assert_eq!(released.hold.tenant, T1);
    assert_eq!(released.hold.code, "ZN-M130");
    assert!(
        released
            .hold
            .message
            .contains(&format!("shop:item row {}:", ids[0])),
        "{}",
        released.hold.message
    );

    audited(t.db(), &released).await?;

    // Still held, so still refused on every channel until a run moves it.
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M130")]
    );
    // A second release is refused, naming the first.
    let again = executor.release_hold(T1, &release()?).await.err();
    let again = again.map_or_default(|e| e.to_string());
    assert!(
        again.starts_with(&format!(
            "ZN-M132: the hold of tenant 1 was already released by ops on test-host at {}",
            released.released_at
        )),
        "{again}"
    );

    // The fixed module now reaches T1: the pending release is contracted first, T1 recomputes from
    // its first row and its hold is deleted; T2 moves to the new target too.
    let moved = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await?;
    assert!(moved.contracted.is_some(), "the pending release contracted");
    assert!(moved.held.is_empty() && moved.holds.is_empty());
    let tenants: Vec<TenantId> = moved.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(tenants, [T1, T2]);
    assert_eq!(
        zn_install::held(t.db(), &[T1, T2]).await?,
        Vec::<Hold>::new()
    );
    let totals = rows(t.db(), T1, "shop_item", &["total"]).await?;
    assert_eq!(
        totals,
        [vec![Some(dec("199.98"))], vec![Some(dec("4.00"))]],
        "recomputed by the fixed module"
    );
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"])
            .await?
            .len(),
        1,
        "the audit record stays"
    );
    let gone = executor.release_hold(T1, &release()?).await.err();
    assert_eq!(
        gone.map(|e| e.code()),
        Some("ZN-M132"),
        "nothing to release"
    );
    Ok(())
}

#[tokio::test]
async fn a_release_refuses_to_wait_for_a_run_and_a_new_hold_clears_it() -> Result {
    let (t, executor) = database().await?;
    let (path, _) = held_with_a_release_pending(&executor, t.db()).await?;

    // An install run holds the migration lock: refused at once, nothing written.
    let run = Migrator::connect(t.owner_url(), 2000).await?;
    run.lock().await?;
    let busy = executor.release_hold(T1, &release()?).await.err();
    assert_eq!(
        busy.as_ref().map(ToString::to_string).as_deref(),
        Some(
            "ZN-M134: an install run (zn migrate, or a server's start) is under way, so the hold \
             of tenant 1 cannot be released now; release it once the run has ended"
        )
    );
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"]).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    run.unlock().await?;
    executor.release_hold(T1, &release()?).await?;

    // The same target again, the row still slow: T1 is held again for a new cause, so the release
    // no longer applies and the fixed module is refused again until another release.
    let again = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &paged()?)
        .await?;
    assert_eq!(codes(&again.held), [(T1, "ZN-M130")]);
    let refused = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-M091"));
    let second = executor.release_hold(T1, &release()?).await?;
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"])
            .await?
            .len(),
        2,
        "one audit record per release"
    );
    assert_eq!(second.hold.code, "ZN-M130");
    let moved = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await?;
    assert_eq!(moved.holds, Vec::<Hold>::new());
    Ok(())
}

/// What a release sends (docs/decisions.md section 5 "Releasing a hold"): the data role's check,
/// on the owner connection the lock tried, the ledger read and the lock released, and the
/// tenant's transaction: its `BEGIN` (two statements with the tenant's setting, one round trip),
/// the hold read and locked, the audit insert, then the hold's mark, the audit log record and the
/// `COMMIT` in one wave (docs/decisions.md 7.7: the record is one statement more and no round trip
/// more; the wave saves one): 11 statements in 8 round trips. Opening the owner connection (its session settings) is connection setup, which
/// the meter does not count, as for a run.
const RELEASE: zn_testkit::Counts = zn_testkit::Counts {
    statements: 11,
    syncs: 10,
    prepares: 0,
    round_trips: 8,
};

/// The audit record of `released`, written in the same transaction; T2 sees none of it (row-level
/// security).
async fn audited(db: &zn_sql::Db, released: &zn_install::Released) -> Result {
    let columns = [
        "id",
        "code",
        "message",
        "held_at",
        "reason",
        "released_by",
        "released_at",
        "released_as",
    ];
    let audit = rows(db, T1, "zn_tenant_hold_release", &columns).await?;
    let [row] = audit.as_slice() else {
        panic!("one audit row: {audit:?}");
    };
    assert_eq!(row[0], Some(int(released.record)));
    assert_eq!(row[1], Some(txt("ZN-M130")));
    assert_eq!(row[2], Some(txt(&released.hold.message)));
    assert_eq!(row[3], Some(Value::Timestamp(released.held_at.clone())));
    assert_eq!(row[4], Some(txt("only the fixed module moves it\u{7f}")));
    assert_eq!(row[5], Some(txt("ops on test-host")));
    assert_eq!(row[6], Some(Value::Timestamp(released.released_at.clone())));
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    assert_eq!(row[7], Some(txt(&app)), "the role it logged in as");
    assert_eq!(released.released_as, app);
    // Append-only for the application role: no update, no delete (rule 19).
    let tx = db.begin(T1).await?;
    let table = zn_sql::Ident::new("zn_tenant_hold_release")?;
    let update = tx
        .update(&zn_sql::query::Update {
            tenant: T1,
            from: zn_sql::query::TableRef {
                table: table.clone(),
                alias: table.clone(),
            },
            columns: vec![zn_sql::Ident::new("reason")?],
            computed: Vec::new(),
            rows: vec![(released.record, vec![Some(txt("rewritten"))])],
            filter: zn_sql::query::Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await
        .err();
    assert_eq!(update.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    tx.rollback().await?;
    let tx = db.begin(T1).await?;
    let delete = tx
        .delete(&zn_sql::query::Delete {
            tenant: T1,
            from: zn_sql::query::TableRef {
                table: table.clone(),
                alias: table,
            },
            ids: vec![released.record],
            filter: zn_sql::query::Cond::True,
        })
        .await
        .err();
    assert_eq!(delete.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    tx.rollback().await?;
    assert_eq!(
        rows(db, T2, "zn_tenant_hold_release", &["id"]).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    audit_logged(db).await
}

/// The release wrote exactly one audit log record, in its transaction, with its columns from its
/// body, after the install runs' `module.install` records, and T1's chain verifies; T2's chain (its
/// head made by the install run) holds the install runs' records only.
async fn audit_logged(db: &zn_sql::Db) -> Result {
    let alias = zn_sql::Ident::new("a")?;
    let col = |c: &str| -> Result<zn_sql::query::Col> {
        Ok(zn_sql::query::Col {
            alias: alias.clone(),
            column: zn_sql::Ident::new(c)?,
        })
    };
    let read = |tenant| -> Result<zn_sql::query::Select> {
        Ok(zn_sql::query::Select {
            tenant,
            from: zn_sql::query::TableRef {
                table: zn_sql::Ident::new("zn_audit")?,
                alias: alias.clone(),
            },
            columns: ["seq", "kind", "actor", "via", "subject"]
                .iter()
                .map(|c| col(c))
                .collect::<Result<_>>()?,
            filter: zn_sql::query::Cond::True,
            order: vec![zn_sql::query::OrderBy {
                col: col("seq")?,
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(100),
            offset: None,
        })
    };
    let mut logged = db.select(&read(T1)?).await?;
    let modules = |rows: &[Vec<Option<Value>>]| {
        rows.iter().all(|r| {
            r.get(1..4) == Some(&[Some(txt("module.install")), None, Some(txt("install"))][..])
        })
    };
    let release = logged.pop().ok_or("T1 holds the release record")?;
    let n = i64::try_from(logged.len())? + 1;
    assert_eq!(
        release,
        [
            Some(int(n)),
            Some(txt("tenant.hold_release")),
            None,
            Some(txt("cli:ops on test-host")),
            Some(txt("tenant")),
        ]
    );
    assert!(n > 1 && modules(&logged), "{logged:?}");
    let others = db.select(&read(T2)?).await?;
    assert!(!others.is_empty() && modules(&others), "{others:?}");
    let page = zn_sql::audit::VerifyPage::DEFAULT;
    let statement = zn_sql::audit::VerifyStatement::DEFAULT;
    let keep = zn_sql::audit::KEEP.from_vars(|_| None)?;
    let one = zn_sql::audit::verify(db, T1, page, statement, keep, None).await?;
    assert_eq!(
        (one.records, one.head.seq, one.broken),
        (n.unsigned_abs(), n, None)
    );
    let two = zn_sql::audit::verify(db, T2, page, statement, keep, None).await?;
    let records = u64::try_from(others.len())?;
    assert_eq!((two.records, two.broken), (records, None));
    Ok(())
}

#[tokio::test]
async fn a_database_with_a_hold_before_the_release_migration_upgrades_and_releases() -> Result {
    // A database at install-0005 (an older binary) holding T1: the release is refused until the
    // migration is applied, then the hold reads as not released and the release works, its record
    // in T1's audit chain (the audit log's migration made every tenant's head from the tenant table,
    // as in a deployment); a second migrate applies nothing.
    let t = zn_testkit::TestDb::new("install", "SELECT 1").await?;
    migrate(
        t.owner_url(),
        &[zn_sql::ddl::FrameworkMigration {
            id: common::TENANT_MIGRATION,
            ops: zn_sql::control::tenant_tables(None)?,
        }],
    )
    .await?;
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script("INSERT INTO zn_tenant (name) VALUES ('one'), ('two')")
        .await?;
    let all = zn_install::framework_migrations(&common::app_role()?)?;
    let at = all
        .iter()
        .position(|m| m.id == zn_install::schema::HOLD_RELEASE_MIGRATION)
        .ok_or("install-0006 is listed")?;
    let before = &all[..at];
    assert_eq!(migrate(t.owner_url(), before).await?.len(), 5);
    insert(
        t.db(),
        T1,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![Some(txt("ZN-M090")), Some(txt("ZN-M090: refused"))]],
    )
    .await?;
    let executor = zn_install::Executor::new(t.owner_url(), common::app_role()?, t.db().clone());
    let early = executor.release_hold(T1, &release()?).await.err();
    assert_eq!(
        early.as_ref().map(ToString::to_string).as_deref(),
        Some(
            "ZN-M134: the hold of tenant 1 cannot be released yet: this database lacks the \
             framework migration install-0006-hold-release that records releases; run zn migrate \
             first"
        )
    );

    let every = zn_install::framework_migrations(&common::app_role()?)?;
    assert_eq!(
        migrate(t.owner_url(), &every).await?,
        [
            zn_install::schema::HOLD_RELEASE_MIGRATION,
            zn_install::schema::RELAXED_MIGRATION,
            zn_sql::files::MIGRATION,
            zn_install::schema::NUMBERED_MIGRATION,
            zn_sql::cascade::MIGRATION,
            zn_install::schema::RELEASE_SYNC_MIGRATION,
            zn_install::schema::IDS_MIGRATION,
            zn_install::schema::STEPS_MIGRATION
        ]
    );
    // The held tenants' listing every run and `zn_install::held` read (the server's lists).
    migrate(t.owner_url(), &common::listings()?).await?;
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M090")]
    );
    let released = executor.release_hold(T1, &release()?).await?;
    assert_eq!(released.hold.message, "ZN-M090: refused");
    let chain = zn_sql::audit::verify(
        t.db(),
        T1,
        zn_sql::audit::VerifyPage::DEFAULT,
        zn_sql::audit::VerifyStatement::DEFAULT,
        zn_sql::audit::KEEP.from_vars(|_| None)?,
        None,
    )
    .await?;
    assert_eq!((chain.records, &chain.broken), (1, &None), "{chain:?}");
    assert_eq!(
        migrate(t.owner_url(), &every).await?,
        Vec::<&str>::new(),
        "a second migrate applies nothing"
    );
    Ok(())
}

/// Applies the entries of `list` the ledger lacks, under the migration lock, as the server's
/// framework-migration runner does; returns their ids.
async fn migrate(
    owner: &str,
    list: &[zn_sql::ddl::FrameworkMigration],
) -> Result<Vec<&'static str>> {
    let m = Migrator::connect(owner, 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let applied = m.applied().await?;
    let mut done = Vec::new();
    for entry in list {
        if !applied.iter().any(|id| id == entry.id) {
            m.apply(entry).await?;
            done.push(entry.id);
        }
    }
    m.unlock().await?;
    Ok(done)
}

/// Rule 17 for the holds a run reads (docs/decisions.md 5 "Holds read once for every tenant"): the
/// held tenants are listed once for every tenant (`zn_held_tenants`, one statement while fewer than
/// 10,000 are held), so 1 stale tenant and 100 cost the same with none held, where each tenant
/// cost a transaction of 4 statements in 3 round trips before (400 and 300 for 100 tenants); only
/// a held tenant among them is read, as itself, in one statement that sets the tenant itself (#698:
/// a transaction of 4 statements in 3 round trips each before).
#[tokio::test]
async fn the_holds_of_any_number_of_tenants_are_listed_in_one_statement() -> Result {
    let (t, _executor) = database().await?;
    let db = t.db();
    let hundred: Vec<TenantId> = (1..=100).map(TenantId).collect();
    let (nobody, sent_nobody) = zn_testkit::measure(zn_install::held(db, &[])).await;
    assert_eq!(codes(&nobody?), []);
    zn_testkit::Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("the holds of no tenant", sent_nobody)?;
    let one = zn_testkit::Budget {
        statements: 1,
        round_trips: 1,
    };
    let (single, sent_single) = zn_testkit::measure(zn_install::held(db, &[T1])).await;
    assert_eq!(codes(&single?), []);
    one.check("the holds of 1 stale tenant, none held", sent_single)?;
    let (many, sent_many) = zn_testkit::measure(zn_install::held(db, &hundred)).await;
    assert_eq!(codes(&many?), []);
    one.check("the holds of 100 stale tenants, none held", sent_many)?;
    assert_eq!(sent_many, sent_single, "100 tenants cost what 1 costs");

    // Tenants 7 and 3 held, and tenant 200, which no caller asks about: in the callers' order, each
    // read as itself, the others never read.
    let row_of = |code: &str| vec![vec![Some(txt(code)), Some(txt(&format!("{code}: x")))]];
    for (tenant, code) in [(7, "ZN-M090"), (3, "ZN-M130"), (200, "ZN-M089")] {
        insert(
            db,
            TenantId(tenant),
            "zn_tenant_hold",
            &["code", "message"],
            row_of(code),
        )
        .await?;
    }
    let (two, sent) = zn_testkit::measure(zn_install::held(db, &hundred)).await;
    assert_eq!(
        codes(&two?),
        [(TenantId(3), "ZN-M130"), (TenantId(7), "ZN-M090")]
    );
    // The listing, then one statement for each held tenant, which sets the tenant itself.
    zn_testkit::Budget {
        statements: 1 + 2,
        round_trips: 1 + 2,
    }
    .check("the holds of 100 tenants, 2 of them held", sent)?;
    let reversed: Vec<TenantId> = hundred.iter().rev().copied().collect();
    assert_eq!(
        codes(&zn_install::held(db, &reversed).await?),
        [(TenantId(7), "ZN-M090"), (TenantId(3), "ZN-M130")],
        "in the callers' order"
    );
    assert_eq!(
        codes(&zn_install::held(db, &[TenantId(200), T1]).await?),
        [(TenantId(200), "ZN-M089")]
    );
    Ok(())
}

/// Without `sql-0004-held-tenants` (the server's lists apply it before any run) the holds cannot
/// be listed: `ZN-M080` naming the listing and the command that applies it, nothing guessed.
#[tokio::test]
async fn the_holds_without_the_held_listing_are_refused_naming_the_migration() -> Result {
    let t = zn_testkit::TestDb::new("install", "SELECT 1").await?;
    migrate(
        t.owner_url(),
        &zn_install::framework_migrations(&common::app_role()?)?,
    )
    .await?;
    let refused = zn_install::held(t.db(), &[T1]).await.err();
    let text = refused
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M080"), "{text}");
    assert!(
        text.contains("listing the held tenants") && text.contains("run zn migrate"),
        "{text}"
    );
    assert!(text.contains("42883"), "the function is missing: {text}");
    Ok(())
}

// ── held tenants outside a run | docs/decisions.md 5 "A hold holds back the contract" (#672) ──

/// A run that would not contract reads no hold of a tenant outside it: the constant part of a run
/// with nothing to move (`skip.rs`), with or without such a hold.
const NOTHING_TO_MOVE: zn_testkit::Budget = zn_testkit::Budget {
    statements: 7,
    round_trips: 7,
};

/// `NOTHING_TO_MOVE` and what a run that would contract adds to read the tenants held outside it:
/// one listing of every held tenant (`zn_held_tenants`, one statement per 10,000 held), then one
/// statement per held tenant outside the run, which sets the tenant itself (row-level security
/// scopes it). A contract that names none of them (no `ZN-M091`) stops at the first that holds it
/// back (#698), so `outside` counts the holds read up to that one. Asked to contract, the run also
/// lists its tenants with a live delete job first (one statement for up to 1,000 installed tables,
/// none listed here; docs/decisions.md 5 "The install waits for delete jobs").
fn would_contract(outside: u32) -> zn_testkit::Budget {
    zn_testkit::Budget {
        statements: NOTHING_TO_MOVE.statements + 1 + outside + 1,
        round_trips: NOTHING_TO_MOVE.round_trips + 1 + outside + 1,
    }
}

/// The phase of release `id`.
async fn phase(t: &zn_testkit::TestDb, id: i64) -> Result<zn_sql::control::ReleasePhase> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let latest = m.latest_releases(3).await?;
    let found = latest.into_iter().find(|r| r.id == id);
    Ok(found.ok_or("no such release")?.phase)
}

/// A run for T2 alone while T1 is held outside it (by its own run to V2, whose release is still to
/// be contracted): asked to contract, it waits for T1 like a run for every tenant; given a new
/// target, which would first contract V2's release, it is refused with `ZN-M091` naming T1 (and a
/// further tenant held outside it). Not asked to contract, it reads no hold outside it. Once the
/// holds are released the contract runs, and T1 stays held until a run moves it.
#[tokio::test]
async fn a_run_for_some_tenants_waits_for_the_tenants_held_outside_it() -> Result {
    let (t, executor) = database().await?;
    let (path, _) = held_with_a_release_pending(&executor, t.db()).await?;
    let v2 = path.shop(Shop::V2)?;
    let latest = Migrator::connect(t.owner_url(), 2000)
        .await?
        .latest_releases(1)
        .await?;
    let pending = latest.first().ok_or("no release")?.id;
    assert_eq!(
        phase(&t, pending).await?,
        zn_sql::control::ReleasePhase::Expanded
    );

    // Not asked to contract: nothing more read than a run with nothing to move.
    let (quiet, sent) =
        zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &Options::default()))).await;
    assert_eq!(quiet?.contracted, None);
    NOTHING_TO_MOVE.check("a run for T2 that would not contract", sent)?;

    // Asked to contract: T1, held outside the run, holds the contract back.
    let contract = Options {
        contract: true,
        ..Options::default()
    };
    let (waited, sent) = zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &contract))).await;
    assert_eq!(waited?.contracted, None, "no contract past T1");
    would_contract(1).check("a run for T2 asked to contract, T1 held", sent)?;
    assert_eq!(
        phase(&t, pending).await?,
        zn_sql::control::ReleasePhase::Expanded
    );

    // A further tenant held outside the run: nothing more, the read stops at T1, the first that
    // holds the contract back (#698).
    let t3 = TenantId(3);
    insert(
        t.db(),
        t3,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![
            Some(txt("ZN-M090")),
            Some(txt("ZN-M090: held by the test")),
        ]],
    )
    .await?;
    let (waited, sent) = zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &contract))).await;
    assert_eq!(waited?.contracted, None);
    would_contract(1).check("a run for T2 asked to contract, T1 and T3 held", sent)?;

    // A new target would contract V2's release first: refused, naming both, nothing applied.
    let refused = executor.run(&fixed(&path)?, &[T2], &paged()?).await;
    let Err(InstallError::ContractHeld {
        release: r,
        tenants,
    }) = &refused
    else {
        panic!("expected ZN-M091: {refused:?}");
    };
    assert_eq!((*r, tenants.as_slice()), (pending, &[T1.0, t3.0][..]));
    assert_eq!(
        phase(&t, pending).await?,
        zn_sql::control::ReleasePhase::Expanded
    );

    // Released, the holds no longer hold the contract back: the run for T2 contracts V2's release
    // and moves T2 to the fixed module; T1 and T3 stay held until a run moves them.
    executor.release_hold(T1, &release()?).await?;
    // T1's released hold no longer holds the contract back, so the read goes on to T3.
    let (waited, sent) = zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &contract))).await;
    assert_eq!(waited?.contracted, None, "no contract past T3");
    would_contract(2).check("a run for T2 asked to contract, T1 released, T3 held", sent)?;
    let refused = executor.run(&fixed(&path)?, &[T2], &paged()?).await;
    let Err(InstallError::ContractHeld { tenants, .. }) = &refused else {
        panic!("expected ZN-M091 for T3: {refused:?}");
    };
    assert_eq!(tenants, &[t3.0], "T3 still holds it back");
    // T3 has no audit head (no run moved it), so its release is marked as the owner.
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script("UPDATE \"zn_tenant_hold\" SET \"released_at\" = now() WHERE \"tenant_id\" = 3")
        .await?;
    let moved = executor.run(&fixed(&path)?, &[T2], &paged()?).await?;
    assert_eq!(
        moved.contracted,
        Some(pending),
        "the pending release contracted"
    );
    let tenants: Vec<TenantId> = moved.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(tenants, [T2]);
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2, t3]).await?),
        [(T1, "ZN-M130"), (t3, "ZN-M090")],
        "still refused on every channel"
    );

    // A run for every tenant moves T1 (the fixed module no longer loops) and deletes its hold.
    let all = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await?;
    let tenants: Vec<TenantId> = all.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(tenants, [T1]);
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2, t3]).await?),
        [(t3, "ZN-M090")]
    );
    Ok(())
}

/// Holds `tenant` with `code` (unreleased), as a run would.
async fn hold(db: &zn_sql::Db, tenant: TenantId, code: &str) -> Result {
    insert(
        db,
        tenant,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![
            Some(txt(code)),
            Some(txt(&format!("{code}: held by the test"))),
        ]],
    )
    .await?;
    Ok(())
}

/// A contract that names none of the held tenants reads the holds outside the run in tenant order
/// up to the first that holds it back (#698): a released hold (T1) and a hold for repeated numbers
/// (T3, `ZN-H819`) do not, so with T4 held too it reads three; once T4's hold is released it reads
/// all three, finds none, and the contract runs.
#[tokio::test]
async fn a_contract_reads_past_released_and_numbered_holds_outside_the_run() -> Result {
    let (t, executor) = database().await?;
    let (path, _) = held_with_a_release_pending(&executor, t.db()).await?;
    let v2 = path.shop(Shop::V2)?;
    let latest = Migrator::connect(t.owner_url(), 2000)
        .await?
        .latest_releases(1)
        .await?;
    let pending = latest.first().ok_or("no release")?.id;
    executor.release_hold(T1, &release()?).await?;
    let (t3, t4) = (TenantId(3), TenantId(4));
    hold(t.db(), t3, "ZN-H819").await?;
    hold(t.db(), t4, "ZN-M090").await?;
    let contract = Options {
        contract: true,
        ..Options::default()
    };

    // T1 released and T3 numbered are read past; T4 holds the contract back.
    let (waited, sent) = zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &contract))).await;
    assert_eq!(waited?.contracted, None, "no contract past T4");
    would_contract(3).check(
        "a run for T2 asked to contract, T1 released, T3 numbered, T4 held",
        sent,
    )?;
    assert_eq!(
        phase(&t, pending).await?,
        zn_sql::control::ReleasePhase::Expanded
    );

    // T4 released as the owner (no run moved it, so it has no audit head): nothing outside the run
    // holds the contract back, so the run for T2 contracts V2's release.
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script("UPDATE \"zn_tenant_hold\" SET \"released_at\" = now() WHERE \"tenant_id\" = 4")
        .await?;
    let ran = executor.run(&v2, &[T2], &contract).await?;
    assert_eq!(
        ran.contracted,
        Some(pending),
        "the pending release contracted"
    );
    assert_ne!(
        phase(&t, pending).await?,
        zn_sql::control::ReleasePhase::Expanded
    );
    Ok(())
}

/// What a run for T2 to a new target sends with no release pending, asked to contract, T1 held
/// outside it: the schema half (its expand steps), T2's walk (with its delete phase key tried, its
/// delete jobs read and the key released: 3 statements, docs/decisions.md 5 "The install waits for
/// delete jobs"), the read of the tenants held outside the run (one listing and one statement
/// for T1) and, asked to contract, the listing of the run's tenants with a live delete job (one
/// statement), measured once.
const OWN_RELEASE_HELD: zn_testkit::Budget = zn_testkit::Budget {
    statements: 59,
    round_trips: 51,
};

/// With no release pending, a run for T2 to a new target asked to contract would contract its own
/// release right after its expand steps: T1, held outside the run, holds it back, so the release
/// ends `Expanded` and nothing is contracted; T2 moves to it all the same.
#[tokio::test]
async fn a_run_for_some_tenants_leaves_its_own_release_expanded_while_a_tenant_outside_is_held()
-> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let contract = Options {
        contract: true,
        ..Options::default()
    };
    let first = executor
        .run(&path.shop(Shop::V1)?, &[T1, T2], &contract)
        .await?;
    assert_eq!(first.contracted, first.release, "nothing left pending");
    insert(
        t.db(),
        T1,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![
            Some(txt("ZN-M090")),
            Some(txt("ZN-M090: held by the test")),
        ]],
    )
    .await?;
    // A held tenant never has a finished target.
    Migrator::connect(t.owner_url(), 2000)
        .await?
        .forget_synced(&[T1])
        .await?;
    let v2 = path.shop(Shop::V2)?;
    let (outcome, sent) = zn_testkit::measure(Box::pin(executor.run(&v2, &[T2], &contract))).await;
    let outcome = outcome?;
    let own = outcome.release.ok_or("no release recorded")?;
    assert_eq!(outcome.contracted, None, "no contract past T1");
    assert_eq!(
        phase(&t, own).await?,
        zn_sql::control::ReleasePhase::Expanded
    );
    let tenants: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(tenants, [T2]);
    OWN_RELEASE_HELD.check("a run for T2 to V2 asked to contract, T1 held", sent)?;
    Ok(())
}
