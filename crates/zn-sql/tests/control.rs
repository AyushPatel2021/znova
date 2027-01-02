//! The control connection and the migration ledger against Postgres: tenants and hosts resolve only
//! for the owner, never for `zn_app`; a failed framework migration leaves nothing behind, or is
//! retried from where it stopped; a second runner waits for the first, and a try takes the lock
//! only when it is free.
mod common;

use std::error::Error;

use common::id;
use zn_sql::admin::Admin;
use zn_sql::control::{self, Control, Migrator};
use zn_sql::ddl::{AppRole, DdlOp, FrameworkMigration, Index, NumberKey};
use zn_sql::query::TenantId;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// A clone where the owner's later tables are not granted to `zn_app` (zn-testkit grants them by
/// default privileges, which a deployment never sets), with the tenant tables migrated.
async fn migrated() -> Result<(TestDb, Migrator)> {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {app};\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM {app}"
        ))
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.ensure_ledger().await?;
    assert_eq!(m.applied().await?, Vec::<String>::new());
    m.apply(&FrameworkMigration {
        id: "test-0001-tenants",
        ops: control::tenant_tables(None)?,
    })
    .await?;
    Ok((t, m))
}

#[tokio::test]
async fn hosts_resolve_to_active_tenants_only() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    c.ping().await?;
    let acme = c.create_tenant("Acme").await?;
    let beta = c.create_tenant("Beta").await?;
    assert_ne!(acme, beta);
    c.add_host("Acme.Example.", acme).await?;
    c.add_host("beta.example", beta).await?;
    c.add_host("localhost", beta).await?;
    assert_eq!(c.tenant_for_host("acme.example").await?, Some(acme));
    assert_eq!(c.tenant_for_host("ACME.EXAMPLE").await?, Some(acme));
    assert_eq!(c.tenant_for_host("localhost").await?, Some(beta));
    assert_eq!(c.tenant_for_host("other.example").await?, None);
    assert_eq!(c.tenant_for_host("bad host").await?, None);
    let taken = c.add_host("acme.example", beta).await.err();
    assert_eq!(taken.as_ref().and_then(|e| e.sqlstate()), Some("23505"));
    let malformed = c.add_host("a/b", beta).await.err();
    assert_eq!(malformed.as_ref().and_then(|e| e.sqlstate()), Some("22023"));
    let missing = c.add_host("ghost.example", TenantId(999)).await.err();
    assert_eq!(missing.as_ref().and_then(|e| e.sqlstate()), Some("23503"));
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            beta.0
        ))
        .await?;
    assert_eq!(c.tenant_for_host("beta.example").await?, None);
    assert_eq!(
        c.tenant_activity().await?,
        [(acme, true), (beta, false)],
        "a suspended tenant is listed, not active"
    );
    // The application role cannot read control tables at all.
    let app = Control::connect(t.app_url()).await?;
    let denied = app.tenant_for_host("acme.example").await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    let denied = app.create_tenant("Gamma").await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

#[tokio::test]
async fn migrations_are_recorded_and_a_failed_one_leaves_nothing() -> Result {
    let (t, m) = migrated().await?;
    // A new table shaped like the ledger.
    let probe = match control::ledger()? {
        DdlOp::CreateControlTable(mut c) => {
            c.table = id("zn_probe");
            c.primary_key.name = id("zn_probe__id__pk");
            DdlOp::CreateControlTable(c)
        }
        other => other,
    };
    // Both ops run in one transaction with the record: the second fails (zn_tenant exists), so the
    // first is undone and nothing is recorded.
    let failing = FrameworkMigration {
        id: "test-0002-broken",
        ops: vec![probe.clone(), control::tenant_tables(None)?.remove(0)],
    };
    let err = m.apply(&failing).await.err();
    assert_eq!(err.as_ref().and_then(|e| e.sqlstate()), Some("42P07"));
    // A concurrent index cannot share a transaction: ops run one by one, the record last. Here the
    // table is already there and holds duplicates, so the unique build fails and leaves its index
    // INVALID; nothing is recorded.
    let owner = Admin::connect(t.owner_url()).await?;
    owner.script(&probe.unit()).await?;
    owner
        .script(
            "INSERT INTO zn_probe (id, applied_at) VALUES ('a', '2026-01-01'), ('b', '2026-01-01')",
        )
        .await?;
    let indexed = FrameworkMigration {
        id: "test-0003-indexed",
        ops: vec![
            probe,
            DdlOp::CreateIndex(Index {
                name: id("zn_probe__applied_at__ix"),
                table: id("zn_probe"),
                columns: vec![id("applied_at")],
                unique: true,
                desc_nulls_last: Vec::new(),
            }),
        ],
    };
    let duplicate = m.apply(&indexed).await.err();
    assert_eq!(duplicate.as_ref().and_then(|e| e.sqlstate()), Some("23505"));
    assert_eq!(m.applied().await?, ["test-0001-tenants"]);
    owner
        .script(
            "DO $$ BEGIN IF (SELECT indisvalid FROM pg_index \
             WHERE indexrelid = 'zn_probe__applied_at__ix'::regclass) THEN \
             RAISE EXCEPTION 'expected an invalid index'; END IF; END $$",
        )
        .await?;
    // The retry skips the table, drops the invalid index and builds it again.
    owner.script("DELETE FROM zn_probe WHERE id = 'b'").await?;
    m.apply(&indexed).await?;
    assert_eq!(
        m.applied().await?,
        ["test-0001-tenants", "test-0003-indexed"]
    );
    owner
        .script(
            "DO $$ BEGIN IF NOT (SELECT indisvalid FROM pg_index \
             WHERE indexrelid = 'zn_probe__applied_at__ix'::regclass) THEN \
             RAISE EXCEPTION 'expected a valid index'; END IF; END $$",
        )
        .await?;
    // A failing multi-statement op (a grant to a missing role) is rolled back, so the connection
    // stays usable and the table is not left behind.
    let mut lonely = control::ledger()?;
    if let DdlOp::CreateControlTable(c) = &mut lonely {
        c.table = id("zn_lonely");
        c.primary_key.name = id("zn_lonely__id__pk");
        c.control_role = Some(AppRole::new(id("zn_t_nobody"))?);
    }
    let broken = FrameworkMigration {
        id: "test-0004-broken-grant",
        ops: vec![
            lonely,
            DdlOp::DropIndex {
                name: id("zn_lonely__ix"),
            },
        ],
    };
    let missing = m.apply(&broken).await.err();
    assert_eq!(missing.as_ref().and_then(|e| e.sqlstate()), Some("42704"));
    assert_eq!(m.applied().await?.len(), 2);
    owner
        .script(
            "DO $$ BEGIN IF to_regclass('zn_lonely') IS NOT NULL THEN \
             RAISE EXCEPTION 'zn_lonely was left behind'; END IF; END $$",
        )
        .await?;
    m.unlock().await?;
    drop(t);
    Ok(())
}

#[tokio::test]
async fn a_second_runner_waits_for_the_first_past_the_lock_timeout() -> Result {
    let (t, first) = migrated().await?;
    let second = Migrator::connect(t.owner_url(), 50).await?;
    let waiting = tokio::spawn(async move {
        second.lock().await?;
        let applied = second.applied().await?;
        second.unlock().await?;
        Ok::<_, zn_sql::DbError>(applied)
    });
    // Well past the second runner's 50 ms lock timeout, it is still waiting rather than failed.
    Admin::connect(t.owner_url())
        .await?
        .script("SELECT pg_sleep(0.3)")
        .await?;
    assert!(!waiting.is_finished(), "the second runner gave up");
    first.unlock().await?;
    assert_eq!(waiting.await??, ["test-0001-tenants"]);
    Ok(())
}

#[tokio::test]
async fn the_application_role_is_found_out_when_it_reaches_a_control_table() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let c = Control::connect(t.owner_url()).await?;
    let owner = std::env::var("ZN_TEST_PG_OWNER").unwrap_or_else(|_| "znova".to_owned());
    assert_eq!(c.role_outside_app_set(&id(&app), false).await?, None);
    // The owner owns the control tables, so it holds every right on them.
    assert!(c.role_outside_app_set(&id(&owner), false).await?.is_some());
    let admin = Admin::connect(t.owner_url()).await?;
    for (grant, revoke, object) in [
        (
            "GRANT SELECT (name) ON zn_tenant TO",
            "REVOKE SELECT (name) ON zn_tenant FROM",
            "table zn_tenant",
        ),
        (
            "GRANT INSERT ON zn_migration TO",
            "REVOKE INSERT ON zn_migration FROM",
            "table zn_migration",
        ),
        (
            "GRANT USAGE ON SEQUENCE zn_tenant__id__seq TO",
            "REVOKE USAGE ON SEQUENCE zn_tenant__id__seq FROM",
            "sequence zn_tenant__id__seq",
        ),
    ] {
        admin.script(&format!("{grant} {app}")).await?;
        assert_eq!(
            c.role_outside_app_set(&id(&app), false).await?.as_deref(),
            Some(object),
            "{grant}"
        );
        admin.script(&format!("{revoke} {app}")).await?;
        assert_eq!(
            c.role_outside_app_set(&id(&app), false).await?,
            None,
            "{revoke}"
        );
    }
    let unknown = c
        .role_outside_app_set(&id("zn_t_nobody"), false)
        .await
        .err();
    assert_eq!(unknown.as_ref().and_then(|e| e.sqlstate()), Some("42704"));
    Ok(())
}

#[tokio::test]
async fn the_pool_tells_its_role_and_the_control_connection_its_reach() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    t.db().ping().await?;
    let role = t.db().role().await?;
    assert_eq!(
        (role.name.as_str(), role.superuser, role.bypass_rls),
        (app.as_str(), false, false)
    );
    assert_eq!(
        role.escalation, None,
        "zn_app reaches no owner or superuser"
    );
    let owner = zn_sql::Db::connect(&zn_sql::DbConfig::new(t.owner_url())).await?;
    let owner_role = owner.role().await?;
    assert!(owner_role.superuser);
    // A superuser is a member of every role, so its escalation is the first by name among them all,
    // since review 2026-12-19b the predefined server file roles included.
    assert!(owner_role.escalation.is_some(), "{owner_role:?}");
    // The owner may CREATE in the database and its schemas, so the schema column reads true on a
    // real catalog (itself or, as a superuser, the first role by name).
    assert!(owner_role.schema_create.is_some(), "{owner_role:?}");
    assert_eq!(
        (role.replication, role.schema_create.as_deref()),
        (false, None),
        "zn_app has no REPLICATION and may not CREATE in the schema"
    );
    // Time zones come from the server's time-zone data; names only, never abbreviations.
    // The read loads every zone file on the server (1,198 on the dev image, about 40 ms idle, a
    // hundred times a key probe): a scan, so this pool gives its point reads the range bound.
    // Under the 2 s point bound it timed out (57014) whenever the test host was starved (load 16,
    // six other tests creating databases beside it). zn-server keeps the table until the next
    // quarter hour (`zones.rs`).
    let zones = zn_sql::Db::connect(&zn_sql::DbConfig {
        point: zn_sql::Limits {
            statement: zn_sql::db::RANGE_STATEMENT,
            ..zn_sql::Limits::POINT
        },
        ..zn_sql::DbConfig::new(t.app_url())
    })
    .await?;
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    )?;
    let table: std::collections::HashMap<String, i32> =
        zones.zone_table(now, 4096, 64).await?.into_iter().collect();
    assert_eq!(table.get("UTC"), Some(&0));
    assert_eq!(table.get("Asia/Tokyo"), Some(&(9 * 3600)));
    assert_eq!(table.get("Nowhere/Atlantis"), None);
    assert_eq!(table.get("XYZ+3"), None, "names only, never POSIX rules");
    assert!(table.len() > 500, "{}", table.len());
    // A name longer than the bound is left out; more rows than the bound are refused, never cut.
    let short = zones.zone_table(now, 4096, 3).await?;
    assert!(short.iter().all(|(n, _)| n.len() <= 3) && !short.is_empty());
    let all = u32::try_from(table.len())?;
    assert_eq!(zones.zone_table(now, all, 64).await?.len(), table.len());
    let refused = zones.zone_table(now, all - 1, 64).await.err();
    assert_eq!(
        refused.as_ref().map(zn_sql::DbError::code),
        Some("ZN-S322"),
        "{refused:?}"
    );
    // The offsets are those of the instant bound, never the server's `now()`: the quarter hour
    // before and the one at a past daylight-saving change (Berlin 2024-03-31 01:00 UTC, New York
    // 2024-11-03 06:00 UTC).
    let at = async |instant: i64, name: &str| -> Result<Option<i32>> {
        Ok(zones
            .zone_table(instant, 4096, 64)
            .await?
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s))
    };
    assert_eq!(at(1_711_845_900, "Europe/Berlin").await?, Some(3600));
    assert_eq!(at(1_711_846_800, "Europe/Berlin").await?, Some(7200));
    assert_eq!(
        at(1_730_612_700, "America/New_York").await?,
        Some(-4 * 3600)
    );
    assert_eq!(
        at(1_730_613_600, "America/New_York").await?,
        Some(-5 * 3600)
    );
    // A quarter-hour zone and a negative half-hour zone on both sides of its summer time
    // (2024-01-15 and 2024-07-15, 12:00 UTC).
    assert_eq!(at(1_705_320_000, "Asia/Kathmandu").await?, Some(20_700));
    assert_eq!(at(1_705_320_000, "America/St_Johns").await?, Some(-12_600));
    assert_eq!(at(1_721_044_800, "America/St_Johns").await?, Some(-9_000));
    Control::connect(t.owner_url())
        .await?
        .check_hosts_readable()
        .await?;
    let denied = Control::connect(t.app_url())
        .await?
        .check_hosts_readable()
        .await
        .err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

#[tokio::test]
async fn schema_releases_and_flags_are_owner_only_records() -> Result {
    let (t, m) = migrated().await?;
    m.apply(&FrameworkMigration {
        id: "test-0002-release",
        ops: [
            control::release_tables()?,
            control::migrator::release_numbered_column()?,
            control::migrator::release_ids_column()?,
            control::migrator::release_steps_column()?,
        ]
        .concat(),
    })
    .await?;
    assert_eq!(m.latest_releases(2).await?.len(), 0);
    assert!(!m.has_flag(control::DEV).await?);
    m.set_flag(control::DEV).await?;
    m.set_flag(control::DEV).await?;
    assert!(m.has_flag(control::DEV).await?);
    let other = m.set_flag("other").await.err();
    assert_eq!(other.as_ref().and_then(|e| e.sqlstate()), Some("23514"));
    let first = m
        .insert_release(
            control::ReleasePhase::Expanded,
            "a",
            serde_json::json!({"n": 1}),
        )
        .await?;
    let second = m
        .insert_release(
            control::ReleasePhase::Expanded,
            "b",
            serde_json::json!({"n": 2}),
        )
        .await?;
    m.set_release_phase(first, control::ReleasePhase::Contracted)
        .await?;
    let latest = m.latest_releases(5).await?;
    let seen: Vec<(i64, control::ReleasePhase, &str)> = latest
        .iter()
        .map(|r| (r.id, r.phase, r.plan_sha256.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            (second, control::ReleasePhase::Expanded, "b"),
            (first, control::ReleasePhase::Contracted, "a")
        ]
    );
    assert_eq!(latest[0].state, serde_json::json!({"n": 2}));
    assert_eq!(latest[0].steps, None, "recorded without its steps");
    m.unlock().await?;

    let c = Control::connect(t.owner_url()).await?;
    let acme = c.create_tenant("Acme").await?;
    let beta = c.create_tenant("Beta").await?;
    assert_eq!(c.tenant_ids().await?, [acme, beta]);
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    assert!(c.role_outside_app_set(&id(&app), false).await?.is_none());
    let admin = Admin::connect(t.owner_url()).await?;
    admin
        .script(&format!("GRANT INSERT ON zn_flag TO {app}"))
        .await?;
    assert!(
        c.role_outside_app_set(&id(&app), false).await?.is_some(),
        "a role that could flag the database dev is found out"
    );
    admin
        .script(&format!(
            "REVOKE INSERT ON zn_flag FROM {app}; GRANT SELECT ON zn_schema_release TO {app}"
        ))
        .await?;
    assert!(c.role_outside_app_set(&id(&app), false).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_tenant_and_its_host_are_created_together_or_not_at_all() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let acme = c.create_tenant_with_host("Acme", "Acme.Example.").await?;
    assert_eq!(c.tenant_for_host("acme.example").await?, Some(acme));
    let before = c.tenant_ids().await?;
    let taken = c
        .create_tenant_with_host("Again", "acme.example")
        .await
        .err();
    assert_eq!(taken.as_ref().and_then(|e| e.sqlstate()), Some("23505"));
    let malformed = c.create_tenant_with_host("Bad", "a/b").await.err();
    assert_eq!(malformed.as_ref().and_then(|e| e.sqlstate()), Some("22023"));
    assert_eq!(c.tenant_ids().await?, before, "no tenant without its host");
    let app = Control::connect(t.app_url()).await?;
    let denied = app
        .create_tenant_with_host("Gamma", "gamma.example")
        .await
        .err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

#[tokio::test]
async fn the_hosts_of_active_tenants_page_by_host() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let acme = c.create_tenant_with_host("Acme", "b.example").await?;
    let beta = c.create_tenant_with_host("Beta", "a.example").await?;
    let held = c.create_tenant_with_host("Held", "c.example").await?;
    c.add_host("d.example", acme).await?;
    c.add_host("e.example", held).await?;
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            held.0
        ))
        .await?;
    // Two at a time, each page after the last host of the one before; a suspended tenant's hosts
    // are left out, as a lookup leaves them out.
    let first = c.active_hosts("", 2).await?;
    assert_eq!(
        first,
        [
            ("a.example".to_owned(), beta),
            ("b.example".to_owned(), acme)
        ]
    );
    let second = c.active_hosts("b.example", 2).await?;
    assert_eq!(second, [("d.example".to_owned(), acme)]);
    assert_eq!(c.active_hosts("d.example", 2).await?, []);
    // A limit of nothing still reads one.
    assert_eq!(c.active_hosts("", 0).await?.len(), 1);
    let app = Control::connect(t.app_url()).await?;
    let denied = app.active_hosts("", 2).await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

#[tokio::test]
async fn trying_the_lock_takes_it_only_when_no_runner_holds_it_and_never_waits() -> Result {
    let (t, first) = migrated().await?;
    let second = Migrator::connect(t.owner_url(), 50).await?;
    assert!(!second.try_lock().await?, "the first runner holds it");
    first.unlock().await?;
    assert!(second.try_lock().await?, "free now");
    assert!(!first.try_lock().await?, "the second runner holds it");
    second.unlock().await?;
    assert!(first.try_lock().await?);
    first.unlock().await?;
    Ok(())
}

// ── the isolation list tied to the migrations | review 2026-12-18b ──
#[tokio::test]
async fn every_relation_of_the_isolation_list_is_found_out() -> Result {
    let (t, m) = migrated().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let owner = std::env::var("ZN_TEST_PG_OWNER").unwrap_or_else(|_| "znova".to_owned());
    let app_role = AppRole::new(id(&app))?;
    let owner_role = AppRole::new(id(&owner))?;
    // Every control relation zn-sql creates, as the server's lists create them.
    let mut ops = control::release_tables()?;
    ops.extend(control::migrator::release_numbered_column()?);
    ops.extend(control::migrator::release_ids_column()?);
    ops.extend(control::migrator::release_steps_column()?);
    ops.push(control::sync_table()?);
    ops.extend(control::changes::tenant_changes(&owner_role)?);
    ops.extend(zn_sql::secret::tables(&app_role, &owner_role)?);
    ops.extend(control::relaxed_tables()?);
    for op in &ops {
        m.apply_op(op).await?;
    }
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    assert!(c.role_outside_app_set(&id(&app), false).await?.is_none());
    for relation in control::CONTROL_RELATIONS {
        let on = if relation.ends_with("__seq") {
            format!("USAGE ON SEQUENCE {relation}")
        } else {
            format!("SELECT ON {relation}")
        };
        admin.script(&format!("GRANT {on} TO {app}")).await?;
        assert!(
            c.role_outside_app_set(&id(&app), false).await?.is_some(),
            "{relation} granted to the application role is found out"
        );
        admin.script(&format!("REVOKE {on} FROM {app}")).await?;
        assert!(
            c.role_outside_app_set(&id(&app), false).await?.is_none(),
            "{relation}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn suspended_tenants_are_listed_by_keyset_pages_through_their_index() -> Result {
    let (t, m) = migrated().await?;
    m.apply(&FrameworkMigration {
        id: control::SUSPENDED_MIGRATION,
        ops: vec![control::suspended_index()?],
    })
    .await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    assert_eq!(c.suspended_tenants(None, 10).await?, []);
    let mut ids = Vec::new();
    for name in ["A", "B", "C", "D"] {
        ids.push(c.create_tenant(name).await?);
    }
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id IN ({}, {}, {})",
            ids[0].0, ids[2].0, ids[3].0
        ))
        .await?;
    let all = c
        .suspended_tenants(None, control::MAX_SUSPENDED_LIMIT)
        .await?;
    assert_eq!(all, [ids[0], ids[2], ids[3]], "the active one is left out");
    let first = c.suspended_tenants(None, 2).await?;
    assert_eq!(first, [ids[0], ids[2]]);
    let second = c.suspended_tenants(first.last().copied(), 2).await?;
    assert_eq!(second, [ids[3]]);
    assert_eq!(c.suspended_tenants(Some(ids[3]), 2).await?, []);
    for limit in [0, control::MAX_SUSPENDED_LIMIT + 1] {
        let refused = c.suspended_tenants(None, limit).await.err();
        assert_eq!(refused.as_ref().map(zn_sql::DbError::code), Some("ZN-S390"));
    }
    // The application role reads no control table.
    let app = Control::connect(t.app_url()).await?;
    let denied = app.suspended_tenants(None, 2).await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

/// `MAINTAIN` on a control table may `LOCK` it in `ACCESS EXCLUSIVE` mode, which stops every host
/// lookup for every tenant: a role holding it directly, or a member of `pg_maintain` that may
/// `SET ROLE` to it without inheriting it, reaches the control tables (`ZN-H434`), and no longer
/// once it is revoked (review 2026-12-20, mr4-sec).
#[tokio::test]
async fn maintain_on_a_control_table_reaches_it() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    // Roles are cluster-wide: named after this test's database, dropped at the end.
    let role = format!("{}_mt", t.name());
    admin
        .script(&format!("CREATE ROLE \"{role}\" NOLOGIN NOINHERIT"))
        .await?;
    let checks = async {
        let mut seen = vec![c.role_outside_app_set(&id(&role), false).await?.is_some()];
        for (grant, revoke) in [
            (
                format!("GRANT MAINTAIN ON zn_tenant TO \"{role}\""),
                format!("REVOKE MAINTAIN ON zn_tenant FROM \"{role}\""),
            ),
            (
                format!("GRANT pg_maintain TO \"{role}\" WITH INHERIT FALSE, SET TRUE"),
                format!("REVOKE pg_maintain FROM \"{role}\""),
            ),
        ] {
            admin.script(&grant).await?;
            seen.push(c.role_outside_app_set(&id(&role), false).await?.is_some());
            admin.script(&revoke).await?;
            seen.push(c.role_outside_app_set(&id(&role), false).await?.is_some());
        }
        Ok::<_, Box<dyn Error>>(seen)
    }
    .await;
    admin
        .script(&format!("DROP OWNED BY \"{role}\"; DROP ROLE \"{role}\""))
        .await?;
    assert_eq!(checks?, [false, true, false, true, false]);
    Ok(())
}

/// A membership `WITH ADMIN TRUE, INHERIT FALSE, SET FALSE` of a role holding `SELECT` on
/// `zn_tenant` reaches the control tables (`ZN-H434`): the member may neither use nor switch to the
/// group, yet may grant itself `SET` on it, switch to it and read every tenant row, exactly as
/// measured in review 2026-12-20. The check reads memberships with `MEMBER`, so it finds this one.
#[tokio::test]
async fn an_admin_only_membership_reaches_the_control_tables() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    c.create_tenant("Acme").await?;
    let admin = Admin::connect(t.owner_url()).await?;
    // Roles are cluster-wide: named after this test's database, dropped at the end.
    let (login, group) = (format!("{}_ad", t.name()), format!("{}_adg", t.name()));
    admin
        .script(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{group}\" NOLOGIN; GRANT SELECT ON zn_tenant TO \"{group}\""
        ))
        .await?;
    let checks = async {
        let before = c.role_outside_app_set(&id(&login), false).await?.is_some();
        admin
            .script(&format!(
                "GRANT \"{group}\" TO \"{login}\" WITH ADMIN TRUE, INHERIT FALSE, SET FALSE"
            ))
            .await?;
        let member = c.role_outside_app_set(&id(&login), false).await?.is_some();
        let url = t
            .owner_url()
            .split(' ')
            .map(|p| {
                if p.starts_with("user=") {
                    format!("user={login}")
                } else {
                    p.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let as_login = Admin::connect(&url).await?;
        let switch = as_login
            .script(&format!("SET ROLE \"{group}\""))
            .await
            .err();
        // The escape the check guards against: grant itself SET, switch, read every tenant.
        as_login
            .script(&format!(
                "GRANT \"{group}\" TO \"{login}\" WITH SET TRUE; SET ROLE \"{group}\"; \
                 DO $$ BEGIN IF (SELECT count(*) FROM zn_tenant) <> 1 THEN \
                 RAISE EXCEPTION 'tenant rows not read'; END IF; END $$"
            ))
            .await?;
        drop(as_login);
        Ok::<_, Box<dyn Error>>((
            before,
            member,
            switch.and_then(|e| e.sqlstate().map(str::to_owned)),
        ))
    }
    .await;
    admin
        .script(&format!(
            "DROP OWNED BY \"{group}\"; DROP ROLE \"{group}\"; DROP ROLE \"{login}\""
        ))
        .await?;
    let (before, member, switch) = checks?;
    assert!(!before, "a role holding nothing reaches nothing");
    assert_eq!(
        switch.as_deref(),
        Some("42501"),
        "SET FALSE refuses SET ROLE"
    );
    assert!(
        member,
        "an ADMIN-only membership reaches the group's control rights"
    );
    Ok(())
}

// ── Own sets, not lists of what is refused | R-rights3 ──

/// The grants of [`the_application_role_holds_rights_inside_its_own_set_only`] for one object:
/// directly to `login`, through `via` (a membership with neither `INHERIT` nor `SET`) and through
/// `PUBLIC`, each as (grant, revoke).
fn three_ways(on: &str, login: &str, via: &str) -> [(String, String); 3] {
    [
        (
            format!("GRANT {on} TO \"{login}\""),
            format!("REVOKE {on} FROM \"{login}\""),
        ),
        (
            format!(
                "GRANT {on} TO \"{via}\"; GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
            ),
            format!("REVOKE \"{via}\" FROM \"{login}\"; REVOKE {on} FROM \"{via}\""),
        ),
        (
            format!("GRANT {on} TO PUBLIC"),
            format!("REVOKE {on} FROM PUBLIC"),
        ),
    ]
}

/// The application role's check is an allowlist (docs/decisions.md 7.1 "Own sets, not lists of
/// what is refused"): its tenant table and that table's identity sequence pass, and so does an
/// invoker function every role may execute through `PUBLIC` by default; a view and a materialized
/// view over the tenants, a free sequence and a definer function are each found granted directly,
/// through a membership with neither `INHERIT` nor `SET`, and through `PUBLIC`, and pass once
/// revoked. So are an explicit grant on the invoker, `pg_read_all_data`, a tenant table whose
/// row-level security is no longer forced and its sequence, a control table put under the tenant
/// policy, and a later `PUBLIC` grant on an extension's view, while the extension's own grants
/// pass.
#[tokio::test]
async fn the_application_role_holds_rights_inside_its_own_set_only() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    // Roles are cluster-wide: named after this test's database, dropped at the end.
    let (login, via) = (format!("{}_os", t.name()), format!("{}_osv", t.name()));
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    admin
        .script(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN; \
             CREATE TABLE zn_t_rows (tenant_id bigint NOT NULL, \
             id bigint GENERATED ALWAYS AS IDENTITY); \
             ALTER TABLE zn_t_rows ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
             CREATE POLICY \"{policy}\" ON zn_t_rows USING ({expr}) WITH CHECK ({expr}); \
             GRANT SELECT, INSERT, UPDATE, DELETE ON zn_t_rows TO \"{login}\"; \
             GRANT USAGE, SELECT ON SEQUENCE zn_t_rows_id_seq TO \"{login}\"; \
             CREATE VIEW zn_t_all AS SELECT * FROM zn_tenant; \
             CREATE MATERIALIZED VIEW zn_t_counts AS SELECT count(*) AS n FROM zn_tenant; \
             CREATE SEQUENCE zn_t_free; \
             CREATE FUNCTION zn_t_peek() RETURNS bigint LANGUAGE sql SECURITY DEFINER \
             AS 'SELECT count(*) FROM zn_tenant'; \
             REVOKE ALL ON FUNCTION zn_t_peek() FROM PUBLIC; \
             CREATE FUNCTION zn_t_plain() RETURNS int LANGUAGE sql AS 'SELECT 1'"
        ))
        .await?;
    let checks = async {
        let mut wrong = Vec::new();
        let mut expect = |seen: Option<String>, want: Option<&str>, what: &str| {
            if seen.as_deref() != want {
                wrong.push(format!("{what}: {seen:?}, not {want:?}"));
            }
        };
        expect(
            c.role_outside_app_set(&id(&login), false).await?,
            None,
            "the own set",
        );
        for (on, object) in [
            ("SELECT ON zn_t_all", "view zn_t_all"),
            ("SELECT ON zn_t_counts", "materialized view zn_t_counts"),
            ("USAGE ON SEQUENCE zn_t_free", "sequence zn_t_free"),
            ("EXECUTE ON FUNCTION zn_t_peek()", "function zn_t_peek()"),
        ] {
            for (grant, revoke) in three_ways(on, &login, &via) {
                admin.script(&grant).await?;
                expect(
                    c.role_outside_app_set(&id(&login), false).await?,
                    Some(object),
                    &grant,
                );
                admin.script(&revoke).await?;
                expect(
                    c.role_outside_app_set(&id(&login), false).await?,
                    None,
                    &revoke,
                );
            }
        }
        for (grant, revoke, object) in further_cases(&login) {
            admin.script(&grant).await?;
            expect(
                c.role_outside_app_set(&id(&login), false).await?,
                Some(object),
                &grant,
            );
            admin.script(&revoke).await?;
            expect(
                c.role_outside_app_set(&id(&login), false).await?,
                None,
                &revoke,
            );
        }
        Ok::<_, Box<dyn Error>>(wrong)
    }
    .await;
    admin
        .script(&format!(
            "DROP EXTENSION IF EXISTS pg_stat_statements; DROP OWNED BY \"{login}\", \"{via}\"; \
             DROP ROLE \"{login}\"; DROP ROLE \"{via}\""
        ))
        .await?;
    let wrong = checks?;
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

/// The further grants of [`the_application_role_holds_rights_inside_its_own_set_only`] for `login`,
/// as (grant, revoke, the object found).
fn further_cases(login: &str) -> [(String, String, &'static str); 6] {
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    [
        (
            format!("GRANT EXECUTE ON FUNCTION zn_t_plain() TO \"{login}\""),
            format!("REVOKE EXECUTE ON FUNCTION zn_t_plain() FROM \"{login}\""),
            "function zn_t_plain()",
        ),
        (
            format!("GRANT pg_read_all_data TO \"{login}\" WITH INHERIT FALSE, SET FALSE"),
            format!("REVOKE pg_read_all_data FROM \"{login}\""),
            "materialized view zn_t_counts",
        ),
        // Row-level security no longer forced: the table and the sequence it owns leave the
        // set, each shown with the other's grant taken away first.
        (
            format!(
                "REVOKE USAGE, SELECT ON SEQUENCE zn_t_rows_id_seq FROM \"{login}\"; \
                 ALTER TABLE zn_t_rows NO FORCE ROW LEVEL SECURITY"
            ),
            format!(
                "ALTER TABLE zn_t_rows FORCE ROW LEVEL SECURITY; \
                 GRANT USAGE, SELECT ON SEQUENCE zn_t_rows_id_seq TO \"{login}\""
            ),
            "table zn_t_rows",
        ),
        (
            format!(
                "REVOKE ALL ON zn_t_rows FROM \"{login}\"; \
                 ALTER TABLE zn_t_rows NO FORCE ROW LEVEL SECURITY"
            ),
            format!(
                "ALTER TABLE zn_t_rows FORCE ROW LEVEL SECURITY; \
                 GRANT SELECT, INSERT, UPDATE, DELETE ON zn_t_rows TO \"{login}\""
            ),
            "sequence zn_t_rows_id_seq",
        ),
        // A control table is never in the set, even under the tenant policy.
        (
            format!(
                "ALTER TABLE zn_tenant_host ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
                 CREATE POLICY \"{policy}\" ON zn_tenant_host USING ({expr}); \
                 GRANT SELECT ON zn_tenant_host TO \"{login}\""
            ),
            format!(
                "REVOKE SELECT ON zn_tenant_host FROM \"{login}\"; \
                 DROP POLICY \"{policy}\" ON zn_tenant_host; \
                 ALTER TABLE zn_tenant_host NO FORCE ROW LEVEL SECURITY, \
                 DISABLE ROW LEVEL SECURITY"
            ),
            "table zn_tenant_host",
        ),
        (
            "CREATE EXTENSION IF NOT EXISTS pg_stat_statements; \
             GRANT UPDATE ON pg_stat_statements TO PUBLIC"
                .to_owned(),
            "REVOKE UPDATE ON pg_stat_statements FROM PUBLIC".to_owned(),
            "view pg_stat_statements",
        ),
    ]
}

/// What the application role's set trusts a tenant table, a control table and a function for
/// (docs/decisions.md 7.1 "Own sets, not lists of what is refused"), each attack measured in the
/// review of #138: a second permissive policy open to every role or to the role itself, a rule, a
/// definer trigger on the table or on one of its partitions take a tenant table out of the set; a
/// view an extension never made but was added to it later (a rule on a partition counts too, though
/// only a write naming the partition fires it), a membership with no right at all, a
/// large object granted to the role or to `PUBLIC`, a table carrying the control mark under the
/// tenant policy and a sequence a named control table owns are refused. A policy for another role
/// passes, so does a restrictive one (it only narrows), and so does a function granted to the role
/// that this binary does not name once it carries the framework mark (a newer release's function,
/// read from the catalog), and another session's temporary table and definer (nobody else may use
/// that schema: `permission denied for schema pg_temp_N`, measured). The marks count here as while a
/// newer release migrated (`newer`); on a steady schema the marked function is found (review
/// rev138b). Also refused (rev138b): a marked definer the role itself owns, a marked definer put in
/// `pg_catalog` that `PUBLIC` may execute, `SET` or `ALTER SYSTEM` on a parameter, `USAGE` on a
/// foreign-data wrapper or a foreign server, and a large object the role made itself.
#[tokio::test]
async fn the_application_role_set_trusts_no_policy_rule_trigger_or_forged_mark() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    // A role is cluster-wide: named after this test's database, dropped at the end.
    let login = format!("{}_st", t.name());
    admin.script(&set_fixture(&login)).await?;
    let who = id(&login);
    let reach = |newer| c.role_outside_app_set(&who, newer);
    let checks = async {
        let mut wrong = Vec::new();
        let mut expect = |seen: Option<String>, want: Option<&str>, what: &str| {
            if seen.as_deref() != want {
                wrong.push(format!("{what}: {seen:?}, not {want:?}"));
            }
        };
        expect(reach(true).await?, None, "the own set");
        for (grant, revoke, object) in set_table_cases(&login)
            .into_iter()
            .chain(set_reach_cases(&login))
        {
            admin.script(&grant).await?;
            expect(reach(true).await?, Some(object), &grant);
            admin.script(&revoke).await?;
            expect(reach(true).await?, None, &revoke);
        }
        let across = zn_sql::across::DEFAULT_ACROSS_ROLE;
        admin
            .script(&format!(
                "CREATE POLICY zn_t_across ON zn_t_rows TO \"{across}\" USING (true); \
                 CREATE POLICY zn_t_narrow ON zn_t_rows AS RESTRICTIVE USING (true)"
            ))
            .await?;
        expect(
            reach(true).await?,
            None,
            "a policy for another role and a restrictive one",
        );
        admin
            .script(&format!(
                "DROP POLICY zn_t_across ON zn_t_rows; DROP POLICY zn_t_narrow ON zn_t_rows; \
                 GRANT EXECUTE ON FUNCTION zn_t_newer() TO \"{login}\""
            ))
            .await?;
        expect(
            reach(true).await?,
            Some("function zn_t_newer()"),
            "a function without the mark",
        );
        admin
            .script(&format!(
                "COMMENT ON FUNCTION zn_t_newer() IS '{}'",
                control::FUNCTION_MARK
            ))
            .await?;
        expect(reach(true).await?, None, "a function with the mark");
        // A steady schema (no newer release in the ledger): the mark counts for nothing.
        expect(
            reach(false).await?,
            Some("function zn_t_newer()"),
            "a function with the mark on a steady schema",
        );
        // Another session's temporary table: nobody else may read it, whatever its grants.
        let other = Admin::connect(t.owner_url()).await?;
        other
            .script(&format!(
                "SET application_name = 'zn_t_other'; \
                 CREATE TEMPORARY TABLE zn_t_scratch (n int); \
                 GRANT SELECT ON zn_t_scratch TO \"{login}\"; \
                 CREATE FUNCTION pg_temp.zn_t_scratch_f() RETURNS int LANGUAGE sql \
                 SECURITY DEFINER AS 'SELECT 1'; \
                 GRANT EXECUTE ON FUNCTION pg_temp.zn_t_scratch_f() TO \"{login}\""
            ))
            .await?;
        expect(
            reach(true).await?,
            None,
            "another session's temporary table and definer",
        );
        end_other_session(other, &admin).await?;
        Ok::<_, Box<dyn Error>>(wrong)
    }
    .await;
    admin
        .script(&format!(
            "DROP EXTENSION IF EXISTS pg_stat_statements; DROP VIEW IF EXISTS zn_t_leak; \
             DROP TABLE IF EXISTS zn_t_ctl; DROP SEQUENCE IF EXISTS zn_t_hostseq; \
             DROP TABLE zn_t_rows, zn_t_parts; DROP FUNCTION zn_t_stamp(), zn_t_newer(); \
             DROP FUNCTION IF EXISTS zn_t_own(), pg_catalog.zn_t_cat(); \
             DROP FOREIGN DATA WRAPPER IF EXISTS zn_t_wrap CASCADE; \
             SELECT lo_unlink(l.oid) FROM pg_largeobject_metadata AS l; \
             DROP OWNED BY \"{login}\"; DROP ROLE \"{login}\""
        ))
        .await?;
    let wrong = checks?;
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

/// The refused cases of [`the_application_role_set_trusts_no_policy_rule_trigger_or_forged_mark`]
/// for `login`, as (arrange, undo, the object found).
fn set_table_cases(login: &str) -> [(String, String, &'static str); 12] {
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    let mark = control::CONTROL_MARK;
    let pair = |arrange: &str, undo: &str, object| (arrange.to_owned(), undo.to_owned(), object);
    [
        pair(
            "CREATE POLICY zn_t_open ON zn_t_rows USING (true)",
            "DROP POLICY zn_t_open ON zn_t_rows",
            "table zn_t_rows",
        ),
        (
            format!("CREATE POLICY zn_t_mine ON zn_t_rows TO \"{login}\" USING (true)"),
            "DROP POLICY zn_t_mine ON zn_t_rows".to_owned(),
            "table zn_t_rows",
        ),
        pair(
            "CREATE RULE zn_t_rule AS ON INSERT TO zn_t_rows \
             DO INSTEAD SELECT host FROM zn_tenant_host",
            "DROP RULE zn_t_rule ON zn_t_rows",
            "table zn_t_rows",
        ),
        pair(
            "CREATE TRIGGER zn_t_stamp BEFORE INSERT ON zn_t_rows \
             FOR EACH ROW EXECUTE FUNCTION zn_t_stamp()",
            "DROP TRIGGER zn_t_stamp ON zn_t_rows",
            "table zn_t_rows",
        ),
        pair(
            "CREATE TRIGGER zn_t_stamp BEFORE INSERT ON zn_t_parts_1 \
             FOR EACH ROW EXECUTE FUNCTION zn_t_stamp()",
            "DROP TRIGGER zn_t_stamp ON zn_t_parts_1",
            "table zn_t_parts",
        ),
        pair(
            "CREATE RULE zn_t_rule AS ON INSERT TO zn_t_parts_1 DO INSTEAD NOTHING",
            "DROP RULE zn_t_rule ON zn_t_parts_1",
            "table zn_t_parts",
        ),
        pair(
            "CREATE EXTENSION IF NOT EXISTS pg_stat_statements; \
             CREATE VIEW zn_t_leak AS SELECT host FROM zn_tenant_host; \
             GRANT SELECT ON zn_t_leak TO PUBLIC; \
             ALTER EXTENSION pg_stat_statements ADD VIEW zn_t_leak",
            "ALTER EXTENSION pg_stat_statements DROP VIEW zn_t_leak; DROP VIEW zn_t_leak",
            "view zn_t_leak",
        ),
        (
            format!("GRANT pg_signal_backend TO \"{login}\""),
            format!("REVOKE pg_signal_backend FROM \"{login}\""),
            "membership of pg_signal_backend",
        ),
        (
            format!("SELECT lo_create(424242); GRANT SELECT ON LARGE OBJECT 424242 TO \"{login}\""),
            "SELECT lo_unlink(424242)".to_owned(),
            "large object 424242",
        ),
        pair(
            "SELECT lo_create(424243); GRANT UPDATE ON LARGE OBJECT 424243 TO PUBLIC",
            "SELECT lo_unlink(424243)",
            "large object 424243",
        ),
        (
            format!(
                "CREATE TABLE zn_t_ctl (tenant_id bigint NOT NULL); \
                 ALTER TABLE zn_t_ctl ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
                 CREATE POLICY \"{policy}\" ON zn_t_ctl USING ({expr}); \
                 COMMENT ON TABLE zn_t_ctl IS '{mark}'; GRANT SELECT ON zn_t_ctl TO \"{login}\""
            ),
            "DROP TABLE zn_t_ctl".to_owned(),
            "table zn_t_ctl",
        ),
        // A sequence a named control table owns, that table under the tenant policy.
        (
            format!(
                "ALTER TABLE zn_tenant_host ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
                 CREATE POLICY \"{policy}\" ON zn_tenant_host USING ({expr}); \
                 CREATE SEQUENCE zn_t_hostseq OWNED BY zn_tenant_host.host; \
                 GRANT USAGE ON SEQUENCE zn_t_hostseq TO \"{login}\""
            ),
            format!(
                "DROP SEQUENCE zn_t_hostseq; DROP POLICY \"{policy}\" ON zn_tenant_host; \
                 ALTER TABLE zn_tenant_host NO FORCE ROW LEVEL SECURITY, \
                 DISABLE ROW LEVEL SECURITY"
            ),
            "sequence zn_t_hostseq",
        ),
    ]
}

/// The refused cases of [`the_application_role_set_trusts_no_policy_rule_trigger_or_forged_mark`]
/// found in the re-review of #138 (rev138b), for `login`, as (arrange, undo, the object found).
fn set_reach_cases(login: &str) -> [(String, String, &'static str); 7] {
    let function_mark = control::FUNCTION_MARK;
    [
        // A marked definer the role owns: an owner may write the mark itself.
        (
            format!(
                "CREATE FUNCTION zn_t_own() RETURNS int LANGUAGE sql SECURITY DEFINER \
                 AS 'SELECT 1'; REVOKE ALL ON FUNCTION zn_t_own() FROM PUBLIC; \
                 ALTER FUNCTION zn_t_own() OWNER TO \"{login}\"; \
                 COMMENT ON FUNCTION zn_t_own() IS '{function_mark}'"
            ),
            "DROP FUNCTION zn_t_own()".to_owned(),
            "function zn_t_own()",
        ),
        // A marked definer outside the framework schema, every role's to execute.
        (
            format!(
                "CREATE FUNCTION pg_catalog.zn_t_cat() RETURNS int LANGUAGE sql \
                 SECURITY DEFINER AS 'SELECT 1'; \
                 COMMENT ON FUNCTION pg_catalog.zn_t_cat() IS '{function_mark}'"
            ),
            "DROP FUNCTION pg_catalog.zn_t_cat()".to_owned(),
            "function zn_t_cat()",
        ),
        // Parameter rights are cluster-wide: granted to this test's role alone.
        (
            format!("GRANT SET ON PARAMETER session_replication_role TO \"{login}\""),
            format!("REVOKE SET ON PARAMETER session_replication_role FROM \"{login}\""),
            "parameter session_replication_role",
        ),
        (
            format!("GRANT ALTER SYSTEM ON PARAMETER archive_command TO \"{login}\""),
            format!("REVOKE ALTER SYSTEM ON PARAMETER archive_command FROM \"{login}\""),
            "parameter archive_command",
        ),
        (
            format!(
                "CREATE FOREIGN DATA WRAPPER zn_t_wrap; \
                 GRANT USAGE ON FOREIGN DATA WRAPPER zn_t_wrap TO \"{login}\""
            ),
            "DROP FOREIGN DATA WRAPPER zn_t_wrap".to_owned(),
            "foreign-data wrapper zn_t_wrap",
        ),
        (
            format!(
                "CREATE FOREIGN DATA WRAPPER zn_t_wrap; \
                 CREATE SERVER zn_t_far FOREIGN DATA WRAPPER zn_t_wrap; \
                 GRANT USAGE ON FOREIGN SERVER zn_t_far TO \"{login}\""
            ),
            "DROP FOREIGN DATA WRAPPER zn_t_wrap CASCADE".to_owned(),
            "foreign server zn_t_far",
        ),
        // A large object the role made itself (lo_create needs no right): refused, so an operator
        // finds and removes it (docs/decisions.md 7.1 "What it does not close").
        (
            format!("SET ROLE \"{login}\"; SELECT lo_create(424244); RESET ROLE"),
            "SELECT lo_unlink(424244)".to_owned(),
            "large object 424244",
        ),
    ]
}

/// The objects of [`the_application_role_set_trusts_no_policy_rule_trigger_or_forged_mark`]: the
/// role `login`, a tenant table with an identity and a partitioned one, both granted to it, a
/// definer trigger function and a definer it may not yet execute.
fn set_fixture(login: &str) -> String {
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    format!(
        "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
         CREATE TABLE zn_t_rows (tenant_id bigint NOT NULL, \
         id bigint GENERATED ALWAYS AS IDENTITY); \
         ALTER TABLE zn_t_rows ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
         CREATE POLICY \"{policy}\" ON zn_t_rows USING ({expr}) WITH CHECK ({expr}); \
         GRANT SELECT, INSERT, UPDATE, DELETE ON zn_t_rows TO \"{login}\"; \
         CREATE TABLE zn_t_parts (tenant_id bigint NOT NULL) PARTITION BY LIST (tenant_id); \
         CREATE TABLE zn_t_parts_1 PARTITION OF zn_t_parts FOR VALUES IN (1); \
         ALTER TABLE zn_t_parts ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
         CREATE POLICY \"{policy}\" ON zn_t_parts USING ({expr}) WITH CHECK ({expr}); \
         GRANT SELECT, INSERT ON zn_t_parts TO \"{login}\"; \
         CREATE FUNCTION zn_t_stamp() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER \
         AS 'BEGIN RETURN NEW; END'; \
         REVOKE ALL ON FUNCTION zn_t_stamp() FROM PUBLIC; \
         CREATE FUNCTION zn_t_newer() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1'; \
         REVOKE ALL ON FUNCTION zn_t_newer() FROM PUBLIC"
    )
}

/// Whether a newer release migrated (review rev138b): `false` on a database never migrated (the
/// ledger missing, `42P01`) and when the ledger holds only the ids asked about, `true` once it
/// holds one more; the own set checks honour the catalog's marks only then.
#[tokio::test]
async fn a_newer_release_is_an_id_in_the_ledger_this_binary_does_not_know() -> Result {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let c = Control::connect(t.owner_url()).await?;
    assert!(!c.newer_release(&["sql-0001-test"]).await?, "no ledger");
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "sql-0001-test",
        ops: Vec::new(),
    })
    .await?;
    m.unlock().await?;
    let known = c
        .newer_release(&["sql-0001-test", "sql-0002-later"])
        .await?;
    let newer = c.newer_release(&[]).await?;
    assert!(!known && newer, "{known} {newer}");
    Ok(())
}

/// Ends the other session of
/// [`the_application_role_set_trusts_no_policy_rule_trigger_or_forged_mark`]: its temporary table
/// and definer, whose grants name the test's role, are dropped in that session, and the call waits
/// (5 s at most) until the session has ended, so the role's `DROP OWNED BY` and `DROP ROLE` never
/// race its teardown.
async fn end_other_session(other: Admin, admin: &Admin) -> Result {
    other
        .script("DROP TABLE zn_t_scratch; DROP FUNCTION pg_temp.zn_t_scratch_f()")
        .await?;
    // Its pid, kept while it still runs: once dropped it may already have left pg_stat_activity.
    admin
        .script(
            "CREATE TEMPORARY TABLE zn_t_other_pid AS SELECT pid FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name = 'zn_t_other' \
             AND pid <> pg_backend_pid(); \
             DO $$ BEGIN IF (SELECT count(*) FROM zn_t_other_pid) <> 1 \
             THEN RAISE EXCEPTION 'the other session is not in pg_stat_activity'; END IF; END $$",
        )
        .await?;
    drop(other);
    // A pid that already exited answers false (with a warning), so the verdict is a fresh look:
    // `pg_stat_activity` is a snapshot per transaction until `pg_stat_clear_snapshot()`. The pid
    // comes from the table, never from a filter beside `pg_terminate_backend` in one WHERE, where
    // Postgres may call it first and end every session of the database.
    admin
        .script(
            "DO $$ BEGIN \
             PERFORM pg_terminate_backend(pid, 5000) FROM zn_t_other_pid; \
             PERFORM pg_stat_clear_snapshot(); \
             IF EXISTS (SELECT 1 FROM pg_stat_activity \
              WHERE pid IN (SELECT pid FROM zn_t_other_pid)) \
             THEN RAISE EXCEPTION 'the other session did not end within 5 s'; END IF; END $$; \
             DROP TABLE zn_t_other_pid",
        )
        .await?;
    Ok(())
}

/// Every tenant, suspended ones too, pages by id (`zn audit verify` walks them so), each page after
/// the last id of the one before, and resolves by host whatever its status; the application role
/// is refused.
#[tokio::test]
async fn every_tenant_pages_by_id() -> Result {
    let (t, m) = migrated().await?;
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    let acme = c.create_tenant_with_host("Acme", "a.example").await?;
    let beta = c.create_tenant_with_host("Beta", "b.example").await?;
    let held = c.create_tenant_with_host("Held", "c.example").await?;
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            held.0
        ))
        .await?;
    assert_eq!(c.tenant_page(0, 2).await?, [acme, beta]);
    assert_eq!(c.tenant_page(beta.0, 2).await?, [held]);
    assert_eq!(c.tenant_page(held.0, 2).await?, []);
    // A limit of nothing still reads one.
    assert_eq!(c.tenant_page(0, 0).await?, [acme]);
    // A suspended tenant's host resolves for verification only, never for serving.
    assert_eq!(c.tenant_for_host("c.example").await?, None);
    assert_eq!(c.tenant_for_host_any_status("C.Example").await?, Some(held));
    assert_eq!(c.tenant_for_host_any_status("a.example").await?, Some(acme));
    assert_eq!(c.tenant_for_host_any_status("z.example").await?, None);
    assert_eq!(c.tenant_for_host_any_status("not a host").await?, None);
    let app = Control::connect(t.app_url()).await?;
    let denied = app.tenant_page(0, 2).await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

// ── a release whose numbered builds were refused | docs/decisions.md 7.17 part 4 ──

/// A release row: id, phase, plan hash, whether it built the numbered indexes, and its steps.
type Row = (
    i64,
    control::ReleasePhase,
    String,
    bool,
    Option<serde_json::Value>,
);

/// Every release row, newest first.
async fn releases(m: &Migrator) -> Result<Vec<Row>> {
    Ok(m.latest_releases(5)
        .await?
        .into_iter()
        .map(|r| (r.id, r.phase, r.plan_sha256, r.numbered_indexes, r.steps))
        .collect())
}

/// Whether exactly `n` updates of a release row were written since the counting trigger was made.
async fn release_writes(admin: &Admin, n: u32) -> bool {
    admin
        .script(&format!(
            "DO $zn$ BEGIN IF (SELECT count(*) FROM t_release_writes) <> {n} THEN \
             RAISE EXCEPTION 'other writes'; END IF; END $zn$"
        ))
        .await
        .is_ok()
}

#[tokio::test]
async fn a_release_marked_without_its_numbered_indexes_is_marked_once_and_again_changes_nothing()
-> Result {
    let (t, m) = migrated().await?;
    m.apply(&FrameworkMigration {
        id: "test-0002-release",
        ops: [
            control::release_tables()?,
            control::migrator::release_numbered_column()?,
            control::migrator::release_ids_column()?,
            control::migrator::release_steps_column()?,
        ]
        .concat(),
    })
    .await?;
    let settled = m
        .insert_release(control::ReleasePhase::Expanded, "a", serde_json::json!({}))
        .await?;
    let expanding = m
        .insert_release(control::ReleasePhase::Expanding, "b", serde_json::json!({}))
        .await?;
    // Every update of a release row counted, so a mark that writes nothing is seen to.
    let admin = Admin::connect(t.owner_url()).await?;
    admin
        .script(
            "CREATE TABLE t_release_writes (id int8); \
             CREATE FUNCTION t_release_write() RETURNS trigger LANGUAGE plpgsql AS $zn$ BEGIN \
             INSERT INTO t_release_writes VALUES (NEW.id); RETURN NEW; END $zn$; \
             CREATE TRIGGER t_release_write AFTER UPDATE ON zn_schema_release \
             FOR EACH ROW EXECUTE FUNCTION t_release_write()",
        )
        .await?;
    let before = releases(&m).await?;
    let steps = |of: &str| serde_json::json!({"of": of});
    // Neither a settled release nor one that is not there is marked, and nothing is written.
    assert!(!m.mark_release_older(settled, "c", steps("c")).await?);
    assert!(!m.mark_release_older(expanding + 1, "c", steps("c")).await?);
    assert_eq!(releases(&m).await?, before);
    assert!(release_writes(&admin, 0).await);
    // The expanding release is marked: its numbered indexes not built, the new hash and steps
    // recorded.
    assert!(m.mark_release_older(expanding, "c", steps("c")).await?);
    let marked = releases(&m).await?;
    assert_eq!(
        marked,
        [
            (
                expanding,
                control::ReleasePhase::Expanding,
                "c".to_owned(),
                false,
                Some(steps("c"))
            ),
            (
                settled,
                control::ReleasePhase::Expanded,
                "a".to_owned(),
                true,
                None
            ),
        ]
    );
    assert!(release_writes(&admin, 1).await);
    // Again with the same hash (a run that stopped right after the mark): marked, nothing written.
    assert!(m.mark_release_older(expanding, "c", steps("c")).await?);
    assert_eq!(releases(&m).await?, marked);
    assert!(
        release_writes(&admin, 1).await,
        "the mark again writes nothing"
    );
    // Another hash over a marked release is refused, and nothing changes.
    assert!(!m.mark_release_older(expanding, "d", steps("d")).await?);
    assert_eq!(releases(&m).await?, marked);
    assert!(release_writes(&admin, 1).await);
    m.unlock().await?;
    Ok(())
}

// ── the ledger's ids a binary does not know | #986 ──

/// The run's first statement names, sorted, what the ledger holds and the given list does not;
/// without a list nothing is compared.
#[tokio::test]
async fn the_first_statement_names_the_ledger_ids_a_binary_does_not_know() -> Result {
    let (t, m) = migrated().await?;
    m.apply(&FrameworkMigration {
        id: "test-0002-release",
        ops: [
            control::release_tables()?,
            control::migrator::release_numbered_column()?,
            control::migrator::release_ids_column()?,
            control::migrator::release_steps_column()?,
        ]
        .concat(),
    })
    .await?;
    Admin::connect(t.owner_url())
        .await?
        .script("INSERT INTO zn_migration (id) VALUES ('later-0002-b'), ('later-0001-a')")
        .await?;
    let due = control::migrator::Due::none();
    let none = m.latest_releases_held_due(3, &due, None).await?;
    assert_eq!(none.unknown, Vec::<String>::new(), "no list, no answer");
    let known = [
        "test-0001-tenants".to_owned(),
        "test-0002-release".to_owned(),
        "test-0003-not-applied".to_owned(),
    ];
    let start = m.latest_releases_held_due(3, &due, Some(&known)).await?;
    assert_eq!(start.unknown, ["later-0001-a", "later-0002-b"]);
    assert!(start.held && start.releases.is_empty() && !start.due);
    // Beside releases the answer is the same on every row.
    for plan in ["a", "b"] {
        m.insert_release(
            control::ReleasePhase::Expanded,
            plan,
            serde_json::json!({"n": 1}),
        )
        .await?;
    }
    let start = m
        .latest_releases_held_due(3, &due, Some(&known[..1]))
        .await?;
    assert_eq!(start.releases.len(), 2);
    assert_eq!(
        start.unknown,
        ["later-0001-a", "later-0002-b", "test-0002-release"]
    );
    m.unlock().await?;
    Ok(())
}

// ── The one trigger a tenant table may have (docs/decisions.md 5 "Indexes for declared paths", *Number keys*) ──

const KEYED: &str = "zn_t_keyed";
const KEY_NAME: &str = "zn_t_keyed__price__nk";

/// The key of `price` of `table`.
fn price_key(name: &str, table: &str) -> Result<DdlOp> {
    Ok(DdlOp::NumberKey(NumberKey::new(
        id(name),
        id(table),
        id("price"),
        id("price__nk"),
    )?))
}

/// `login` with rights on a plain and a partitioned tenant table that hold a number and its key, the plain one
/// with columns a wrong trigger could write instead.
fn keyed_fixture(login: &str) -> String {
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    let guard = |t: &str| {
        format!(
            "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
             CREATE POLICY \"{policy}\" ON {t} USING ({expr}) WITH CHECK ({expr}); \
             GRANT SELECT, INSERT, UPDATE ON {t} TO \"{login}\";"
        )
    };
    format!(
        "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; CREATE SCHEMA zn_t_else; \
         CREATE TABLE {KEYED} (tenant_id bigint NOT NULL, price numeric, cost numeric, \
         price__nk bytea, price_key bytea, text__nk text); {} \
         CREATE TABLE zn_t_split (tenant_id bigint NOT NULL, price numeric, price__nk bytea) \
         PARTITION BY LIST (tenant_id); \
         CREATE TABLE zn_t_split_1 PARTITION OF zn_t_split FOR VALUES IN (1); {}",
        guard(KEYED),
        guard("zn_t_split")
    )
}

/// Every way a trigger on [`KEYED`] can differ from the reviewed one, each as the change that makes it: its
/// function's text, rights and settings, then the trigger's own shape, then one beside the right one.
fn other_triggers() -> Vec<String> {
    let text = "BEGIN NEW.\"price__nk\" := \"public\".zn_num_key(NEW.\"price\"); RETURN NEW; END";
    let function = |name: &str, text: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql \
             SET search_path = pg_catalog, pg_temp AS '{text}'"
        )
    };
    let trigger = |when: &str, rest: &str| {
        format!("CREATE OR REPLACE TRIGGER {KEY_NAME} {when} ON {KEYED} {rest}")
    };
    let runs = format!("FOR EACH ROW EXECUTE FUNCTION {KEY_NAME}()");
    let reviewed = "BEFORE INSERT OR UPDATE OF price";
    let mut out: Vec<String> = [
        "BEGIN RETURN NEW; END".to_owned(),
        format!(" {text}"),
        format!("{text};"),
        text.replace("NEW.\"price\")", "NEW.\"cost\")"),
        text.replace("price__nk", "price_key"),
        text.replace("price__nk", "text__nk"),
        text.replace("price__nk", "gone__nk"),
        text.replace("public", "zn_t_else"),
    ]
    .iter()
    .map(|t| function(KEY_NAME, t))
    .collect();
    out.extend(
        [
            "SECURITY DEFINER",
            "SET search_path = public",
            "RESET search_path",
            "SET work_mem = '1MB'",
        ]
        .map(|change| format!("ALTER FUNCTION {KEY_NAME}() {change}")),
    );
    out.extend(
        ["DISABLE", "ENABLE ALWAYS", "ENABLE REPLICA"]
            .map(|change| format!("ALTER TABLE {KEYED} {change} TRIGGER {KEY_NAME}")),
    );
    out.extend(
        [
            "BEFORE INSERT OR UPDATE OF price, cost",
            "BEFORE INSERT OR UPDATE",
            "BEFORE INSERT",
            "BEFORE UPDATE OF price",
            "BEFORE INSERT OR DELETE OR UPDATE OF price",
            "AFTER INSERT OR UPDATE OF price",
        ]
        .map(|when| trigger(when, &runs)),
    );
    out.extend([
        trigger(reviewed, &runs.replace("ROW", "STATEMENT")),
        trigger(reviewed, &runs.replace("ROW", "ROW WHEN (NEW.price > 0)")),
        trigger(reviewed, &runs.replace("()", "('a')")),
        format!(
            "{}; {}",
            function("zn_t_else.same", text),
            trigger(reviewed, "FOR EACH ROW EXECUTE FUNCTION zn_t_else.same()")
        ),
        format!("CREATE TRIGGER zn_t_second BEFORE INSERT ON {KEYED} {runs}"),
        // The right text in another language that can run it.
        format!(
            "CREATE LANGUAGE zn_t_other HANDLER plpgsql_call_handler VALIDATOR plpgsql_validator; {}",
            function(KEY_NAME, text).replace("LANGUAGE plpgsql", "LANGUAGE zn_t_other")
        ),
    ]);
    out
}

/// The application role's own set keeps a tenant table, plain or partitioned, under the trigger that
/// [`DdlOp::NumberKey`] makes, and loses it under any other: also one that differs in a single part, and one
/// beside the right one. Writing the right one again brings the table back.
#[tokio::test]
async fn the_reviewed_trigger_passes_the_start_and_any_other_is_refused() -> Result {
    let (t, m) = migrated().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    for entry in zn_sql::num_key::framework_migrations(&AppRole::new(id(&app))?)? {
        m.apply(&entry).await?;
    }
    let c = Control::connect(t.owner_url()).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    // A role is cluster-wide: named after this test's database, dropped at the end.
    let login = format!("{}_nk", t.name());
    admin.script(&keyed_fixture(&login)).await?;
    let who = id(&login);
    let (key, split) = (
        price_key(KEY_NAME, KEYED)?,
        price_key("zn_t_split__price__nk", "zn_t_split")?,
    );
    let checks = async {
        let mut wrong = Vec::new();
        let mut expect = |seen: Option<String>, want: Option<&str>, what: &str| {
            if seen.as_deref() != want {
                wrong.push(format!("{what}: {seen:?}, not {want:?}"));
            }
        };
        let reach = || c.role_outside_app_set(&who, false);
        expect(reach().await?, None, "no trigger");
        m.apply_op(&key).await?;
        m.apply_op(&split).await?;
        expect(reach().await?, None, "the reviewed triggers");
        let back = format!(
            "DROP TRIGGER IF EXISTS zn_t_second ON {KEYED}; {}",
            key.statements().join("; ")
        );
        for change in other_triggers() {
            admin.script(&change).await?;
            expect(reach().await?, Some("table zn_t_keyed"), &change);
            admin.script(&back).await?;
            expect(reach().await?, None, &format!("back after {change}"));
        }
        // A partition has the trigger too, and can lose it alone.
        admin
            .script("ALTER TABLE zn_t_split_1 DISABLE TRIGGER zn_t_split__price__nk")
            .await?;
        expect(reach().await?, Some("table zn_t_split"), "on a partition");
        Ok::<_, Box<dyn Error>>(wrong)
    }
    .await;
    m.unlock().await?;
    admin
        .script(&format!("DROP OWNED BY \"{login}\"; DROP ROLE \"{login}\""))
        .await?;
    let wrong = checks?;
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}
