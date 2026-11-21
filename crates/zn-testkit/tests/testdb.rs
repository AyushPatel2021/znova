//! `TestDb` against the real server: clone, roles, drop, setup failures.

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::query::{Col, Cond, Select, TableRef, TenantId, Value};
use zn_sql::{Ident, block_on};
use zn_testkit::{TestDb, TestkitError};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const SETUP: &str = "CREATE TABLE kit_note (tenant_id bigint NOT NULL, id bigint NOT NULL, body text, \
                     PRIMARY KEY (tenant_id, id));\
                     INSERT INTO kit_note VALUES (1, 1, 'one'), (2, 2, 'two');";

fn maintenance() -> String {
    let port = std::env::var("ZN_TEST_PG_PORT").unwrap_or_else(|_| "54318".into());
    let host = std::env::var("ZN_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let owner = std::env::var("ZN_TEST_PG_OWNER").unwrap_or_else(|_| "znova".into());
    format!("host={host} port={port} user={owner} dbname=postgres")
}

fn notes(tenant: i64) -> Result<Select> {
    let id = |s: &str| Ident::new(s);
    Ok(Select {
        tenant: TenantId(tenant),
        from: TableRef {
            table: id("kit_note")?,
            alias: id("n")?,
        },
        columns: vec![Col {
            alias: id("n")?,
            column: id("body")?,
        }],
        filter: Cond::True,
        order: vec![],
        limit: None,
        offset: None,
    })
}

#[test]
fn clone_serves_the_app_role_and_drops_with_the_guard() -> Result {
    block_on(async {
        let t = TestDb::new("kit", SETUP).await?;
        let name = Ident::new(t.name())?;
        assert!(t.name().starts_with("zn_t_kit_"));
        assert!(t.app_url().contains("user=zn_app") && t.app_url().contains(t.name()));
        assert!(t.owner_url().contains(t.name()));
        // No RLS on this table: the compiled tenant predicate alone filters.
        let rows = t.db().select(&notes(2)?).await?;
        assert_eq!(rows, vec![vec![Some(Value::Text("two".into()))]]);
        // The app role cannot change the schema; the owner can.
        let app = Admin::connect(t.app_url()).await?;
        let denied = app.script("CREATE TABLE kit_x (a int)").await;
        assert_eq!(
            denied.err().and_then(|e| e.sqlstate().map(str::to_owned)),
            Some("42501".into())
        );
        Admin::connect(t.owner_url())
            .await?
            .script("CREATE TABLE kit_x (a int)")
            .await?;
        // Tables the owner creates later are granted too.
        app.script("INSERT INTO kit_x VALUES (1)").await?;
        drop(app);
        let admin = Admin::connect(&maintenance()).await?;
        assert!(admin.database_exists(&name).await?);
        drop(t);
        assert!(!admin.database_exists(&name).await?);
        Ok::<(), Box<dyn Error>>(())
    })?
}

#[test]
fn clones_are_independent() -> Result {
    block_on(async {
        let a = TestDb::new("kit", SETUP).await?;
        let b = TestDb::new("kit", SETUP).await?;
        assert_ne!(a.name(), b.name());
        Admin::connect(a.owner_url())
            .await?
            .script("DELETE FROM kit_note")
            .await?;
        assert_eq!(a.db().select(&notes(1)?).await?.len(), 0);
        assert_eq!(b.db().select(&notes(1)?).await?.len(), 1);
        Ok::<(), Box<dyn Error>>(())
    })?
}

#[test]
fn a_failing_setup_reports_and_leaves_no_template() -> Result {
    block_on(async {
        let bad = "CREATE TABLE kit_ok (a int); SELECT no_such_function();";
        let err = TestDb::new("kitbad", bad).await.err();
        assert!(matches!(err, Some(TestkitError::Setup(_))), "{err:?}");
        let admin = Admin::connect(&maintenance()).await?;
        assert_eq!(admin.databases("zn_t_kitbad_").await?.len(), 0);
        Ok::<(), Box<dyn Error>>(())
    })?
}

#[test]
fn the_database_is_dropped_when_a_test_panics() -> Result {
    let name = std::sync::Mutex::new(String::new());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        block_on(async {
            let Ok(t) = TestDb::new("kit", SETUP).await else {
                return;
            };
            if let Ok(mut n) = name.lock() {
                t.name().clone_into(&mut n);
            }
            panic!("a failing test");
        })
    }));
    assert!(outcome.is_err(), "the test body must have panicked");
    let name = name.into_inner().map_err(|e| e.to_string())?;
    assert!(name.starts_with("zn_t_kit_"), "{name:?}");
    block_on(async {
        let admin = Admin::connect(&maintenance()).await?;
        assert!(!admin.database_exists(&Ident::new(&name)?).await?);
        Ok::<(), Box<dyn Error>>(())
    })?
}

#[test]
fn bad_prefixes_are_refused() -> Result {
    block_on(async {
        let err = TestDb::new("Bad", SETUP).await.err();
        assert!(matches!(err, Some(TestkitError::InvalidPrefix(_))));
        Ok::<(), Box<dyn Error>>(())
    })?
}
