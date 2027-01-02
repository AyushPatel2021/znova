//! The cross-tenant listings against Postgres 18 (docs/decisions.md 7.1), run as `zn_app`:
//!
//! 1. the catalog holds exactly the reviewed `SECURITY DEFINER` functions, owned by the across role,
//!    with the fixed search path, returning only tenant ids and counts, executable by the
//!    application role only; the across role holds exactly the columns its reads list, and running
//!    an op again takes back a column granted outside it and drops an old signature of its name;
//! 2. the application role reads no job row itself (nor another tenant's with a tenant set) and
//!    cannot become the across role, yet gets every tenant with work, and nothing else, through the
//!    listing;
//! 3. the walk goes round robin, advances over tenants whose jobs are all in the future and stops
//!    at its bounds; the lease and schedule halves each go round robin with their own marker, beside
//!    the ready half, and list a held tenant (its work stays due) once a round, never every page;
//! 4. a table or function a caller creates cannot stand in for what the listing reads;
//! 5. the bounds hold at their maximum;
//! 6. a tenant holding a million ready jobs next to 1,000 tenants with one due job each: the first
//!    page reaches the other tenants, reads buffers bounded by the steps it walks, by index only,
//!    and each listing sends one statement at 1 tenant and at 1,000; at the maximum bounds the walk
//!    answers within the reader's statement timeout;
//! 7. the held tenants' listing answers the ids of every held tenant and nothing else, in keyset
//!    pages over the primary key, one statement whatever the number of tenants, to the application
//!    role only;
//! 8. the delete jobs' listing answers the ids of the tenants with a live delete job of the named
//!    tables and nothing else, in keyset pages by a loose index scan, one statement a page;
//! 9. the install's keys: the edge key a delete job's start tries shared and the install holds
//!    exclusive, each tenant's phase key, and the delete action of a foreign key;
//! 10. the parked jobs' listing (#753);
//! 11. the listing of the tenants behind a release answers the ids of the tenants, held or not, with
//!     no finished data half since the release (nor one of its own target) and nothing else, in
//!     keyset walks of at most 10,000 tenants with a marker row, one statement a walk, to the
//!     application role only, its plan inside the function probing keys, the generic one too
//!     (#849).
mod common;

use std::error::Error;
use std::sync::{Arc, Mutex};

use common::id;
use tokio_postgres::{AsyncMessage, Client, NoTls};
use zn_sql::across::{
    self, CASCADE_TENANTS_BODY, DEFAULT_ACROSS_ROLE, Due, DueTenant, MAX_CASCADE_LIMIT,
    MAX_CASCADE_MODELS, MAX_DEPTH_CAP, MAX_DUE_LIMIT, MAX_DUE_SCAN, MAX_HELD_LIMIT, READY_CAP,
    Resume,
};
use zn_sql::across::{MAX_BEHIND_LIMIT, MAX_PARKED_LIMIT, PARKED_TENANTS_BODY};
use zn_sql::admin::Admin;
use zn_sql::cascade::VALUE_TABLE;
use zn_sql::control::Migrator;
use zn_sql::ddl::{
    AppRole, Column, ColumnType, CreateTable, DEFINERS, DdlOp, FrameworkMigration, PrimaryKey,
    SqlType, TableColumn,
};
use zn_sql::query::{TenantId, Verdict};
use zn_sql::{Db, DbError, TENANT_SETTING};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// A database with the queue tables, `sql-0001-across`, the held tenants' listing, `zn_guard` and
/// the delete jobs' tables and listing applied by the migrator, as the server's start applies them, and the
/// owner's connection.
async fn migrated() -> Result<(TestDb, Admin)> {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let app = app_role()?;
    let across = AppRole::new(id(DEFAULT_ACROSS_ROLE))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0001-queue",
        ops: zn_sql::queue::tables(&app)?,
    })
    .await?;
    for entry in across::framework_migrations(&app, &across)? {
        m.apply(&entry).await?;
    }
    m.apply(&FrameworkMigration {
        id: "install-0004-hold",
        ops: vec![hold_table(&app)],
    })
    .await?;
    for entry in across::held_migrations(&app, &across)? {
        m.apply(&entry).await?;
    }
    for entry in zn_sql::wave::framework_migrations(&app)?
        .into_iter()
        .chain(zn_sql::cascade::framework_migrations(&app)?)
        .chain(zn_sql::cascade::tenant_migrations(&app, &across)?)
    {
        m.apply(&entry).await?;
    }
    // The parked jobs' state and index, then their listing (#753).
    m.apply(&FrameworkMigration {
        id: "jobs-0010-parked",
        ops: zn_sql::queue::parked_states()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0014-parked-kind",
        ops: zn_sql::queue::parked_kind_index()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0015-drop-parked-ix",
        ops: zn_sql::queue::parked_index_drop()?,
    })
    .await?;
    for entry in across::parked_migrations(&app, &across)? {
        m.apply(&entry).await?;
    }
    // The tenants, the releases and the finished targets, then the listing of the tenants behind a
    // release (#849).
    let mut control = zn_sql::control::tenant_tables(None)?;
    control.extend(zn_sql::control::release_tables()?);
    control.extend(zn_sql::control::migrator::release_sync_column()?);
    control.push(zn_sql::control::sync_table()?);
    m.apply(&FrameworkMigration {
        id: "server-0001-tenants",
        ops: control,
    })
    .await?;
    for entry in across::behind_migrations(&app, &across)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    Ok((t, owner))
}

/// `zn_tenant_hold` with the install executor's columns and key (`zn_install::schema`; zn-sql
/// cannot depend on it, and the server's tests apply the real one): tenant-scoped, FORCE
/// row-level security, DML granted to the application role.
fn hold_table(app: &AppRole) -> DdlOp {
    let plain = |name: &str, ty: ColumnType| {
        TableColumn::Plain(Column {
            name: id(name),
            ty,
            not_null: true,
            default: None,
        })
    };
    DdlOp::CreateTable(CreateTable {
        table: id(across::HOLD_TABLE),
        columns: vec![
            plain("tenant_id", ColumnType::Bigint),
            plain("code", ColumnType::Text),
            plain("message", ColumnType::Text),
        ],
        primary_key: PrimaryKey {
            name: id("zn_tenant_hold__tenant__pk"),
            columns: vec![id("tenant_id")],
        },
        checks: vec![],
        app_role: app.clone(),
    })
}

async fn raw(url: &str) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

/// `n` jobs of `tenant` in `state`, due `secs` from now (negative: in the past); a running job's
/// lease ended a minute ago.
fn jobs(tenant: i64, n: u32, state: &str, secs: i64) -> String {
    format!(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at, lease_until) \
         SELECT {tenant}, 'probe', '{{}}', 3, '{state}', now() + make_interval(secs => {secs}), \
         CASE WHEN '{state}' = 'running' THEN now() - interval '1 minute' END \
         FROM generate_series(1, {n});"
    )
}

/// `VACUUM (ANALYZE)` of the queue, alone (it cannot run inside a transaction), so the listings
/// read the indexes only and the planner knows the skew.
async fn vacuum(owner: &Admin) -> Result {
    owner.script("VACUUM (ANALYZE) zn_job").await?;
    Ok(())
}

/// One ready job in each tenant of `first..=last`, due `secs` from now.
fn one_each(first: i64, last: i64, secs: i64) -> String {
    format!(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT g, 'probe', '{{}}', 3, now() + make_interval(secs => {secs}) \
         FROM generate_series({first}::int8, {last}::int8) AS g;"
    )
}

fn schedule(tenant: i64, name: &str, secs: i64) -> String {
    format!(
        "INSERT INTO zn_job_schedule (tenant_id, name, cron, next_at) \
         VALUES ({tenant}, '{name}', '0 * * * *', now() + make_interval(secs => {secs}));"
    )
}

fn due(tenant: i64, ready: u32, schedules: u32) -> DueTenant {
    DueTenant {
        tenant: TenantId(tenant),
        ready,
        schedules,
    }
}

fn sorted(mut d: Due) -> Due {
    d.tenants.sort_by_key(|t| t.tenant.0);
    d
}

/// A page with the ready half resumed after `after` and the other two from the start.
async fn listing(db: &Db, after: Option<i64>, limit: u32, scan: u32) -> Result<Due> {
    let after = Resume {
        ready: after.map(TenantId),
        ..Resume::default()
    };
    Ok(sorted(db.due_tenants(after, limit, scan).await?))
}

/// What Postgres prints for a result column of `ty` in `pg_get_function_result`.
fn pg_name(ty: SqlType) -> &'static str {
    ty.catalog_name()
}

#[tokio::test]
async fn the_catalog_holds_only_the_reviewed_definers() -> Result {
    let (t, owner) = migrated().await?;
    let c = raw(t.owner_url()).await?;
    let rows = c
        .query(
            "SELECT p.proname::text, pg_get_userbyid(p.proowner)::text, \
             coalesce(array_to_string(p.proconfig, ';'), ''), pg_get_function_result(p.oid), \
             p.provolatile::text, l.lanname::text, p.prosqlbody IS NOT NULL, \
             coalesce(array_to_string(ARRAY(SELECT DISTINCT pg_get_userbyid(a.grantee)::text \
               FROM aclexplode(p.proacl) AS a), ','), 'PUBLIC'), \
             oidvectortypes(p.proargtypes) \
             FROM pg_proc AS p JOIN pg_namespace AS n ON n.oid = p.pronamespace \
             JOIN pg_language AS l ON l.oid = p.prolang \
             WHERE p.prosecdef AND n.nspname NOT LIKE 'pg\\_%' \
             AND n.nspname <> 'information_schema' ORDER BY 1",
            &[],
        )
        .await?;
    let names: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let mut reviewed: Vec<&str> = DEFINERS.iter().map(|d| d.name).collect();
    reviewed.sort_unstable();
    assert_eq!(names, reviewed, "every definer function is a reviewed one");
    for row in &rows {
        let name: String = row.get(0);
        let definer = DEFINERS
            .iter()
            .find(|d| d.name == name)
            .ok_or("listed above")?;
        let wanted: Vec<String> = definer
            .returns
            .iter()
            .map(|(column, ty)| format!("{column} {}", pg_name(*ty)))
            .collect();
        let result: String = row.get(3);
        assert_eq!(result, format!("TABLE({})", wanted.join(", ")), "{name}");
        let args: Vec<&str> = definer.args.iter().map(|ty| pg_name(*ty)).collect();
        assert_eq!(
            row.get::<_, String>(8),
            args.join(", "),
            "{name}: its identity"
        );
        assert_eq!(row.get::<_, String>(1), DEFAULT_ACROSS_ROLE, "{name} owner");
        assert_eq!(
            row.get::<_, String>(2),
            "search_path=pg_catalog, pg_temp",
            "{name}"
        );
        assert_eq!(row.get::<_, String>(4), "s", "{name} is STABLE");
        assert_eq!(row.get::<_, String>(5), "sql", "{name}");
        assert!(row.get::<_, bool>(6), "{name} has a standard body");
        let mut wanted = vec![
            app_role()?.ident().as_str().to_owned(),
            DEFAULT_ACROSS_ROLE.to_owned(),
        ];
        wanted.sort();
        let acl: String = row.get(7);
        let mut grantees: Vec<String> = acl.split(',').map(str::to_owned).collect();
        grantees.sort();
        assert_eq!(
            grantees, wanted,
            "{name}: only its owner and the application role hold EXECUTE"
        );
    }
    let wanted = granted_columns()?;
    assert_eq!(column_privileges(&c).await?, wanted);
    let tables: i64 = c
        .query_one(
            "SELECT count(*) FROM information_schema.table_privileges WHERE grantee = $1::text",
            &[&DEFAULT_ACROSS_ROLE],
        )
        .await?
        .get(0);
    assert_eq!(tables, 0, "the across role holds no table-level privilege");
    // A column granted outside the list is taken back when the op runs again.
    owner
        .script(&format!(
            "GRANT SELECT (payload) ON zn_job TO {DEFAULT_ACROSS_ROLE}"
        ))
        .await?;
    assert_ne!(column_privileges(&c).await?, wanted);
    let depth = across::functions(&app_role()?, &across_role()?)?
        .pop()
        .ok_or("two functions")?;
    owner.script(&depth.unit()).await?;
    assert_eq!(column_privileges(&c).await?, wanted);
    old_signature_is_dropped(&owner, &c, &depth).await?;
    Ok(())
}

fn across_role() -> Result<AppRole> {
    Ok(AppRole::new(id(DEFAULT_ACROSS_ROLE))?)
}

/// `table.column` for every column the listings' reads grant the across role, sorted.
fn granted_columns() -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut ops = across::functions(&app_role()?, &across_role()?)?;
    ops.push(across::held_function(&app_role()?, &across_role()?)?);
    ops.push(across::cascade_function(&app_role()?, &across_role()?)?);
    ops.push(across::behind_function(&app_role()?, &across_role()?)?);
    for op in ops {
        let DdlOp::Function(f) = op else {
            return Err("only functions".into());
        };
        for read in f.reads() {
            for column in &read.columns {
                out.push(format!("{}.{}", read.table.as_str(), column.as_str()));
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The across role's column `SELECT` privileges, as `table.column`, sorted.
async fn column_privileges(c: &Client) -> Result<Vec<String>> {
    let rows = c
        .query(
            "SELECT table_name::text || '.' || column_name::text \
             FROM information_schema.column_privileges \
             WHERE grantee = $1::text AND privilege_type = 'SELECT'",
            &[&DEFAULT_ACROSS_ROLE],
        )
        .await?;
    let mut out: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    out.sort();
    Ok(out)
}

#[tokio::test]
async fn the_app_role_gets_tenant_ids_and_counts_and_no_rows() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}{}{}{}",
            jobs(1, 3, "ready", -60),
            jobs(2, 1, "ready", -60),
            jobs(3, 1, "ready", 3600),
            jobs(4, 1, "running", -600),
            jobs(6, 2, "done", -600),
            schedule(5, "nightly", -60) + &schedule(7, "later", 3600),
        ))
        .await?;
    let listed = listing(t.db(), None, 100, 100).await?;
    assert_eq!(
        listed,
        Due {
            tenants: vec![due(1, 3, 0), due(2, 1, 0), due(4, 1, 0), due(5, 0, 1)],
            resume: Resume {
                ready: Some(TenantId(3)),
                leases: Some(TenantId(4)),
                schedules: Some(TenantId(5)),
            },
        },
        "tenants with work now, and the last tenant each half walked (3's job and 7's schedule \
         are not yet due)"
    );
    let depth = t.db().queue_depth(10).await?;
    assert_eq!((depth.ready.n, depth.running.n, depth.tenants.n), (5, 1, 3));
    assert!(!depth.ready.capped && !depth.running.capped && !depth.tenants.capped);
    let c = raw(t.app_url()).await?;
    let seen: i64 = c
        .query_one("SELECT count(*) FROM zn_job", &[])
        .await?
        .get(0);
    assert_eq!(
        seen, 0,
        "without a tenant the application role reads no job"
    );
    let set_role = c
        .batch_execute(&format!("SET ROLE {DEFAULT_ACROSS_ROLE}"))
        .await
        .err()
        .and_then(|e| e.code().map(|s| s.code().to_owned()));
    assert_eq!(
        set_role.as_deref(),
        Some("42501"),
        "cannot become the across role"
    );
    let column = c
        .query(
            "SELECT kind FROM zn_due_tenants(NULL, NULL, NULL, 1, 1)",
            &[],
        )
        .await
        .err()
        .and_then(|e| e.code().map(|s| s.code().to_owned()));
    assert_eq!(column.as_deref(), Some("42703"), "no row data comes out");
    // With a tenant set, the application role reads that tenant's rows only, while the listing it
    // calls in the same transaction still answers with tenant ids and counts.
    c.batch_execute(&format!("BEGIN; SET LOCAL {TENANT_SETTING} = '1'"))
        .await?;
    let mine = c
        .query_one(
            "SELECT count(*), count(*) FILTER (WHERE tenant_id <> 1) FROM zn_job",
            &[],
        )
        .await?;
    assert_eq!((mine.get::<_, i64>(0), mine.get::<_, i64>(1)), (3, 0));
    let schedules: i64 = c
        .query_one("SELECT count(*) FROM zn_job_schedule", &[])
        .await?
        .get(0);
    assert_eq!(
        schedules, 0,
        "tenant 1 has no schedule; 5's and 7's stay hidden"
    );
    let listed = c
        .query(
            "SELECT tenant_id FROM zn_due_tenants(NULL, NULL, NULL, 100, 100) WHERE ready IS NOT NULL",
            &[],
        )
        .await?;
    assert_eq!(listed.len(), 4, "the listing ignores the caller's tenant");
    c.batch_execute("COMMIT").await?;
    Ok(())
}

#[tokio::test]
async fn the_walk_goes_round_robin_and_stops_at_its_bounds() -> Result {
    let (t, owner) = migrated().await?;
    let mut setup = String::new();
    for tenant in 1..=5 {
        setup.push_str(&jobs(tenant, 1, "ready", -60));
    }
    for tenant in 11..=13 {
        setup.push_str(&jobs(tenant, 1, "ready", 3600));
    }
    owner.script(&setup).await?;
    let ids = |d: &Due| d.tenants.iter().map(|t| t.tenant.0).collect::<Vec<_>>();
    let first = listing(t.db(), None, 2, 100).await?;
    assert_eq!(
        (ids(&first), first.resume.ready),
        (vec![1, 2], Some(TenantId(2)))
    );
    let second = listing(t.db(), Some(2), 2, 100).await?;
    assert_eq!(
        (ids(&second), second.resume.ready),
        (vec![3, 4], Some(TenantId(4)))
    );
    // Past tenant 5 the due ones are 11 to 13 (in the future, walked but not listed), then the walk
    // wraps to the start and stops once two were due.
    let third = listing(t.db(), Some(4), 2, 100).await?;
    assert_eq!(
        (ids(&third), third.resume.ready),
        (vec![1, 5], Some(TenantId(1)))
    );
    // Only future jobs ahead: nothing listed, but the walk still advances by its scan.
    let future = listing(t.db(), Some(5), 10, 2).await?;
    assert_eq!(
        (ids(&future), future.resume.ready),
        (vec![], Some(TenantId(12)))
    );
    let scan = listing(t.db(), None, 100, 3).await?;
    assert_eq!(
        (ids(&scan), scan.resume.ready),
        (vec![1, 2, 3], Some(TenantId(3)))
    );
    // A whole round never walks a tenant twice.
    let round = listing(t.db(), Some(3), 100, 100).await?;
    assert_eq!(
        (ids(&round), round.resume.ready),
        (vec![1, 2, 3, 4, 5], Some(TenantId(3)))
    );
    owner.script("DELETE FROM zn_job").await?;
    assert_eq!(listing(t.db(), Some(3), 10, 10).await?, Due::default());
    Ok(())
}

#[tokio::test]
async fn nothing_a_caller_creates_changes_what_the_listing_reads() -> Result {
    let (t, owner) = migrated().await?;
    owner.script(&jobs(1, 1, "ready", -60)).await?;
    let c = raw(t.app_url()).await?;
    c.batch_execute(
        "CREATE TEMP TABLE zn_job (tenant_id int8, state text, run_at timestamptz, \
         lease_until timestamptz); \
         INSERT INTO zn_job VALUES (99, 'ready', now() - interval '1 hour', NULL); \
         CREATE FUNCTION pg_temp.now() RETURNS timestamptz LANGUAGE sql \
         AS $$ SELECT timestamptz '2999-01-01' $$",
    )
    .await?;
    let rows = c
        .query(
            "SELECT tenant_id FROM zn_due_tenants(NULL, NULL, NULL, 10, 10) WHERE ready IS NOT NULL",
            &[],
        )
        .await?;
    let tenants: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    assert_eq!(
        tenants,
        [1],
        "the temporary table and function are not read"
    );
    let public = c
        .batch_execute(
            "CREATE FUNCTION public.now() RETURNS timestamptz LANGUAGE sql \
             AS $$ SELECT timestamptz '2999-01-01' $$",
        )
        .await
        .err()
        .and_then(|e| e.code().map(|s| s.code().to_owned()));
    assert_eq!(public.as_deref(), Some("42501"), "no CREATE in the schema");
    Ok(())
}

#[tokio::test]
async fn the_bounds_hold_at_their_maximum() -> Result {
    let (t, owner) = migrated().await?;
    owner.script(&jobs(1, 3, "ready", -60)).await?;
    let at_max = listing(t.db(), None, MAX_DUE_LIMIT, MAX_DUE_SCAN).await?;
    assert_eq!(at_max.tenants, [due(1, 3, 0)]);
    let above = t
        .db()
        .due_tenants(Resume::default(), MAX_DUE_LIMIT + 1, MAX_DUE_SCAN)
        .await
        .err()
        .map(|e| e.code());
    assert_eq!(above, Some("ZN-S390"));
    let scan = t
        .db()
        .due_tenants(Resume::default(), MAX_DUE_LIMIT, MAX_DUE_SCAN + 1)
        .await
        .err()
        .map(|e| e.code());
    assert_eq!(scan, Some("ZN-S390"));
    let depth = t.db().queue_depth(MAX_DEPTH_CAP).await?;
    assert_eq!((depth.ready.n, depth.ready.capped), (3, false));
    let capped = t.db().queue_depth(2).await?;
    assert_eq!((capped.ready.n, capped.ready.capped), (2, true));
    let refused = t
        .db()
        .queue_depth(MAX_DEPTH_CAP + 1)
        .await
        .err()
        .map(|e| e.code());
    assert_eq!(refused, Some("ZN-S390"));
    Ok(())
}

/// The buffers (shared hits and reads) the top plan node of `EXPLAIN (ANALYZE, BUFFERS) <sql>`
/// reports: a function scan counts every page its function's statement touched.
async fn buffers(c: &Client, sql: &str) -> Result<u64> {
    let rows = c
        .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), &[])
        .await?;
    let line = rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .find(|l| l.trim_start().starts_with("Buffers:"))
        .ok_or("no Buffers line")?;
    let mut total = 0;
    for part in line.split_whitespace() {
        if let Some(n) = part
            .strip_prefix("hit=")
            .or_else(|| part.strip_prefix("read="))
        {
            total += n.trim_end_matches(',').parse::<u64>()?;
        }
    }
    Ok(total)
}

/// Sequential scans of `zn_job` and `zn_job_schedule` by this session's open transaction.
async fn seq_scans(c: &Client) -> Result<i64> {
    Ok(c.query_one(
        "SELECT coalesce(sum(seq_scan), 0)::int8 FROM pg_stat_xact_user_tables \
             WHERE relname IN ('zn_job', 'zn_job_schedule')",
        &[],
    )
    .await?
    .get(0))
}

#[tokio::test]
async fn a_million_jobs_next_to_a_thousand_tenants_hide_none_of_them() -> Result {
    let (t, owner) = migrated().await?;
    // Tenant 1's backlog is older than every other tenant's job, so a listing in `run_at` order
    // would read it first.
    owner.script(&jobs(1, 1_000_000, "ready", -3600)).await?;
    vacuum(&owner).await?;
    let one = budgets(t.db(), "1 tenant").await?;
    owner.script(&one_each(2, 1001, -60)).await?;
    vacuum(&owner).await?;
    let thousand = budgets(t.db(), "1,001 tenants").await?;
    assert_eq!(one.tenants.len(), 1);
    assert_eq!(thousand.tenants.len(), 100, "the first page is full");
    assert_eq!(
        thousand.tenants[0],
        due(1, READY_CAP, 0),
        "the backlog is counted to the cap"
    );
    assert!(
        thousand.tenants[1..]
            .iter()
            .all(|d| d.tenant.0 > 1 && d.ready == 1),
        "the first page reaches the tenants beyond the backlog"
    );
    let c = raw(t.app_url()).await?;
    let scan = 1_000;
    let read = buffers(
        &c,
        &format!("SELECT * FROM zn_due_tenants(NULL, NULL, NULL, 100, {scan})"),
    )
    .await?;
    // The limit stops the walk at step 100, every step due (measured: 1,264 on this fresh
    // connection, 627 once the body is planned).
    let most = buffer_bound(100, 100);
    assert!(
        read < most,
        "{read} buffers for the first page, at most {most}"
    );
    c.batch_execute("BEGIN").await?;
    c.query(
        "SELECT * FROM zn_due_tenants(NULL, NULL, NULL, 100, 1000)",
        &[],
    )
    .await?;
    c.query("SELECT * FROM zn_queue_depth(1000)", &[]).await?;
    assert_eq!(seq_scans(&c).await?, 0, "index only, around both listings");
    c.batch_execute("COMMIT").await?;
    schedules_wrap(&owner, &c).await?;
    churned(&owner, &c).await?;
    let depth = t.db().queue_depth(100).await?;
    assert_eq!(
        (
            depth.ready.n,
            depth.ready.capped,
            depth.tenants.n,
            depth.tenants.capped
        ),
        (100, true, 100, true)
    );
    // At the maximum bounds: 9,000 tenants with only future jobs after the last due one, so one
    // call walks all of them, wraps and goes on until its 10,000 steps are spent, through the
    // point reader and its statement timeout.
    owner.script(&one_each(1002, 10_001, 3600)).await?;
    vacuum(&owner).await?;
    let full = listing(t.db(), Some(1001), MAX_DUE_LIMIT, MAX_DUE_SCAN).await?;
    assert_eq!(
        full.tenants.len(),
        1_000,
        "9,000 future tenants, the wrap, then 1,000 due ones: both bounds meet at step 10,000"
    );
    assert_eq!(full.resume.ready, Some(TenantId(1_000)));
    let read = buffers(
        &c,
        &format!("SELECT * FROM zn_due_tenants(1001, NULL, NULL, {MAX_DUE_LIMIT}, {MAX_DUE_SCAN})"),
    )
    .await?;
    // 10,000 steps, 1,000 of them due (measured: 33,137, about 3 a step and 3 more a due tenant).
    let most = buffer_bound(MAX_DUE_SCAN, MAX_DUE_LIMIT);
    assert!(
        read < most,
        "{read} buffers at the maximum bounds, at most {most}"
    );
    // The alternative of a listing in `run_at` order over a non-tenant-led index (the brief's 0.3
    // point 4): its first 1,000 due rows are all tenant 1's, so it finds no other tenant.
    owner
        .script("CREATE INDEX zn_t_run_at ON zn_job (run_at) WHERE state = 'ready'; ANALYZE zn_job")
        .await?;
    let by_run_at = raw(t.owner_url()).await?;
    let alternative = "SELECT count(DISTINCT x.tenant_id) FROM (SELECT j.tenant_id FROM zn_job AS j \
         WHERE j.state = 'ready' AND j.run_at <= now() ORDER BY j.run_at LIMIT 1000) AS x";
    let found: i64 = by_run_at.query_one(alternative, &[]).await?.get(0);
    assert_eq!(found, 1, "the run_at order is starved by the backlog");
    Ok(())
}

/// The first page (100 due tenants, 1,000 steps) and the queue depth, each sending one statement.
async fn budgets(db: &Db, at: &str) -> Result<Due> {
    let (page, sent) = measure(db.due_tenants(Resume::default(), 100, 1_000)).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check(&format!("due_tenants at {at}"), sent)?;
    let (depth, sent) = measure(db.queue_depth(1_000)).await;
    depth?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check(&format!("queue_depth at {at}"), sent)?;
    Ok(sorted(page?))
}

/// `n` running jobs of `tenant` whose lease ends `secs` from now (negative: expired).
fn leases(tenant: i64, n: u32, secs: i64) -> String {
    format!(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at, lease_until) \
         SELECT {tenant}, 'probe', '{{}}', 3, 'running', now() - interval '1 hour', \
         now() + make_interval(secs => {secs}) FROM generate_series(1, {n});"
    )
}

/// One page after `after`, its tenants sorted, as a poller calls it: every marker of the previous
/// answer passed back.
async fn page(db: &Db, after: Resume, limit: u32, scan: u32) -> Result<(Vec<i64>, Resume)> {
    let d = sorted(db.due_tenants(after, limit, scan).await?);
    Ok((d.tenants.iter().map(|t| t.tenant.0).collect(), d.resume))
}

#[tokio::test]
async fn the_lease_half_goes_round_robin_past_a_held_tenant() -> Result {
    let (t, owner) = migrated().await?;
    // Tenant 1 is held: nobody takes its 1,500 expired leases back, so it stays due every poll.
    let mut setup = leases(1, 1_500, -60);
    for tenant in 2..=4 {
        setup.push_str(&leases(tenant, 1, -60));
    }
    // Tenant 11's lease runs on: walked, never listed.
    setup.push_str(&leases(11, 1, 3600));
    // The ready half walks tenants 21 and 22 at the same time, after its own marker.
    setup.push_str(&jobs(21, 1, "ready", -60));
    setup.push_str(&jobs(22, 1, "ready", -60));
    owner.script(&setup).await?;
    let first = t.db().due_tenants(Resume::default(), 2, 100).await?;
    assert_eq!(
        sorted(first.clone()).tenants,
        [
            due(1, READY_CAP, 0),
            due(2, 1, 0),
            due(21, 1, 0),
            due(22, 1, 0)
        ],
        "the held tenant's expired leases are counted to the cap"
    );
    assert_eq!(
        first.resume,
        Resume {
            ready: Some(TenantId(22)),
            leases: Some(TenantId(2)),
            schedules: None,
        }
    );
    // The ready half wraps to 21 on its own while the lease half goes on after 2: 3, 4, then 11
    // (walked, its lease runs on), the wrap, and the held tenant once per round.
    let (second, at) = page(t.db(), first.resume, 2, 100).await?;
    assert_eq!(
        (second, at.ready, at.leases),
        (vec![3, 4, 21, 22], Some(TenantId(22)), Some(TenantId(4)))
    );
    let (third, at) = page(t.db(), at, 2, 100).await?;
    assert_eq!(
        (third, at.ready, at.leases),
        (vec![1, 2, 21, 22], Some(TenantId(22)), Some(TenantId(2)))
    );
    // Over six pages each tenant with an expired lease is listed exactly as often as the held one.
    let mut seen = std::collections::BTreeMap::<i64, u32>::new();
    let mut at = Resume::default();
    for _ in 0..6 {
        let (ids, next) = page(t.db(), at, 2, 100).await?;
        for id in ids.into_iter().filter(|id| *id < 20) {
            *seen.entry(id).or_default() += 1;
        }
        at = next;
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [(1, 3), (2, 3), (3, 3), (4, 3)],
        "a held tenant never fills a page"
    );
    // A scan of one step walks one tenant of the lease half and one of the ready half.
    let (one, at) = page(t.db(), Resume::default(), 10, 1).await?;
    assert_eq!(
        (one, at.ready, at.leases),
        (vec![1, 21], Some(TenantId(21)), Some(TenantId(1)))
    );
    Ok(())
}

#[tokio::test]
async fn the_schedule_half_goes_round_robin_past_a_held_tenant() -> Result {
    let (t, owner) = migrated().await?;
    // Tenant 1 is held: none of its 50 schedules ticks, so they are the oldest due ones.
    let mut setup = String::new();
    for n in 0..50 {
        setup.push_str(&schedule(1, &format!("held_{n}"), -7200));
    }
    for tenant in 2..=4 {
        setup.push_str(&schedule(tenant, "nightly", -60));
    }
    setup.push_str(&schedule(11, "later", 3600));
    setup.push_str(&jobs(21, 1, "ready", -60));
    owner.script(&setup).await?;
    let first = t.db().due_tenants(Resume::default(), 2, 100).await?;
    assert_eq!(
        sorted(first.clone()).tenants,
        [due(1, 0, 50), due(2, 0, 1), due(21, 1, 0)]
    );
    assert_eq!(
        first.resume,
        Resume {
            ready: Some(TenantId(21)),
            leases: None,
            schedules: Some(TenantId(2)),
        }
    );
    let (second, at) = page(t.db(), first.resume, 2, 100).await?;
    assert_eq!((second, at.schedules), (vec![3, 4, 21], Some(TenantId(4))));
    // After 4 nothing later is due (11's schedule is not), so the half wraps to the held tenant
    // and takes it once, then goes on from 2.
    let (third, at) = page(t.db(), at, 2, 100).await?;
    assert_eq!((third, at.schedules), (vec![1, 2, 21], Some(TenantId(2))));
    let mut seen = std::collections::BTreeMap::<i64, u32>::new();
    let mut at = Resume::default();
    for _ in 0..6 {
        let (ids, next) = page(t.db(), at, 2, 100).await?;
        for id in ids.into_iter().filter(|id| *id < 20) {
            *seen.entry(id).or_default() += 1;
        }
        at = next;
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [(1, 3), (2, 3), (3, 3), (4, 3)],
        "a held tenant never fills a page"
    );
    // The scan bounds the schedules read: the oldest 50 are all the held tenant's.
    let (scan, at) = page(t.db(), Resume::default(), 10, 50).await?;
    assert_eq!((scan, at.schedules), (vec![1, 21], Some(TenantId(1))));
    Ok(())
}

/// The buffers one call of `zn_due_tenants` may read when its walk takes `steps` steps and finds
/// `due` due tenants: one descent a step and one more a due tenant (its capped count), each at most
/// 4 pages (an index of a million entries is 3 levels deep, plus a leaf boundary), and 1,000 for
/// planning the body on a fresh connection (measured: about 640) and the capped counts' leaves.
fn buffer_bound(steps: u32, due: u32) -> u64 {
    u64::from(steps) * 4 + u64::from(due) * 4 + 1_000
}

/// The functions named `name` in the catalog, every overload counted.
async fn overloads(c: &Client, name: &str) -> Result<i64> {
    Ok(c.query_one(
        "SELECT count(*) FROM pg_proc WHERE proname = $1::text",
        &[&name],
    )
    .await?
    .get(0))
}

/// 100,000 schedule rows (100 for each of tenants 2 to 1,001, one of them due), then the wrap path
/// (every marker set) stays on the indexes; the rows are removed again.
async fn schedules_wrap(owner: &Admin, c: &Client) -> Result {
    owner
        .script(
            "INSERT INTO zn_job_schedule (tenant_id, name, cron, next_at) \
             SELECT t, 's' || n, '0 * * * *', \
             now() + make_interval(secs => CASE WHEN n = 1 THEN -60 ELSE 3600 END) \
             FROM generate_series(2::int8, 1001::int8) AS t, generate_series(1, 100) AS n; \
             ANALYZE zn_job_schedule",
        )
        .await?;
    c.batch_execute("BEGIN").await?;
    let rows = c
        .query(
            "SELECT * FROM zn_due_tenants(500, 500, 500, 100, 1000)",
            &[],
        )
        .await?;
    let scans = seq_scans(c).await?;
    c.batch_execute("COMMIT").await?;
    assert_eq!(scans, 0, "the wrap path reads by index only");
    // 100 tenants after 500 from the ready half and the same 100 from the schedule half, then the
    // markers of the two halves that walked (no job is running).
    assert_eq!(rows.len(), 102);
    owner.script("DELETE FROM zn_job_schedule").await?;
    Ok(())
}

/// Tenant 1's 100,000 oldest jobs leased and finished with autovacuum off: dead entries at the front
/// of its range in the ready index.
async fn churned(owner: &Admin, c: &Client) -> Result {
    owner
        .script(
            "ALTER TABLE zn_job SET (autovacuum_enabled = false); \
             UPDATE zn_job SET state = 'running', lease_until = now() + interval '1 minute' \
             WHERE tenant_id = 1 AND id IN (SELECT j.id FROM zn_job AS j WHERE j.tenant_id = 1 \
             AND j.state = 'ready' ORDER BY j.run_at, j.id LIMIT 100000); \
             UPDATE zn_job SET state = 'done', finished_at = now(), lease_until = NULL \
             WHERE tenant_id = 1 AND state = 'running'",
        )
        .await?;
    let page = "SELECT * FROM zn_due_tenants(NULL, NULL, NULL, 100, 1000)";
    // The first scan after the churn visits the dead entries' heap pages and marks them dead in the
    // index (measured: 3,674, about one page per 36 dead entries above the vacuumed 699); the next
    // scan skips them (861). The bound of `buffer_bound` assumes vacuum or an earlier scan.
    let first = buffers(c, page).await?;
    let most = buffer_bound(100, 100) + 100_000 / 20;
    assert!(
        first < most,
        "{first} buffers after the churn, at most {most}"
    );
    let next = buffers(c, page).await?;
    let most = buffer_bound(100, 100);
    assert!(next < most, "{next} buffers once marked, at most {most}");
    vacuum(owner).await?;
    owner
        .script("ALTER TABLE zn_job RESET (autovacuum_enabled)")
        .await?;
    Ok(())
}

/// An old signature left by `CREATE OR REPLACE` with other argument types (an overload, owned by the
/// across role and running with its rights) is dropped when `depth`'s op runs again.
async fn old_signature_is_dropped(owner: &Admin, c: &Client, depth: &DdlOp) -> Result {
    owner
        .script(&format!(
            "CREATE FUNCTION zn_queue_depth(cap int8) RETURNS TABLE (ready int8, running int8, \
             tenants int8) LANGUAGE sql STABLE SECURITY DEFINER \
             BEGIN ATOMIC SELECT 1::int8, 1::int8, 1::int8; END; \
             ALTER FUNCTION zn_queue_depth(int8) OWNER TO {DEFAULT_ACROSS_ROLE}"
        ))
        .await?;
    assert_eq!(overloads(c, "zn_queue_depth").await?, 2);
    owner.script(&depth.unit()).await?;
    assert_eq!(
        overloads(c, "zn_queue_depth").await?,
        1,
        "the old signature is dropped"
    );
    let left: String = c
        .query_one(
            "SELECT oidvectortypes(proargtypes) FROM pg_proc WHERE proname = 'zn_queue_depth'",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(left, "integer", "the reviewed signature stays");
    Ok(())
}

// ── held tenants listed across tenants (decisions 7.1 "Held tenants listed across tenants") ──

fn held(tenant: i64) -> TenantId {
    TenantId(tenant)
}

/// The hold rows of `tenants` with `code`, as the install executor writes them.
fn holds(first: i64, last: i64, code: &str) -> String {
    format!(
        "INSERT INTO zn_tenant_hold (tenant_id, code, message) \
         SELECT g, '{code}', 'the record named k-' || g || ' broke a check' \
         FROM generate_series({first}::int8, {last}::int8) AS g;"
    )
}

#[tokio::test]
async fn the_held_listing_answers_tenant_ids_only_one_statement_a_page() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}",
            holds(1, 1, "ZN-M090"),
            holds(2, 2, "ZN-M130"),
            holds(4, 4, "not a code: free text"),
        ))
        .await?;
    let db = t.db();
    let (all, sent) = measure(db.held_tenants(None, 100)).await;
    assert_eq!(
        all?,
        vec![held(1), held(2), held(4)],
        "every held tenant, whatever its code"
    );
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    one.check("held_tenants at 3 tenants", sent)?;
    // Keyset pages: a full page means there may be more.
    assert_eq!(db.held_tenants(None, 2).await?, vec![held(1), held(2)]);
    assert_eq!(db.held_tenants(Some(TenantId(2)), 2).await?, vec![held(4)]);
    assert_eq!(db.held_tenants(Some(TenantId(4)), 2).await?, vec![]);
    // A bound out of range is refused before anything is sent.
    for limit in [0, MAX_HELD_LIMIT + 1] {
        let (refused, sent) = measure(db.held_tenants(None, limit)).await;
        assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a refused bound", sent)?;
    }
    // 10,000 more held tenants: the maximum page in one statement, the rest in the next.
    owner
        .script(&format!(
            "{}ANALYZE zn_tenant_hold",
            holds(10, 10_009, "ZN-M089")
        ))
        .await?;
    let (page, sent) = measure(db.held_tenants(None, MAX_HELD_LIMIT)).await;
    let page = page?;
    one.check("held_tenants at 10,003 tenants", sent)?;
    assert_eq!(page.len(), 10_000);
    assert_eq!(page.first(), Some(&held(1)));
    assert_eq!(page.last(), Some(&held(10_006)));
    let rest = db
        .held_tenants(page.last().copied(), MAX_HELD_LIMIT)
        .await?;
    assert_eq!(rest.len(), 3);
    assert_eq!(rest.last(), Some(&held(10_009)));
    // By the primary key, never a sequential scan of the table.
    let c = raw(t.owner_url()).await?;
    let plan: Vec<String> = c
        .query(
            "EXPLAIN SELECT h.tenant_id FROM zn_tenant_hold AS h \
             WHERE h.tenant_id > -9223372036854775808 ORDER BY h.tenant_id LIMIT 10000",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        plan.iter().all(|line| !line.contains("Seq Scan")),
        "{plan:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_held_listing_gives_no_row_data_and_runs_for_the_app_role_only() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}",
            holds(1, 1, "ZN-M090"),
            holds(2, 2, "ZN-M160")
        ))
        .await?;
    let c = raw(t.app_url()).await?;
    let code = |r: std::result::Result<Vec<tokio_postgres::Row>, tokio_postgres::Error>| {
        r.err().and_then(|e| e.code().map(|s| s.code().to_owned()))
    };
    let message = c
        .query("SELECT message FROM zn_held_tenants(NULL, 10)", &[])
        .await;
    assert_eq!(code(message).as_deref(), Some("42703"), "no message");
    let hold_code = c
        .query("SELECT code FROM zn_held_tenants(NULL, 10)", &[])
        .await;
    assert_eq!(code(hold_code).as_deref(), Some("42703"), "no code");
    let seen: i64 = c
        .query_one("SELECT count(*) FROM zn_tenant_hold", &[])
        .await?
        .get(0);
    assert_eq!(
        seen, 0,
        "without a tenant the application role reads no hold"
    );
    // With a tenant set: its own hold row only, while the listing answers every tenant's id.
    c.batch_execute(&format!("BEGIN; SET LOCAL {TENANT_SETTING} = '1'"))
        .await?;
    let mine: i64 = c
        .query_one("SELECT count(*) FROM zn_tenant_hold", &[])
        .await?
        .get(0);
    let listed: i64 = c
        .query_one("SELECT count(*) FROM zn_held_tenants(NULL, 10)", &[])
        .await?
        .get(0);
    c.batch_execute("ROLLBACK").await?;
    assert_eq!((mine, listed), (1, 2));
    // Any other role is refused: one named after this test's database (roles are cluster-wide).
    let peer = format!("{}_peer", t.name());
    owner
        .script(&format!("CREATE ROLE \"{peer}\" NOLOGIN"))
        .await?;
    let o = raw(t.owner_url()).await?;
    o.batch_execute(&format!("SET ROLE \"{peer}\"")).await?;
    let refused = o
        .query("SELECT tenant_id FROM zn_held_tenants(NULL, 10)", &[])
        .await;
    o.batch_execute("RESET ROLE").await?;
    owner.script(&format!("DROP ROLE \"{peer}\"")).await?;
    assert_eq!(code(refused).as_deref(), Some("42501"), "another role");
    Ok(())
}

/// The one pager over the held listing (`Db::held_pages`, decisions 5 "Holds read once for every
/// tenant"): keyset pages in tenant order, a full page asking once more, no page past the highest
/// tenant asked about, and only the tenants the caller keeps.
#[tokio::test]
async fn the_held_pager_pages_in_order_stops_past_the_highest_asked_and_keeps_what_is_asked()
-> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}",
            holds(1, 2, "ZN-M090"),
            holds(4, 4, "ZN-M130"),
            holds(9, 9, "ZN-M089"),
        ))
        .await?;
    let db = t.db();
    let page = |statements| Budget {
        statements,
        round_trips: statements,
    };
    let (all, sent) = measure(db.held_pages(None, 2, |_| true)).await;
    assert_eq!(all?, vec![held(1), held(2), held(4), held(9)]);
    page(3).check("two full pages of 2 and the empty one after", sent)?;
    let (low, sent) = measure(db.held_pages(Some(held(3)), 2, |_| true)).await;
    assert_eq!(
        low?,
        vec![held(1), held(2)],
        "nothing past the highest asked"
    );
    page(2).check("the page reaching past 3 is the last", sent)?;
    let (exact, sent) = measure(db.held_pages(Some(held(2)), 2, |_| true)).await;
    assert_eq!(exact?, vec![held(1), held(2)]);
    page(1).check("a page ending on the highest asked is the last", sent)?;
    let (kept, sent) = measure(db.held_pages(Some(held(9)), 10, |t| t.0 % 2 == 0)).await;
    assert_eq!(kept?, vec![held(2), held(4)], "only what the caller keeps");
    page(1).check("one page while it is not full", sent)?;
    let (refused, sent) = measure(db.held_pages(None, 0, |_| true)).await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
    page(0).check("a refused page size sends nothing", sent)?;
    Ok(())
}

// ── Writer definers left out of the across check (docs/decisions.md 7.7 "Writer definers") ──

/// The across check's column 13 leaves out a definer the audit role owns that is one of
/// `ddl::WRITERS`, and, while the schema is newer, any definer it owns in the current schema with
/// the fixed search path; it still refuses a definer of any other owner, a writer's name owned by
/// another role, and the writers of an audit role that does not exist.
#[tokio::test]
async fn the_across_check_leaves_the_audit_roles_writers_to_its_own_check() -> Result {
    let (t, owner) = migrated().await?;
    let (audit, other) = (format!("{}_au", t.name()), format!("{}_o", t.name()));
    owner
        .script(&format!(
            "CREATE ROLE \"{audit}\" NOLOGIN; CREATE ROLE \"{other}\" NOLOGIN"
        ))
        .await?;
    let result = writers_left_out(&t, &owner, &audit, &other).await;
    owner
        .script(&format!(
            "DROP OWNED BY \"{audit}\", \"{other}\"; DROP ROLE \"{audit}\"; DROP ROLE \"{other}\""
        ))
        .await?;
    result
}

async fn writers_left_out(t: &TestDb, owner: &Admin, audit: &str, other: &str) -> Result {
    use zn_sql::across::{AcrossRole, Unfit};
    let across = id(DEFAULT_ACROSS_ROLE);
    let check = |audit: &str, newer: bool| {
        let audit = id(audit);
        let across = across.clone();
        async move { t.db().across_role(&across, &audit, newer).await }
    };
    let definer = |name: &str, role: &str| {
        let f = format!("FUNCTION {name}(bytea)");
        format!(
            "CREATE FUNCTION {name}(body bytea) RETURNS int8 LANGUAGE plpgsql SECURITY DEFINER \
             SET search_path = pg_catalog, pg_temp AS $f$BEGIN RETURN 1; END$f$; \
             REVOKE ALL ON {f} FROM PUBLIC; ALTER {f} OWNER TO \"{role}\""
        )
    };
    let other_definer =
        |name: &str| AcrossRole::Unfit(Unfit::OtherDefiner(format!("public.{name}(bytea)")));
    assert_eq!(check(audit, false).await?, AcrossRole::Fit);
    owner.script(&definer("zn_audit_append", audit)).await?;
    assert_eq!(check(audit, false).await?, AcrossRole::Fit, "a writer");
    let gone = format!("{}_none", t.name());
    assert_eq!(
        check(&gone, false).await?,
        other_definer("zn_audit_append"),
        "no audit role: nothing left out"
    );
    owner.script(&definer("zn_t_next", audit)).await?;
    assert_eq!(
        check(audit, false).await?,
        other_definer("zn_t_next"),
        "not a writer, not newer"
    );
    assert_eq!(
        check(audit, true).await?,
        AcrossRole::Fit,
        "a newer release's writer, judged by the audit role's check"
    );
    owner
        .script("ALTER FUNCTION zn_t_next(bytea) SET search_path = public")
        .await?;
    assert_eq!(check(audit, true).await?, other_definer("zn_t_next"));
    owner.script("DROP FUNCTION zn_t_next(bytea)").await?;
    owner
        .script(&format!(
            "ALTER FUNCTION zn_audit_append(bytea) OWNER TO \"{other}\""
        ))
        .await?;
    assert_eq!(
        check(audit, true).await?,
        other_definer("zn_audit_append"),
        "a writer's name owned by another role"
    );
    owner.script(&definer("zn_t_more", other)).await?;
    owner.script("DROP FUNCTION zn_audit_append(bytea)").await?;
    assert_eq!(
        check(audit, true).await?,
        other_definer("zn_t_more"),
        "a definer of any other owner"
    );
    Ok(())
}

// ── delete jobs listed across tenants (decisions 7.1 "Delete jobs listed across tenants") ──

/// Delete jobs of `tenants` on `model` in `state`, `n` per tenant, as a job's start writes them.
fn cascades(first: i64, last: i64, model: &str, state: &str, n: u32) -> String {
    format!(
        "INSERT INTO zn_cascade (tenant_id, model, state, edges) \
         SELECT g, '{model}', '{state}', decode(repeat('ab', 32), 'hex') \
         FROM generate_series({first}::int8, {last}::int8) AS g, generate_series(1, {n});"
    )
}

fn names(models: &[&str]) -> Vec<String> {
    models.iter().map(|m| (*m).to_owned()).collect()
}

fn none_sent(sent: zn_testkit::Counts, what: &str) -> Result {
    Ok(Budget {
        statements: 0,
        round_trips: 0,
    }
    .check(what, sent)?)
}

#[tokio::test]
async fn the_cascade_listing_answers_tenants_with_a_live_job_of_the_tables_one_statement_a_page()
-> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}{}{}{}{}{}{}",
            cascades(1, 1, "zt_a", "walking", 1),
            cascades(2, 2, "zt_a", "done", 1),
            cascades(3, 3, "zt_a", "refused", 1),
            cascades(4, 4, "zt_b", "blocked", 1),
            cascades(5, 5, "zt_c", "deleting", 1),
            cascades(6, 6, "zt_a", "fencing", 1),
            cascades(6, 6, "zt_a", "checking", 2),
            cascades(6, 6, "zt_b", "deleting", 1),
            cascades(7, 7, "zt_b", "checking", 1),
        ))
        .await?;
    let db = t.db();
    let ab = names(&["zt_a", "zt_b"]);
    let (all, sent) = measure(db.cascade_tenants(&ab, None, 100)).await;
    let ids = |v: &[i64]| v.iter().map(|t| TenantId(*t)).collect::<Vec<_>>();
    assert_eq!(
        all?,
        ids(&[1, 4, 6, 7]),
        "every live state, each tenant once; done, refused and other tables are not listed"
    );
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    one.check("cascade_tenants at 7 tenants", sent)?;
    assert_eq!(
        db.cascade_tenants(&names(&["zt_c"]), None, 100).await?,
        ids(&[5])
    );
    assert_eq!(
        db.cascade_tenants(&names(&["zt_none"]), None, 100).await?,
        ids(&[])
    );
    // Keyset pages: a full page means there may be more.
    assert_eq!(db.cascade_tenants(&ab, None, 2).await?, ids(&[1, 4]));
    assert_eq!(
        db.cascade_tenants(&ab, Some(TenantId(4)), 2).await?,
        ids(&[6, 7])
    );
    assert_eq!(
        db.cascade_tenants(&ab, Some(TenantId(7)), 2).await?,
        ids(&[])
    );
    // No table named lists nothing and sends nothing; a bound out of range sends nothing either.
    let (empty, sent) = measure(db.cascade_tenants(&[], None, 100)).await;
    assert_eq!(empty?, ids(&[]));
    none_sent(sent, "no table named")?;
    for limit in [0, MAX_CASCADE_LIMIT + 1] {
        let (refused, sent) = measure(db.cascade_tenants(&ab, None, limit)).await;
        assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
        none_sent(sent, "a refused limit")?;
    }
    let most: Vec<String> = (0..MAX_CASCADE_MODELS).map(|n| format!("zt_{n}")).collect();
    assert_eq!(db.cascade_tenants(&most, None, 10).await?, ids(&[]));
    let more: Vec<String> = (0..=MAX_CASCADE_MODELS)
        .map(|n| format!("zt_{n}"))
        .collect();
    let (refused, sent) = measure(db.cascade_tenants(&more, None, 10)).await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
    none_sent(sent, "too many tables")?;
    // The pager: keyset pages in tenant order, only what the caller keeps.
    let (paged, sent) = measure(db.cascade_pages(&ab, 2, |_| true)).await;
    assert_eq!(paged?, ids(&[1, 4, 6, 7]));
    Budget {
        statements: 3,
        round_trips: 3,
    }
    .check("two full pages of 2 and the empty one after", sent)?;
    assert_eq!(
        db.cascade_pages(&ab, 10, |t| t.0 % 2 == 0).await?,
        ids(&[4, 6])
    );
    cascade_at_scale(&t, &owner, &ab).await
}

/// 10,000 more tenants with a live job, and many finished ones: the maximum page in one
/// statement, the rest in the next, and the body reads the live index, never the whole table.
async fn cascade_at_scale(t: &TestDb, owner: &Admin, ab: &[String]) -> Result {
    let db = t.db();
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    owner
        .script(&format!(
            "{}{}ANALYZE zn_cascade",
            cascades(10, 10_009, "zt_a", "walking", 1),
            cascades(10, 10_009, "zt_a", "done", 5),
        ))
        .await?;
    let (page, sent) = measure(db.cascade_tenants(ab, None, MAX_CASCADE_LIMIT)).await;
    let page = page?;
    one.check("cascade_tenants at 10,004 tenants", sent)?;
    assert_eq!(page.len(), 10_000);
    assert_eq!(page.first(), Some(&TenantId(1)));
    assert_eq!(page.last(), Some(&TenantId(10_005)));
    let rest = db
        .cascade_tenants(ab, page.last().copied(), MAX_CASCADE_LIMIT)
        .await?;
    assert_eq!(rest.len(), 4);
    assert_eq!(rest.last(), Some(&TenantId(10_009)));
    // The body itself reads the live index, never a sequential scan of the table.
    let body = CASCADE_TENANTS_BODY
        .replace("$1", "ARRAY['zt_a', 'zt_b']")
        .replace("$2", "NULL::int8")
        .replace("$3", "10000")
        .replace(';', "");
    let c = raw(t.owner_url()).await?;
    let plan: Vec<String> = c
        .query(&format!("EXPLAIN {body}"), &[])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        plan.iter().all(|line| !line.contains("Seq Scan")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|line| line.contains("zn_cascade__live__ix")),
        "{plan:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_cascade_listing_gives_no_row_data_and_runs_for_the_app_role_only() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}",
            cascades(1, 1, "zt_a", "walking", 1),
            cascades(2, 2, "zt_a", "checking", 1)
        ))
        .await?;
    let c = raw(t.app_url()).await?;
    let code = |r: std::result::Result<Vec<tokio_postgres::Row>, tokio_postgres::Error>| {
        r.err().and_then(|e| e.code().map(|s| s.code().to_owned()))
    };
    let call = "FROM zn_cascade_tenants(ARRAY['zt_a'], NULL, 10)";
    for column in ["model", "state", "cursor", "starter"] {
        let read = c.query(&format!("SELECT {column} {call}"), &[]).await;
        assert_eq!(code(read).as_deref(), Some("42703"), "no {column}");
    }
    let seen: i64 = c
        .query_one("SELECT count(*) FROM zn_cascade", &[])
        .await?
        .get(0);
    assert_eq!(
        seen, 0,
        "without a tenant the application role reads no job"
    );
    // With a tenant set: its own job only, while the listing answers every tenant's id.
    c.batch_execute(&format!("BEGIN; SET LOCAL {TENANT_SETTING} = '1'"))
        .await?;
    let mine: i64 = c
        .query_one("SELECT count(*) FROM zn_cascade", &[])
        .await?
        .get(0);
    let listed: i64 = c
        .query_one(&format!("SELECT count(*) {call}"), &[])
        .await?
        .get(0);
    c.batch_execute("ROLLBACK").await?;
    assert_eq!((mine, listed), (1, 2));
    // The limit is clamped inside the function too, whatever the caller sends.
    let clamped: i64 = c
        .query_one(
            "SELECT count(*) FROM zn_cascade_tenants(ARRAY['zt_a'], NULL, 0)",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(clamped, 1, "a limit below 1 reads as 1");
    let peer = format!("{}_peer", t.name());
    owner
        .script(&format!("CREATE ROLE \"{peer}\" NOLOGIN"))
        .await?;
    let o = raw(t.owner_url()).await?;
    o.batch_execute(&format!("SET ROLE \"{peer}\"")).await?;
    let refused = o.query(&format!("SELECT tenant_id {call}"), &[]).await;
    o.batch_execute("RESET ROLE").await?;
    owner.script(&format!("DROP ROLE \"{peer}\"")).await?;
    assert_eq!(code(refused).as_deref(), Some("42501"), "another role");
    Ok(())
}

// ── the install's keys (decisions 5 "The install waits for delete jobs") ──

/// A delete job's start holds the edge key shared for its transaction: while the install holds it
/// exclusive the start's guard raises `ZNV01` at once (no wait), and while a start holds it the
/// install's try answers `false`; the install's unlock tells whether it held the key.
#[tokio::test]
async fn the_edge_key_stops_a_start_while_the_install_holds_it_and_the_install_waits_for_starts()
-> Result {
    let (t, _owner) = migrated().await?;
    let db = t.db();
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    // A start alone takes the key shared; two starts share it.
    let start = db.begin(TenantId(1)).await?;
    let (held, sent) = measure(start.edge_guard(7)).await;
    held?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the start's guard", sent)?;
    let other = db.begin(TenantId(2)).await?;
    other.edge_guard(7).await?;
    assert!(
        !m.try_edge_lock().await?,
        "a start in flight holds it shared"
    );
    start.commit().await?;
    other.rollback().await?;
    // Both ended: the install takes it, and a start's guard now refuses with its op.
    assert!(m.try_edge_lock().await?);
    let refused = db.begin(TenantId(1)).await?;
    let verdict = refused.edge_guard(7).await;
    refused.rollback().await?;
    match verdict {
        Err(DbError::Verdict { verdict, op, ids }) => {
            assert_eq!(
                (verdict, op, ids),
                (Verdict::Missing, 7, vec![0]),
                "the op, and id 0: no record"
            );
        }
        other => return Err(format!("expected ZNV01, got {other:?}").into()),
    }
    assert!(m.unlock_edge().await?, "the install held it");
    assert!(!m.unlock_edge().await?, "held no more");
    let again = db.begin(TenantId(1)).await?;
    again.edge_guard(7).await?;
    again.commit().await?;
    Ok(())
}

/// The install holds each tenant's phase key shared; a delete job moving into the phase that
/// relies on computed values takes it exclusive for a moment, so the install's try answers
/// `false` while one moves, and `true` for every other tenant.
#[tokio::test]
async fn the_phase_key_is_per_tenant_and_shared_between_installs() -> Result {
    let (t, owner) = migrated().await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let peer = Migrator::connect(t.owner_url(), 2000).await?;
    assert!(m.try_phase_shared(TenantId(1)).await?);
    assert!(peer.try_phase_shared(TenantId(1)).await?, "shared");
    assert!(peer.unlock_phase_shared(TenantId(1)).await?);
    assert!(
        !peer.unlock_phase_shared(TenantId(1)).await?,
        "held no more"
    );
    assert!(m.unlock_phase_shared(TenantId(1)).await?);
    // A job moving holds tenant 1's key exclusive: the install cannot take it, tenant 2's it can.
    let c = raw(t.owner_url()).await?;
    c.batch_execute(
        "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('zn_cascade:' || 1::text, 0))",
    )
    .await?;
    assert!(!m.try_phase_shared(TenantId(1)).await?, "a job is moving");
    assert!(m.try_phase_shared(TenantId(2)).await?);
    assert!(m.unlock_phase_shared(TenantId(2)).await?);
    c.batch_execute("COMMIT").await?;
    assert!(m.try_phase_shared(TenantId(1)).await?, "it moved");
    assert!(m.unlock_phase_shared(TenantId(1)).await?);
    // The delete action of a foreign key, as Postgres holds it; none when it is not there.
    let table = id(VALUE_TABLE);
    assert_eq!(
        m.fk_action(&table, &id("zn_cascade_value__job__fk"))
            .await?,
        Some('c')
    );
    assert_eq!(
        m.fk_action(&table, &id("zn_cascade_value__key__pk"))
            .await?,
        None
    );
    assert_eq!(
        m.fk_action(&id("zt_none"), &id("zt_none__a__fk")).await?,
        None
    );
    owner
        .script(
            "ALTER TABLE zn_cascade_value DROP CONSTRAINT zn_cascade_value__job__fk, \
             ADD CONSTRAINT zn_cascade_value__job__fk FOREIGN KEY (tenant_id, job) \
             REFERENCES zn_cascade (tenant_id, id)",
        )
        .await?;
    assert_eq!(
        m.fk_action(&table, &id("zn_cascade_value__job__fk"))
            .await?,
        Some('a'),
        "an action changed outside the planner is seen"
    );
    Ok(())
}

#[tokio::test]
async fn the_cascade_pager_lists_any_number_of_tables_in_slices() -> Result {
    let (t, owner) = migrated().await?;
    // 1,001 tables: tenant 3 has a job in the first slice and in the second, tenant 4 in the first,
    // tenant 5 in the second alone (the 1,001st table).
    owner
        .script(&format!(
            "{}{}{}{}",
            cascades(3, 3, "zt_0", "walking", 1),
            cascades(3, 3, "zt_1000", "checking", 1),
            cascades(4, 4, "zt_500", "deleting", 1),
            cascades(5, 5, "zt_1000", "blocked", 1),
        ))
        .await?;
    let more: Vec<String> = (0..=MAX_CASCADE_MODELS)
        .map(|n| format!("zt_{n}"))
        .collect();
    let ids = |v: &[i64]| v.iter().map(|t| TenantId(*t)).collect::<Vec<_>>();
    let (paged, sent) = measure(t.db().cascade_pages(&more, 10, |_| true)).await;
    assert_eq!(paged?, ids(&[3, 4, 5]), "each tenant once, in order");
    Budget {
        statements: 2,
        round_trips: 2,
    }
    .check("one page in each of two slices", sent)?;
    assert_eq!(
        t.db().cascade_pages(&more, 10, |t| t.0 != 4).await?,
        ids(&[3, 5])
    );
    Ok(())
}

#[test]
fn the_listing_reads_the_live_states_and_the_install_uses_the_shared_ones() {
    use zn_sql::cascade::{BEFORE_NO_RETURN, LIVE, PHASE};
    let lists: Vec<Vec<&str>> = CASCADE_TENANTS_BODY
        .split("c.state IN (")
        .skip(1)
        .map(|rest| {
            rest.split(')')
                .next()
                .unwrap_or_default()
                .split(", ")
                .map(|s| s.trim_matches('\''))
                .collect()
        })
        .collect();
    assert_eq!(lists.len(), 2, "both descents of the walk name the states");
    for list in &lists {
        assert_eq!(
            list.as_slice(),
            LIVE,
            "the body's states are the live index's"
        );
    }
    assert!(
        PHASE
            .iter()
            .chain(&BEFORE_NO_RETURN)
            .all(|s| LIVE.contains(s))
    );
}

// ── what the jobs loop's relist reads from the listing (#733) ──

#[tokio::test]
async fn the_ready_half_answers_what_the_relist_reads() -> Result {
    let (t, owner) = migrated().await?;
    let mut setup = String::new();
    for tenant in [21, 23, 25] {
        setup.push_str(&jobs(tenant, 1, "ready", -60));
    }
    owner.script(&setup).await?;
    let ready = |d: &Due| -> Vec<i64> {
        d.tenants
            .iter()
            .filter(|t| t.ready > 0)
            .map(|t| t.tenant.0)
            .collect()
    };
    // Fewer due tenants than the limit, from the start: all of them, and the last one answered.
    let all = listing(t.db(), None, 10, 100).await?;
    assert_eq!(
        (ready(&all), all.resume.ready),
        (vec![21, 23, 25], Some(TenantId(25)))
    );
    // From a marker that holds no job, round the circle: the last tenant before it, in the walk's
    // order, is answered (so the relist sees the wrap on its next listing, and a short page is
    // never full).
    let round = listing(t.db(), Some(24), 10, 100).await?;
    assert_eq!(
        (ready(&round), round.resume.ready),
        (vec![21, 23, 25], Some(TenantId(23)))
    );
    // At the limit: exactly the limit's tenants (what makes a page full), and the last answered.
    let full = listing(t.db(), Some(22), 2, 100).await?;
    assert_eq!(
        (ready(&full), full.resume.ready),
        (vec![23, 25], Some(TenantId(25)))
    );
    Ok(())
}

/// A delete job's move into `checking` holds the contract lock shared and its tenant's phase key
/// exclusive for its transaction, in one statement: while the install holds the lock exclusive (a
/// contract running) or the tenant's phase key shared (its data step) the move raises `ZNV01` at
/// once, and while a move is in flight the install's try of the lock answers `false`.
#[tokio::test]
async fn a_move_into_checking_and_a_contract_keep_each_other_out() -> Result {
    let (t, _owner) = migrated().await?;
    let db = t.db();
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let refused = |verdict: std::result::Result<(), DbError>| match verdict {
        Err(DbError::Verdict { verdict, op, ids }) => {
            (verdict, op, ids) == (Verdict::Missing, 9, vec![0])
        }
        _ => false,
    };
    // A move alone: one statement; the install can take neither key meanwhile.
    let moving = db.begin(TenantId(1)).await?;
    let (entered, sent) = measure(moving.phase_entry(9)).await;
    entered?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the move's entry", sent)?;
    assert!(!m.try_contract_lock().await?, "a move in flight");
    assert!(!m.try_phase_shared(TenantId(1)).await?, "the tenant moving");
    // Another tenant's move shares the lock.
    let other = db.begin(TenantId(2)).await?;
    other.phase_entry(9).await?;
    other.rollback().await?;
    moving.commit().await?;
    // The install holds the lock: a move is refused with its op.
    assert!(m.try_contract_lock().await?);
    let tx = db.begin(TenantId(1)).await?;
    let verdict = tx.phase_entry(9).await;
    tx.rollback().await?;
    assert!(refused(verdict), "refused while a contract runs");
    assert!(m.unlock_contract().await?, "the install held it");
    assert!(!m.unlock_contract().await?, "held no more");
    // The install's data half on tenant 1: its move is refused, tenant 2's goes on.
    assert!(m.try_phase_shared(TenantId(1)).await?);
    let tx = db.begin(TenantId(1)).await?;
    let verdict = tx.phase_entry(9).await;
    tx.rollback().await?;
    assert!(refused(verdict), "refused during the tenant's data step");
    let tx = db.begin(TenantId(2)).await?;
    tx.phase_entry(9).await?;
    tx.commit().await?;
    assert!(m.unlock_phase_shared(TenantId(1)).await?);
    let tx = db.begin(TenantId(1)).await?;
    tx.phase_entry(9).await?;
    tx.commit().await?;
    Ok(())
}

// ── parked jobs listed across tenants (decisions 7.1 "Parked jobs listed across tenants", #753) ──

/// `n` jobs of each tenant from `first` to `last` in `state`, as a lease parks them.
fn jobs_in(first: i64, last: i64, state: &str, n: u32) -> String {
    format!(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state) \
         SELECT g, 'test:secret-kind', '{{\"note\": \"payload text\"}}', 5, '{state}' \
         FROM generate_series({first}::int8, {last}::int8) AS g, generate_series(1, {n});"
    )
}

#[tokio::test]
async fn parked_definer_keyset_after_and_limit_refused_before_send() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}{}",
            jobs_in(1, 1, "parked", 3),
            jobs_in(2, 2, "ready", 2),
            jobs_in(4, 4, "parked", 1),
            jobs_in(5, 5, "dead", 1),
        ))
        .await?;
    let db = t.db();
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    let (all, sent) = measure(db.parked_tenants(None, 100)).await;
    assert_eq!(all?, vec![TenantId(1), TenantId(4)], "parked jobs only");
    one.check("parked_tenants at 2 tenants", sent)?;
    assert_eq!(db.parked_tenants(None, 1).await?, vec![TenantId(1)]);
    assert_eq!(
        db.parked_tenants(Some(TenantId(1)), 1).await?,
        vec![TenantId(4)]
    );
    assert_eq!(db.parked_tenants(Some(TenantId(4)), 1).await?, vec![]);
    for limit in [0, MAX_PARKED_LIMIT + 1] {
        let (refused, sent) = measure(db.parked_tenants(None, limit)).await;
        assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a refused bound", sent)?;
    }
    Ok(())
}

#[tokio::test]
async fn parked_definer_tenant_ids_only_column_privileges_and_app_role_only() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}",
            jobs_in(1, 1, "parked", 1),
            jobs_in(2, 2, "parked", 1)
        ))
        .await?;
    let c = raw(t.app_url()).await?;
    let code = |r: std::result::Result<Vec<tokio_postgres::Row>, tokio_postgres::Error>| {
        r.err().and_then(|e| e.code().map(|s| s.code().to_owned()))
    };
    let call = "FROM zn_parked_tenants(NULL, 10)";
    for column in ["kind", "payload", "state", "id"] {
        let read = c.query(&format!("SELECT {column} {call}"), &[]).await;
        assert_eq!(code(read).as_deref(), Some("42703"), "no {column}");
    }
    let seen: i64 = c
        .query_one("SELECT count(*) FROM zn_job", &[])
        .await?
        .get(0);
    assert_eq!(
        seen, 0,
        "without a tenant the application role reads no job"
    );
    c.batch_execute(&format!("BEGIN; SET LOCAL {TENANT_SETTING} = '1'"))
        .await?;
    let mine: i64 = c
        .query_one("SELECT count(*) FROM zn_job", &[])
        .await?
        .get(0);
    let listed: i64 = c
        .query_one(&format!("SELECT count(*) {call}"), &[])
        .await?
        .get(0);
    c.batch_execute("ROLLBACK").await?;
    assert_eq!((mine, listed), (1, 2));
    let clamped: i64 = c
        .query_one("SELECT count(*) FROM zn_parked_tenants(NULL, 0)", &[])
        .await?
        .get(0);
    assert_eq!(clamped, 1, "a limit below 1 reads as 1");
    // The across role reads the queue's listed columns only, never a payload or a kind.
    let o = raw(t.owner_url()).await?;
    o.batch_execute(&format!("SET ROLE \"{DEFAULT_ACROSS_ROLE}\""))
        .await?;
    let payload = o.query("SELECT payload FROM zn_job LIMIT 1", &[]).await;
    let kind = o.query("SELECT kind FROM zn_job LIMIT 1", &[]).await;
    o.batch_execute("RESET ROLE").await?;
    assert_eq!(code(payload).as_deref(), Some("42501"), "no payload");
    assert_eq!(code(kind).as_deref(), Some("42501"), "no kind");
    let peer = format!("{}_peer", t.name());
    owner
        .script(&format!("CREATE ROLE \"{peer}\" NOLOGIN"))
        .await?;
    o.batch_execute(&format!("SET ROLE \"{peer}\"")).await?;
    let refused = o.query(&format!("SELECT tenant_id {call}"), &[]).await;
    o.batch_execute("RESET ROLE").await?;
    owner.script(&format!("DROP ROLE \"{peer}\"")).await?;
    assert_eq!(code(refused).as_deref(), Some("42501"), "another role");
    Ok(())
}

/// One descent per listed tenant, whatever its number of parked jobs: beside 100,000 parked jobs
/// of one tenant and every other state of the queue, a page of 10,003 tenants is one statement,
/// and the body reads the parked index, never a sequential scan.
#[tokio::test]
async fn parked_definer_one_descent_per_tenant_and_a_page_of_10000() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "{}{}{}{}ANALYZE zn_job",
            jobs_in(1, 1, "parked", 100_000),
            jobs_in(2, 10_003, "parked", 1),
            jobs_in(1, 2_000, "ready", 5),
            jobs_in(1, 2_000, "done", 5),
        ))
        .await?;
    let db = t.db();
    let (page, sent) = measure(db.parked_tenants(None, MAX_PARKED_LIMIT)).await;
    let page = page?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("parked_tenants at 10,003 tenants", sent)?;
    assert_eq!(page.len(), 10_000);
    assert_eq!(page.last(), Some(&TenantId(10_000)));
    let rest = db
        .parked_tenants(page.last().copied(), MAX_PARKED_LIMIT)
        .await?;
    assert_eq!(
        rest,
        vec![TenantId(10_001), TenantId(10_002), TenantId(10_003)]
    );
    let body = PARKED_TENANTS_BODY
        .replace("$1", "NULL::int8")
        .replace("$2", "10000")
        .replace(';', "");
    let c = raw(t.owner_url()).await?;
    let plan: Vec<String> = c
        .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {body}"), &[])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        plan.iter().all(|line| !line.contains("Seq Scan")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|line| line.contains("zn_job__parked_kind__ix")),
        "{plan:?}"
    );
    // The first tenant's 100,000 jobs cost one descent: the whole walk stays in the low tens of
    // thousands of buffers (three or four per tenant), far below one per parked job.
    let first = plan
        .iter()
        .find_map(|l| l.trim_start().strip_prefix("Buffers:"))
        .ok_or_else(|| format!("no buffers: {plan:?}"))?;
    let top: u64 = first
        .split_whitespace()
        .filter_map(|part| {
            part.strip_prefix("hit=")
                .or_else(|| part.strip_prefix("read="))
                .and_then(|n| n.trim_end_matches(',').parse::<u64>().ok())
        })
        .sum();
    assert!(top < 60_000, "{top} buffers: {plan:?}");
    Ok(())
}

// ── tenants behind a release listed across tenants (decisions 7.1, #849) ──

/// `n` tenants more in `zn_tenant` (ids from 1 in a fresh database).
fn tenants(n: u32) -> String {
    format!("INSERT INTO zn_tenant (name) SELECT 'tenant ' || g FROM generate_series(1, {n}) AS g;")
}

/// A release recorded `secs` from now (0: now) for the target of `key` (`None`: recorded before the
/// key was); its id.
async fn release(c: &Client, secs: i32, key: Option<&str>) -> Result<i64> {
    let key = key.map_or_else(|| "NULL".to_owned(), |k| format!("'{k}'"));
    let sql = format!(
        "INSERT INTO zn_schema_release (phase, plan_sha256, state, created_at, sync_sha256) \
         VALUES ('expanded', 'p', '{{}}', now() + make_interval(secs => {secs}), {key}) \
         RETURNING id"
    );
    Ok(c.query_one(&sql, &[]).await?.get(0))
}

/// `tenant`'s data half finished `secs` from now (negative: before).
fn synced(tenant: i64, secs: i64) -> String {
    format!(
        "INSERT INTO zn_tenant_sync (tenant_id, sync_sha256, synced_at) \
         VALUES ({tenant}, 'k', now() + make_interval(secs => {secs})) \
         ON CONFLICT (tenant_id) DO UPDATE SET synced_at = EXCLUDED.synced_at;"
    )
}

fn ids(list: &[i64]) -> Vec<TenantId> {
    list.iter().copied().map(TenantId).collect()
}

/// Behind: no finished data half, or one recorded before the release was (a tenant created after
/// the release and never moved included), held or not (the install leaves out the tenants the
/// holds' rule names itself), each listed once; a release that is not there leaves every tenant
/// behind. The walk is a keyset page of tenants with a marker row, and a bound out of range is refused before
/// anything is sent.
#[tokio::test]
async fn behind_definer_lists_the_tenants_without_a_finished_data_half_since_held_or_not() -> Result
{
    let (t, owner) = migrated().await?;
    let c = raw(t.owner_url()).await?;
    owner.script(&tenants(4)).await?;
    let r = release(&c, 0, None).await?;
    // 1 finished after the release, 2 before it, 3 never; 4 is held (and never finished, as a held
    // tenant), listed all the same; 5 is created after the release and never moved; 6 finished
    // after it.
    owner
        .script(&format!(
            "{}{}{}{}{}",
            synced(1, 1),
            synced(2, -60),
            tenants(2),
            synced(6, 1),
            "SELECT set_config('zn.tenant_id', '4', false); \
             INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES (4, 'ZN-M089', 'held');",
        ))
        .await?;
    let db = t.db();
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    let (page, sent) = measure(db.behind_tenants(r, None, 100)).await;
    let page = page?;
    one.check("behind_tenants at 6 tenants", sent)?;
    assert_eq!(page.tenants, ids(&[2, 3, 4, 5]), "{page:?}");
    assert_eq!((page.last, page.walked), (Some(TenantId(6)), 6));
    // Pages of two tenants walked, each with its marker; the walk after the last is empty.
    let mut walks = Vec::new();
    let mut after = None;
    loop {
        let walk = db.behind_tenants(r, after, 2).await?;
        walks.push((walk.tenants.clone(), walk.walked));
        if walk.walked < 2 {
            break;
        }
        after = walk.last;
    }
    assert_eq!(
        walks,
        [
            (ids(&[2]), 2),
            (ids(&[3, 4]), 2),
            (ids(&[5]), 2),
            (ids(&[]), 0)
        ]
    );
    let none = db.behind_tenants(r, Some(TenantId(6)), 2).await?;
    assert_eq!((none.tenants, none.last, none.walked), (vec![], None, 0));
    assert_eq!(db.behind_pages(r, 2).await?, ids(&[2, 3, 4, 5]));
    // A release recorded after every finished target, or one that is not there: every tenant.
    let every = ids(&[1, 2, 3, 4, 5, 6]);
    let later = release(&c, 3_600, None).await?;
    assert_eq!(db.behind_pages(later, 100).await?, every);
    assert_eq!(db.behind_pages(later + 1_000, 100).await?, every);
    // A release recorded later for the target tenants 1, 2 and 6 finished (key `k`): they ran every
    // data step of its target before it was recorded, so none of them is behind it; tenants 3, 4
    // and 5 (no row) are. Another key is judged by time alone.
    let same = release(&c, 3_600, Some("k")).await?;
    assert_eq!(db.behind_pages(same, 100).await?, ids(&[3, 4, 5]));
    let other = release(&c, 3_600, Some("other")).await?;
    assert_eq!(db.behind_pages(other, 100).await?, every);
    for limit in [0, MAX_BEHIND_LIMIT + 1] {
        let (refused, sent) = measure(db.behind_tenants(r, None, limit)).await;
        assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S390"));
        Budget {
            statements: 0,
            round_trips: 0,
        }
        .check("a refused bound", sent)?;
    }
    Ok(())
}

/// Tenant ids and counts only: no other column of the listing, the across role reads only the
/// columns granted (never a tenant's name or status, a plan, a release's state or a hold's
/// message; the keys it reads are SHA-256 hashes), and another role
/// may not call it. (That the application role reaches no control table is the server's start
/// check, `ZN-H434`; this harness grants it the tables it makes.)
#[tokio::test]
async fn behind_definer_gives_tenant_ids_only_to_the_app_role_only() -> Result {
    let (t, owner) = migrated().await?;
    let o = raw(t.owner_url()).await?;
    owner.script(&tenants(2)).await?;
    let r = release(&o, 0, None).await?;
    let c = raw(t.app_url()).await?;
    let code = |r: std::result::Result<Vec<tokio_postgres::Row>, tokio_postgres::Error>| {
        r.err().and_then(|e| e.code().map(|s| s.code().to_owned()))
    };
    let call = format!("FROM zn_behind_tenants({r}, NULL, 10)");
    for column in [
        "name",
        "status",
        "sync_sha256",
        "synced_at",
        "plan_sha256",
        "id",
    ] {
        let read = c.query(&format!("SELECT {column} {call}"), &[]).await;
        assert_eq!(code(read).as_deref(), Some("42703"), "no {column}");
    }
    let listed: i64 = c
        .query_one(&format!("SELECT count(*) {call}"), &[])
        .await?
        .get(0);
    assert_eq!(listed, 3, "two tenants behind and the marker");
    o.batch_execute(&format!("SET ROLE \"{DEFAULT_ACROSS_ROLE}\""))
        .await?;
    let mut reads = Vec::new();
    for (column, table) in [
        ("name", "zn_tenant"),
        ("status", "zn_tenant"),
        ("plan_sha256", "zn_schema_release"),
        ("phase", "zn_schema_release"),
        ("state", "zn_schema_release"),
        ("message", "zn_tenant_hold"),
    ] {
        let read = o
            .query(&format!("SELECT {column} FROM {table} LIMIT 1"), &[])
            .await;
        reads.push((column, code(read)));
    }
    o.batch_execute("RESET ROLE").await?;
    for (column, read) in reads {
        assert_eq!(
            read.as_deref(),
            Some("42501"),
            "the across role reads no {column}"
        );
    }
    let peer = format!("{}_peer", t.name());
    owner
        .script(&format!("CREATE ROLE \"{peer}\" NOLOGIN"))
        .await?;
    o.batch_execute(&format!("SET ROLE \"{peer}\"")).await?;
    let refused = o.query(&format!("SELECT tenant_id {call}"), &[]).await;
    o.batch_execute("RESET ROLE").await?;
    owner.script(&format!("DROP ROLE \"{peer}\"")).await?;
    assert_eq!(code(refused).as_deref(), Some("42501"), "another role");
    Ok(())
}

/// One statement per 10,000 tenants walked, and one more when their number is a multiple of it:
/// 1 for none and for 9,999, 2 for 10,000 and 10,001. A walk of 10,000 tenants with every one
/// behind reads a bounded number of buffers (a few per tenant: its index entry, and a probe of the
/// finished targets' primary key). The plans inside the function, as a call runs them, probe keys
/// and scan no table, the generic plan too.
#[tokio::test]
async fn behind_definer_walks_10000_tenants_a_statement() -> Result {
    let (t, owner) = migrated().await?;
    let c = raw(t.owner_url()).await?;
    let r = release(&c, 0, None).await?;
    let db = t.db();
    let mut made = 0;
    for (n, statements) in [(0, 1), (9_999, 1), (10_000, 2), (10_001, 2)] {
        owner.script(&tenants(n - made)).await?;
        made = n;
        let (behind, sent) = measure(db.behind_pages(r, MAX_BEHIND_LIMIT)).await;
        assert_eq!(behind?.len(), n as usize, "every tenant behind at {n}");
        Budget {
            statements,
            round_trips: statements,
        }
        .check(&format!("behind_pages at {n} tenants"), sent)?;
    }
    // Most tenants up to date and some held, as in a real database: the held ones are listed too,
    // and the finished targets are probed by their key, never scanned.
    owner
        .script(&format!(
            "INSERT INTO zn_tenant_sync (tenant_id, sync_sha256, synced_at) \
             SELECT g, 'k', now() + interval '1 minute' FROM generate_series(1, 9000) AS g; \
             {}ANALYZE zn_tenant, zn_tenant_sync",
            holds(9_001, 9_100, "ZN-M089")
        ))
        .await?;
    assert_eq!(db.behind_pages(r, MAX_BEHIND_LIMIT).await?.len(), 1_001);
    // The plans inside the function, as a call runs them: auto_explain logs each statement the call
    // runs, at NOTICE so this session receives it. A walk of 1,500 tenants a call takes 7 calls,
    // past the 5 custom plans after which the plan cache may keep a generic one; a walk with the
    // generic plan forced proves that one too.
    let (e, notices) = noticed(t.owner_url()).await?;
    e.batch_execute(
        "LOAD 'auto_explain'; SET auto_explain.log_min_duration = 0; \
         SET auto_explain.log_nested_statements = on; SET auto_explain.log_analyze = on; \
         SET auto_explain.log_buffers = on; SET auto_explain.log_level = notice",
    )
    .await?;
    let call = e
        .prepare("SELECT tenant_id, walked FROM zn_behind_tenants($1::int8, $2::int8, $3::int4)")
        .await?;
    for mode in ["auto", "force_generic_plan"] {
        e.batch_execute(&format!("SET plan_cache_mode = {mode}"))
            .await?;
        let (mut after, mut listed, mut calls) = (None::<i64>, 0, 0);
        loop {
            let rows = e.query(&call, &[&r, &after, &1_500_i32]).await?;
            calls += 1;
            let marker = rows.last().ok_or("no marker")?;
            listed += rows.len() - 1;
            if marker.get::<_, i32>(1) < 1_500 {
                break;
            }
            after = marker.get(0);
        }
        assert_eq!((listed, calls), (1_001, 7), "{mode}");
    }
    e.batch_execute("SET plan_cache_mode = auto").await?;
    e.query(&call, &[&r, &None::<i64>, &10_000_i32]).await?;
    let plans: Vec<String> = notices
        .lock()
        .map_err(|_| "notices poisoned")?
        .iter()
        .filter(|n| n.contains("zn_tenant_sync"))
        .cloned()
        .collect();
    assert_eq!(plans.len(), 15, "a plan a call: {plans:?}");
    for plan in &plans {
        for table in ["zn_tenant_sync", "zn_tenant ", "zn_schema_release"] {
            assert!(
                !plan.contains(&format!("Seq Scan on {table}")),
                "{table}: {plan}"
            );
        }
    }
    let plan: Vec<&str> = plans.last().ok_or("no plan")?.lines().collect();
    let first = plan
        .iter()
        .find_map(|l| l.trim_start().strip_prefix("Buffers:"))
        .ok_or_else(|| format!("no buffers: {plan:?}"))?;
    let top: u64 = first
        .split_whitespace()
        .filter_map(|part| {
            part.strip_prefix("hit=")
                .or_else(|| part.strip_prefix("read="))
                .and_then(|n| n.trim_end_matches(',').parse::<u64>().ok())
        })
        .sum();
    // Measured: 29,115 buffers for 10,000 tenants, 9,000 of them up to date (about 3 each), in the
    // generic plan, about 26 ms.
    assert!(top < 60_000, "{top} buffers: {plan:?}");
    Ok(())
}

/// A connection whose notices gather in the list returned with it (`auto_explain`'s plans, logged at
/// `NOTICE`).
async fn noticed(url: &str) -> Result<(Client, Arc<Mutex<Vec<String>>>)> {
    let (client, mut conn) = tokio_postgres::connect(url, NoTls).await?;
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&notices);
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| conn.poll_message(cx)).await {
            if let AsyncMessage::Notice(n) = message
                && let Ok(mut list) = sink.lock()
            {
                list.push(n.message().to_owned());
            }
        }
    });
    Ok((client, notices))
}
