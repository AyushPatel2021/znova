//! Stored secrets against Postgres 18, as `zn_app` under FORCE row-level security
//! (docs/decisions.md 7.6): set, list and delete with their statement budgets; a canary value never
//! in a list, a `Debug` or an error and never in the table as plaintext; a sealed value moved to
//! another tenant or name, or whose origins or uses were edited in SQL, does not open; the fetch of
//! 1 name and of 100 sends the same count; two first starts with different keys keep one check
//! value; the application role cannot reach the check table.
#![allow(clippy::unwrap_used)]

mod common;

use std::error::Error;

use zn_secret::cipher::Plain;
use zn_secret::store::{self, Keys};
use zn_secret::{Limits, MasterKey, Name, NewSecret, SecretError, Version, Wrapper};
use zn_sql::admin::Admin;
use zn_sql::audit::BodyLimit;
use zn_sql::control::{Control, Migrator};
use zn_sql::ddl::AppRole;
use zn_sql::query::{TenantId, Value};
use zn_sql::secret;
use zn_sql::{Db, DbConfig, End, Ident, Item, Opening, Wave};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const ACME: TenantId = TenantId(1);
const BETA: TenantId = TenantId(2);

fn role(var: &str, default: &str) -> Result<AppRole> {
    let name = std::env::var(var).unwrap_or_else(|_| default.to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// A database with `sql-0005-secrets` applied, where the owner's tables are not granted to
/// `zn_app` by default (a deployment never sets default privileges); the owner serves as the
/// control role.
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new("secret", "SELECT 1").await?;
    let app = role("ZN_TEST_PG_APP", "zn_app")?;
    let owner = role("ZN_TEST_PG_OWNER", "znova")?;
    let admin = Admin::connect(t.owner_url()).await?;
    admin
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {0};\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM {0}",
            app.ident().as_str()
        ))
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for entry in secret::framework_migrations(&app, &owner)? {
        m.apply(&entry).await?;
    }
    common::audited(&m, &admin).await?;
    m.unlock().await?;
    Ok(t)
}

async fn pool(t: &TestDb) -> Result<Db> {
    let mut c = DbConfig::requests(t.app_url());
    c.readers = 1;
    c.scanners = 0;
    c.writers = 2;
    c.waits.per_tenant = 1;
    Ok(Db::connect(&c).await?)
}

fn v1() -> Version {
    Version::FIRST
}

/// A canary value drawn at run time, so no real secret is ever written anywhere.
fn canary() -> String {
    let mut bytes = [0_u8; 8];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::try_from((std::process::id() as usize + i * 37) % 26).unwrap_or(0) + b'a';
    }
    format!("canary-{}", String::from_utf8_lossy(&bytes))
}

fn secret(name: &str, origins: &[&str], uses: &[&str], value: &str) -> Result<NewSecret> {
    let origins: Vec<String> = origins.iter().map(|s| (*s).to_owned()).collect();
    let uses: Vec<String> = uses.iter().map(|s| (*s).to_owned()).collect();
    Ok(NewSecret::new(
        &Limits::DEFAULT,
        name,
        &origins,
        &uses,
        Plain::new(value.as_bytes().to_vec()),
    )?)
}

async fn ready(t: &TestDb) -> Result<(Keys, Control)> {
    let control = Control::connect(t.owner_url()).await?;
    let keys = Keys::check(MasterKey::random(v1())?, &control).await?;
    assert_eq!(keys.state(), "ready");
    Ok((keys, control))
}

/// The sealed rows of `names`, read in one transaction.
async fn fetch(db: &Db, tenant: TenantId, names: &[String]) -> Result<Vec<secret::Fetched>> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(secret::fetch(tenant, names)));
    let answers = db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await?;
    Ok(secret::fetched(answers.get(at))?)
}

#[tokio::test]
async fn set_list_and_delete_keep_their_budgets_and_never_show_the_value() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    let value = canary();
    let s = secret(
        "api",
        &["https://API.example.com", "https://b.example.com/"],
        &["zn.call", "contacts"],
        &value,
    )?;
    assert!(!format!("{s:?}").contains(&value), "{s:?}");
    // The first set makes the tenant's data key; later ones find it. Both cost the same: the
    // audit record is one statement more in the commit's round trip (docs/decisions.md 7.7).
    let (done, first) = measure(store::set(
        &db,
        master,
        ACME,
        &s,
        "ops on host",
        BodyLimit::DEFAULT,
    ))
    .await;
    done?;
    let (done, again) = measure(store::set(
        &db,
        master,
        ACME,
        &s,
        "ops on host",
        BodyLimit::DEFAULT,
    ))
    .await;
    done?;
    let budget = Budget {
        statements: 6,
        round_trips: 2,
    };
    budget.check("secret set, first", first)?;
    budget.check("secret set, again", again)?;
    store::set(
        &db,
        master,
        ACME,
        &secret("b-two", &["smtps://mail.example.com"], &["mail"], "x")?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    let (page, sent) = measure(store::list(&db, ACME, "", 10)).await;
    let page = page?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("secret list", sent)?;
    assert!(!page.more);
    let names: Vec<&str> = page.items.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["api", "b-two"]);
    assert_eq!(
        page.items[0].origins,
        ["https://api.example.com:443", "https://b.example.com:443"]
    );
    assert_eq!(page.items[0].uses, ["contacts", "zn.call"]);
    assert_eq!(page.items[0].set_by, "ops on host");
    assert!(!format!("{page:?}").contains(&value));
    // Keyset paging by name.
    let first_page = store::list(&db, ACME, "", 1).await?;
    assert!(first_page.more);
    assert_eq!(first_page.items.len(), 1);
    let next = store::list(&db, ACME, &first_page.items[0].name, 1).await?;
    assert_eq!(next.items[0].name, "b-two");
    assert!(!next.more);
    // A page outside its range is refused before anything is sent, never cut (rule 18).
    for limit in [0, secret::MAX_SECRETS_LIMIT + 1] {
        let (refused, sent) = measure(store::list(&db, ACME, "", limit)).await;
        let code = refused.err().map(|e| e.code());
        assert_eq!(code, Some("ZN-S390"), "limit {limit}");
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("secret list refused", sent)?;
    }
    let widest = store::list(&db, ACME, "", secret::MAX_SECRETS_LIMIT).await?;
    assert_eq!(widest.items.len(), 2);
    // The table never holds the plaintext.
    let rows = fetch(&db, ACME, &["api".to_owned()]).await?;
    assert_eq!(rows.len(), 1);
    assert!(
        !rows[0]
            .sealed
            .windows(value.len())
            .any(|w| w == value.as_bytes())
    );
    assert_eq!(
        store::open(master, ACME, &rows[0])?.expose(),
        value.as_bytes()
    );
    deleted_and_logged(&t, &db, &value).await
}

/// The first test's delete, with its budget, then one record per set and delete, in order, never
/// the value; the chain holds.
async fn deleted_and_logged(t: &TestDb, db: &Db, value: &str) -> Result {
    // Delete: one write with its record; a second delete finds nothing and writes none.
    let name = Name::new("api", &Limits::DEFAULT)?;
    let (done, sent) = measure(store::delete(db, ACME, &name, "ops", BodyLimit::DEFAULT)).await;
    done?;
    Budget {
        statements: 5,
        round_trips: 1,
    }
    .check("secret delete", sent)?;
    let gone = store::delete(db, ACME, &name, "ops", BodyLimit::DEFAULT)
        .await
        .err();
    assert_eq!(gone, Some(SecretError::NotFound { name: "api".into() }));
    assert!(!gone.is_some_and(|e| e.to_string().contains(value)));
    assert_eq!(store::list(db, ACME, "", 10).await?.items.len(), 1);
    let record = |kind: &str, via: &str, subject: &str| {
        vec![
            Some(Value::Text(kind.to_owned())),
            None,
            Some(Value::Text(via.to_owned())),
            Some(Value::Text(subject.to_owned())),
        ]
    };
    assert_eq!(
        common::records(db, ACME).await?,
        [
            record("secret.set", "cli:ops on host", "api"),
            record("secret.set", "cli:ops on host", "api"),
            record("secret.set", "cli:ops", "b-two"),
            record("secret.delete", "cli:ops", "api"),
        ]
    );
    common::verified(db, ACME, 4).await?;
    let admin = Admin::connect(t.owner_url()).await?;
    common::bodies_hold(&admin, "https://api.example.com:443", true).await?;
    common::bodies_hold(&admin, value, false).await?;
    Ok(())
}

#[tokio::test]
async fn tenants_are_apart_and_a_moved_value_never_opens() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    let o = ["https://api.example.com"];
    store::set(
        &db,
        master,
        ACME,
        &secret("api", &o, &["contacts"], "acme-value")?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    store::set(
        &db,
        master,
        BETA,
        &secret("api", &o, &["contacts"], "beta-value")?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    store::set(
        &db,
        master,
        BETA,
        &secret("other", &o, &["contacts"], "beta-other")?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    // Each tenant sees its own only.
    assert_eq!(store::list(&db, ACME, "", 10).await?.items.len(), 1);
    assert_eq!(store::list(&db, BETA, "", 10).await?.items.len(), 2);
    let acme = fetch(&db, ACME, &["api".to_owned(), "other".to_owned()]).await?;
    assert_eq!(acme.len(), 1, "another tenant's name is not found");
    assert_eq!(store::open(master, ACME, &acme[0])?.expose(), b"acme-value");
    let other = Name::new("other", &Limits::DEFAULT)?;
    assert_eq!(
        store::delete(&db, ACME, &other, "ops", BodyLimit::DEFAULT)
            .await
            .err(),
        Some(SecretError::NotFound {
            name: "other".into()
        })
    );
    // A database writer copies Acme's sealed value into Beta's row, and Beta's into another name.
    Admin::connect(t.owner_url())
        .await?
        .script(
            "UPDATE zn_secret SET sealed = (SELECT sealed FROM zn_secret WHERE tenant_id = 1 AND name = 'api') \
             WHERE tenant_id = 2 AND name = 'api';\
             UPDATE zn_secret SET sealed = (SELECT sealed FROM zn_secret WHERE tenant_id = 2 AND name = 'api') \
             WHERE tenant_id = 2 AND name = 'other'",
        )
        .await?;
    let beta = fetch(&db, BETA, &["api".to_owned(), "other".to_owned()]).await?;
    assert_eq!(beta.len(), 2);
    for row in &beta {
        assert_eq!(
            store::open(master, BETA, row).err(),
            Some(SecretError::Open {
                what: "sealed value"
            }),
            "{}",
            row.name
        );
    }
    // A row presented as another tenant's does not open either (the data key binds the tenant).
    assert!(store::open(master, BETA, &acme[0]).is_err());
    Ok(())
}

#[tokio::test]
async fn origins_or_uses_edited_in_sql_make_the_open_fail() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    for name in ["o", "u", "kept"] {
        store::set(
            &db,
            master,
            ACME,
            &secret(name, &["https://api.example.com"], &["contacts"], "value")?,
            "ops",
            BodyLimit::DEFAULT,
        )
        .await?;
    }
    Admin::connect(t.owner_url())
        .await?
        .script(
            "UPDATE zn_secret SET origins = '[\"https://api.example.com:443\", \"https://evil.example:443\"]' \
             WHERE name = 'o';\
             UPDATE zn_secret SET uses = '[\"billing\", \"contacts\"]' WHERE name = 'u'",
        )
        .await?;
    let rows = fetch(&db, ACME, &["o".into(), "u".into(), "kept".into()]).await?;
    let opened: Vec<(String, bool)> = rows
        .iter()
        .map(|r| (r.name.clone(), store::open(master, ACME, r).is_ok()))
        .collect();
    assert_eq!(
        opened,
        [
            ("kept".to_owned(), true),
            ("o".to_owned(), false),
            ("u".to_owned(), false)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_fetch_of_one_name_and_of_a_hundred_sends_the_same_count() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    let names: Vec<String> = (0..100).map(|i| format!("s{i:03}")).collect();
    for name in &names {
        store::set(
            &db,
            master,
            ACME,
            &secret(name, &["https://a.example"], &["zn.call"], name)?,
            "ops",
            BodyLimit::DEFAULT,
        )
        .await?;
    }
    let (one, sent_one) = measure(fetch(&db, ACME, &names[..1])).await;
    let (all, sent_all) = measure(fetch(&db, ACME, &names)).await;
    let budget = Budget {
        statements: 4,
        round_trips: 1,
    };
    budget.check("secret fetch, 1 name", sent_one)?;
    budget.check("secret fetch, 100 names", sent_all)?;
    assert_eq!(one?.len(), 1);
    let all = all?;
    assert_eq!(all.len(), 100);
    for row in &all {
        assert_eq!(
            store::open(master, ACME, row)?.expose(),
            row.name.as_bytes()
        );
    }
    Ok(())
}

#[tokio::test]
async fn two_first_starts_with_different_keys_keep_one_check_value() -> Result {
    let t = migrated().await?;
    let a = Control::connect(t.owner_url()).await?;
    let b = Control::connect(t.owner_url()).await?;
    let bytes_a = [0x11_u8; 32];
    let bytes_b = [0x22_u8; 32];
    let (ka, kb) = tokio::join!(
        Keys::check(MasterKey::from_bytes(bytes_a, v1())?, &a),
        Keys::check(MasterKey::from_bytes(bytes_b, v1())?, &b),
    );
    let mut states = [ka?.state(), kb?.state()];
    states.sort_unstable();
    assert_eq!(states, ["ready", "wrong"]);
    // One value is stored; restarting either key gives the same verdict as before.
    let winner = if Keys::check(MasterKey::from_bytes(bytes_a, v1())?, &a)
        .await?
        .state()
        == "ready"
    {
        bytes_a
    } else {
        bytes_b
    };
    let loser = if winner == bytes_a { bytes_b } else { bytes_a };
    let wrong = Keys::check(MasterKey::from_bytes(loser, v1())?, &a).await?;
    assert_eq!(
        wrong.master().err(),
        Some(SecretError::WrongKey { version: 1 })
    );
    assert_eq!(format!("{wrong:?}"), "Keys::Wrong(1)");
    let (_, stored) = a
        .secret_check(1, &MasterKey::from_bytes(winner, v1())?.check_value()?)
        .await?;
    MasterKey::from_bytes(winner, v1())?.verify_check(&stored)?;
    // Another version is refused until rotation exists: no second check row is left behind.
    let v2 = Version::new(2).ok_or("version")?;
    assert_eq!(
        Keys::check(MasterKey::from_bytes(loser, v2)?, &a)
            .await
            .err(),
        Some(SecretError::CheckVersion {
            stored: 1,
            given: 2
        })
    );
    assert_eq!(
        Keys::absent().master().err(),
        Some(SecretError::KeyFileUnset)
    );
    Ok(())
}

#[tokio::test]
async fn the_application_role_cannot_reach_the_check_table() -> Result {
    let t = migrated().await?;
    let owner = Control::connect(t.owner_url()).await?;
    let app = role("ZN_TEST_PG_APP", "zn_app")?;
    assert!(
        owner
            .role_outside_app_set(app.ident(), false)
            .await?
            .is_none()
    );
    let as_app = Control::connect(t.app_url()).await?;
    let refused = as_app
        .secret_check(1, b"x")
        .await
        .err()
        .map(|e| e.to_string());
    assert!(
        refused.as_deref().is_some_and(|e| e.contains("42501")),
        "{refused:?}"
    );
    Ok(())
}

// ── data keys append-only, verify-only key check | review 2026-12-18b ──

/// The SQLSTATE of `script` run on `url`, or `None` when it succeeds.
async fn sqlstate(url: &str, script: &str) -> Result<Option<String>> {
    Ok(Admin::connect(url)
        .await?
        .script(script)
        .await
        .err()
        .and_then(|e| e.sqlstate().map(str::to_owned)))
}

/// What the application role may do to `zn_tenant_key`, each statement on its own connection and
/// in a transaction rolled back, so nothing it does stays (no stray key row): `(update, delete,
/// truncate, insert, select)` as SQLSTATEs (`None`: allowed).
async fn key_rights(t: &TestDb) -> Result<[Option<String>; 5]> {
    let url = t.app_url();
    let run = |statement: &str| {
        format!("BEGIN; SELECT set_config('zn.tenant_id', '3', true); {statement}; ROLLBACK")
    };
    Ok([
        sqlstate(url, &run("UPDATE zn_tenant_key SET master_version = 9")).await?,
        sqlstate(url, &run("DELETE FROM zn_tenant_key")).await?,
        sqlstate(url, &run("TRUNCATE zn_tenant_key")).await?,
        sqlstate(
            url,
            &run(
                "INSERT INTO zn_tenant_key (tenant_id, version, wrapped, master_version) \
                 VALUES (3, 7, decode(repeat('ab', 61), 'hex'), 1)",
            ),
        )
        .await?,
        sqlstate(url, &run("SELECT count(*) FROM zn_tenant_key")).await?,
    ])
}

#[tokio::test]
async fn the_application_role_only_reads_and_adds_data_keys() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    let refused = Some("42501".to_owned());
    assert_eq!(
        key_rights(&t).await?,
        [refused.clone(), refused.clone(), refused, None, None],
        "UPDATE, DELETE and TRUNCATE refused, INSERT and SELECT kept"
    );
    // Set (an upsert of the value), list, fetch, open and delete all still work: the values table
    // keeps UPDATE and DELETE.
    let value = canary();
    for v in ["first", value.as_str()] {
        store::set(
            &db,
            master,
            ACME,
            &secret("api", &["https://api.example.com"], &["contacts"], v)?,
            "ops",
            BodyLimit::DEFAULT,
        )
        .await?;
    }
    let page = store::list(&db, ACME, "", 10).await?;
    assert_eq!(page.items.len(), 1);
    let rows = fetch(&db, ACME, &["api".to_owned()]).await?;
    let row = rows.first().ok_or("no row")?;
    assert_eq!(store::open(master, ACME, row)?.expose(), value.as_bytes());
    store::delete(
        &db,
        ACME,
        &Name::new("api", &Limits::DEFAULT)?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    assert_eq!(store::list(&db, ACME, "", 10).await?.items.len(), 0);
    Ok(())
}

#[tokio::test]
async fn the_upgrade_from_the_previous_release_keeps_the_secrets_and_runs_once() -> Result {
    // A release before `sql-0006`: only `sql-0005-secrets`, with data written under it.
    let t = TestDb::new("secret", "SELECT 1").await?;
    let app = role("ZN_TEST_PG_APP", "zn_app")?;
    let owner = role("ZN_TEST_PG_OWNER", "znova")?;
    let admin = Admin::connect(t.owner_url()).await?;
    admin
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {0};\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM {0}",
            app.ident().as_str()
        ))
        .await?;
    let lists = secret::framework_migrations(&app, &owner)?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(lists.first().ok_or("sql-0005")?).await?;
    // The audit log the set below writes its record to (its order in the ledger does not matter).
    common::audited(&m, &admin).await?;
    m.unlock().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    let value = canary();
    store::set(
        &db,
        master,
        ACME,
        &secret("api", &["https://api.example.com"], &["contacts"], &value)?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    let before = key_rights(&t).await?;
    assert_eq!(
        (before[0].as_deref(), before[1].as_deref()),
        (None, None),
        "the previous release let zn_app update and delete keys"
    );

    // The current release: what is not in the ledger, as the runner applies it; twice.
    let mut runs = Vec::new();
    for _ in 0..2 {
        m.lock().await?;
        let applied = m.applied().await?;
        let mut ran = Vec::new();
        for entry in lists.iter().filter(|e| !applied.iter().any(|a| a == e.id)) {
            m.apply(entry).await?;
            ran.push(entry.id);
        }
        m.unlock().await?;
        runs.push(ran);
    }
    assert_eq!(
        runs,
        [
            vec![
                secret::KEYS_APPEND_ONLY_MIGRATION,
                secret::CHECK_APPEND_ONLY_MIGRATION
            ],
            Vec::<&str>::new()
        ],
        "the second run changes nothing"
    );
    let refused = Some("42501".to_owned());
    assert_eq!(
        key_rights(&t).await?,
        [refused.clone(), refused.clone(), refused, None, None]
    );
    // The secret written before the upgrade still opens, and a new one can be set.
    let rows = fetch(&db, ACME, &["api".to_owned()]).await?;
    let row = rows.first().ok_or("no row")?;
    assert_eq!(store::open(master, ACME, row)?.expose(), value.as_bytes());
    store::set(
        &db,
        master,
        BETA,
        &secret("other", &["https://api.example.com"], &["contacts"], "v")?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn verify_only_never_stores_the_check_and_judges_like_the_start() -> Result {
    let t = migrated().await?;
    let control = Control::connect(t.owner_url()).await?;
    let laptop = [0x33_u8; 32];
    let deployment = [0x44_u8; 32];
    // No check stored: refused with its code, and still none stored afterwards.
    assert_eq!(
        Keys::verify(MasterKey::from_bytes(laptop, v1())?, &control)
            .await
            .err(),
        Some(SecretError::NoCheck { version: 1 })
    );
    assert_eq!(control.stored_secret_check().await?, None);
    let no_file = Keys::start_verified(&zn_secret::Settings::default(), &control).await?;
    assert_eq!(no_file.state(), "absent");
    // The start stores the deployment's check; verify then accepts that key only.
    let started = Keys::check(MasterKey::from_bytes(deployment, v1())?, &control).await?;
    assert_eq!(started.state(), "ready");
    let stored = control.stored_secret_check().await?;
    let ready = Keys::verify(MasterKey::from_bytes(deployment, v1())?, &control).await?;
    assert_eq!(ready.state(), "ready");
    let wrong = Keys::verify(MasterKey::from_bytes(laptop, v1())?, &control).await?;
    assert_eq!(
        wrong.master().err(),
        Some(SecretError::WrongKey { version: 1 })
    );
    let v2 = Version::new(2).ok_or("version")?;
    assert_eq!(
        Keys::verify(MasterKey::from_bytes(deployment, v2)?, &control)
            .await
            .err(),
        Some(SecretError::CheckVersion {
            stored: 1,
            given: 2
        })
    );
    assert_eq!(
        control.stored_secret_check().await?,
        stored,
        "verifying changed nothing"
    );
    // The control connection of the application role cannot read the check either.
    let as_app = Control::connect(t.app_url()).await?;
    let refused = as_app.stored_secret_check().await.err();
    assert_eq!(refused.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

// ── The audit records of set and delete | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

#[tokio::test]
async fn a_refused_record_stores_and_deletes_nothing() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let (keys, _control) = ready(&t).await?;
    let master = keys.master()?;
    // A record over ZN_AUDIT_BODY_BYTES is refused before anything is sent.
    let uses: Vec<String> = (0..40)
        .map(|i| format!("module_{i:02}.a_long_use_name"))
        .collect();
    let uses: Vec<&str> = uses.iter().map(String::as_str).collect();
    let wide = secret("wide", &["https://a.example"], &uses, "value")?;
    let smallest = BodyLimit::new(BodyLimit::MIN)?;
    let (refused, sent) = measure(store::set(&db, master, ACME, &wide, "ops", smallest)).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-A563"));
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("secret set refused by its record", sent)?;
    // The same secret fits the default.
    store::set(&db, master, ACME, &wide, "ops", BodyLimit::DEFAULT).await?;
    // A tenant without its audit head (made by the install run) is refused, and nothing stays:
    // no secret, no data key.
    let headless = TenantId(common::TENANTS + 1);
    let canary = "canary-7c41-value";
    let s = secret("api", &["https://a.example"], &["zn.call"], canary)?;
    let refused = store::set(&db, master, headless, &s, "ops", BodyLimit::DEFAULT).await;
    // The refusal's text and Debug, what a log line carries, never hold the value (rule 19).
    let shown = refused.as_ref().err().map(|e| format!("{e} {e:?}"));
    assert!(
        shown.as_ref().is_some_and(|s| !s.contains(canary)),
        "{shown:?}"
    );
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-A561"));
    let listed = store::list(&db, headless, "", 10).await?;
    assert_eq!(listed.items.first().map(|i| i.name.as_str()), None);
    let keys_left = db
        .select(&zn_sql::query::Select {
            tenant: headless,
            from: zn_sql::query::TableRef {
                table: Ident::new("zn_tenant_key")?,
                alias: Ident::new("k")?,
            },
            columns: vec![zn_sql::query::Col {
                alias: Ident::new("k")?,
                column: Ident::new("version")?,
            }],
            filter: zn_sql::query::Cond::True,
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    assert_eq!(keys_left.first(), None, "no data key without its secret");
    // A delete refused by its record keeps the secret.
    let name = Name::new("wide", &Limits::DEFAULT)?;
    let refused = store::delete(&db, ACME, &name, " ", BodyLimit::DEFAULT).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-A562"));
    assert_eq!(store::list(&db, ACME, "", 10).await?.items.len(), 1);
    common::verified(&db, ACME, 1).await?;
    Ok(())
}
