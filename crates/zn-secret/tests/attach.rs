//! Stored secrets attached to calls (docs/decisions.md 7.6 "Opening", slice 2) against Postgres 18,
//! as `zn_app` under FORCE row-level security: the fetch rides in a claim's first wave for exactly
//! one statement more and no round trip more, the same for 1 name and 100; a fetched secret opens
//! through egress's `Secret` trait for a use it lists and never for another, a use widened in SQL
//! never opens, and egress refuses an origin outside the secret's before anything is sent; two first
//! sets for a new tenant, and a set that loses the first-key race, keep one data key.
#![allow(clippy::unwrap_used)]

mod common;

use std::error::Error;
use std::sync::Arc;

use zn_egress::{
    Caller, Destination, Egress, HeaderValue, Operator, Refused, Request, Secret, Tenant,
};
use zn_secret::attach::{self, Batch};
use zn_secret::cipher::Plain;
use zn_secret::keys::new_data_key;
use zn_secret::store::{self, Keys};
use zn_secret::{Limits, MasterKey, NewSecret, Version, Wrapper};
use zn_sql::admin::Admin;
use zn_sql::audit::BodyLimit;
use zn_sql::control::{Control, Migrator};
use zn_sql::ddl::AppRole;
use zn_sql::query::{Col, Cond, Select, TableRef, TenantId};
use zn_sql::secret;
use zn_sql::{Db, DbConfig, End, Ident, Item, Opening, Wave};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const ACME: TenantId = TenantId(1);

fn role(var: &str, default: &str) -> Result<AppRole> {
    let name = std::env::var(var).unwrap_or_else(|_| default.to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// A database with `sql-0005-secrets` applied (as in `tests/store.rs`).
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new("secret_attach", "SELECT 1").await?;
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
    c.writers = 3;
    c.waits.per_tenant = 2;
    Ok(Db::connect(&c).await?)
}

async fn ready(t: &TestDb) -> Result<Keys> {
    let control = Control::connect(t.owner_url()).await?;
    let keys = Keys::check(MasterKey::random(Version::FIRST)?, &control).await?;
    assert_eq!(keys.state(), "ready");
    Ok(keys)
}

/// A canary value drawn at run time.
fn canary() -> String {
    format!("canary-attach-{}", std::process::id())
}

fn secret(name: &str, uses: &[&str], value: &str) -> Result<NewSecret> {
    Ok(NewSecret::new(
        &Limits::DEFAULT,
        name,
        &["https://api.example.com".to_owned()],
        &uses.iter().map(|u| (*u).to_owned()).collect::<Vec<_>>(),
        Plain::new(value.as_bytes().to_vec()),
    )?)
}

/// A stand-in for a call job's own claim select: a compiled query-model select, tenant-filtered by
/// the renderer, as the claim's units select is.
fn claim_select(tenant: TenantId) -> Result<Item> {
    Ok(Item::Select(Select {
        tenant,
        from: TableRef {
            table: Ident::new("zn_secret")?,
            alias: Ident::new("u")?,
        },
        columns: vec![Col {
            alias: Ident::new("u")?,
            column: Ident::new("name")?,
        }],
        filter: Cond::True,
        order: Vec::new(),
        limit: Some(100),
        offset: None,
    }))
}

/// The claim transaction: its first wave (the claim select, plus the secrets' fetch when `names`
/// is given) opens it, then it commits. What a sealed fetch answered, as a [`Batch`].
async fn claim(db: &Db, keys: &Keys, tenant: TenantId, names: Option<&[String]>) -> Result<Batch> {
    let mut wave = Wave::new();
    wave.push(claim_select(tenant)?);
    let at = names.map(|n| wave.push(Item::Fixed(attach::fetch(tenant, n))));
    let (tx, answers) = db.open(tenant, Opening::default(), wave).await?;
    let batch = match at {
        Some(at) => Batch::read(keys, tenant, answers.get(at))?,
        None => Batch::of(keys, tenant, Vec::new()),
    };
    tx.finish(Wave::new(), End::Commit).await?;
    Ok(batch)
}

#[tokio::test]
async fn the_fetch_rides_in_the_claims_first_wave_for_one_statement_more() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let keys = ready(&t).await?;
    let names: Vec<String> = (0..100).map(|i| format!("s{i:03}")).collect();
    for name in &names {
        store::set(
            &db,
            keys.master()?,
            ACME,
            &secret(name, &["zn.call"], name)?,
            "ops",
            BodyLimit::DEFAULT,
        )
        .await?;
    }
    let (alone, sent_alone) = measure(claim(&db, &keys, ACME, None)).await;
    let (one, sent_one) = measure(claim(&db, &keys, ACME, Some(&names[..1]))).await;
    let (all, sent_all) = measure(claim(&db, &keys, ACME, Some(&names))).await;
    assert!(alone?.is_empty());
    assert_eq!(one?.len(), 1);
    let all = all?;
    assert_eq!(all.len(), 100);
    // The claim alone: BEGIN with the tenant and its select, then COMMIT.
    Budget {
        statements: 4,
        round_trips: 2,
    }
    .check("claim without secrets", sent_alone)?;
    // The fetch is one statement in the same round trip, for 1 name and for 100.
    let with = Budget {
        statements: 5,
        round_trips: 2,
    };
    with.check("claim with the fetch of 1 name", sent_one)?;
    with.check("claim with the fetch of 100 names", sent_all)?;
    // Every fetched secret opens for its use, through egress's trait.
    for name in &names {
        let opened = all.attach(name, "zn.call")?.open();
        assert!(opened.is_ok_and(|o| o.len() == name.len()), "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn a_fetched_secret_opens_only_for_a_listed_use_and_its_own_origins() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let keys = ready(&t).await?;
    let value = canary();
    store::set(
        &db,
        keys.master()?,
        ACME,
        &secret("api", &["zn.call"], &value)?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    store::set(
        &db,
        keys.master()?,
        ACME,
        &secret("widened", &["zn.call"], &value)?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    // A database writer adds a use without the key.
    Admin::connect(t.owner_url())
        .await?
        .script("UPDATE zn_secret SET uses = '[\"billing\", \"zn.call\"]' WHERE name = 'widened'")
        .await?;
    let names = ["api".to_owned(), "widened".to_owned(), "absent".to_owned()];
    let batch = claim(&db, &keys, ACME, Some(&names)).await?;
    assert_eq!(batch.len(), 2, "an absent name is simply not fetched");
    let api = batch.attach("api", "zn.call")?;
    assert!(api.allows("https://api.example.com:443"));
    assert!(!api.allows("https://api.example.com"), "canonical only");
    assert!(!api.allows("http://api.example.com:443"));
    assert!(!api.allows("https://evil.example:443"));
    let opened = api.open().map_err(|r| format!("{r:?}"))?;
    assert_eq!(opened.len(), value.len());
    // Another use is refused before the key is touched; a widened use passes the list and still
    // does not open (the seal binds the uses).
    assert_eq!(
        batch.attach("api", "billing")?.open().err(),
        Some(Refused::Use)
    );
    assert_eq!(
        batch.attach("widened", "billing")?.open().err(),
        Some(Refused::Sealed("ZN-G848"))
    );
    assert_eq!(
        batch.attach("absent", "zn.call").err().map(|e| e.code()),
        Some("ZN-G859")
    );
    // Without a usable key nothing opens.
    let none = Batch::read(&Keys::absent(), ACME, None).err();
    assert_eq!(none.map(|e| e.code()), Some("ZN-G861"));
    let rows = claim(&db, &Keys::absent(), ACME, Some(&names[..1])).await?;
    assert_eq!(
        rows.attach("api", "zn.call")?.open().err(),
        Some(Refused::Key("ZN-G840"))
    );
    // No value in any Debug.
    let debug = format!("{batch:?} {api:?} {opened:?}");
    assert!(!debug.contains(&value), "{debug}");
    assert!(debug.contains("api"), "{debug}");
    Ok(())
}

#[tokio::test]
async fn egress_refuses_an_origin_outside_the_fetched_secret_before_sending() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let keys = ready(&t).await?;
    let value = canary();
    store::set(
        &db,
        keys.master()?,
        ACME,
        &secret("api", &["zn.call"], &value)?,
        "ops",
        BodyLimit::DEFAULT,
    )
    .await?;
    let batch = claim(&db, &keys, ACME, Some(&["api".to_owned()])).await?;
    let attached: Arc<dyn Secret> = batch.attach("api", "zn.call")?;
    let egress = Egress::new()?;
    // Port 9 (discard) on loopback: the refusal comes before any connection is tried.
    let origin = "http://127.0.0.1:9";
    let e = egress
        .send(
            Request::get(
                format!("{origin}/hook"),
                Destination::Operator(Operator::new(origin)?),
                Caller::Tenant(Tenant(ACME.0)),
            )
            .header(
                "Authorization",
                HeaderValue::secret(attached, "Bearer {{secret}}")?,
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "ZN-G870");
    assert!(!e.to_string().contains(&value), "{e}");
    assert!(!format!("{e:?}").contains(&value), "{e:?}");
    let stats = egress.stats().secrets;
    assert_eq!((stats.opened, stats.off_origin), (0, 1));
    Ok(())
}

#[tokio::test]
async fn two_first_sets_for_a_new_tenant_keep_one_data_key() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let keys = ready(&t).await?;
    let master = keys.master()?;
    for tenant in (10..20).map(TenantId) {
        let a = secret("a", &["zn.call"], "value-a")?;
        let b = secret("b", &["zn.call"], "value-b")?;
        let (ra, rb) = tokio::join!(
            store::set(&db, master, tenant, &a, "ops", BodyLimit::DEFAULT),
            store::set(&db, master, tenant, &b, "ops", BodyLimit::DEFAULT),
        );
        ra?;
        rb?;
        let batch = claim(&db, &keys, tenant, Some(&["a".to_owned(), "b".to_owned()])).await?;
        assert_eq!(batch.len(), 2);
        for (name, value) in [("a", "value-a"), ("b", "value-b")] {
            let opened = batch.attach(name, "zn.call")?.open();
            assert!(opened.is_ok_and(|o| o.len() == value.len()), "{name}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_set_that_loses_the_first_key_race_asks_once_more() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let keys = ready(&t).await?;
    let master = keys.master()?;
    let tenant = TenantId(30);
    // Another set's first key, inserted and not yet committed.
    let other = new_data_key(master, tenant.0, Version::FIRST)?;
    let mut wave = Wave::new();
    wave.push(Item::Fixed(secret::ensure_key(
        tenant,
        &other.wrapped,
        i64::from(master.version().get()),
    )));
    let (blocker, _) = db.open(tenant, Opening::default(), wave).await?;
    let s = secret("api", &["zn.call"], "value")?;
    let racing = {
        let db = db.clone();
        let keys = keys.clone();
        tokio::spawn(async move {
            let (done, sent) = measure(store::set(
                &db,
                keys.master()?,
                tenant,
                &s,
                "ops",
                BodyLimit::DEFAULT,
            ))
            .await;
            done?;
            Ok::<_, Box<dyn Error + Send + Sync>>(sent)
        })
    };
    // Wait until the racing insert waits on the uncommitted key (a condition, not a time).
    Admin::connect(t.owner_url())
        .await?
        .script(
            "DO $$ BEGIN FOR i IN 1..60000 LOOP \
               PERFORM pg_stat_clear_snapshot(); \
               EXIT WHEN EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                 WHERE NOT l.granted AND l.locktype = 'transactionid' \
                 AND a.datname = current_database()); \
               IF i = 60000 THEN RAISE EXCEPTION 'the racing set never waited'; END IF; \
               PERFORM pg_sleep(0.001); END LOOP; END $$",
        )
        .await?;
    blocker.finish(Wave::new(), End::Commit).await?;
    let sent = racing.await?.map_err(|e| e.to_string())?;
    // Its ensure statement saw neither row (its snapshot predates the commit), so it asked once
    // more in the same transaction: one statement and one round trip more than a set's 6 in 2.
    Budget {
        statements: 7,
        round_trips: 3,
    }
    .check("secret set after a lost first-key race", sent)?;
    // The other set's key won and sealed the value.
    let batch = claim(&db, &keys, tenant, Some(&["api".to_owned()])).await?;
    assert!(
        batch
            .attach("api", "zn.call")?
            .open()
            .is_ok_and(|o| o.len() == 5)
    );
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(secret::fetch(tenant, &["api".to_owned()])));
    let answers = db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await?;
    let rows = secret::fetched(answers.get(at))?;
    assert_eq!(rows[0].key.wrapped, other.wrapped);
    Ok(())
}

/// Records the origin egress asks about, and allows none.
struct Recorder(std::sync::Mutex<Vec<String>>);

impl Secret for Recorder {
    fn name(&self) -> &'static str {
        "probe"
    }

    fn allows(&self, origin: &str) -> bool {
        self.0.lock().unwrap().push(origin.to_owned());
        false
    }

    fn open(&self) -> std::result::Result<zn_egress::Opened, Refused> {
        Err(Refused::Use)
    }
}

#[tokio::test]
async fn egress_and_the_store_spell_an_origin_the_same_way() -> Result {
    let egress = Egress::new()?;
    for given in [
        "https://API.Example.COM",
        "HTTPS://api.example.com/",
        "https://api.example.com.:8443",
        "https://api.example.com:443",
        "https://192.0.2.10",
        "https://[2001:DB8::0:1]:444",
        "https://[2001:db8::1]",
        "https://xn--bcher-kva.example",
    ] {
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let secret: Arc<dyn Secret> = recorder.clone();
        let e = egress
            .send(
                Request::get(given, Destination::Public, Caller::Tenant(Tenant(1)))
                    .header("Authorization", HeaderValue::secret(secret, "{{secret}}")?),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "ZN-G870", "{given}");
        let asked = recorder.0.lock().unwrap().clone();
        let stored = zn_secret::Origin::parse(given)?;
        assert_eq!(asked, [stored.as_str()], "{given}");
    }
    Ok(())
}
