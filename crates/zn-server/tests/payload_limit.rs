//! `ZN_JOBS_PAYLOAD_BYTES` is applied at a server's start (docs/decisions.md 2.3 "Size bounds", #472).
//! The limit is one value per process and every start sets it, so this test has a binary of its own:
//! beside other servers, one started with the default would put it back.

mod common;

use common::Result;
use common::serve::{config, database, free_port, scratch, until, zn_migrate};

/// After a start at 2 KiB a payload of one byte more is refused, with or without a worker.
#[test]
fn a_start_applies_the_job_payload_limit() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[("ZN_JOBS_PAYLOAD_BYTES", "2048")])?;
        zn_migrate(&db, &config).await?;
        let client = async {
            until(port, "/health/ready", 200).await?;
            // Refused before any statement, so any tenant's transaction serves.
            let tx = db.db().begin(zn_sql::query::TenantId(1)).await?;
            let job = zn_jobs::NewJob::new(
                "sales:expire",
                serde_json::json!("x".repeat(2047)),
                zn_jobs::RunAs::Role("sales:manager".into()),
            );
            let refused = zn_jobs::enqueue(&tx, &job).await.map_err(|e| e.code());
            tx.rollback().await?;
            assert_eq!(refused, Err("ZN-J712"));
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                Err(format!("the server stopped: {served:?}").into())
            }
            done = client => done,
        }
    })?
}
