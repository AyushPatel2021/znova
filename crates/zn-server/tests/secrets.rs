//! Stored secrets at the server (docs/decisions.md 7.6) against Postgres 18:
//!
//! 1. The secrets migrations (`sql-0005-secrets`, `sql-0006-secret-keys-append-only`,
//!    `sql-0007-secret-check-append-only`) upgrade a database migrated by the release before them
//!    (the real lists in the real order without them), with tenants in place; a second run applies
//!    nothing. `sql-0007` alone upgrades the release before it with a check stored: the control role
//!    could change it there and no longer can.
//! 2. The start's key check on the control role's connection: a key file `zn secret keygen` wrote is
//!    ready; a second key file for the same version is wrong (every secret use `ZN-G846`); a loose
//!    mode, a bad length and a missing file refuse the start; no `ZN_KEY_FILE` starts without
//!    secrets (`ZN-G840`), which is also what a state answers before the check ran.
//! 3. The application role cannot reach the check table, and the start's isolation check still
//!    passes with it in place.
//! 4. The key state is a gauge on the operator listener: `zn_secret_key{state}` is 1 for `absent`
//!    before the check, then `ready` or `wrong`, and 0 for the others.
//! 5. The job worker's effect keys come from the checked master key (docs/decisions.md 2.3 "Effect
//!    jobs"): a worker with an effect kind starts under a ready key and is refused (`ZN-J713`)
//!    before the check, without a key file and under a wrong key.
mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use common::{Result, Server, app_role, control_role, control_url};
use zn_secret::{Keys, SecretError, Settings};
use zn_server::config::Config;
use zn_sql::control::Control;

/// The configuration of `s`'s database, for `migrate::lists`.
fn config(s: &Server) -> Result<Config> {
    let vars: HashMap<&str, String> = [
        ("ZN_DATABASE_URL", s.db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", s.db.owner_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(&s.db)?),
        ("ZN_MODULE_PATH", env!("CARGO_MANIFEST_DIR").to_owned()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

/// A fresh folder of this test, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("zn-server-secrets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn settings(key_file: Option<PathBuf>) -> Settings {
    Settings {
        key_file,
        ..Settings::default()
    }
}

#[test]
fn the_secrets_migration_upgrades_a_database_with_tenants_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        // The secrets migrations: the tables, then the data keys append-only (review 2026-12-18b),
        // then the check append-only for the control role (review 2026-12-19).
        let secrets = [
            zn_sql::secret::MIGRATION,
            zn_sql::secret::KEYS_APPEND_ONLY_MIGRATION,
            zn_sql::secret::CHECK_APPEND_ONLY_MIGRATION,
        ];
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| !secrets.contains(&m.id))
                    .cloned()
                    .collect()
            })
            .collect();
        assert_eq!(
            zn_server::migrate::ids(&lists).len(),
            zn_server::migrate::ids(&previous).len() + secrets.len(),
            "the secrets migrations are in the lists once each"
        );
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, secrets);
        assert_eq!(zn_sql::secret::MIGRATION, "sql-0005-secrets");
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        // The tenants are untouched and the isolation check passes with the check table in place.
        let control = Control::connect(&control_url(&s.db)?).await?;
        assert_eq!(control.tenant_for_host(common::ACME).await?, Some(s.acme));
        zn_server::check_isolation(&control, &app_role()?, false).await?;
        let as_app = Control::connect(s.db.app_url()).await?;
        let refused = as_app
            .secret_check(1, b"x")
            .await
            .err()
            .map(|e| e.to_string());
        assert!(
            refused.as_deref().is_some_and(|e| e.contains("42501")),
            "{refused:?}"
        );
        // The control role stores and reads the check, never changes or removes it.
        let check = control.secret_check(1, b"stored check value").await?;
        assert_eq!(check, (1, b"stored check value".to_vec()));
        let as_control = zn_sql::admin::Admin::connect(&control_url(&s.db)?).await?;
        for statement in [
            "UPDATE zn_secret_check SET master_version = 9",
            "DELETE FROM zn_secret_check",
        ] {
            let refused = as_control
                .script(statement)
                .await
                .err()
                .map(|e| e.to_string());
            assert!(
                refused.as_deref().is_some_and(|e| e.contains("42501")),
                "{statement}: {refused:?}"
            );
        }
        assert_eq!(control.stored_secret_check().await?.map(|c| c.0), Some(1));
        Ok(())
    })?
}

#[test]
fn the_start_checks_the_key_file_against_its_version() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let control = Control::connect(&control_url(&s.db)?).await?;
        let dir = Scratch::new("start")?;
        let first = dir.0.join("first.key");
        let second = dir.0.join("second.key");
        zn_secret::keygen(&first)?;
        zn_secret::keygen(&second)?;
        // No key file: the start goes on without secrets; so does a state before the check.
        let absent = start(&settings(None), &control).await?;
        assert_eq!(absent.master().err(), Some(SecretError::KeyFileUnset));
        assert_eq!(s.state.keys().state(), "absent");
        // The first key of version 1 is stored and checks; restarting with it still does.
        assert_eq!(
            start(&settings(Some(first.clone())), &control)
                .await?
                .state(),
            "ready"
        );
        let again = start(&settings(Some(first.clone())), &control).await?;
        assert_eq!(again.state(), "ready");
        s.state.set_keys(again);
        assert_eq!(s.state.keys().state(), "ready");
        // Another key file for the same version starts, but refuses every secret use.
        let wrong = start(&settings(Some(second)), &control).await?;
        assert_eq!(
            wrong.master().err(),
            Some(SecretError::WrongKey { version: 1 })
        );
        // A bad key file refuses the start, with its code.
        let loose = dir.0.join("loose.key");
        std::fs::copy(&first, &loose)?;
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644))?;
        let short = dir.0.join("short.key");
        std::fs::write(&short, [1_u8; 31])?;
        std::fs::set_permissions(&short, std::fs::Permissions::from_mode(0o600))?;
        for (path, code) in [
            (loose, "ZN-G844"),
            (short, "ZN-G845"),
            (dir.0.join("missing.key"), "ZN-G841"),
        ] {
            let got = start(&settings(Some(path.clone())), &control).await.err();
            assert_eq!(got.as_ref().map(SecretError::code), Some(code), "{path:?}");
            // As the server reports it.
            let start = got
                .map(zn_server::StartError::Secret)
                .map(|e| e.to_string());
            assert!(
                start.as_deref().is_some_and(|e| e.starts_with(code)),
                "{start:?}"
            );
        }
        Ok(())
    })?
}

// ── the key state on the operator listener | decisions 7.6 slice 2 ──

/// The `zn_secret_key` series of what the operator listener renders for `s`, by state.
fn key_gauge(s: &Server) -> Vec<(String, String)> {
    let text = zn_server::metrics::Metrics::new(
        zn_server::metrics::sources(&s.state, None),
        None,
        zn_server::metrics::Limits::default(),
    )
    .render();
    text.lines()
        .filter_map(|l| l.strip_prefix("zn_secret_key{state=\""))
        .filter_map(|l| l.split_once("\"} "))
        .map(|(state, value)| (state.to_owned(), value.to_owned()))
        .collect()
}

fn one_of(state: &str) -> Vec<(String, String)> {
    // In the order the scrape renders them (sorted by label).
    ["absent", "ready", "wrong"]
        .into_iter()
        .map(|s| (s.to_owned(), if s == state { "1" } else { "0" }.to_owned()))
        .collect()
}

#[test]
fn the_key_state_is_a_gauge_on_the_operator_listener() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let control = Control::connect(&control_url(&s.db)?).await?;
        let dir = Scratch::new("gauge")?;
        let first = dir.0.join("first.key");
        let second = dir.0.join("second.key");
        zn_secret::keygen(&first)?;
        zn_secret::keygen(&second)?;
        // Before the start's check (and without a key file): absent.
        assert_eq!(key_gauge(&s), one_of("absent"));
        let ready = start(&settings(Some(first)), &control).await?;
        s.state.set_keys(ready);
        assert_eq!(key_gauge(&s), one_of("ready"));
        // Another server given a key that does not open the stored check.
        let wrong = start(&settings(Some(second)), &control).await?;
        let w = Server::new().await?;
        w.state.set_keys(wrong);
        assert_eq!(key_gauge(&w), one_of("wrong"));
        Ok(())
    })?
}

/// The server start's key check: [`Keys::load`], then [`Keys::checked`] (stores the check).
async fn start(settings: &Settings, control: &Control) -> std::result::Result<Keys, SecretError> {
    Keys::checked(Keys::load(settings)?, control).await
}

// ── The check append-only for the control role: the upgrade | review 2026-12-19 ──

/// The release before `sql-0007` (every list but it), with a check stored by the control role, which
/// may still update it there; then the current lists apply `sql-0007` alone, the check is kept, the
/// control role's `UPDATE` and `DELETE` answer `42501`, and a second run applies nothing.
#[test]
fn the_check_migration_upgrades_the_release_before_it_with_a_check_stored() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != zn_sql::secret::CHECK_APPEND_ONLY_MIGRATION)
                    .cloned()
                    .collect()
            })
            .collect();
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        let control = Control::connect(&control_url(&s.db)?).await?;
        let stored = control.secret_check(1, b"the check before").await?;
        assert_eq!(stored, (1, b"the check before".to_vec()));
        let as_control = zn_sql::admin::Admin::connect(&control_url(&s.db)?).await?;
        let change = "UPDATE zn_secret_check SET master_version = master_version";
        as_control.script(change).await?;
        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [zn_sql::secret::CHECK_APPEND_ONLY_MIGRATION]);
        assert_eq!(control.stored_secret_check().await?, Some(stored));
        for statement in [change, "DELETE FROM zn_secret_check"] {
            let refused = as_control
                .script(statement)
                .await
                .err()
                .map(|e| e.to_string());
            assert!(
                refused.as_deref().is_some_and(|e| e.contains("42501")),
                "{statement}: {refused:?}"
            );
        }
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        Ok(())
    })?
}

// ── Effect keys from the master key (docs/decisions.md 2.3 "Effect jobs") ──

/// An effect kind that performs nothing: only its registration matters here.
struct Idle;

impl zn_jobs::EffectHandler for Idle {
    type Claim = ();
    type Outcome = ();

    fn claim<'a>(
        &'a self,
        _job: &'a zn_jobs::Job,
        _tx: &'a zn_sql::Tx,
    ) -> zn_jobs::Claiming<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn perform<'a>(
        &'a self,
        _job: &'a zn_jobs::Job,
        _claim: &'a (),
        _keys: zn_jobs::EffectKeys,
        _soft_deadline: std::time::Instant,
        _sink: &'a zn_jobs::OutcomeSink<()>,
    ) -> zn_jobs::Performing<'a> {
        Box::pin(async {})
    }

    fn record<'a>(
        &'a self,
        _job: &'a zn_jobs::Job,
        _claim: &'a (),
        _outcomes: &'a [()],
        _tx: &'a zn_sql::Tx,
    ) -> zn_jobs::Recording<'a> {
        Box::pin(async { Ok(zn_jobs::Finish::Done) })
    }
}

/// A worker of `s`'s handlers plus one effect kind: `Ok` once it would start, else the code.
async fn effect_worker(s: &Server) -> Result<std::result::Result<(), String>> {
    let handlers = zn_server::jobs::handlers(
        &s.state,
        zn_auth::AuthConfig::default(),
        zn_jobs::SweepConfig::default(),
    )
    .with_effect("zn.test.idle", Idle);
    let db = zn_sql::Db::connect(&zn_sql::DbConfig::jobs(s.db.app_url(), 3)).await?;
    let config = zn_jobs::Config {
        per_tenant: Some(1),
        ..common::jobs::quick()
    };
    let started = zn_jobs::Worker::new(db, handlers, Vec::new(), config);
    Ok(started.map(drop).map_err(|e| e.code().to_owned()))
}

#[test]
fn effect_kinds_start_only_under_a_ready_master_key() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let control = Control::connect(&control_url(&s.db)?).await?;
        let refused = Err(zn_jobs::code::EFFECT_MISUSE.to_owned());
        // Before the start's check, which is also the state without a key file: refused.
        assert_eq!(effect_worker(&s).await?, refused);
        let dir = Scratch::new("effects")?;
        let first = dir.0.join("first.key");
        let second = dir.0.join("second.key");
        zn_secret::keygen(&first)?;
        zn_secret::keygen(&second)?;
        let ready = start(&settings(Some(first)), &control).await?;
        s.state.set_keys(ready);
        assert_eq!(effect_worker(&s).await?, Ok(()));
        // Another server given a key that does not open the stored check: refused.
        let wrong = start(&settings(Some(second)), &control).await?;
        assert_eq!(wrong.state(), "wrong");
        let w = Server::new().await?;
        w.state.set_keys(wrong);
        assert_eq!(effect_worker(&w).await?, refused);
        Ok(())
    })?
}
