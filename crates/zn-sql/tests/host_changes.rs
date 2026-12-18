//! The host change log against Postgres 18 (docs/decisions.md 7.1 "Host changes"): the triggers
//! record every host a write changes and nothing else; a change is read once its transaction
//! committed, also when it committed after a later transaction was already read, and never again;
//! the later pages of one read see exactly what its first page saw; old rows are dropped by the
//! next write; a page outside its bounds is refused before anything is sent; the page walks the
//! primary key.
mod common;

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::control::changes::{self, MAX_CHANGE_PAGE};
use zn_sql::control::{self, ChangeMark, Control, Migrator, NextPage};
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::{DbError, Ident};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn control_role() -> Result<AppRole> {
    let name = std::env::var("ZN_TEST_PG_CONTROL").unwrap_or_else(|_| "zn_control".to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// A database with the tenant tables and the change log, and the owner's control connection.
async fn migrated() -> Result<(TestDb, Control)> {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for (id, ops) in [
        ("test-0001-tenants", control::tenant_tables(None)?),
        (
            changes::CHANGES_MIGRATION,
            changes::tenant_changes(&control_role()?)?,
        ),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    m.unlock().await?;
    let c = Control::connect(t.owner_url()).await?;
    Ok((t, c))
}

/// The hosts changed after `since`, read whole in pages of `limit`, and the mark to read after.
async fn changed(c: &Control, since: &ChangeMark, limit: u32) -> Result<(Vec<String>, ChangeMark)> {
    let first = c.host_changes(Some(since), None, limit).await?;
    let upto = first.mark;
    let mut hosts: Vec<String> = Vec::new();
    let mut page = first.hosts;
    loop {
        hosts.extend(page.iter().map(|h| h.host.clone()));
        let full = page.len() >= limit as usize;
        let Some(after) = page.pop() else { break };
        if !full {
            break;
        }
        let next = NextPage {
            upto: &upto,
            after: &after,
        };
        page = c.host_changes(Some(since), Some(next), limit).await?.hosts;
    }
    Ok((hosts, upto))
}

async fn mark(c: &Control) -> Result<ChangeMark> {
    let first = c.host_changes(None, None, 1).await?;
    assert!(first.hosts.is_empty(), "no mark, no changes");
    Ok(first.mark)
}

#[tokio::test]
async fn the_triggers_record_every_host_a_write_changes_and_nothing_else() -> Result {
    let (t, c) = migrated().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let m0 = mark(&c).await?;
    let acme = c.create_tenant_with_host("Acme", "acme.example").await?;
    c.add_host("www.acme.example", acme).await?;
    let (hosts, m1) = changed(&c, &m0, 100).await?;
    assert_eq!(hosts, ["acme.example", "www.acme.example"], "added hosts");
    let (hosts, m1) = changed(&c, &m1, 100).await?;
    assert!(hosts.is_empty(), "read once: {hosts:?}");
    // A renamed tenant changes no host; a suspend changes every host of the tenant, once each.
    owner
        .script(&format!(
            "UPDATE zn_tenant SET name = 'Acme 2' WHERE id = {}; \
             UPDATE zn_tenant SET status = 'suspended' WHERE id = {0}; \
             UPDATE zn_tenant SET status = 'suspended' WHERE id = {0}",
            acme.0
        ))
        .await?;
    let (hosts, m2) = changed(&c, &m1, 100).await?;
    assert_eq!(hosts, ["acme.example", "www.acme.example"], "a suspend");
    // A host moved to another tenant and back in one transaction is recorded once.
    let beta = c.create_tenant("Beta").await?;
    owner
        .script(&format!(
            "BEGIN; UPDATE zn_tenant_host SET tenant_id = {} WHERE host = 'www.acme.example'; \
             UPDATE zn_tenant_host SET tenant_id = {} WHERE host = 'www.acme.example'; COMMIT",
            beta.0, acme.0
        ))
        .await?;
    let (hosts, m3) = changed(&c, &m2, 100).await?;
    assert_eq!(hosts, ["www.acme.example"], "a move");
    // A renamed host: the old name and the new one.
    owner
        .script(
            "UPDATE zn_tenant_host SET host = 'shop.acme.example' WHERE host = 'www.acme.example'",
        )
        .await?;
    let (hosts, m4) = changed(&c, &m3, 100).await?;
    assert_eq!(hosts, ["shop.acme.example", "www.acme.example"], "a rename");
    // A deleted tenant: its hosts go by the cascade and record themselves.
    owner
        .script(&format!("DELETE FROM zn_tenant WHERE id = {}", acme.0))
        .await?;
    let (hosts, _) = changed(&c, &m4, 100).await?;
    assert_eq!(
        hosts,
        ["acme.example", "shop.acme.example"],
        "a deleted tenant"
    );
    Ok(())
}

#[tokio::test]
async fn a_change_that_commits_after_a_later_one_is_read_once_it_commits() -> Result {
    let (t, c) = migrated().await?;
    let tenant = c.create_tenant("Acme").await?;
    let m0 = mark(&c).await?;
    // The early writer takes its transaction id first and commits last.
    let early = Admin::connect(t.owner_url()).await?;
    early
        .script(&format!(
            "BEGIN; INSERT INTO zn_tenant_host (host, tenant_id) VALUES ('early.example', {})",
            tenant.0
        ))
        .await?;
    c.add_host("late.example", tenant).await?;
    let (hosts, m1) = changed(&c, &m0, 100).await?;
    assert_eq!(
        hosts,
        ["late.example"],
        "the early one is not committed yet"
    );
    early.script("COMMIT").await?;
    let (hosts, m2) = changed(&c, &m1, 100).await?;
    assert_eq!(
        hosts,
        ["early.example"],
        "read once it committed, not skipped"
    );
    let (hosts, _) = changed(&c, &m2, 100).await?;
    assert!(hosts.is_empty(), "and never again: {hosts:?}");
    // A transaction rolled back records nothing.
    let gone = Admin::connect(t.owner_url()).await?;
    gone.script(&format!(
        "BEGIN; INSERT INTO zn_tenant_host (host, tenant_id) VALUES ('gone.example', {}); ROLLBACK",
        tenant.0
    ))
    .await?;
    let (hosts, _) = changed(&c, &m2, 100).await?;
    assert!(hosts.is_empty(), "{hosts:?}");
    Ok(())
}

#[tokio::test]
async fn the_later_pages_of_a_read_see_what_its_first_page_saw() -> Result {
    let (t, c) = migrated().await?;
    let tenant = c.create_tenant("Acme").await?;
    let m0 = mark(&c).await?;
    for i in 1..=5 {
        c.add_host(&format!("h{i}.example"), tenant).await?;
    }
    let first = c.host_changes(Some(&m0), None, 2).await?;
    assert_eq!(first.hosts.len(), 2);
    // Committed after the first page: not part of this read, which reads what that page saw.
    c.add_host("h6.example", tenant).await?;
    let mut hosts: Vec<String> = first.hosts.iter().map(|h| h.host.clone()).collect();
    let mut after = first.hosts.last().cloned().ok_or("a full page")?;
    loop {
        let next = NextPage {
            upto: &first.mark,
            after: &after,
        };
        let page = c.host_changes(Some(&m0), Some(next), 2).await?;
        hosts.extend(page.hosts.iter().map(|h| h.host.clone()));
        match page.hosts.last() {
            Some(last) if page.hosts.len() == 2 => after = last.clone(),
            _ => break,
        }
    }
    let want: Vec<String> = (1..=5).map(|i| format!("h{i}.example")).collect();
    assert_eq!(hosts, want);
    let (hosts, _) = changed(&c, &first.mark, 2).await?;
    assert_eq!(hosts, ["h6.example"], "read by the next read");
    // Out of bounds: refused before anything is sent.
    for limit in [0, MAX_CHANGE_PAGE + 1] {
        let refused = c.host_changes(Some(&m0), None, limit).await;
        assert!(
            matches!(refused, Err(DbError::Listing { asked, .. }) if asked == limit),
            "{refused:?}"
        );
    }
    let full = c.host_changes(Some(&m0), None, MAX_CHANGE_PAGE).await?;
    assert_eq!(full.hosts.len(), 6);
    // The page walks the primary key, never the whole table.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "DO $zn$ DECLARE p text; BEGIN SET LOCAL enable_seqscan = off; \
             EXPLAIN (FORMAT JSON) SELECT c.txid, c.host FROM zn_tenant_change AS c \
             WHERE (c.txid, c.host) > (1, '') ORDER BY c.txid, c.host LIMIT 10 INTO p; \
             IF p NOT LIKE '%zn_tenant_change__pk%' THEN RAISE EXCEPTION 'no key walk: %', p; \
             END IF; END $zn$",
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_write_drops_the_changes_kept_past_their_time() -> Result {
    let (t, c) = migrated().await?;
    let tenant = c.create_tenant("Acme").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let kept = changes::CHANGES_KEPT_SECONDS;
    owner
        .script(&format!(
            "INSERT INTO zn_tenant_change (txid, host, at) VALUES \
             (1, 'old.example', now() - make_interval(secs => {kept} + 60)), \
             (2, 'young.example', now() - make_interval(secs => {kept} - 600))"
        ))
        .await?;
    c.add_host("new.example", tenant).await?;
    owner
        .script(
            "DO $zn$ BEGIN \
             IF EXISTS (SELECT 1 FROM zn_tenant_change WHERE host = 'old.example') THEN \
             RAISE EXCEPTION 'an old change was kept'; END IF; \
             IF NOT EXISTS (SELECT 1 FROM zn_tenant_change WHERE host = 'young.example') THEN \
             RAISE EXCEPTION 'a young change was dropped'; END IF; \
             IF NOT EXISTS (SELECT 1 FROM zn_tenant_change WHERE host = 'new.example') THEN \
             RAISE EXCEPTION 'the change was not recorded'; END IF; END $zn$",
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn the_application_role_is_found_out_when_it_reaches_the_change_log() -> Result {
    let (t, c) = migrated().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let admin = Admin::connect(t.owner_url()).await?;
    // zn-testkit grants the owner's tables by default privileges, which a deployment never sets.
    admin
        .script(&format!(
            "REVOKE ALL ON zn_tenant, zn_tenant_host, zn_migration, zn_tenant_change FROM {app}; \
             REVOKE ALL ON SEQUENCE zn_tenant__id__seq FROM {app}"
        ))
        .await?;
    let role = Ident::new(&app)?;
    assert!(!c.role_reaches_control_tables(&role).await?);
    admin
        .script(&format!("GRANT SELECT (host) ON zn_tenant_change TO {app}"))
        .await?;
    assert!(
        c.role_reaches_control_tables(&role).await?,
        "a role that reads the change log would list hosts"
    );
    Ok(())
}
