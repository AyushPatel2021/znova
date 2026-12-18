//! A start with nothing to do, measured (docs/decisions.md section 5 "Tenants already up to date"):
//! [`zn_install::Executor::run`] over many tenants that already have the target, as the server's
//! start and `zn migrate` run it.
//!
//! ```text
//! cargo run -p zn-install --release --example start_tenants -j 2 -- setup 1000
//! cargo run -p zn-install --release --example start_tenants -j 2 -- run
//! cargo run -p zn-install --release --example start_tenants -j 2 -- forget
//! cargo run -p zn-install --release --example start_tenants -j 2 -- drop
//! ```
//!
//! `setup <tenants>` creates the database (`ZN_BENCH_DB`, `scratch_start` by default) on the dev
//! Postgres (`ZN_TEST_PG_*`, as zn-testkit), installs the executor's test fixture and moves tenants 1
//! to `<tenants>` to it. `run` runs the same target again for those tenants (`ZN_BENCH_TENANTS`,
//! 1,000 by default) and reports its wall time, the statements and round trips it sent, the
//! process's threads before the run and at most during it (sampled every 2 ms), and its peak memory
//! (`VmHWM`). `forget` deletes every tenant's finished target, so the next `run` moves them all
//! again (the walk a start made before tenants were skipped). Run each measurement in its own
//! process. `drop` removes the database.
#![allow(clippy::print_stdout, reason = "a benchmark reports on stdout")]

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{ModulePath, Result, Shop, app_role};
use zn_install::{Executor, Options};
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::query::TenantId;
use zn_sql::{Db, DbConfig, Ident};

struct Server {
    host: String,
    port: String,
    owner: String,
    app: String,
    db: String,
}

impl Server {
    fn from_env() -> Self {
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
        Self {
            host: var("ZN_TEST_PG_HOST", "127.0.0.1"),
            port: var("ZN_TEST_PG_PORT", "54318"),
            owner: var("ZN_TEST_PG_OWNER", "znova"),
            app: var("ZN_TEST_PG_APP", "zn_app"),
            db: var("ZN_BENCH_DB", "scratch_start"),
        }
    }

    fn url(&self, user: &str, db: &str) -> String {
        format!(
            "host={} port={} user={user} dbname={db}",
            self.host, self.port
        )
    }

    async fn executor(&self) -> Result<Executor> {
        let db = Db::connect(&DbConfig::install(self.url(&self.app, &self.db))).await?;
        Ok(Executor::new(
            self.url(&self.owner, &self.db),
            app_role()?,
            db,
        ))
    }
}

fn tenants(n: u64) -> Result<Vec<TenantId>> {
    (1..=n).map(|t| Ok(TenantId(i64::try_from(t)?))).collect()
}

async fn setup(server: &Server, n: u64) -> Result {
    let admin = Admin::connect(&server.url(&server.owner, "postgres")).await?;
    let name = Ident::new(&server.db)?;
    if !admin.database_exists(&name).await? {
        admin.create_database(&name, None).await?;
    }
    let m = Migrator::connect(&server.url(&server.owner, &server.db), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let applied = m.applied().await?;
    let mut migrations = zn_install::framework_migrations(&app_role()?)?;
    // The queue and the listings, the held tenants' one included (every run reads it).
    migrations.extend(common::listings()?);
    for migration in migrations
        .iter()
        .filter(|f| !applied.iter().any(|a| a == f.id))
    {
        m.apply(migration).await?;
    }
    m.unlock().await?;
    let path = ModulePath::new()?;
    let started = Instant::now();
    server
        .executor()
        .await?
        .run(&path.shop(Shop::V1)?, &tenants(n)?, &Options::default())
        .await?;
    println!(
        "setup: {n} tenants in {} ({} ms)",
        server.db,
        started.elapsed().as_millis()
    );
    Ok(())
}

fn status(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or(0)
}

async fn run(server: &Server, n: u64) -> Result {
    let executor = server.executor().await?;
    let path = ModulePath::new()?;
    let modules = path.shop(Shop::V1)?;
    let tenants = tenants(n)?;
    let threads_before = status("Threads:");
    let (stop, peak) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let sampler = {
        let (stop, peak) = (stop.clone(), peak.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                peak.fetch_max(status("Threads:"), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    let started = Instant::now();
    let (outcome, counts) = zn_testkit::measure(Box::pin(executor.run(
        &modules,
        &tenants,
        &Options::default(),
    )))
    .await;
    let wall = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    sampler.await?;
    let outcome = outcome?;
    println!(
        "tenants={n} wall_ms={} synced={} statements={} round_trips={} threads_before={} \
         threads_peak={} peak_rss_kib={}",
        wall.as_millis(),
        outcome.tenants.len(),
        counts.statements,
        counts.round_trips,
        threads_before,
        peak.load(Ordering::Relaxed),
        status("VmHWM:"),
    );
    Ok(())
}

async fn forget(server: &Server, n: u64) -> Result {
    let m = Migrator::connect(&server.url(&server.owner, &server.db), 2000).await?;
    m.forget_synced(&tenants(n)?).await?;
    println!("forgot the finished targets of {n} tenants");
    Ok(())
}

async fn drop_database(server: &Server) -> Result {
    let admin = Admin::connect(&server.url(&server.owner, "postgres")).await?;
    let name = Ident::new(&server.db)?;
    if admin.database_exists(&name).await? {
        admin.drop_database(&name).await?;
    }
    println!("dropped {}", server.db);
    Ok(())
}

fn bench_tenants() -> u64 {
    std::env::var("ZN_BENCH_TENANTS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1_000)
}

#[tokio::main]
async fn main() -> Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let server = Server::from_env();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["setup", n] => setup(&server, n.parse()?).await,
        ["run"] => run(&server, bench_tenants()).await,
        ["forget"] => forget(&server, bench_tenants()).await,
        ["drop"] => drop_database(&server).await,
        _ => Err("usage: setup <tenants> | run | forget | drop".into()),
    }
}
