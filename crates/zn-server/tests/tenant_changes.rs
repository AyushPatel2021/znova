//! Host changes reach a serving process without waiting for the host cache's TTL (docs/decisions.md
//! 7.1 "Host changes", CLAUDE.md rules 8, 17 and 19), against Postgres 18 (the test server's cache
//! trusts a host for an hour, so nothing here is the TTL):
//!
//! 1. a tenant suspended in the control table while the server serves answers as an unknown host
//!    (`404 ZN-H404`, as before for a suspended tenant) after one refresh; made active again, it is
//!    served after the next; each refresh sends exactly one statement, also when nothing changed;
//! 2. a removed host is not found after one refresh, and a host moved to another tenant resolves to
//!    it;
//! 3. a failing refresh keeps serving from the cache (the TTL is the bound) and keeps its mark, so
//!    the first refresh that works reads what changed meanwhile;
//! 4. more changed hosts than one page: 999 in one statement, exactly 1,000 and 1,001 in two;
//! 5. the background watch picks a suspend up on its own;
//! 6. `server-0003-tenant-changes` upgrades a database migrated by the release before it (the real
//!    lists of `migrate::lists` without it) with tenants in place: exactly that migration, a second
//!    run applies nothing, the control role's writes are recorded, the application role still
//!    reaches no control table, and a binary of the release before starts beside it;
//! 7. with the cache off (a zero TTL) nothing is read and no watch runs;
//! 8. with no mark (the start's read failed) a refresh reads one in one statement and expires every
//!    cached host once;
//! 9. a read longer than one refresh goes on from its last page at the next refresh instead of
//!    starting again, one statement per page, and moves the mark only when it ends.
mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{ACME, BETA, Result, Server, USER, app_role, control_role, control_url};
use zn_server::state::AppState;
use zn_server::tenant::changes::{self, PAGE, Refreshed};
use zn_sql::control::Control;
use zn_sql::control::changes::CHANGES_MIGRATION;
use zn_sql::ddl::AppRole;
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);

/// The test server with the change log migrated and its first mark read, as a start does.
async fn with_changes() -> Result<Server> {
    let s = Server::new().await?;
    zn_server::migrate::run(
        s.db.owner_url(),
        &[zn_server::migrate::tenant_changes(&control_role()?)?],
    )
    .await?;
    changes::start(&s.state, DEADLINE).await;
    assert!(s.state.tenants().changes().has_mark());
    Ok(s)
}

/// The status and code of a read of record 1 of `host`: `404 ZN-H406` served (there is no record),
/// `404 ZN-H404` no tenant at the host.
async fn read(s: &Server, host: &str) -> Result<(StatusCode, String)> {
    let (status, body) = s.get(host, USER, "demo:item", 1).await?;
    Ok((status, body["code"].as_str().unwrap_or_default().to_owned()))
}

fn served() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "ZN-H406".to_owned())
}

fn unknown() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "ZN-H404".to_owned())
}

/// One refresh, measured: exactly `statements` statements, one round trip each.
async fn refresh_in(state: &AppState, what: &str, statements: u32) -> Result<Refreshed> {
    let (done, sent) = measure(changes::refresh(state, DEADLINE)).await;
    Budget {
        statements,
        round_trips: statements,
    }
    .check(what, sent)?;
    Ok(done?)
}

/// One refresh in one statement.
async fn refresh(s: &Server, what: &str) -> Result<Refreshed> {
    refresh_in(&s.state, what, 1).await
}

fn named(named: usize, expired: usize) -> Refreshed {
    Refreshed {
        named,
        expired,
        ..Refreshed::default()
    }
}

#[test]
fn a_suspend_while_serving_is_refused_after_one_refresh_and_a_resume_served() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        assert_eq!(read(&s, ACME).await?, served());
        assert_eq!(read(&s, BETA).await?, served());
        assert_eq!(
            refresh(&s, "nothing changed").await?,
            named(0, 0),
            "nothing changed: one statement, nothing expired"
        );
        // Another process suspends acme: the cache serves it until a refresh.
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        assert_eq!(read(&s, ACME).await?, served(), "cached until a refresh");
        assert_eq!(refresh(&s, "the suspend").await?, named(1, 1));
        // The answer a suspended tenant always got, without waiting for the TTL.
        assert_eq!(read(&s, ACME).await?, unknown());
        assert_eq!(read(&s, ACME).await?, unknown(), "and cached as unknown");
        assert_eq!(read(&s, BETA).await?, served(), "beta is not touched");
        assert_eq!(
            s.state.tenants().get(BETA, Instant::now()),
            Some(Some(s.beta))
        );
        // Made active again: the cached unknown host is forgotten and looked up.
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'active' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        assert_eq!(refresh(&s, "the resume").await?, named(1, 1));
        assert_eq!(read(&s, ACME).await?, served());
        // A change of the name alone changes no host.
        s.owner(&format!(
            "UPDATE zn_tenant SET name = 'Acme 2' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        assert_eq!(refresh(&s, "a renamed tenant").await?, named(0, 0));
        let stats = s.state.tenants().stats();
        assert_eq!(
            (
                stats.change_reads,
                stats.change_failures,
                stats.change_failing,
                stats.changed
            ),
            (4, 0, 0, 2)
        );
        Ok(())
    })?
}

#[test]
fn a_removed_host_is_not_found_and_a_moved_one_follows_its_tenant() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        let control = Control::connect(&control_url(&s.db)?).await?;
        control.add_host("shop.acme.test", s.acme).await?;
        control.add_host("old.acme.test", s.acme).await?;
        assert_eq!(refresh(&s, "two hosts added").await?, named(2, 0));
        assert_eq!(read(&s, "shop.acme.test").await?, served());
        assert_eq!(read(&s, "old.acme.test").await?, served());
        s.owner(
            "DELETE FROM zn_tenant_host WHERE host = 'old.acme.test'; \
             UPDATE zn_tenant_host SET tenant_id = (SELECT id FROM zn_tenant WHERE name = 'Beta') \
             WHERE host = 'shop.acme.test'",
        )
        .await?;
        assert_eq!(
            read(&s, "old.acme.test").await?,
            served(),
            "cached until a refresh"
        );
        assert_eq!(refresh(&s, "a removal and a move").await?, named(2, 2));
        assert_eq!(read(&s, "old.acme.test").await?, unknown());
        assert_eq!(read(&s, "shop.acme.test").await?, served());
        let now = Instant::now();
        assert_eq!(
            s.state.tenants().get("shop.acme.test", now),
            Some(Some(s.beta)),
            "the moved host serves its new tenant"
        );
        // A host unknown and cached as such resolves once it is added.
        assert_eq!(read(&s, "new.acme.test").await?, unknown());
        control.add_host("new.acme.test", s.acme).await?;
        assert_eq!(refresh(&s, "a host added").await?, named(1, 1));
        assert_eq!(read(&s, "new.acme.test").await?, served());
        Ok(())
    })?
}

#[test]
fn a_failing_refresh_keeps_serving_from_the_cache_and_keeps_its_mark() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        assert_eq!(read(&s, ACME).await?, served());
        let control = control_role()?;
        let control = control.ident().as_str();
        s.owner(&format!(
            "REVOKE SELECT ON zn_tenant_change FROM \"{control}\"; \
             UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        let failed = changes::refresh(&s.state, DEADLINE).await;
        let e = failed.err().map_or_else(String::new, |e| e.to_string());
        assert!(
            e.starts_with("ZN-H507: the host changes could not be read (") && e.contains("42501"),
            "{e}"
        );
        // The cache stays: acme resolves from it until its TTL, the documented bound.
        assert_eq!(read(&s, ACME).await?, served());
        let stats = s.state.tenants().stats();
        assert_eq!(
            (
                stats.change_reads,
                stats.change_failures,
                stats.change_failing
            ),
            (0, 1, 1)
        );
        s.owner(&format!(
            "GRANT SELECT ON zn_tenant_change TO \"{control}\""
        ))
        .await?;
        // The mark stayed: the suspend made while the reads failed is read now.
        assert_eq!(
            refresh(&s, "the refresh after a failure").await?,
            named(1, 1)
        );
        assert_eq!(read(&s, ACME).await?, unknown());
        assert_eq!(s.state.tenants().stats().change_failing, 0);
        Ok(())
    })?
}

#[test]
fn more_changed_hosts_than_a_page_come_back_in_two_statements() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        let page = usize::try_from(PAGE)?;
        for (n, statements) in [(page - 1, 1), (page, 2), (page + 1, 2)] {
            s.owner(&format!(
                "INSERT INTO zn_tenant_host (host, tenant_id) \
                 SELECT 'p{n}-' || g || '.test', {} FROM generate_series(1, {n}) AS g",
                s.acme.0
            ))
            .await?;
            let done = refresh_in(&s.state, &format!("{n} hosts"), statements).await?;
            assert_eq!(done, named(n, 0), "{n} hosts");
            assert_eq!(refresh(&s, "after them").await?, named(0, 0));
        }
        Ok(())
    })?
}

#[test]
fn the_background_watch_picks_up_a_suspend() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        assert_eq!(read(&s, ACME).await?, served());
        let watch = changes::watch(s.state.clone(), Duration::from_millis(50))
            .ok_or("the cache is on, so a watch runs")?;
        s.owner(&format!(
            "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        // A bound for a broken loop, not a latency claim: the watch reads every 50 ms here.
        let start = Instant::now();
        let outcome = loop {
            let now = read(&s, ACME).await?;
            if now == unknown() {
                break Ok(());
            }
            if start.elapsed() > Duration::from_secs(30) {
                break Err(format!("still {now:?}"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        watch.abort();
        outcome?;
        Ok(())
    })?
}

#[test]
fn the_change_log_upgrades_a_database_with_tenants_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != CHANGES_MIGRATION)
                    .cloned()
                    .collect()
            })
            .collect();
        assert_eq!(
            zn_server::migrate::ids(&lists).len(),
            zn_server::migrate::ids(&previous).len() + 1,
            "the change log is in the lists once"
        );
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [CHANGES_MIGRATION]);
        assert_eq!(CHANGES_MIGRATION, "server-0003-tenant-changes");
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        // The tenants in place resolve as before; the control role's writes are recorded through
        // the triggers (it holds no EXECUTE on their function, and needs none).
        let control = Control::connect(&control_url(&s.db)?).await?;
        assert_eq!(control.tenant_for_host(ACME).await?, Some(s.acme));
        let mark = control.host_changes(None, None, PAGE).await?.mark;
        control.add_host("late.acme.test", s.acme).await?;
        let page = control.host_changes(Some(&mark), None, PAGE).await?;
        let hosts: Vec<&str> = page.hosts.iter().map(|c| c.host.as_str()).collect();
        assert_eq!(hosts, ["late.acme.test"]);
        // A status change by the control role (as `zn tenant` and an operator's session write it)
        // goes through the trigger too: every host of the tenant.
        zn_sql::admin::Admin::connect(&control_url(&s.db)?)
            .await?
            .script(&format!(
                "UPDATE zn_tenant SET status = 'suspended' WHERE id = {}",
                s.acme.0
            ))
            .await?;
        let page = control.host_changes(Some(&page.mark), None, PAGE).await?;
        let mut hosts: Vec<&str> = page.hosts.iter().map(|c| c.host.as_str()).collect();
        hosts.sort_unstable();
        assert_eq!(hosts, [ACME, "late.acme.test"]);
        // The application role still reaches no control table, the change log included.
        zn_server::check_isolation(&control, &app_role()?, false).await?;
        // A binary of the release before: the schema is newer than it, and its start checks pass.
        let older = control
            .schema_version(&zn_server::migrate::ids(&previous))
            .await?;
        assert_eq!(
            older.newer,
            [CHANGES_MIGRATION],
            "the ledger holds an id the older binary does not know"
        );
        let across = AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
        zn_server::startup::check_across_role(s.db.db(), &across, &audit_role()?, true).await?;
        zn_server::startup::check_across_role(s.db.db(), &across, &audit_role()?, false).await?;
        Ok(())
    })?
}

#[test]
fn with_the_cache_off_nothing_is_read() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let off = AppState::new(
            s.db.db().clone(),
            Control::connect(&control_url(&s.db)?).await?,
            s.state.registry().clone(),
            Duration::ZERO,
            zn_server::admission::Holds::none(),
        );
        // No change log here: a read would fail, so nothing is sent at all.
        changes::start(&off, DEADLINE).await;
        assert!(!off.tenants().changes().has_mark());
        assert_eq!(refresh_in(&off, "the cache off", 0).await?, named(0, 0));
        assert!(changes::watch(off, Duration::from_millis(50)).is_none());
        Ok(())
    })?
}

#[test]
fn with_no_mark_a_refresh_reads_one_and_expires_every_cached_host() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        zn_server::migrate::run(
            s.db.owner_url(),
            &[zn_server::migrate::tenant_changes(&control_role()?)?],
        )
        .await?;
        let control = control_role()?;
        let control = control.ident().as_str();
        // The start's read fails: no mark.
        s.owner(&format!(
            "REVOKE SELECT ON zn_tenant_change FROM \"{control}\""
        ))
        .await?;
        changes::start(&s.state, DEADLINE).await;
        assert!(!s.state.tenants().changes().has_mark());
        assert_eq!(read(&s, ACME).await?, served());
        assert_eq!(read(&s, BETA).await?, served());
        assert_eq!(read(&s, "nobody.test").await?, unknown());
        s.owner(&format!(
            "GRANT SELECT ON zn_tenant_change TO \"{control}\""
        ))
        .await?;
        // Nothing cached before can be checked against a mark: all of it goes, in one statement.
        let done = refresh(&s, "the first mark").await?;
        assert_eq!(done, named(0, 3), "acme, beta and the unknown host");
        assert!(s.state.tenants().changes().has_mark());
        assert_eq!(s.state.tenants().get(ACME, Instant::now()), None);
        assert_eq!(read(&s, ACME).await?, served(), "looked up again");
        assert_eq!(refresh(&s, "after the mark").await?, named(0, 0));
        Ok(())
    })?
}

#[test]
fn a_read_longer_than_one_refresh_goes_on_where_it_stopped() -> Result {
    zn_sql::block_on(async {
        let s = with_changes().await?;
        let page = usize::try_from(PAGE)?;
        let n = 2 * page + page / 2;
        s.owner(&format!(
            "INSERT INTO zn_tenant_host (host, tenant_id) \
             SELECT 'r' || g || '.test', {} FROM generate_series(1, {n}) AS g",
            s.acme.0
        ))
        .await?;
        // One page per refresh (as a read that runs past its deadline would): each goes on after
        // the last page read, never from the first, in one statement each.
        for what in ["the first page", "the second page"] {
            let (done, sent) = measure(changes::refresh_pages(&s.state, DEADLINE, 1)).await;
            Budget {
                statements: 1,
                round_trips: 1,
            }
            .check(what, sent)?;
            let done = done?;
            assert_eq!((done.named, done.more), (page, true), "{what}");
            assert!(s.state.tenants().changes().resuming());
        }
        // Committed while the read was under way: read after it ends, not by it.
        s.owner(&format!(
            "INSERT INTO zn_tenant_host (host, tenant_id) VALUES ('late.test', {})",
            s.acme.0
        ))
        .await?;
        let done = refresh(&s, "the last page").await?;
        assert_eq!(
            done,
            named(n - 2 * page, 0),
            "the rest, then the mark moves"
        );
        assert!(!s.state.tenants().changes().resuming());
        assert_eq!(refresh(&s, "the change after it").await?, named(1, 0));
        assert_eq!(refresh(&s, "nothing left").await?, named(0, 0));
        Ok(())
    })?
}

/// The default audit role (`ZN_AUDIT_ROLE`), whose writers the across check leaves out
/// (docs/decisions.md 7.7 "Writer definers").
fn audit_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::audit_role::DEFAULT_AUDIT_ROLE,
    )?)?)
}
