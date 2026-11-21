//! The first `TestDb` of a process removes what crashed runs left behind. Its own binary, so the
//! leftovers exist before this process's one sweep.

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::{Ident, block_on};
use zn_testkit::TestDb;

#[test]
fn first_test_db_sweeps_stale_databases() -> Result<(), Box<dyn Error>> {
    block_on(async {
        let port = std::env::var("ZN_TEST_PG_PORT").unwrap_or_else(|_| "54318".into());
        let host = std::env::var("ZN_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let owner = std::env::var("ZN_TEST_PG_OWNER").unwrap_or_else(|_| "znova".into());
        let admin = Admin::connect(&format!(
            "host={host} port={port} user={owner} dbname=postgres"
        ))
        .await?;
        // A pid above the kernel's maximum is never alive.
        let dead_clone = Ident::new("zn_t_sweep_4294967295_0")?;
        let unfinished = Ident::new("zn_t_sweep_tpl_00000000deadbeef")?;
        let old = Ident::new("zn_t_sweep_tpl_00000000feedface")?;
        let fresh = Ident::new("zn_t_sweep_tpl_00000000cafebabe")?;
        let live_clone = Ident::new(&format!("zn_t_sweep_{}_999", std::process::id()))?;
        // A dead process's clone that someone is still connected to: never forced away.
        let in_use = Ident::new("zn_t_sweep_4294967294_0")?;
        for db in [&dead_clone, &unfinished, &old, &fresh, &live_clone, &in_use] {
            admin.drop_database(db).await?;
            admin.create_database(db, None).await?;
        }
        admin.stamp(&old, 1).await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        admin.stamp(&fresh, now).await?;
        let session = Admin::connect(&format!(
            "host={host} port={port} user={owner} dbname={}",
            in_use.as_str()
        ))
        .await?;

        let t = TestDb::new("sweep", "SELECT 1").await?;

        assert!(!admin.database_exists(&dead_clone).await?);
        assert!(!admin.database_exists(&unfinished).await?);
        assert!(!admin.database_exists(&old).await?);
        assert!(admin.database_exists(&fresh).await?);
        assert!(admin.database_exists(&live_clone).await?);
        assert!(admin.database_exists(&in_use).await?);
        assert_eq!(admin.stamped(&fresh).await?, Some(now));
        drop(session);
        for db in [&fresh, &live_clone, &in_use] {
            admin.drop_database(db).await?;
        }
        drop(t);
        Ok::<(), Box<dyn Error>>(())
    })?
}
