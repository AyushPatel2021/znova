//! The audit log's migration (`sql-0008-audit-log`, docs/decisions.md 7.7) upgrading a database the
//! release before it migrated, with data in place (the upgrade test of routine RO2, by hand until its
//! gate lands): the real lists of `migrate::lists` without it, then with it.
//!
//! - exactly that migration is applied, and a second run applies nothing;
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
                    .filter(|m| m.id != zn_sql::ddl::AUDIT_LOG_MIGRATION)
                    .cloned()
                    .collect()
            })
            .collect();
        assert_eq!(
            zn_server::migrate::ids(&lists).len(),
            zn_server::migrate::ids(&previous).len() + 1,
            "the audit log is in the lists once"
        );
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        s.owner(&releases(s.acme)).await?;

        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [zn_sql::ddl::AUDIT_LOG_MIGRATION]);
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
