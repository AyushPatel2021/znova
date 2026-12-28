//! Recompute page sizes, measured (docs/decisions.md section 5 "Recompute pages"): the stored
//! `shop:item.total` of the executor's test fixture recomputed over many rows of one tenant, through
//! [`zn_install::Executor::run`] exactly as an upgrade runs it, on the install pool's bounds.
//!
//! ```text
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- setup 1000000
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- reset change
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- run 500 change 2
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- reset same
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- run 500 same 2
//! cargo run -p zn-install --release --example recompute_pages -j 2 -- drop
//! ```
//!
//! `setup <rows>` creates the database (`ZN_BENCH_DB`, `scratch_recompute` by default) on the dev
//! Postgres (`ZN_TEST_PG_*`, as zn-testkit), installs the fixture and inserts the rows. `reset
//! <mode>` prepares a run: `change` clears the stored totals, so the run writes every row; `same`
//! leaves them, so the run reads and computes every row and writes none; both vacuum. `run <page>
//! <mode> [writers]` then recomputes every row once with `<page>` rows per page (`ZN_BENCH_ROWS`
//! names how many rows `setup` inserted, 1,000,000 by default). `writers` tasks meanwhile edit random items on the request pool's bounds, as users
//! would, and report how long their edits waited. Run each configuration in its own process: the peak
//! memory reported is the process's (`VmHWM`). `drop` removes the database.
//!
//! The run reports the executor's own page numbers (`zn_install::Paging`): pages committed, the
//! longest page transaction (open to commit), the longest compute call of one page, and the page
//! tries retried after a lock wait, and the pages that held their rows past the page budget
//! (`ZN_INSTALL_PAGE_BUDGET_MS` from the environment, else 500 ms; each halves the pages after it),
//! the times calm pages doubled the rows back, and the page tries cancelled by the page's statement
//! bound.
//! Commits and WAL are read around a run from outside, since
//! zn-sql's admin connection returns no rows (the benchmark's numbers in decisions came this way):
//!
//! ```text
//! select xact_commit, pg_current_wal_lsn() from pg_stat_database where datname = 'scratch_recompute';
//! select pg_wal_lsn_diff('<lsn after>', '<lsn before>');
//! ```
//!
//! The run stops itself when the machine's available memory falls under 2.5 GiB.
#![allow(clippy::print_stdout, reason = "a benchmark reports on stdout")]

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{LOGIC, ModulePath, Result, Shop, T1, app_role};
use zn_install::{Executor, Options, PageBudget, PageRows, Paging};
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::query::{Cond, TableRef, Update, Value};
use zn_sql::{Db, DbConfig, DbError, Ident};

/// Below this much available memory the run stops (the machine is shared).
const MEMORY_FLOOR_KIB: u64 = 2_500 * 1024;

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
            db: var("ZN_BENCH_DB", "scratch_recompute"),
        }
    }

    fn url(&self, user: &str, db: &str) -> String {
        format!(
            "host={} port={} user={user} dbname={db}",
            self.host, self.port
        )
    }
}

/// `people` and `shop` V1 with a bundle that differs from every earlier run's, so the executor
/// recomputes every stored compute (decisions 5: a changed `logic.sha256` recomputes them all).
fn modules(path: &ModulePath) -> Result<Vec<zn_install::Module>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let bundle = format!("{LOGIC}\n// run {nanos}\n");
    let mut manifest = common::shop(Shop::V1);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(&manifest, Some(&bundle), Some(&common::shop_lock(Shop::V1)))?;
    path.load()
}

async fn setup(server: &Server, rows: u64) -> Result {
    let admin = Admin::connect(&server.url(&server.owner, "postgres")).await?;
    let name = Ident::new(&server.db)?;
    if !admin.database_exists(&name).await? {
        admin.create_database(&name, None).await?;
    }
    let owner_url = server.url(&server.owner, &server.db);
    let m = Migrator::connect(&owner_url, 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    // A second setup on the same database applies only what is new.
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
    let db = Db::connect(&DbConfig::install(server.url(&server.app, &server.db))).await?;
    let executor = Executor::new(owner_url.clone(), app_role()?, db);
    let path = ModulePath::new()?;
    executor
        .run(&modules(&path)?, &[T1], &Options::default())
        .await?;
    // Prices 0.01 to 9.97 (never the fixture's failing 13.00), quantities 1 to 50.
    let owner = Admin::connect(&owner_url).await?;
    owner
        .script(&format!(
            "TRUNCATE shop_item RESTART IDENTITY; INSERT INTO shop_item (tenant_id, name, price, qty) \
             SELECT 1, 'item ' || g, ((g % 997) + 1) / 100.0, g % 50 + 1 \
             FROM generate_series(1, {rows}) g"
        ))
        .await?;
    // VACUUM runs outside a transaction: a script of its own.
    owner.script("VACUUM ANALYZE shop_item").await?;
    println!("setup: {rows} items in {}", server.db);
    Ok(())
}

/// What the editing tasks saw.
#[derive(Default)]
struct Edits {
    waits: Vec<Duration>,
    lock_timeouts: u64,
    other_errors: u64,
}

/// The table and column the editors write.
#[derive(Clone)]
struct Target {
    from: TableRef,
    name: Ident,
}

async fn edit_one(db: &Db, target: &Target, id: i64) -> std::result::Result<(), DbError> {
    let tx = db.begin(T1).await?;
    tx.update(&Update {
        tenant: T1,
        from: target.from.clone(),
        columns: vec![target.name.clone()],
        computed: Vec::new(),
        rows: vec![(id, vec![Some(Value::Text(format!("edited {id}")))])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await
}

/// Edits random items until `stop`, one at a time, 2 ms apart.
async fn editor(db: Db, target: Target, rows: u64, seed: u64, stop: Arc<AtomicBool>) -> Edits {
    let mut edits = Edits::default();
    let mut state = seed | 1;
    while !stop.load(Ordering::Relaxed) {
        // xorshift64: spread over every id, no dependency for a benchmark.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let id = i64::try_from(state % rows + 1).unwrap_or(1);
        let started = Instant::now();
        match edit_one(&db, &target, id).await {
            Ok(()) => edits.waits.push(started.elapsed()),
            Err(e) if e.sqlstate() == Some("55P03") => edits.lock_timeouts += 1,
            Err(_) => edits.other_errors += 1,
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    edits
}

fn status_kib(file: &str, key: &str) -> u64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or(0)
}

/// Prepares a run: `change` clears every stored total, `same` keeps them; both vacuum, so no run
/// pays for the dead rows of the one before. Kept apart from `run`, outside what it measures.
async fn reset(server: &Server, mode: &str) -> Result {
    let admin = Admin::connect(&server.url(&server.owner, &server.db)).await?;
    match mode {
        "change" => admin.script("UPDATE shop_item SET total = NULL").await?,
        "same" => {}
        _ => return Err(format!("mode {mode:?}: change or same").into()),
    }
    admin.script("VACUUM ANALYZE shop_item").await?;
    Ok(())
}

async fn run(server: &Server, page: PageRows, mode: &str, writers: u64) -> Result {
    let owner_url = server.url(&server.owner, &server.db);
    let rows = bench_rows();
    let db = Db::connect(&DbConfig::install(server.url(&server.app, &server.db))).await?;
    let executor = Executor::new(owner_url, app_role()?, db);
    let path = ModulePath::new()?;
    let modules = modules(&path)?;
    let budget = PageBudget::from_vars(|k| std::env::var(k).ok(), Duration::from_secs(2))?;
    let options = Options {
        page_rows: page,
        page_budget: budget,
        ..Options::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let guard = {
        let stop = stop.clone();
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let available = status_kib("/proc/meminfo", "MemAvailable:");
                if available < MEMORY_FLOOR_KIB {
                    println!("stopped: {available} KiB available");
                    std::process::exit(2);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
    };
    let mut editing = Vec::new();
    if writers > 0 {
        let edits_db =
            Db::connect(&DbConfig::requests(server.url(&server.app, &server.db))).await?;
        let target = Target {
            from: TableRef {
                table: Ident::new("shop_item")?,
                alias: Ident::new("i")?,
            },
            name: Ident::new("name")?,
        };
        for n in 0..writers {
            let seed = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() ^ (n << 32);
            editing.push(tokio::spawn(editor(
                edits_db.clone(),
                target.clone(),
                rows,
                seed,
                stop.clone(),
            )));
        }
    }
    let started = Instant::now();
    let outcome = executor.run(&modules, &[T1], &options).await;
    let wall = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    let mut edits = Edits::default();
    for task in editing {
        let e = task.await?;
        edits.waits.extend(e.waits);
        edits.lock_timeouts += e.lock_timeouts;
        edits.other_errors += e.other_errors;
    }
    guard.await?;
    let outcome = outcome?;
    let recomputed: u64 = outcome.tenants.iter().map(|t| t.recomputed).sum();
    let paging = all_pages(&outcome);
    edits.waits.sort();
    let pick = |q: usize| {
        edits
            .waits
            .get((edits.waits.len().saturating_sub(1)) * q / 100)
            .map_or(0, Duration::as_micros)
    };
    println!(
        "page={} budget_ms={} mode={mode} rows={rows} wall_ms={} recomputed={recomputed} pages={} \
         longest_page_ms={} longest_compute_ms={} lock_retries={} halvings={} second_tries={} \
         overruns={} growths={} cancels={} peak_rss_kib={} edits={} edit_p50_us={} edit_p99_us={} edit_max_us={} \
         edit_lock_timeouts={} edit_errors={}",
        page.get(),
        budget.get().as_millis(),
        wall.as_millis(),
        paging.pages,
        paging.longest_page.as_millis(),
        paging.longest_compute.as_millis(),
        paging.lock_retries,
        paging.halvings,
        paging.second_tries,
        paging.overruns,
        paging.growths,
        paging.cancels,
        status_kib("/proc/self/status", "VmHWM:"),
        edits.waits.len(),
        pick(50),
        pick(99),
        pick(100),
        edits.lock_timeouts,
        edits.other_errors,
    );
    Ok(())
}

/// The number of items `setup` inserted, from `ZN_BENCH_ROWS` (1,000,000 by default): the editors
/// pick ids from 1 to it.
fn bench_rows() -> u64 {
    std::env::var("ZN_BENCH_ROWS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1_000_000)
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
        ["setup", rows] => setup(&server, rows.parse()?).await,
        ["reset", mode] => reset(&server, mode).await,
        ["run", page, mode] => run(&server, PageRows::parse(page)?, mode, 0).await,
        ["run", page, mode, writers] => {
            run(&server, PageRows::parse(page)?, mode, writers.parse()?).await
        }
        ["drop"] => drop_database(&server).await,
        _ => Err(
            "usage: setup <rows> | reset <change|same> | run <page> <change|same> [writers] | drop"
                .into(),
        ),
    }
}

/// Every tenant's recompute pages together: the counts added up, the longest kept.
fn all_pages(outcome: &zn_install::Outcome) -> Paging {
    outcome
        .tenants
        .iter()
        .map(|t| t.paging)
        .fold(Paging::default(), |all, t| Paging {
            pages: all.pages + t.pages,
            longest_page: all.longest_page.max(t.longest_page),
            longest_compute: all.longest_compute.max(t.longest_compute),
            lock_retries: all.lock_retries + t.lock_retries,
            halvings: all.halvings + t.halvings,
            second_tries: all.second_tries + t.second_tries,
            overruns: all.overruns + t.overruns,
            growths: all.growths + t.growths,
            cancels: all.cancels + t.cancels,
        })
}
