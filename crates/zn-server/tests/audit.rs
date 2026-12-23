//! The audit log's migrations (`sql-0008-audit-log`, then `sql-0009-audit-drop-owner`,
//! docs/decisions.md 7.7) upgrading a database the release before them migrated, with data in place
//! (the upgrade test of routine RO2, by hand until its gate lands): the real lists of
//! `migrate::lists` without them, then with them; and the release that had only the first.
//!
//! - exactly those migrations are applied, and a second run applies nothing;
//! - the released holds already there are copied into their tenant's chain, in release order, and
//!   every tenant gets its head, so both chains verify (one with records, one without);
//! - the start checks pass over it: the audit role with its writer due, the pool's role;
//! - an action appends after the copies, and the chain still verifies.

mod common;

use common::{Result, Server};
use zn_sql::audit::{self, Body, BodyLimit, Kind, VerifyPage, VerifyStatement, Via};
use zn_sql::query::TenantId;
use zn_sql::{End, Item, Wave};

/// Two released holds of `tenant`, the second with characters past ASCII.
fn releases(tenant: TenantId) -> String {
    let t = tenant.0;
    format!(
        "INSERT INTO zn_tenant_hold_release (tenant_id, code, message, held_at, reason, \
         released_by, released_as, released_at) VALUES \
         ({t}, 'ZN-M090', 'a step failed', '2026-10-02 03:04:05+00', 'fixed the data', 'ops', \
          'znova', '2026-10-03 00:00:00+00'), \
         ({t}, 'ZN-M079', 'another', '2026-11-01 00:00:00+00', 'caf\u{e9} \u{1f600}', 'ops', \
          'znova', '2026-11-02 00:00:00+00')"
    )
}

async fn verified(s: &Server, tenant: TenantId) -> Result<(u64, i64)> {
    let v = audit::verify(
        s.db.db(),
        tenant,
        VerifyPage::DEFAULT,
        VerifyStatement::DEFAULT,
        audit::KEEP.from_vars(|_| None)?,
        None,
    )
    .await?;
    assert_eq!(v.broken, None, "{v:?}");
    Ok((v.records, v.head.seq))
}

#[test]
fn the_audit_log_upgrades_a_database_with_released_holds_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let config = common::config(&s)?;
        let lists = zn_server::migrate::lists(&config)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| {
                        m.id != zn_sql::ddl::AUDIT_LOG_MIGRATION
                            && m.id != audit::DROP_OWNER_MIGRATION
                    })
                    .cloned()
                    .collect()
            })
            .collect();
        assert_eq!(
            zn_server::migrate::ids(&lists).len(),
            zn_server::migrate::ids(&previous).len() + 2,
            "the audit log's migrations are in the lists once each"
        );
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        s.owner(&releases(s.acme)).await?;

        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(
            applied,
            [
                zn_sql::ddl::AUDIT_LOG_MIGRATION,
                audit::DROP_OWNER_MIGRATION
            ]
        );
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );

        let due = [zn_sql::ddl::AUDIT_LOG_MIGRATION.to_owned()];
        zn_server::startup::check_audit_role(
            s.db.db(),
            &config.audit_role,
            &config.control_role,
            &due,
            false,
        )
        .await?;
        zn_server::startup::check_pool(s.db.db(), &config.app_role).await?;

        assert_eq!(verified(&s, s.acme).await?, (2, 2), "both releases copied");
        assert_eq!(
            verified(&s, s.beta).await?,
            (0, 0),
            "a head without records"
        );

        // An action after the upgrade appends after the copies.
        let body = Body::new(
            Kind::SessionRevoke,
            Some(7),
            Via::cli("ops")?,
            Some("user:9"),
            serde_json::Map::new(),
        )?;
        let tx = s.db.db().begin(s.acme).await?;
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(audit::append(
            s.acme,
            &body,
            BodyLimit::default(),
        )?));
        let answers = tx.finish(wave, End::Commit).await?;
        assert_eq!(audit::appended(answers.get(at))?, 3);
        assert_eq!(verified(&s, s.acme).await?, (3, 3));
        Ok(())
    })?
}

/// A database the release with only `sql-0008-audit-log` migrated, with records in place, takes
/// `sql-0009-audit-drop-owner` alone: the start checks still pass, a second run applies nothing, the
/// chain still verifies, the application role still appends, and an `audit.drop` record from it is
/// refused (`ZN-A562`).
#[test]
fn the_drop_owner_migration_upgrades_a_database_with_records_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let config = common::config(&s)?;
        let lists = zn_server::migrate::lists(&config)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != audit::DROP_OWNER_MIGRATION)
                    .cloned()
                    .collect()
            })
            .collect();
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        s.owner(&releases(s.acme)).await?;
        let append = async |body: &Body| {
            let tx = s.db.db().begin(s.acme).await?;
            let mut wave = Wave::new();
            let at = wave.push(Item::Fixed(audit::append(
                s.acme,
                body,
                BodyLimit::default(),
            )?));
            let answers = tx.finish(wave, End::Commit).await?;
            Ok::<_, Box<dyn std::error::Error>>(audit::appended(answers.get(at))?)
        };
        let revoke = Body::new(
            Kind::SessionRevoke,
            Some(7),
            Via::cli("ops")?,
            Some("user:9"),
            serde_json::Map::new(),
        )?;
        assert_eq!(append(&revoke).await?, 1, "the release before appends");

        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [audit::DROP_OWNER_MIGRATION]);
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        let due = [zn_sql::ddl::AUDIT_LOG_MIGRATION.to_owned()];
        zn_server::startup::check_audit_role(
            s.db.db(),
            &config.audit_role,
            &config.control_role,
            &due,
            false,
        )
        .await?;
        zn_server::startup::check_pool(s.db.db(), &config.app_role).await?;
        assert_eq!(verified(&s, s.acme).await?, (1, 1));

        assert_eq!(append(&revoke).await?, 2, "other kinds still append");
        let drop = Body::audit_drop("zn_audit_p202601", 1, &[7; 32], "2026-02-01T00:00:00Z")?;
        let tx = s.db.db().begin(s.acme).await?;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(audit::append(
            s.acme,
            &drop,
            BodyLimit::default(),
        )?));
        let e = tx
            .finish(wave, End::Commit)
            .await
            .err()
            .ok_or("the application role wrote a drop record")?;
        let refused = audit::body_error(&e.error).ok_or("not an audit refusal")?;
        assert_eq!(refused.code(), "ZN-A562");
        assert_eq!(verified(&s, s.acme).await?, (2, 2), "nothing more written");
        Ok(())
    })?
}
