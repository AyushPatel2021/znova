//! The delete job's statements against Postgres 18, run as `zn_app` (docs/decisions.md 2.2 "The
//! delete job's statements", #833 step 5a):
//!
//! 1. the edge gate passes exactly the expected foreign keys and reads the given schema only, and
//!    refuses a table of the reach that is not there (a renamed leaf);
//! 2. the start writes the job, its roots at round 0 and its queue job behind the gate in one
//!    statement, and nothing behind a failing gate;
//! 3. the walk reads at most its page per statement and resumes from the cursor; a diamond is
//!    stamped once and a cycle ends; a level is read by the round index;
//! 4. a re-walk counts the members it inserts (joiners) and removes the rows it no longer reaches
//!    (escapees) in pages, never a root;
//! 5. the fence passes only once every transaction that held an id when it started has ended;
//! 6. the move into `checking` lets one job of a tenant in, oldest first, waiting for an older job
//!    whose queue job is live (parked and running past its lease included) and not for a dead one;
//!    it refuses dead and purged jobs, waits out a purge in flight, and a dead or purged job it does
//!    not refuse (past the lock cap, or held) keeps the phase;
//! 7. an adoption takes the job once for two workers, and takes no advisory key (from zero edges,
//!    beside the install's edge lock); the jobs route reads the starter's job only;
//!    the clean-up pages remove work rows, then values, a lock cap at a time;
//! 8. every statement leads with the tenant; the across role check reads the current schema; the
//!    migration's index and check are in place, and the check counts octets as the cursor does.
mod common;

use std::error::Error;
use std::time::Duration;

use common::id;
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use zn_sql::cascade::{
    After, Ahead, Clean, Cursor, DeadRefused, JobState, MAX_CURSOR_OCTETS, MAX_LIVE_JOBS,
    MAX_REVIVALS, PhaseMove, Phased, Reach, Refusal, Revisited, Revive, Start, Started, Walk,
    WalkEdge, printed_octets,
};
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::meter::capture;
use zn_sql::param::{texts, typed};
use zn_sql::query::{Statement, TenantId};
use zn_sql::{Db, DbConfig, DbError, End, Ident, Wave};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Projects and their tasks (a task under a project, or under another task) of every tenant, as
/// the planner makes them: tenant-led keys, composite foreign keys, row-level security forced.
const SCHEMA: &str = r"
CREATE TABLE zt_project (tenant_id bigint NOT NULL, id bigint NOT NULL, PRIMARY KEY (tenant_id, id));
CREATE TABLE zt_task (
  tenant_id bigint NOT NULL, id bigint NOT NULL, project bigint, parent bigint,
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT zt_task__project__fk FOREIGN KEY (tenant_id, project)
    REFERENCES zt_project (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT zt_task__parent__fk FOREIGN KEY (tenant_id, parent)
    REFERENCES zt_task (tenant_id, id) ON DELETE CASCADE);
CREATE INDEX zt_task__project__ix ON zt_task (tenant_id, project);
CREATE INDEX zt_task__parent__ix ON zt_task (tenant_id, parent);
ALTER TABLE zt_project ENABLE ROW LEVEL SECURITY;
ALTER TABLE zt_project FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON zt_project USING ({policy}) WITH CHECK ({policy});
ALTER TABLE zt_task ENABLE ROW LEVEL SECURITY;
ALTER TABLE zt_task FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON zt_task USING ({policy}) WITH CHECK ({policy});
GRANT SELECT, INSERT, UPDATE, DELETE ON zt_project, zt_task TO {app};
";

/// The foreign keys into both tables, as a release lists them.
const EXPECTED: [&str; 2] = ["zt_task__parent__fk:c", "zt_task__project__fk:c"];

fn app_name() -> String {
    std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
}

/// The tables above, the queue, then the delete jobs' migrations as the server applies them; a
/// handle as `zn_app` whose lock cap is `cap`.
async fn migrated(cap: u32) -> Result<(TestDb, Client, Db)> {
    let setup = SCHEMA
        .replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
        .replace("{app}", &app_name());
    let t = TestDb::new("sql", &setup).await?;
    let app = AppRole::new(id(&app_name()))?;
    let across = AppRole::new(id(zn_sql::across::DEFAULT_ACROSS_ROLE))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0001-queue",
        ops: zn_sql::queue::tables(&app)?,
    })
    .await?;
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
    // The dead rows by kind, which the sweep's revisit reads (#934).
    m.apply(&FrameworkMigration {
        id: "jobs-0007-dead-kind",
        ops: zn_sql::queue::dead_kind_index()?,
    })
    .await?;
    for entry in zn_sql::wave::framework_migrations(&app)?
        .into_iter()
        .chain(zn_sql::cascade::framework_migrations(&app)?)
        .chain(zn_sql::cascade::tenant_migrations(&app, &across)?)
    {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    let owner = connect(t.owner_url()).await?;
    let mut config = DbConfig::requests(t.app_url());
    config.lock_cap = cap;
    let db = Db::connect(&config).await?;
    Ok((t, owner, db))
}

fn ident(name: &str) -> Ident {
    id(name)
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// The walk edges of a project: its tasks, then their subtasks.
struct Edges {
    project: Ident,
    task: Ident,
    by_project: Ident,
    by_parent: Ident,
}

impl Edges {
    fn new() -> Self {
        Self {
            project: ident("zt_project"),
            task: ident("zt_task"),
            by_project: ident("project"),
            by_parent: ident("parent"),
        }
    }

    fn list(&self) -> [WalkEdge<'_>; 2] {
        [
            WalkEdge {
                from: &self.project,
                table: &self.task,
                column: &self.by_project,
            },
            WalkEdge {
                from: &self.task,
                table: &self.task,
                column: &self.by_parent,
            },
        ]
    }
}

/// Starts a job of `tenant` on `model` over `roots` in one transaction; its id.
async fn start(db: &Db, tenant: i64, model: &str, roots: &[i64]) -> Result<i64> {
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let model = ident(model);
    let tx = db.begin(TenantId(tenant)).await?;
    let job = tx
        .cascade_start(&Start {
            model: &model,
            roots,
            starter: Some(5),
            edges: &[7; 32],
            reach: Reach {
                schema: "public",
                tables: &tables,
                expected: &expected,
            },
            max_attempts: 3,
            live: 8,
        })
        .await?;
    let Started::Job(job) = job else {
        return Err(format!("the gate passes: {job:?}").into());
    };
    tx.commit().await?;
    Ok(job)
}

/// What a generation did: statements sent, rows stamped and joined.
#[derive(Debug, Default, PartialEq, Eq)]
struct Generation {
    statements: u32,
    stamped: u32,
    joined: u32,
}

/// Walks the job's current generation to its end as the handler will, one walk statement per
/// transaction, each at most `cap` rows: a level's first edge starts its count of stamped rows
/// from nothing, and a level whose level before stamped nothing ends the generation.
async fn generation(db: &Db, tenant: i64, job: i64, cap: u32) -> Result<Generation> {
    let edges = Edges::new();
    let list = edges.list();
    let mut done = Generation::default();
    for _ in 0..10_000 {
        let tx = db.begin(TenantId(tenant)).await?;
        let row = tx.cascade_job(job).await?.ok_or("the job")?;
        let Some(Cursor::Walk(mut at)) = row.cursor else {
            return Err(format!("not walking: {:?}", row.cursor).into());
        };
        let level_start = at.edge == 0 && at.after.is_none();
        if level_start && at.level > 0 && at.found == 0 {
            tx.rollback().await?;
            return Ok(done);
        }
        if level_start {
            at.found = 0;
        }
        let edge = usize::try_from(at.edge)?;
        let next = if edge + 1 < list.len() {
            Walk {
                edge: at.edge + 1,
                after: None,
                ..at
            }
        } else {
            Walk {
                level: at.level + 1,
                edge: 0,
                after: None,
                ..at
            }
        };
        let walked = tx
            .cascade_walk(job, list[edge], &at, cap, &Cursor::Walk(next))
            .await?;
        assert!(walked.written && walked.hits <= cap);
        tx.commit().await?;
        done.statements += 1;
        done.stamped += walked.stamped;
        done.joined += walked.joined;
    }
    Err("the walk did not end".into())
}

/// The job's work rows as `(model, id, round)`, read by the owner.
async fn work(owner: &Client, tenant: i64, job: i64) -> Result<Vec<(String, i64, i64)>> {
    let rows = owner
        .query(
            &format!(
                "SELECT model, id, round FROM zn_cascade_work \
                 WHERE tenant_id = {tenant} AND job = {job} ORDER BY model, id"
            ),
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// One integer the owner reads.
async fn int(owner: &Client, sql: &str) -> Result<i64> {
    Ok(owner.query_one(sql, &[]).await?.get(0))
}

/// A connection as `url` says, no tenant set (the owner bypasses row-level security).
async fn connect(url: &str) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

fn parsed(text: Option<String>) -> Result<Option<serde_json::Value>> {
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

/// Moves the job to the next generation (from the roots, its first round after the last).
async fn next_generation(db: &Db, tenant: i64, job: i64) -> Result {
    let tx = db.begin(TenantId(tenant)).await?;
    let (row, sent) = measure(tx.cascade_job(job)).await;
    one("the job read", sent)?;
    let row = row?.ok_or("the job")?;
    let (moved, sent) = measure(tx.cascade_move(
        job,
        &[JobState::Walking, JobState::Fencing],
        JobState::Walking,
        &Cursor::walk_from(row.round + 1),
    ))
    .await;
    one("a state move", sent)?;
    assert!(moved?);
    tx.commit().await?;
    Ok(())
}

async fn raw(url: &str, tenant: i64) -> Result<Client> {
    let client = connect(url).await?;
    client
        .batch_execute(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false)"
        ))
        .await?;
    Ok(client)
}

// ── 1. the edge gate ──

#[tokio::test]
async fn edges_match_equal_passes_any_difference_refuses() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let tables = strings(&["zt_project", "zt_task"]);
    let check = |expected: Vec<String>| {
        let (db, tables) = (&db, &tables);
        async move {
            let tx = db.begin(TenantId(1)).await?;
            let reach = Reach {
                schema: "public",
                tables,
                expected: &expected,
            };
            let (ok, sent) = measure(tx.cascade_edges_match(&reach)).await;
            Budget {
                statements: 1,
                round_trips: 1,
            }
            .check("the edge gate", sent)?;
            Result::Ok(ok?)
        }
    };
    assert!(check(strings(&EXPECTED)).await?, "equal");
    assert!(
        !check(strings(&EXPECTED[..1])).await?,
        "one missing from the list"
    );
    let mut extra = strings(&EXPECTED);
    extra.push("zt_task__zz__fk:c".to_owned());
    assert!(!check(extra).await?, "one more in the list");
    let mut reversed = strings(&EXPECTED);
    reversed.reverse();
    assert!(!check(reversed).await?, "the list must be sorted");
    assert!(
        !check(strings(&[
            "zt_task__parent__fk:r",
            "zt_task__project__fk:c"
        ]))
        .await?,
        "an action changed"
    );
    // A key added by someone else into a reached table refuses.
    owner
        .batch_execute(
            "CREATE TABLE zt_note (tenant_id bigint NOT NULL, id bigint NOT NULL, task bigint, \
             PRIMARY KEY (tenant_id, id), CONSTRAINT zt_note__task__fk FOREIGN KEY (tenant_id, task) \
             REFERENCES zt_task (tenant_id, id));",
        )
        .await?;
    assert!(!check(strings(&EXPECTED)).await?, "an unknown key");
    let mut known = strings(&EXPECTED);
    known.push("zt_note__task__fk:a".to_owned());
    known.sort();
    assert!(check(known).await?, "a key the release knows");
    // A missing table drops out, and its keys with it.
    let only_tasks = vec!["zt_task".to_owned(), "zt_gone".to_owned()];
    let tx = db.begin(TenantId(1)).await?;
    let expected = strings(&EXPECTED);
    let reach = Reach {
        schema: "public",
        tables: &only_tasks,
        expected: &expected,
    };
    assert!(
        !tx.cascade_edges_match(&reach).await?,
        "zt_note's key into zt_task is still there"
    );
    Ok(())
}

#[tokio::test]
async fn edges_match_only_in_given_schema() -> Result {
    let (t, owner, db) = migrated(100).await?;
    // A same-named table in another schema, first on the search path, with a key into its own
    // project table: never read.
    owner
        .batch_execute(&format!(
            "CREATE SCHEMA zt_side; GRANT USAGE ON SCHEMA zt_side TO {app}; \
             CREATE TABLE zt_side.zt_project (tenant_id bigint, id bigint, PRIMARY KEY (tenant_id, id)); \
             CREATE TABLE zt_side.zt_task (tenant_id bigint, id bigint, project bigint, \
             PRIMARY KEY (tenant_id, id), CONSTRAINT zt_side_fk FOREIGN KEY (tenant_id, project) \
             REFERENCES zt_side.zt_project (tenant_id, id)); \
             ALTER ROLE {app} IN DATABASE {db} SET search_path = zt_side, public;",
            app = app_name(),
            db = t.name()
        ))
        .await?;
    let mut config = DbConfig::requests(t.app_url());
    config.lock_cap = 100;
    let side = Db::connect(&config).await?;
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let reach = Reach {
        schema: "public",
        tables: &tables,
        expected: &expected,
    };
    let tx = side.begin(TenantId(1)).await?;
    assert!(
        tx.cascade_edges_match(&reach).await?,
        "the side schema's tables are not read"
    );
    tx.rollback().await?;
    // A key of the side schema into a module table is read, and refuses.
    owner
        .batch_execute(
            "CREATE TABLE zt_side.zt_link (tenant_id bigint, id bigint, task bigint, \
             PRIMARY KEY (tenant_id, id), CONSTRAINT zt_side_link_fk FOREIGN KEY (tenant_id, task) \
             REFERENCES public.zt_task (tenant_id, id));",
        )
        .await?;
    let tx = db.begin(TenantId(1)).await?;
    assert!(!tx.cascade_edges_match(&reach).await?);
    Ok(())
}

// ── 2. the start ──

#[tokio::test]
async fn start_writes_job_roots_and_queue_row() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 10), (1, 11);")
        .await?;
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let model = ident("zt_project");
    let tx = db.begin(TenantId(1)).await?;
    let (job, sent) = measure(tx.cascade_start(&Start {
        model: &model,
        roots: &[11, 10, 11],
        starter: Some(5),
        edges: &[7; 32],
        reach: Reach {
            schema: "public",
            tables: &tables,
            expected: &expected,
        },
        max_attempts: 3,
        live: 8,
    }))
    .await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the start", sent)?;
    let Started::Job(job) = job? else {
        return Err("started".into());
    };
    tx.commit().await?;
    assert_eq!(
        work(&owner, 1, job).await?,
        vec![("zt_project".into(), 10, 0), ("zt_project".into(), 11, 0)],
        "each root once, at round 0"
    );
    let row = owner
        .query_one(
            &format!(
                "SELECT j.state, j.starter, encode(j.edges, 'hex'), j.cursor::text, q.kind, \
                 q.payload::text, q.idempotency_key, q.state, \
                 q.run_as_user IS NULL AND q.run_as_role IS NULL, q.max_attempts \
                 FROM zn_cascade j JOIN zn_job q ON q.tenant_id = j.tenant_id \
                 AND q.id = j.queue_job WHERE j.tenant_id = 1 AND j.id = {job}"
            ),
            &[],
        )
        .await?;
    assert_eq!(
        (
            row.get::<_, String>(0),
            row.get::<_, Option<i64>>(1),
            row.get::<_, String>(2)
        ),
        ("walking".to_owned(), Some(5), "07".repeat(32))
    );
    assert_eq!(parsed(row.get(3))?, Some(Cursor::start().encode()?));
    assert_eq!(row.get::<_, String>(4), zn_sql::cascade::JOB_KIND);
    assert_eq!(parsed(row.get(5))?, Some(json!({ "job": job })));
    assert_eq!(
        (
            row.get::<_, String>(6),
            row.get::<_, String>(7),
            row.get::<_, bool>(8),
            row.get::<_, i64>(9)
        ),
        (format!("cascade:{job}"), "ready".to_owned(), true, 3),
        "the queue job is the job's, run as the framework"
    );
    // A second start draws new ids from both sequences.
    let second = start(&db, 1, "zt_project", &[10]).await?;
    assert!(second > job);
    assert_eq!(
        int(&owner, "SELECT count(DISTINCT queue_job) FROM zn_cascade").await?,
        2
    );
    Ok(())
}

/// A start of tenant 1 on projects over `roots` with `expected` keys, in a transaction left open.
async fn try_start(
    db: &Db,
    roots: &[i64],
    expected: &[String],
) -> Result<(zn_sql::Tx, std::result::Result<Started, DbError>)> {
    let tables = strings(&["zt_project", "zt_task"]);
    let model = ident("zt_project");
    let tx = db.begin(TenantId(1)).await?;
    let got = tx
        .cascade_start(&Start {
            model: &model,
            roots,
            starter: None,
            edges: &[0; 32],
            reach: Reach {
                schema: "public",
                tables: &tables,
                expected,
            },
            max_attempts: 3,
            live: 8,
        })
        .await;
    Ok((tx, got))
}

#[tokio::test]
async fn start_gate_refused_writes_nothing() -> Result {
    let (_t, owner, db) = migrated(2).await?;
    let (tx, got) = try_start(&db, &[1], &strings(&EXPECTED[..1])).await?;
    assert_eq!(got?, Started::Gate { dead: 0 }, "the gate failed");
    tx.commit().await?;
    for table in ["zn_cascade", "zn_cascade_work", "zn_job"] {
        assert_eq!(
            int(&owner, &format!("SELECT count(*) FROM {table}")).await?,
            0,
            "{table}"
        );
    }
    // Refused before sending: no roots, or more distinct roots than the lock cap.
    let all = strings(&EXPECTED);
    let (_tx, got) = try_start(&db, &[], &all).await?;
    assert_eq!(got.err().map(|e| e.code()), Some("ZN-S399"));
    let (_tx, got) = try_start(&db, &[1, 2, 3], &all).await?;
    assert_eq!(
        got.err(),
        Some(DbError::LockCapSetting { asked: 3, max: 2 })
    );
    let (tx, got) = try_start(&db, &[1, 2, 1, 2], &all).await?;
    assert!(matches!(got?, Started::Job(_)), "repeats count once");
    tx.rollback().await?;
    Ok(())
}

// ── 3. the walk ──

#[tokio::test]
async fn walk_page_at_most_cap_resumes_from_cursor() -> Result {
    let (_t, owner, db) = migrated(4).await?;
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (1, 1); \
             INSERT INTO zt_task SELECT 1, g, 1, NULL FROM generate_series(1, 13) AS g;",
        )
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    // The first page: 4 children, the cursor at the fourth.
    let edges = Edges::new();
    let tx = db.begin(TenantId(1)).await?;
    let Some(Cursor::Walk(at)) = tx.cascade_job(job).await?.and_then(|r| r.cursor) else {
        return Err("a new job walks".into());
    };
    let next = Cursor::Walk(Walk { edge: 1, ..at });
    let (walked, sent) = measure(tx.cascade_walk(job, edges.list()[0], &at, 4, &next)).await;
    one("a walk statement", sent)?;
    let walked = walked?;
    assert_eq!(
        (walked.hits, walked.stamped, walked.joined, walked.ended),
        (4, 4, 4, false)
    );
    assert_eq!(walked.at, Some(After { src: 1, child: 4 }));
    let row = tx.cascade_job(job).await?.ok_or("the job")?;
    assert_eq!(
        row.cursor,
        Some(Cursor::Walk(Walk {
            after: Some(After { src: 1, child: 4 }),
            joined: 4,
            found: 4,
            ..at
        }))
    );
    assert_eq!(row.round, 1);
    tx.rollback().await?;
    // The whole level 0 edge: 13 = 3 x 4 + 1 children in exactly 4 statements, then level 1 reads
    // the tasks' subtasks (none) and level 2 has no sources.
    let walked = generation(&db, 1, job, 4).await?;
    assert_eq!(walked.stamped, 13);
    assert_eq!(walked.joined, 13);
    // Edge 0 of level 0: 4 pages; edge 1 of level 0 (tasks under tasks, no task source at round 0):
    // 1; level 1: edge 0 (no project source) 1, edge 1: 13 sources in 4 pages of sources.
    assert_eq!(walked.statements, 4 + 1 + 1 + 4);
    let rows = work(&owner, 1, job).await?;
    assert_eq!(rows.len(), 14);
    assert!(
        rows.iter()
            .filter(|(m, ..)| m == "zt_task")
            .all(|(_, _, round)| *round == 1)
    );
    Ok(())
}

#[tokio::test]
async fn walk_diamond_once_and_cycle_ends() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    // Task 2 is under the project and under task 1; tasks 3 and 4 are each other's parent.
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (1, 1); \
             INSERT INTO zt_task VALUES (1, 1, 1, NULL), (1, 2, 1, NULL), (1, 3, 1, NULL), \
             (1, 4, NULL, NULL); \
             UPDATE zt_task SET parent = 1 WHERE id = 2; UPDATE zt_task SET parent = 3 WHERE id = 4; \
             UPDATE zt_task SET parent = 4 WHERE id = 3;",
        )
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    let walked = generation(&db, 1, job, 100).await?;
    assert_eq!((walked.stamped, walked.joined), (4, 4), "each task once");
    assert_eq!(
        work(&owner, 1, job).await?,
        vec![
            ("zt_project".into(), 1, 0),
            ("zt_task".into(), 1, 1),
            ("zt_task".into(), 2, 1),
            ("zt_task".into(), 3, 1),
            ("zt_task".into(), 4, 2),
        ],
        "the shortest level: task 2 stays at round 1, task 4 is found from task 3"
    );
    Ok(())
}

#[tokio::test]
async fn walk_reads_levels_by_the_round_index() -> Result {
    let (t, owner, db) = migrated(100).await?;
    // A chain of 1,000 tasks, each the parent of the next, walked level by level.
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (1, 1); \
             INSERT INTO zt_task SELECT 1, g, CASE WHEN g = 1 THEN 1 END, NULL \
             FROM generate_series(1, 1000) g; \
             UPDATE zt_task SET parent = id - 1 WHERE id > 1; ANALYZE zt_task;",
        )
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    let walked = generation(&db, 1, job, 100).await?;
    assert_eq!(walked.stamped, 1000);
    assert_eq!(
        int(&owner, "SELECT max(round) FROM zn_cascade_work").await?,
        1000
    );
    // Vacuumed, so the index-only read visits no heap page (as autovacuum leaves a settled table).
    owner
        .batch_execute("VACUUM ANALYZE zn_cascade_work")
        .await?;
    // A level's statement reads its sources by the round index: the deepest level of the job's
    // 1,001 rows costs what the first one does, no row of another level read.
    let c = raw(t.app_url(), 1).await?;
    let mut read = Vec::new();
    for source in [1_i64, 1000] {
        let sql = format!(
            "EXPLAIN (ANALYZE, BUFFERS, COSTS OFF) SELECT w.id FROM zn_cascade_work AS w \
             WHERE w.tenant_id = 1 AND w.job = {job} AND w.round = {source} \
             AND w.model = 'zt_task' ORDER BY w.id LIMIT 100"
        );
        let plan: Vec<String> = c
            .query(&sql, &[])
            .await?
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect();
        let text = plan.join("\n");
        assert!(text.contains("zn_cascade_work__round__ix"), "{text}");
        assert!(text.contains("Heap Fetches: 0"), "{text}");
        let buffers: u64 = plan
            .iter()
            .filter_map(|l| l.trim_start().strip_prefix("Buffers: shared hit="))
            .find_map(|n| n.split_whitespace().next()?.parse().ok())
            .unwrap_or(0);
        // The top node's count, the whole execution (the planning's own count comes after it).
        assert!(buffers <= 8, "{text}");
        read.push(buffers);
    }
    assert!(read[1] <= read[0] + 1, "level 1,000 read {read:?}");
    Ok(())
}

// ── 4. re-walks ──

#[tokio::test]
async fn rewalk_counts_joiners() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (1, 1); \
             INSERT INTO zt_task VALUES (1, 1, 1, NULL), (1, 2, NULL, 1);",
        )
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    assert_eq!(generation(&db, 1, job, 100).await?.joined, 2);
    // A subtask added under task 2 while the walk ran: the re-walk inserts it.
    owner
        .batch_execute("INSERT INTO zt_task VALUES (1, 3, NULL, 2);")
        .await?;
    next_generation(&db, 1, job).await?;
    let again = generation(&db, 1, job, 100).await?;
    assert_eq!(
        (again.stamped, again.joined),
        (3, 1),
        "restamped 2, joined 1"
    );
    let rounds: Vec<i64> = work(&owner, 1, job).await?.iter().map(|r| r.2).collect();
    assert_eq!(rounds, vec![0, 3, 4, 5], "generation 2 starts at round 3");
    // A third generation with nothing new joins nothing.
    next_generation(&db, 1, job).await?;
    assert_eq!(generation(&db, 1, job, 100).await?.joined, 0);
    Ok(())
}

#[tokio::test]
async fn rewalk_escapees_in_pages() -> Result {
    let (_t, owner, db) = migrated(2).await?;
    // Five tasks under task 1, and task 2 a root of its own under task 1 too.
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (1, 1), (1, 2); \
             INSERT INTO zt_task VALUES (1, 1, 1, NULL); \
             INSERT INTO zt_task SELECT 1, g, NULL, 1 FROM generate_series(2, 6) g;",
        )
        .await?;
    let tasks = start(&db, 1, "zt_task", &[1, 2]).await?;
    let first = generation(&db, 1, tasks, 2).await?;
    assert_eq!(first.joined, 4, "task 2 is a root, never inserted again");
    // Every subtask moves away, task 2 included: tasks 3 to 6 are escapees, task 2 stays a root.
    owner
        .batch_execute("UPDATE zt_task SET parent = NULL, project = 2 WHERE id > 1;")
        .await?;
    next_generation(&db, 1, tasks).await?;
    let second = generation(&db, 1, tasks, 2).await?;
    assert_eq!((second.stamped, second.joined), (0, 0));
    let row = db
        .begin(TenantId(1))
        .await?
        .cascade_job(tasks)
        .await?
        .ok_or("the job")?;
    let s0 = match row.cursor {
        Some(Cursor::Walk(w)) => w.s0,
        other => return Err(format!("{other:?}").into()),
    };
    let mut escape = Cursor::Escape {
        s0,
        joined: 0,
        escapees: 0,
    };
    let mut pages = Vec::new();
    loop {
        let tx = db.begin(TenantId(1)).await?;
        let (gone, sent) = measure(tx.cascade_escape(tasks, &escape)).await;
        one("an escapee page", sent)?;
        let gone = gone?;
        escape = tx
            .cascade_job(tasks)
            .await?
            .and_then(|r| r.cursor)
            .ok_or("cursor")?;
        tx.commit().await?;
        pages.push(gone);
        if gone < 2 {
            break;
        }
    }
    assert_eq!(pages, vec![2, 2, 0], "4 escapees, 2 a page");
    assert_eq!(
        escape,
        Cursor::Escape {
            s0,
            joined: 0,
            escapees: 4
        }
    );
    assert_eq!(
        work(&owner, 1, tasks).await?,
        vec![("zt_task".into(), 1, 0), ("zt_task".into(), 2, 0)],
        "the roots stay"
    );
    Ok(())
}

// ── 5. the fence ──

#[tokio::test]
async fn fence_passes_only_after_an_older_xid_ends() -> Result {
    let (t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    generation(&db, 1, job, 100).await?;
    // A writer holds an id from before the fence starts.
    let writer = raw(t.app_url(), 1).await?;
    writer
        .batch_execute("BEGIN; SELECT pg_current_xact_id();")
        .await?;
    let tx = db.begin(TenantId(1)).await?;
    let (fence, sent) = measure(tx.cascade_fence(job, &Cursor::Fence)).await;
    one("the fence's start", sent)?;
    let fence = fence?.ok_or("walking")?;
    assert_eq!(tx.cascade_fence(job, &Cursor::Fence).await?, None, "once");
    tx.commit().await?;
    let fenced = || async {
        let tx = db.begin(TenantId(1)).await?;
        let row = tx.cascade_job(job).await?.ok_or("the job")?;
        tx.rollback().await?;
        assert_eq!((row.state, row.fence_xid), (JobState::Fencing, Some(fence)));
        Result::Ok(row.fenced)
    };
    assert!(!fenced().await?, "the writer's id is below the fence");
    assert!(!fenced().await?, "and stays so while it is open");
    writer.batch_execute("COMMIT").await?;
    // Other tests' transactions may hold older ids a moment longer: poll, with a hang guard.
    let mut passed = false;
    for _ in 0..2_400 {
        if fenced().await? {
            passed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(passed, "the fence passes once the writer ended");
    Ok(())
}

// ── 6. the move into checking ──

/// A job of `tenant` in `state`, created at `minute` past midnight, with a queue job in `queue`
/// (`None`: no queue job); its id.
async fn job_in(
    owner: &Client,
    tenant: i64,
    state: &str,
    minute: i64,
    queue: Option<&str>,
) -> Result<i64> {
    let queue_job = match queue {
        None => "NULL".to_owned(),
        Some(q) => {
            let lease = if q == "running" {
                ", lease_until = now() - interval '1 hour', lease_token = 't'"
            } else {
                ""
            };
            let id = int(
                owner,
                &format!(
                    "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
                     VALUES ({tenant}, 'zn.cascade.delete', '{{}}', 3, now()) RETURNING id"
                ),
            )
            .await?;
            owner
                .batch_execute(&format!(
                    "UPDATE zn_job SET state = '{q}'{lease} WHERE id = {id};"
                ))
                .await?;
            id.to_string()
        }
    };
    int(
        owner,
        &format!(
            "INSERT INTO zn_cascade (tenant_id, model, state, edges, queue_job, created_at) \
             VALUES ({tenant}, 'zt_project', '{state}', decode(repeat('00', 32), 'hex'), \
             {queue_job}, date_trunc('day', now()) + interval '{minute} minutes') RETURNING id"
        ),
    )
    .await
}

async fn phase(db: &Db, tenant: i64, job: i64) -> Result<PhaseMove> {
    Ok(phased(db, tenant, job).await?.moved)
}

#[tokio::test]
async fn phase_move_one_per_tenant_oldest_first() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let older = job_in(&owner, 1, "fencing", 1, Some("ready")).await?;
    let younger = job_in(&owner, 1, "fencing", 2, Some("ready")).await?;
    let elsewhere = job_in(&owner, 2, "checking", 0, Some("ready")).await?;
    assert_eq!(
        phase(&db, 1, younger).await?,
        PhaseMove::Behind(older),
        "oldest first"
    );
    assert_eq!(
        phase(&db, 1, older).await?,
        PhaseMove::Moved,
        "another tenant's job is not ahead"
    );
    assert_eq!(
        phase(&db, 1, younger).await?,
        PhaseMove::Behind(older),
        "one in the phase"
    );
    assert_eq!(
        phase(&db, 1, older).await?,
        PhaseMove::Stayed,
        "already checking"
    );
    let rows = owner
        .query(
            &format!(
                "SELECT state, ahead, cursor::text FROM zn_cascade \
                 WHERE id IN ({older}, {younger}) ORDER BY id"
            ),
            &[],
        )
        .await?;
    let got: Vec<(String, Option<i64>, Option<serde_json::Value>)> = rows
        .iter()
        .map(|r| Ok((r.get(0), r.get(1), parsed(r.get(2))?)))
        .collect::<Result<_>>()?;
    assert_eq!(
        got,
        vec![
            ("checking".to_owned(), None, Some(Cursor::Clear.encode()?)),
            ("fencing".to_owned(), Some(older), None),
        ]
    );
    assert!(elsewhere > 0);
    Ok(())
}

#[tokio::test]
async fn phase_move_waits_for_live_older_jobs_only() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    for (queue, waits) in [
        (Some("dead"), false),
        (Some("done"), false),
        (None, false),
        (Some("parked"), true),
        (Some("running"), true),
        (Some("ready"), true),
    ] {
        owner
            .batch_execute("DELETE FROM zn_cascade; DELETE FROM zn_job;")
            .await?;
        let older = job_in(&owner, 1, "fencing", 1, queue).await?;
        let younger = job_in(&owner, 1, "fencing", 2, Some("ready")).await?;
        let want = if waits {
            PhaseMove::Behind(older)
        } else {
            PhaseMove::Moved
        };
        assert_eq!(phase(&db, 1, younger).await?, want, "{queue:?}");
    }
    Ok(())
}

// ── 7. adoption, the jobs route, the clean-up ──

#[tokio::test]
async fn adoption_one_row_for_two_workers() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    // It waited behind another job: the adoption clears the mark (#936).
    let other = job_in(&owner, 1, "checking", 0, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'checking', round = 4, ahead = {other} WHERE id = {job};"
        ))
        .await?;
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let reach = Reach {
        schema: "public",
        tables: &tables,
        expected: &expected,
    };
    let adopt = |seen: [u8; 32]| {
        let (db, reach) = (&db, &reach);
        async move {
            let tx = db.begin(TenantId(1)).await?;
            let got = tx
                .cascade_adopt(
                    job,
                    &seen,
                    &[9; 32],
                    reach,
                    &Cursor::start(),
                    &Cursor::Recount,
                )
                .await?;
            tx.commit().await?;
            Result::Ok(got)
        }
    };
    // Two workers read the start's edges; the first adopts, the second matches nothing.
    assert_eq!(adopt([7; 32]).await?, Some(JobState::Walking));
    assert_eq!(adopt([7; 32]).await?, None, "already adopted");
    let row = db
        .begin(TenantId(1))
        .await?
        .cascade_job(job)
        .await?
        .ok_or("the job")?;
    assert_eq!(row.edges, [9; 32]);
    assert_eq!(
        row.cursor,
        Some(Cursor::walk_from(5)),
        "from the roots, after round 4"
    );
    let ahead = format!("SELECT count(*) FROM zn_cascade WHERE id = {job} AND ahead IS NULL");
    assert_eq!(int(&owner, &ahead).await?, 1, "no longer waiting");
    // Past the point of no return it recounts first; a refused job is never adopted.
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'deleting' WHERE id = {job};"
        ))
        .await?;
    assert_eq!(adopt([9; 32]).await?, Some(JobState::Deleting));
    let row = db
        .begin(TenantId(1))
        .await?
        .cascade_job(job)
        .await?
        .ok_or("the job")?;
    assert_eq!(row.cursor, Some(Cursor::Recount));
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'refused' WHERE id = {job};"
        ))
        .await?;
    assert_eq!(adopt([9; 32]).await?, None);
    // A catalog other than the list refuses.
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'walking' WHERE id = {job};"
        ))
        .await?;
    let fewer = strings(&EXPECTED[..1]);
    let tx = db.begin(TenantId(1)).await?;
    let other = Reach {
        expected: &fewer,
        ..reach
    };
    let (adopted, sent) = measure(tx.cascade_adopt(
        job,
        &[9; 32],
        &[8; 32],
        &other,
        &Cursor::start(),
        &Cursor::Recount,
    ))
    .await;
    one("an adoption", sent)?;
    assert_eq!(adopted?, None);
    Ok(())
}

#[tokio::test]
async fn route_read_starter_only_one_statement() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET starter = 5, code = NULL WHERE id = {mine};"
        ))
        .await?;
    let read = |job: i64, user: i64, tenant: i64| {
        let db = &db;
        async move {
            let tx = db.begin(TenantId(tenant)).await?;
            let (got, sent) = measure(tx.cascade_status(job, user)).await;
            Budget {
                statements: 1,
                round_trips: 1,
            }
            .check("the jobs route", sent)?;
            Result::Ok(got?)
        }
    };
    let got = read(mine, 5, 1).await?.ok_or("the starter reads it")?;
    assert_eq!(
        (got.state, got.deleted, got.ahead),
        (JobState::Fencing, 0, None)
    );
    assert_eq!(read(mine, 6, 1).await?, None, "another user");
    assert_eq!(read(mine, 5, 2).await?, None, "another tenant");
    assert_eq!(read(mine + 100, 5, 1).await?, None, "no such job");
    Ok(())
}

#[tokio::test]
async fn route_waiting_live_only() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let older = job_in(&owner, 1, "fencing", 1, Some("ready")).await?;
    let mine = job_in(&owner, 1, "fencing", 2, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET starter = 5 WHERE id = {mine}; \
             UPDATE zn_cascade SET starter = 6 WHERE id = {older}; \
             UPDATE zn_cascade SET ahead = {older} WHERE id = {mine};"
        ))
        .await?;
    let ahead = |user: i64| {
        let db = &db;
        async move {
            let tx = db.begin(TenantId(1)).await?;
            let got = tx.cascade_status(mine, user).await?.ok_or("mine")?;
            Result::Ok(got.ahead.ok_or("ahead")?)
        }
    };
    // Another user's job ahead: named by nothing, not even its state or code.
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET code = 'ZN-H445' WHERE id = {older};"
        ))
        .await?;
    let got = ahead(5).await?;
    assert_eq!(
        got,
        Ahead {
            id: None,
            state: None,
            code: None,
            mine: false,
            live: true,
        }
    );
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET code = NULL, starter = 5 WHERE id = {older};"
        ))
        .await?;
    let got = ahead(5).await?;
    assert_eq!(
        (got.id, got.state, got.mine, got.live),
        (Some(older), Some(JobState::Fencing), true, true)
    );
    // Its queue job died: a stale mark.
    owner
        .batch_execute(
            "UPDATE zn_job SET state = 'dead' WHERE id = (SELECT queue_job FROM zn_cascade \
                 WHERE id = (SELECT min(id) FROM zn_cascade));",
        )
        .await?;
    assert!(!ahead(5).await?.live);
    // In the phase it holds the job back while its queue job lives, or past its point of no
    // return whatever its queue job, as the phase move counts it.
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'checking' WHERE id = {older};"
        ))
        .await?;
    let got = ahead(5).await?;
    assert_eq!(
        (got.state, got.mine, got.live),
        (Some(JobState::Checking), true, false)
    );
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET state = 'deleting' WHERE id = {older};"
        ))
        .await?;
    let got = ahead(5).await?;
    assert_eq!(
        (got.state, got.mine, got.live),
        (Some(JobState::Deleting), true, true)
    );
    Ok(())
}

#[tokio::test]
async fn cleanup_pages_work_then_values_2cap_plus_1() -> Result {
    let (_t, owner, db) = migrated(3).await?;
    let job = job_in(&owner, 1, "refused", 1, Some("ready")).await?;
    let other = job_in(&owner, 1, "walking", 2, Some("ready")).await?;
    let empty = job_in(&owner, 1, "walking", 3, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
             SELECT 1, 'zt_task', g, {job} FROM generate_series(1, 7) g; \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) VALUES (1, 'zt_task', 1, {other}); \
             INSERT INTO zn_cascade_value (tenant_id, job, model, id) \
             SELECT 1, {job}, 'zt_task', g FROM generate_series(1, 7) g;"
        ))
        .await?;
    let values = Cursor::Refused {
        refusal: None,
        clean: Clean::Value,
    };
    let kept = Cursor::Refused {
        refusal: None,
        clean: Clean::Kept,
    };
    let mut pages = Vec::new();
    for _ in 0..3 {
        let tx = db.begin(TenantId(1)).await?;
        let (gone, sent) = measure(tx.cascade_clean_work(job, Some(&values))).await;
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("a clean-up page", sent)?;
        pages.push(gone?);
        if pages.len() < 3 {
            assert_eq!(
                tx.cascade_job(job).await?.and_then(|r| r.cursor),
                None,
                "a full page leaves the cursor"
            );
        }
        tx.commit().await?;
    }
    assert_eq!(pages, vec![3, 3, 1]);
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(
        tx.cascade_job(job).await?.and_then(|r| r.cursor),
        Some(values.clone())
    );
    assert!(!tx.cascade_forget(job).await?, "values are left");
    let mut pages = Vec::new();
    for _ in 0..3 {
        pages.push(tx.cascade_clean_values(job, Some(&kept)).await?);
        if pages.len() < 3 {
            assert_eq!(
                tx.cascade_job(job).await?.and_then(|r| r.cursor),
                Some(values.clone()),
                "a full page leaves the cursor"
            );
        }
    }
    assert_eq!(pages, vec![3, 3, 1]);
    assert_eq!(
        tx.cascade_job(job).await?.and_then(|r| r.cursor),
        Some(kept)
    );
    assert_eq!(tx.cascade_clean_values(job, None).await?, 0);
    assert!(
        !tx.cascade_forget(other).await?,
        "a live job is never forgotten"
    );
    assert!(
        !tx.cascade_forget(empty).await?,
        "nor one with nothing left"
    );
    let (forgot, sent) = measure(tx.cascade_forget(job)).await;
    one("the forget", sent)?;
    assert!(forgot?);
    tx.commit().await?;
    assert_eq!(
        int(&owner, "SELECT count(*) FROM zn_cascade_work").await?,
        1,
        "the other job's"
    );
    Ok(())
}

// ── 8. tenants, the across check, the migration ──

/// Every statement of the delete job as the code sends it (captured with [`capture`], never a
/// copy, #897), explained with its own parameters as `zn_app` of tenant 77 with sequential scans
/// off: each one reads our tables by an index whose condition leads with the tenant, given as the
/// statement's own value (`'77'`) or joined from a row already led by it, never by the row
/// policy's setting alone. Tenant 77 appears nowhere else (job ids, users and roots are small), so
/// a condition on another parameter shows.
#[tokio::test]
async fn job_statements_tenant_led() -> Result {
    let (t, owner, db) = migrated(100).await?;
    owner
        .batch_execute(
            "INSERT INTO zt_project VALUES (77, 1), (78, 1); \
             INSERT INTO zt_task VALUES (77, 1, 1, NULL), (77, 2, NULL, 1), (78, 1, 1, NULL), \
             (78, 2, NULL, 1);",
        )
        .await?;
    let (job, sent) = capture(start(&db, 77, "zt_project", &[1])).await;
    let job = job?;
    // The start writes its rows (each `tenant_id` its `$1`, under the policy's check) and reads the
    // catalog and its tenant's live jobs (`ZN_CASCADE_LIVE_JOBS`, #833 step 5b).
    let mut statements: Vec<(&str, Vec<Statement>)> = vec![("the start", sent)];
    let edges = Edges::new();
    let list = edges.list();
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let reach = Reach {
        schema: "public",
        tables: &tables,
        expected: &expected,
    };
    let tx = db.begin(TenantId(77)).await?;
    let (row, sent) = capture(tx.cascade_job(job)).await;
    statements.push(("the job read", sent));
    let Some(Cursor::Walk(at)) = row?.and_then(|r| r.cursor) else {
        return Err("a walking job".into());
    };
    let next = Cursor::Walk(Walk { edge: 1, ..at });
    let (adopted, sent) = capture(tx.cascade_adopt(
        job,
        &[7; 32],
        &[7; 32],
        &reach,
        &Cursor::start(),
        &Cursor::Recount,
    ))
    .await;
    adopted?;
    statements.push(("the adoption", sent));
    let (walked, sent) = capture(tx.cascade_walk(job, list[0], &at, 100, &next)).await;
    walked?;
    statements.push(("the walk", sent));
    // The walk resumed inside an edge: the keyset's other branch.
    let resumed = Walk {
        after: Some(After { src: 1, child: 1 }),
        ..at
    };
    let (walked, sent) = capture(tx.cascade_walk(job, list[1], &resumed, 100, &next)).await;
    walked?;
    statements.push(("the walk after a keyset", sent));
    let escape = Cursor::Escape {
        s0: at.s0,
        joined: 0,
        escapees: 0,
    };
    let (gone, sent) = capture(tx.cascade_escape(job, &escape)).await;
    gone?;
    statements.push(("an escapee page", sent));
    let (fenced, sent) = capture(tx.cascade_fence(job, &Cursor::Fence)).await;
    fenced?;
    statements.push(("the fence", sent));
    let (moved, sent) = capture(tx.cascade_phase(job, &Cursor::Clear)).await;
    moved?;
    statements.push(("the phase move", sent));
    let (moved, sent) = capture(tx.cascade_move(
        job,
        &[JobState::Checking],
        JobState::Refused,
        &Cursor::Refused {
            refusal: Some(Refusal {
                model: "zt_task".to_owned(),
                constraint: "zt_task__parent__fk".to_owned(),
            }),
            clean: Clean::Work,
        },
    ))
    .await;
    moved?;
    statements.push(("a state move", sent));
    let (gone, sent) = capture(tx.cascade_clean_work(job, Some(&Cursor::Await))).await;
    gone?;
    statements.push(("the work clean-up", sent));
    let (gone, sent) = capture(tx.cascade_clean_values(job, Some(&Cursor::Await))).await;
    gone?;
    statements.push(("the values clean-up", sent));
    let (forgot, sent) = capture(tx.cascade_forget(job)).await;
    forgot?;
    statements.push(("the forget", sent));
    let (status, sent) = capture(tx.cascade_status(job, 5)).await;
    status?;
    statements.push(("the route", sent));
    let (revisited, sent) = capture(tx.cascade_revisit(3, REVIVE)).await;
    revisited?;
    statements.push(("the sweep's revisit", sent));
    tx.rollback().await?;
    all_tenant_led(&raw(t.app_url(), 77).await?, statements).await?;
    stamps_its_own(&db, &owner, job).await
}

#[tokio::test]
async fn across_role_check_reads_the_schema() -> Result {
    let (t, _owner, _db) = migrated(100).await?;
    let checked = t
        .db()
        .across_check(
            &ident(zn_sql::across::DEFAULT_ACROSS_ROLE),
            &ident("zn_audit"),
            false,
        )
        .await?;
    assert_eq!(checked.schema, "public");
    Ok(())
}

#[tokio::test]
async fn the_walk_migration_holds_its_index_and_bounds_the_cursor() -> Result {
    let (_t, owner, _db) = migrated(100).await?;
    assert_eq!(
        int(
            &owner,
            "SELECT count(*) FROM pg_indexes WHERE indexname = 'zn_cascade_work__round__ix' \
             AND indexdef LIKE '%(tenant_id, job, round, model, id)'"
        )
        .await?,
        1
    );
    assert_eq!(
        int(
            &owner,
            "SELECT count(*) FROM pg_constraint WHERE conname = 'zn_cascade__cursor__ck' \
             AND convalidated"
        )
        .await?,
        1
    );
    // Postgres counts a cursor's octets as the cursor does, escapes and all.
    let refused = Cursor::Refused {
        refusal: Some(Refusal {
            model: "zt_task".into(),
            constraint: "a \"quoted\" name, tab\there, é, \u{1}".into(),
        }),
        clean: Clean::Work,
    };
    for cursor in [Cursor::start(), Cursor::Fence, refused] {
        let json = cursor.encode()?;
        let octets = int(
            &owner,
            &format!(
                "SELECT octet_length('{}'::jsonb::text)::int8",
                json.to_string().replace('\'', "''")
            ),
        )
        .await?;
        assert_eq!(usize::try_from(octets)?, printed_octets(&json), "{json}");
    }
    // 512 octets pass, 513 are refused.
    let fill = |n: usize| {
        let base = printed_octets(&json!({"p": "fence", "x": ""}));
        json!({"p": "fence", "x": "x".repeat(n - base)}).to_string()
    };
    owner
        .batch_execute(&format!(
            "INSERT INTO zn_cascade (tenant_id, model, state, edges, cursor) VALUES \
             (1, 'zt_project', 'refused', decode(repeat('00', 32), 'hex'), '{}');",
            fill(MAX_CURSOR_OCTETS)
        ))
        .await?;
    let over = owner
        .batch_execute(&format!(
            "INSERT INTO zn_cascade (tenant_id, model, state, edges, cursor) VALUES \
             (1, 'zt_project', 'refused', decode(repeat('00', 32), 'hex'), '{}');",
            fill(MAX_CURSOR_OCTETS + 1)
        ))
        .await;
    assert_eq!(
        over.as_ref()
            .err()
            .and_then(tokio_postgres::Error::as_db_error)
            .and_then(|e| e.constraint()),
        Some("zn_cascade__cursor__ck"),
        "{over:?}"
    );
    Ok(())
}

// ── 8. the values cleared while fencing (brief-s6 amendment) ──

#[tokio::test]
async fn values_cleared_in_pages_while_fencing_then_await() -> Result {
    let (_t, owner, db) = migrated(3).await?;
    let job = job_in(&owner, 1, "fencing", 1, Some("ready")).await?;
    let other = job_in(&owner, 1, "fencing", 2, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "INSERT INTO zn_cascade_value (tenant_id, job, model, id) \
             SELECT 1, {job}, 'zt_task', g FROM generate_series(1, 4) g; \
             INSERT INTO zn_cascade_value (tenant_id, job, model, id) VALUES (1, {other}, 'zt_task', 1);"
        ))
        .await?;
    let mut pages = Vec::new();
    for _ in 0..2 {
        let tx = db.begin(TenantId(1)).await?;
        let (gone, sent) = measure(tx.cascade_clean_values(job, Some(&Cursor::Await))).await;
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("a value clean-up page", sent)?;
        pages.push(gone?);
        let row = tx.cascade_job(job).await?.ok_or("the job")?;
        assert_eq!(row.state, JobState::Fencing, "the clean-up moves no state");
        if pages.len() == 1 {
            assert_eq!(row.cursor, None, "a full page leaves the cursor");
        }
        tx.commit().await?;
    }
    // A full page leaves the cursor; the last, short one sets it, ready for the phase move.
    assert_eq!(pages, vec![3, 1]);
    let tx = db.begin(TenantId(1)).await?;
    let row = tx.cascade_job(job).await?.ok_or("the job")?;
    assert_eq!(
        (row.state, row.cursor),
        (JobState::Fencing, Some(Cursor::Await))
    );
    tx.commit().await?;
    assert_eq!(
        int(
            &owner,
            &format!("SELECT count(*) FROM zn_cascade_value WHERE job = {other}")
        )
        .await?,
        1,
        "the other job's values stay"
    );
    Ok(())
}

/// Fails unless `sent` is one statement in one round trip (rule 17; the page budgets of step 5b
/// add these up).
fn one(what: &str, sent: zn_testkit::Counts) -> Result {
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check(what, sent)?;
    Ok(())
}

// ── the statements as sent, explained (#897) ──

/// Each statement of `statements` (by what it is), explained on `c` (tenant 77) with sequential scans
/// off, is [`tenant_led`]; every step sent at least one.
async fn all_tenant_led(c: &Client, statements: Vec<(&str, Vec<Statement>)>) -> Result {
    c.batch_execute("SET enable_seqscan = off").await?;
    for (what, sent) in statements {
        assert!(!sent.is_empty(), "{what}: nothing sent");
        for st in sent {
            let plan = explained(c, "EXPLAIN (COSTS OFF)", &st).await?;
            let shown = format!("{what}\n{}\n{}", st.sql, plan.join("\n"));
            tenant_led(&plan, 77, true).map_err(|e| format!("{e}\n{shown}"))?;
        }
    }
    Ok(())
}

/// `head` (`EXPLAIN (...)`) of `st` on `c`, with the statement's own parameters bound as the client
/// binds them: the plan's lines.
async fn explained(c: &Client, head: &str, st: &Statement) -> Result<Vec<String>> {
    let texts = texts(&st.params);
    let refs = typed(&texts, &st.sql);
    Ok(c.query_typed(&format!("{head} {}", st.sql), &refs)
        .await?
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect())
}

/// Fails unless `plan` reads at least one of our tables (`zn_`, `zt_`) when it `reads`, none by a
/// sequential scan, and every index condition on them leads with `tenant_id` equal to `tenant` (as
/// the statement's own value) or to another row's `tenant_id` (a join from a row already led by
/// it). The row policy's setting alone (`current_setting(...)`) is no lead: a statement relying on
/// it filters nothing itself. A scan of ours with no index condition at all (a whole index read in
/// its order) fails too; only a bitmap heap scan takes its condition from the index scan under it.
fn tenant_led(plan: &[String], tenant: i64, reads: bool) -> std::result::Result<(), String> {
    let own = format!("tenant_id = '{tenant}'::bigint)");
    let mut ours = false;
    let mut read = 0;
    // The scan of ours whose `Index Cond` line has not come yet.
    let mut bare: Option<String> = None;
    for line in plan {
        let node = line.trim_start().trim_start_matches("->").trim_start();
        let next_node = line.contains("->") || node.split_once(" on ").is_some();
        if next_node && let Some(name) = bare.take() {
            return Err(format!("a scan of {name} with no index condition"));
        }
        if let Some((kind, rest)) = node.split_once(" on ") {
            let name = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"');
            ours = kind.contains("Scan") && (name.starts_with("zn_") || name.starts_with("zt_"));
            if ours {
                read += 1;
                if kind.contains("Seq Scan") {
                    return Err(format!("a sequential scan of {name}"));
                }
                if !kind.contains("Bitmap Heap Scan") {
                    bare = Some(name.to_owned());
                }
            }
        } else if line.contains("->") {
            ours = false;
        }
        if ours && let Some(cond) = node.strip_prefix("Index Cond: ") {
            bare = None;
            let first = cond.trim_start_matches('(');
            let led = first.starts_with(own.trim_end_matches(')'))
                || first.strip_prefix("tenant_id = ").is_some_and(|r| {
                    r.split(')')
                        .next()
                        .is_some_and(|o| o.ends_with(".tenant_id"))
                });
            if !led {
                return Err(format!("not led by tenant {tenant}: {cond}"));
            }
        }
    }
    if let Some(name) = bare {
        return Err(format!("a scan of {name} with no index condition"));
    }
    if reads && read == 0 {
        return Err("no table of ours read".to_owned());
    }
    Ok(())
}

/// The walk statement over wide sources (#897): 50 tasks under the project, each the parent of
/// `cap` subtasks, walked along the parent edge at the tasks' level. The statement keeps at most
/// `cap` children; EXPLAIN ANALYZE of it as sent (rolled back) shows the sources' order kept into
/// an incremental sort under the page's limit, so the subtask index is read for the sources the
/// page needs and the one after (measured: 2 sources, 200 rows), never a lateral for every source
/// (50 x `cap`). Each lateral still reads all of its own source's children, since the foreign key
/// index holds no `id` (`F^2 / cap` over a source of `F` children: accepted, decisions 2.2).
#[tokio::test]
async fn a_walk_over_wide_sources_reads_about_its_page() -> Result {
    const CAP: u32 = 100;
    let (t, owner, db) = migrated(CAP).await?;
    owner
        .batch_execute(&format!(
            "INSERT INTO zt_project VALUES (1, 1); \
             INSERT INTO zt_task SELECT 1, g, 1, NULL FROM generate_series(1, 50) g; \
             INSERT INTO zt_task SELECT 1, 100 + g, NULL, 1 + (g - 1) / {CAP} \
             FROM generate_series(1, 50 * {CAP}) g; \
             ANALYZE zt_project; ANALYZE zt_task;"
        ))
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    let edges = Edges::new();
    let list = edges.list();
    // Walk on until the cursor stands at the tasks' level, on the parent edge, at its start.
    let mut sent = None;
    for _ in 0..10 {
        let tx = db.begin(TenantId(1)).await?;
        let row = tx.cascade_job(job).await?.ok_or("the job")?;
        let Some(Cursor::Walk(at)) = row.cursor else {
            return Err(format!("not walking: {:?}", row.cursor).into());
        };
        let edge = usize::try_from(at.edge)?;
        let next = if edge + 1 < list.len() {
            Walk {
                edge: at.edge + 1,
                after: None,
                ..at
            }
        } else {
            Walk {
                level: at.level + 1,
                edge: 0,
                after: None,
                ..at
            }
        };
        if at.level == 1 && at.edge == 1 && at.after.is_none() {
            let (walked, statements) =
                capture(tx.cascade_walk(job, list[edge], &at, CAP, &Cursor::Walk(next))).await;
            assert_eq!(walked?.hits, CAP, "a full page");
            tx.rollback().await?;
            sent = Some(statements);
            break;
        }
        tx.cascade_walk(job, list[edge], &at, CAP, &Cursor::Walk(next))
            .await?;
        tx.commit().await?;
    }
    let sent = sent.ok_or("the cursor never reached the tasks' parent edge")?;
    let [st] = sent.as_slice() else {
        return Err(format!("one statement, not {}", sent.len()).into());
    };
    let c = raw(t.app_url(), 1).await?;
    c.batch_execute("BEGIN").await?;
    let plan = explained(&c, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF)", st).await?;
    c.batch_execute("ROLLBACK").await?;
    let shown = plan.join("\n");
    // The subtasks read: every scan of the task table's parent index, its rows times its loops.
    let read: f64 = plan
        .iter()
        .filter(|l| l.contains("zt_task__parent__ix"))
        .filter_map(|l| {
            let rows: f64 = l
                .split("rows=")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            let loops: f64 = l
                .split("loops=")
                .nth(1)?
                .trim_end_matches(')')
                .parse()
                .ok()?;
            Some(rows * loops)
        })
        .sum();
    assert!(read > 0.0, "the parent index read nothing\n{shown}");
    assert!(
        read <= f64::from(2 * CAP),
        "read {read} subtasks for a page of {CAP}\n{shown}"
    );
    Ok(())
}

/// [`tenant_led`] on written plans: each way a plan fails, and the shapes that pass.
#[test]
fn tenant_led_reads_plans() {
    let plan = |lines: &[&str]| lines.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
    let led = plan(&[
        "Index Scan using zn_cascade_pkey on zn_cascade j",
        "  Index Cond: ((tenant_id = '77'::bigint) AND (id = '5'::bigint))",
        "  ->  Index Scan using zn_job_pkey on zn_job q",
        "        Index Cond: ((tenant_id = j.tenant_id) AND (id = j.queue_job))",
    ]);
    assert_eq!(tenant_led(&led, 77, true), Ok(()));
    let bitmap = plan(&[
        "Bitmap Heap Scan on zn_cascade_work w",
        "  Recheck Cond: (tenant_id = '77'::bigint)",
        "  ->  Bitmap Index Scan on zn_cascade_work_pkey",
        "        Index Cond: (tenant_id = '77'::bigint)",
    ]);
    assert_eq!(tenant_led(&bitmap, 77, true), Ok(()));
    let whole = plan(&[
        "Limit",
        "  ->  Index Scan using zn_cascade_pkey on zn_cascade j",
        "        Filter: (id = '5'::bigint)",
        "  ->  Index Scan using zn_job_pkey on zn_job q",
        "        Index Cond: ((tenant_id = '77'::bigint) AND (id = 1))",
    ]);
    assert_eq!(
        tenant_led(&whole, 77, true),
        Err("a scan of zn_cascade with no index condition".to_owned())
    );
    let last = plan(&["Index Only Scan using zt_task_pkey on zt_task c"]);
    assert_eq!(
        tenant_led(&last, 77, true),
        Err("a scan of zt_task with no index condition".to_owned())
    );
    let other = plan(&[
        "Index Scan using zn_cascade_pkey on zn_cascade j",
        "  Index Cond: ((tenant_id = '78'::bigint) AND (id = 5))",
    ]);
    assert!(tenant_led(&other, 77, true).is_err_and(|e| e.starts_with("not led by tenant 77")));
    let seq = plan(&["Seq Scan on zn_cascade j"]);
    assert_eq!(
        tenant_led(&seq, 77, true),
        Err("a sequential scan of zn_cascade".to_owned())
    );
    let writes = plan(&["Insert on zn_cascade", "  ->  Result"]);
    assert_eq!(tenant_led(&writes, 77, false), Ok(()));
    assert_eq!(
        tenant_led(&writes, 77, true),
        Err("no table of ours read".to_owned())
    );
}

/// The behaviour beside [`job_statements_tenant_led`]'s plans: the job's generation (after the
/// captures, rolled back, so their cursor stood undisturbed) stamps tenant 77's project and its two
/// tasks, and nothing of tenant 78, which holds the same ids.
async fn stamps_its_own(db: &Db, owner: &Client, job: i64) -> Result {
    generation(db, 77, job, 100).await?;
    assert_eq!(work(owner, 77, job).await?.len(), 3);
    assert_eq!(
        int(
            owner,
            "SELECT count(*) FROM zn_cascade_work WHERE tenant_id = 78"
        )
        .await?,
        0,
        "nothing of tenant 78 stamped"
    );
    Ok(())
}

// ── dead queue jobs at the phase move (#833 step 5b) ──

/// [`Tx::cascade_phase`] of `job` in its own transaction, in one statement.
async fn phased(db: &Db, tenant: i64, job: i64) -> Result<Phased> {
    let tx = db.begin(TenantId(tenant)).await?;
    let (moved, sent) = measure(tx.cascade_phase(job, &Cursor::Clear)).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the phase move", sent)?;
    tx.commit().await?;
    Ok(moved?)
}

/// A job whose queue job died (buried, or given up) holds nothing back before its point of no
/// return: the next phase move goes past a dead `checking` job, refuses every dead job of the
/// tenant still before that point (`walking`, `fencing`, `checking`) at its clean-up's first step,
/// and makes their queue jobs `ready` again with their attempts restarted, so the handler clears
/// their rows. A dead job past its point of no return (`deleting`) keeps the phase: an operator's
/// requeue resumes it. Another tenant's dead job is left alone.
#[tokio::test]
async fn phase_move_refuses_dead_jobs_before_no_return() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let dead_checking = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let dead_walking = job_in(&owner, 1, "walking", 1, Some("dead")).await?;
    let dead_fencing = job_in(&owner, 1, "fencing", 2, Some("dead")).await?;
    let elsewhere = job_in(&owner, 2, "checking", 0, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 3, Some("running")).await?;
    owner
        .batch_execute("UPDATE zn_job SET attempts = 3, finished_at = now() WHERE state = 'dead'")
        .await?;
    let got = phased(&db, 1, mine).await?;
    assert_eq!(
        got,
        Phased {
            moved: PhaseMove::Moved,
            refused: 3,
            requeued: 3,
        }
    );
    let refused = Cursor::Refused {
        refusal: None,
        clean: Clean::Work,
    }
    .encode()?;
    let rows = owner
        .query(
            "SELECT c.id, c.state, c.ahead, c.code, c.cursor::text, q.state, q.attempts, \
             q.finished_at IS NULL FROM zn_cascade AS c JOIN zn_job AS q \
             ON q.tenant_id = c.tenant_id AND q.id = c.queue_job ORDER BY c.id",
            &[],
        )
        .await?;
    for r in &rows {
        let id: i64 = r.get(0);
        let state: String = r.get(1);
        let cursor = parsed(r.get(4))?;
        let queue: String = r.get(5);
        let attempts: i64 = r.get(6);
        if [dead_checking, dead_walking, dead_fencing].contains(&id) {
            assert_eq!(state, "refused", "job {id}");
            assert_eq!(r.get::<_, Option<i64>>(2), None);
            assert_eq!(r.get::<_, Option<String>>(3), None);
            assert_eq!(cursor.as_ref(), Some(&refused));
            assert_eq!((queue.as_str(), attempts, r.get(7)), ("ready", 0, true));
        } else if id == elsewhere {
            assert_eq!((state.as_str(), queue.as_str()), ("checking", "dead"));
        } else {
            assert_eq!((id, state.as_str()), (mine, "checking"));
        }
    }
    // Past its point of no return a dead job keeps the phase, and is not refused.
    owner
        .batch_execute("DELETE FROM zn_cascade; DELETE FROM zn_job;")
        .await?;
    let deleting = job_in(&owner, 1, "deleting", 0, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Behind(deleting),
            refused: 0,
            requeued: 0,
        }
    );
    // A dead job another transaction holds is skipped and still holds the phase: only a job
    // this statement refuses lets it go. A later move refuses it and goes in.
    owner
        .batch_execute("DELETE FROM zn_cascade; DELETE FROM zn_job;")
        .await?;
    let held = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    let holder = db.begin(TenantId(1)).await?;
    holder.cascade_job(held).await?.ok_or("the held job")?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Behind(held),
            refused: 0,
            requeued: 0,
        },
        "a dead job not refused here still holds the phase"
    );
    holder.rollback().await?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Moved,
            refused: 1,
            requeued: 1,
        },
        "refused once nothing holds it"
    );
    Ok(())
}

/// A dead job past the lock cap is not refused by this move, and so still holds the phase.
#[tokio::test]
async fn phase_move_a_dead_job_past_the_lock_cap_holds_the_phase() -> Result {
    let (_t, owner, db) = migrated(1).await?;
    let first = job_in(&owner, 1, "walking", 0, Some("dead")).await?;
    let checking = job_in(&owner, 1, "checking", 1, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 2, Some("running")).await?;
    let got = phased(&db, 1, mine).await?;
    assert_eq!(
        got,
        Phased {
            moved: PhaseMove::Behind(checking),
            refused: 1,
            requeued: 1,
        }
    );
    let state = int(
        &owner,
        &format!("SELECT count(*) FROM zn_cascade WHERE id = {first} AND state = 'refused'"),
    )
    .await?;
    assert_eq!(state, 1, "the oldest dead job refused first");
    assert_eq!(
        phase(&db, 1, mine).await?,
        PhaseMove::Moved,
        "the next move"
    );
    Ok(())
}

/// A queue row purged past `ZN_JOBS_KEEP_DEAD_H` reads as dead: the move refuses the job, and
/// since no row is left to make ready, the same statement enqueues a new one keyed
/// `cascade:<id>` and points the job at it, so its clean-up still runs.
#[tokio::test]
async fn phase_move_refuses_a_purged_queue_row_and_enqueues_anew() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let lost = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let old = int(
        &owner,
        &format!("SELECT queue_job FROM zn_cascade WHERE id = {lost}"),
    )
    .await?;
    owner
        .batch_execute(&format!("DELETE FROM zn_job WHERE id = {old};"))
        .await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Moved,
            refused: 1,
            requeued: 1,
        }
    );
    purged_enqueued(&owner, lost, old).await
}

/// Job `lost`, whose queue row `old` was purged, is refused and points at a new `ready` queue row
/// keyed `cascade:<lost>` of its kind, payload and tenant, run as the framework.
async fn purged_enqueued(owner: &Client, lost: i64, old: i64) -> Result {
    let row = owner
        .query_one(
            "SELECT c.state, c.queue_job, q.state, q.kind, q.payload::text, q.idempotency_key, \
             q.attempts, q.max_attempts, q.run_as_user IS NULL AND q.run_as_role IS NULL, \
             q.tenant_id FROM zn_cascade AS c JOIN zn_job AS q \
             ON q.tenant_id = c.tenant_id AND q.id = c.queue_job WHERE c.id = $1",
            &[&lost],
        )
        .await?;
    let queue: i64 = row.get(1);
    assert_ne!(queue, old, "a new queue row");
    assert_eq!(row.get::<_, String>(0), "refused");
    assert_eq!(row.get::<_, String>(2), "ready");
    assert_eq!(row.get::<_, String>(3), "zn.cascade.delete");
    assert_eq!(
        parsed(row.get(4))?,
        Some(serde_json::json!({ "job": lost }))
    );
    assert_eq!(
        row.get::<_, Option<String>>(5),
        Some(format!("cascade:{lost}"))
    );
    assert_eq!((row.get::<_, i64>(6), row.get::<_, i64>(7)), (0, 3));
    assert!(row.get::<_, bool>(8), "run as the framework");
    assert_eq!(row.get::<_, i64>(9), 1);
    Ok(())
}

// ── the live delete jobs a tenant may hold (#833 step 5b) ──

/// A start of tenant 1 on project 1 allowing `live` live jobs, committed; what it did.
async fn start_capped(db: &Db, live: u32) -> Result<Started> {
    let tx = db.begin(TenantId(1)).await?;
    let (got, sent) = measure(start_live(&tx, live, &strings(&EXPECTED))).await;
    one("the start", sent)?;
    tx.commit().await?;
    Ok(got?)
}

/// `ZN_CASCADE_LIVE_JOBS`: a tenant holding that many live delete jobs starts none more, in the
/// start's own statement, and writes nothing; jobs no longer live (refused, done) and another
/// tenant's do not count. A failed gate answers as such whatever the count; a cap of 0 or past
/// `MAX_LIVE_JOBS` is refused before anything is sent.
#[tokio::test]
async fn start_refused_at_the_live_job_cap() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    let first = start_capped(&db, 2).await?;
    assert!(matches!(first, Started::Job(_)), "{first:?}");
    assert!(matches!(start_capped(&db, 2).await?, Started::Job(_)));
    assert_eq!(
        start_capped(&db, 2).await?,
        Started::Full { dead: 0 },
        "two live"
    );
    assert_eq!(written(&owner).await?, (2, 2, 2), "nothing written");
    assert!(matches!(start_capped(&db, 3).await?, Started::Job(_)));
    // Jobs no longer live free their places; another tenant's never took one.
    owner
        .batch_execute(
            "UPDATE zn_cascade SET state = 'refused' WHERE id = (SELECT min(id) FROM zn_cascade); \
             UPDATE zn_cascade SET state = 'done' WHERE id = (SELECT max(id) FROM zn_cascade);",
        )
        .await?;
    job_in(&owner, 2, "walking", 0, Some("ready")).await?;
    assert!(matches!(start_capped(&db, 2).await?, Started::Job(_)));
    assert_eq!(start_capped(&db, 2).await?, Started::Full { dead: 0 });
    // A failed gate answers as such, full or not.
    for live in [2, 3] {
        let tx = db.begin(TenantId(1)).await?;
        let got = start_live(&tx, live, &strings(&EXPECTED[..1])).await?;
        assert_eq!(got, Started::Gate { dead: 0 }, "{live}");
        tx.rollback().await?;
    }
    // A cap filled with dead jobs frees itself: the start refuses them in its own statement,
    // leaves them out of the count, and starts; a purged queue row reads as dead and is enqueued
    // anew. The refusals count once committed.
    owner
        .batch_execute("DELETE FROM zn_cascade_work; DELETE FROM zn_cascade; DELETE FROM zn_job;")
        .await?;
    let dead = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let lost = job_in(&owner, 1, "walking", 1, Some("dead")).await?;
    let old = int(
        &owner,
        &format!("SELECT queue_job FROM zn_cascade WHERE id = {lost}"),
    )
    .await?;
    owner
        .batch_execute(&format!("DELETE FROM zn_job WHERE id = {old};"))
        .await?;
    let before = db.cascade_refusals().dead;
    let got = start_capped(&db, 2).await?;
    assert!(matches!(got, Started::Job(_)), "{got:?}");
    assert_eq!(db.cascade_refusals().dead, before + 2, "two refused");
    let refused = int(
        &owner,
        &format!(
            "SELECT count(*) FROM zn_cascade AS c JOIN zn_job AS q ON q.id = c.queue_job \
             WHERE c.id = {dead} AND c.state = 'refused' AND q.state = 'ready' AND q.attempts = 0"
        ),
    )
    .await?;
    assert_eq!(refused, 1, "the dead job refused, its queue job ready");
    purged_enqueued(&owner, lost, old).await?;
    // A cap of none, or past the largest: refused before anything is sent.
    for live in [0, MAX_LIVE_JOBS + 1] {
        let tx = db.begin(TenantId(1)).await?;
        let (got, sent) = measure(start_live(&tx, live, &strings(&EXPECTED))).await;
        assert_eq!(sent.statements, 0, "{live}");
        assert_eq!(got.err().map(|e| e.code()), Some("ZN-S399"), "{live}");
        tx.rollback().await?;
    }
    Ok(())
}

/// The delete jobs, work rows and queue jobs of every tenant, read by the owner.
async fn written(owner: &Client) -> Result<(i64, i64, i64)> {
    Ok((
        int(owner, "SELECT count(*) FROM zn_cascade").await?,
        int(owner, "SELECT count(*) FROM zn_cascade_work").await?,
        int(owner, "SELECT count(*) FROM zn_job").await?,
    ))
}

/// `Db::cascade_refusals` (`zn_cascade_refused_total{reason="dead"}`): the jobs a phase move
/// refused for a dead queue job count once their transaction commits, by `Tx::commit` or by a wave
/// ending in `COMMIT`, and never when it rolls back.
#[tokio::test]
async fn dead_refusals_count_once_committed() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let dead = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    let state =
        |id: i64| format!("SELECT count(*) FROM zn_cascade WHERE id = {id} AND state = 'refused'");
    // Rolled back: the refusal is gone, and not counted.
    let tx = db.begin(TenantId(1)).await?;
    let got = tx.cascade_phase(mine, &Cursor::Clear).await?;
    assert_eq!(got.refused, 1);
    tx.rollback().await?;
    assert_eq!(db.cascade_refusals().dead, 0, "a rolled-back refusal");
    assert_eq!(int(&owner, &state(dead)).await?, 0);
    // Ended by a wave ending in ROLLBACK: not counted either.
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.cascade_phase(mine, &Cursor::Clear).await?.refused, 1);
    tx.finish(Wave::new(), End::Rollback).await?;
    assert_eq!(
        db.cascade_refusals().dead,
        0,
        "ended by a rolling-back wave"
    );
    // Committed by a wave ending in COMMIT: counted once.
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.cascade_phase(mine, &Cursor::Clear).await?.refused, 1);
    tx.finish(Wave::new(), End::Commit).await?;
    assert_eq!(db.cascade_refusals().dead, 1, "committed by a wave");
    assert_eq!(int(&owner, &state(dead)).await?, 1);
    // Committed by Tx::commit, after another refusal: counted on top.
    let second = job_in(&owner, 1, "walking", 2, Some("dead")).await?;
    let other = job_in(&owner, 1, "fencing", 3, Some("running")).await?;
    assert_eq!(phased(&db, 1, other).await?.refused, 1);
    assert_eq!(db.cascade_refusals().dead, 2, "committed by Tx::commit");
    assert_eq!(int(&owner, &state(second)).await?, 1);
    Ok(())
}

/// A start of tenant 1 on project 1 in `tx` allowing `live` live jobs, its gate expecting
/// `expected`.
async fn start_live(
    tx: &zn_sql::Tx,
    live: u32,
    expected: &[String],
) -> std::result::Result<Started, DbError> {
    let tables = strings(&["zt_project", "zt_task"]);
    let model = ident("zt_project");
    tx.cascade_start(&Start {
        model: &model,
        roots: &[1],
        starter: Some(5),
        edges: &[7; 32],
        reach: Reach {
            schema: "public",
            tables: &tables,
            expected,
        },
        max_attempts: 3,
        live,
    })
    .await
}

// ── a purge in flight, a purged job holding the phase, a missing leaf (#833 step 5b-2) ──

/// Waits until a backend of the database is blocked by backend `pid`. At most 1,000 looks 10 ms
/// apart (a hang guard; nothing is timed).
async fn until_blocked_by(watcher: &Client, pid: i64) -> Result {
    let sql = format!(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
         AND {pid} = ANY (pg_blocking_pids(pid))"
    );
    for _ in 0..1_000 {
        if int(watcher, &sql).await? > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("nothing waited for backend {pid}").into())
}

/// A purge of a dead queue row committing while the phase move runs: the move reads the row as
/// there in its snapshot, but locks it first, waits for the purge, finds it gone, and so enqueues
/// a new queue row for the refused job instead of updating nothing and leaving the job refused
/// with no clean-up (rv910d).
#[tokio::test]
async fn phase_move_waits_out_a_purge_in_flight_and_enqueues_anew() -> Result {
    let (t, owner, db) = migrated(100).await?;
    let lost = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let old = int(
        &owner,
        &format!("SELECT queue_job FROM zn_cascade WHERE id = {lost}"),
    )
    .await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    let purge = connect(t.owner_url()).await?;
    let pid = int(&purge, "SELECT pg_backend_pid()::int8").await?;
    purge
        .batch_execute(&format!("BEGIN; DELETE FROM zn_job WHERE id = {old};"))
        .await?;
    let commits = async {
        until_blocked_by(&owner, pid).await?;
        purge.batch_execute("COMMIT").await?;
        Result::Ok(())
    };
    let (moved, committed) = tokio::join!(phased(&db, 1, mine), commits);
    committed?;
    assert_eq!(
        moved?,
        Phased {
            moved: PhaseMove::Moved,
            refused: 1,
            requeued: 1,
        }
    );
    purged_enqueued(&owner, lost, old).await
}

/// A job whose queue row was purged and that this move does not refuse (past the lock cap, or
/// held by another transaction) still holds the phase, as a dead one does: only a job the
/// statement refuses lets it go.
#[tokio::test]
async fn phase_move_a_purged_job_past_the_cap_or_held_holds_the_phase() -> Result {
    let (_t, owner, db) = migrated(1).await?;
    // Past the lock cap of 1: the older dead job is refused, the purged one holds the phase.
    let first = job_in(&owner, 1, "walking", 0, Some("dead")).await?;
    let checking = job_in(&owner, 1, "checking", 1, Some("dead")).await?;
    purge_queue_row(&owner, checking).await?;
    let mine = job_in(&owner, 1, "fencing", 2, Some("running")).await?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Behind(checking),
            refused: 1,
            requeued: 1,
        },
        "a purged job past the lock cap"
    );
    assert_eq!(
        int(
            &owner,
            &format!("SELECT count(*) FROM zn_cascade WHERE id = {first} AND state = 'refused'"),
        )
        .await?,
        1
    );
    // Held by another transaction: skipped, and still in the way.
    owner
        .batch_execute("DELETE FROM zn_cascade; DELETE FROM zn_job;")
        .await?;
    let held = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    purge_queue_row(&owner, held).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    let holder = db.begin(TenantId(1)).await?;
    holder.cascade_job(held).await?.ok_or("the held job")?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Behind(held),
            refused: 0,
            requeued: 0,
        },
        "a purged job another transaction holds"
    );
    holder.rollback().await?;
    assert_eq!(
        phased(&db, 1, mine).await?,
        Phased {
            moved: PhaseMove::Moved,
            refused: 1,
            requeued: 1,
        },
        "refused and enqueued anew once nothing holds it"
    );
    Ok(())
}

/// Deletes job `id`'s queue row, as the purge past `ZN_JOBS_KEEP_DEAD_H` does.
async fn purge_queue_row(owner: &Client, id: i64) -> Result {
    owner
        .batch_execute(&format!(
            "DELETE FROM zn_job WHERE id = (SELECT queue_job FROM zn_cascade WHERE id = {id});"
        ))
        .await?;
    Ok(())
}

/// Every table of the reach must be there as a table of the schema: a leaf no foreign key points
/// into, renamed or dropped outside the planner (or a view of its name in its place), fails the
/// gate though the key list is unchanged.
#[tokio::test]
async fn edges_match_refuses_a_renamed_leaf() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute(
            "CREATE TABLE zt_leaf (tenant_id bigint NOT NULL, id bigint NOT NULL, \
             PRIMARY KEY (tenant_id, id));",
        )
        .await?;
    let tables = strings(&["zt_leaf", "zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let check = || {
        let (db, tables, expected) = (&db, &tables, &expected);
        async move {
            let tx = db.begin(TenantId(1)).await?;
            let ok = tx
                .cascade_edges_match(&Reach {
                    schema: "public",
                    tables,
                    expected,
                })
                .await?;
            tx.rollback().await?;
            Result::Ok(ok)
        }
    };
    assert!(check().await?, "every table there");
    owner
        .batch_execute("ALTER TABLE zt_leaf RENAME TO zt_leaf_old")
        .await?;
    assert!(!check().await?, "a renamed leaf");
    owner
        .batch_execute("CREATE VIEW zt_leaf AS SELECT * FROM zt_leaf_old")
        .await?;
    assert!(!check().await?, "a view of its name is no table");
    owner
        .batch_execute("DROP VIEW zt_leaf; ALTER TABLE zt_leaf_old RENAME TO zt_leaf")
        .await?;
    assert!(check().await?, "renamed back");
    Ok(())
}

/// An adoption of a job whose edges are all zero (a job no release's digest names) takes no
/// advisory key: its gate rides in its one statement, so it goes on while the install holds the
/// edge lock exclusive, and the page's transaction holds no advisory lock after it.
#[tokio::test]
async fn adoption_from_zero_edges_takes_no_key() -> Result {
    let (t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    let job = start(&db, 1, "zt_project", &[1]).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET edges = decode(repeat('00', 32), 'hex') WHERE id = {job};"
        ))
        .await?;
    let install = connect(t.owner_url()).await?;
    install
        .batch_execute(&format!(
            "SELECT pg_advisory_lock({})",
            zn_sql::cascade::EDGE_LOCK
        ))
        .await?;
    let tables = strings(&["zt_project", "zt_task"]);
    let expected = strings(&EXPECTED);
    let reach = Reach {
        schema: "public",
        tables: &tables,
        expected: &expected,
    };
    let tx = db.begin(TenantId(1)).await?;
    let (adopted, sent) = measure(tx.cascade_adopt(
        job,
        &[0; 32],
        &[9; 32],
        &reach,
        &Cursor::start(),
        &Cursor::Recount,
    ))
    .await;
    one("an adoption", sent)?;
    assert_eq!(adopted?, Some(JobState::Walking));
    let keys = int(
        &owner,
        &format!(
            "SELECT count(*) FROM pg_locks AS l JOIN pg_stat_activity AS a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND a.usename = '{}'",
            app_name()
        ),
    )
    .await?;
    assert_eq!(keys, 0, "the page holds no advisory key");
    tx.commit().await?;
    Ok(())
}

// ── the sources a walk read (#935) ──

/// A walk statement answers the sources it read, at most the page it was asked: `k` childless
/// sources and a page of `left` read `min(k, left)` of them, and the edge ends only when fewer
/// than `left` were left.
#[tokio::test]
async fn walk_counts_the_sources_it_read() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project SELECT 1, g FROM generate_series(1, 6) AS g;")
        .await?;
    let job = start(&db, 1, "zt_project", &[1, 2, 3, 4, 5, 6]).await?;
    let edges = Edges::new();
    for (left, sources, ended) in [(4, 4, false), (6, 6, false), (7, 6, true), (10, 6, true)] {
        let tx = db.begin(TenantId(1)).await?;
        let Some(Cursor::Walk(at)) = tx.cascade_job(job).await?.and_then(|r| r.cursor) else {
            return Err("a new job walks".into());
        };
        let next = Cursor::Walk(Walk { edge: 1, ..at });
        let walked = tx
            .cascade_walk(job, edges.list()[0], &at, left, &next)
            .await?;
        assert_eq!(
            (walked.hits, walked.sources, walked.ended),
            (0, sources, ended),
            "a page of {left}"
        );
        tx.rollback().await?;
    }
    Ok(())
}

// ── one phase holder rule, one refusal writer (#936) ──

/// A dead holder another transaction locks cannot be refused by the move, so it still holds the
/// phase: the move waits behind it, and the jobs route reads it as not holding (the next move
/// refuses it), so its starter reads that the job retries. Once the lock is released the next
/// move refuses it and moves.
#[tokio::test]
async fn phase_move_waits_behind_a_locked_dead_holder_and_the_route_reads_retrying() -> Result {
    let (t, owner, db) = migrated(100).await?;
    let holder = job_in(&owner, 1, "checking", 0, Some("dead")).await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET starter = 5 WHERE id = {mine};"
        ))
        .await?;
    let locker = connect(t.owner_url()).await?;
    locker
        .batch_execute(&format!(
            "BEGIN; SELECT 1 FROM zn_cascade WHERE id = {holder} FOR UPDATE;"
        ))
        .await?;
    assert_eq!(phase(&db, 1, mine).await?, PhaseMove::Behind(holder));
    let tx = db.begin(TenantId(1)).await?;
    let status = tx.cascade_status(mine, 5).await?.ok_or("the job")?;
    tx.rollback().await?;
    let ahead = status.ahead.ok_or("it waits")?;
    assert!(
        !ahead.live,
        "a dead holder reads as refused next: {ahead:?}"
    );
    locker.batch_execute("COMMIT").await?;
    assert_eq!(phase(&db, 1, mine).await?, PhaseMove::Moved);
    let refused =
        format!("SELECT count(*) FROM zn_cascade WHERE id = {holder} AND state = 'refused'");
    assert_eq!(int(&owner, &refused).await?, 1);
    Ok(())
}

/// The breaker's refusal clears `ahead` as the dead refusal does: a refused job never reads as
/// waiting behind another.
#[tokio::test]
async fn the_breakers_refusal_clears_ahead() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let first = job_in(&owner, 1, "checking", 0, Some("ready")).await?;
    let waiting = job_in(&owner, 1, "fencing", 1, Some("ready")).await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_cascade SET ahead = {first} WHERE id = {waiting};"
        ))
        .await?;
    let tx = db.begin(TenantId(1)).await?;
    let ids = tx.refuse_jobs(&["fencing"], None, "ZN-M096").await?;
    tx.commit().await?;
    assert_eq!(ids, [waiting]);
    let cleared = format!(
        "SELECT count(*) FROM zn_cascade WHERE id = {waiting} AND state = 'refused' \
         AND ahead IS NULL AND code = 'ZN-M096'"
    );
    assert_eq!(int(&owner, &cleared).await?, 1);
    Ok(())
}

// ── the sweep's revisit of dead delete jobs (#934) ──

/// A delete job of `tenant` in `state` whose queue job (payload `{"job": <id>}`, as the start
/// writes it) is dead: the job's id and its queue job's.
async fn ended_job(owner: &Client, tenant: i64, state: &str) -> Result<(i64, i64)> {
    let job = int(
        owner,
        &format!(
            "INSERT INTO zn_cascade (tenant_id, model, state, edges) \
             VALUES ({tenant}, 'zt_project', '{state}', decode(repeat('00', 32), 'hex')) RETURNING id"
        ),
    )
    .await?;
    let queue = int(
        owner,
        &format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             VALUES ({tenant}, 'zn.cascade.delete', jsonb_build_object('job', {job}), 3, now()) \
             RETURNING id"
        ),
    )
    .await?;
    owner
        .batch_execute(&format!(
            "UPDATE zn_job SET state = 'dead', attempts = 3 WHERE id = {queue}; \
             UPDATE zn_cascade SET queue_job = {queue} WHERE id = {job};"
        ))
        .await?;
    Ok((job, queue))
}

/// Whether queue job `queue` is ready again with its attempts restarted.
async fn resumed(owner: &Client, queue: i64) -> Result<bool> {
    Ok(int(
        owner,
        &format!(
            "SELECT count(*) FROM zn_job WHERE id = {queue} AND state = 'ready' AND attempts = 0"
        ),
    )
    .await?
        == 1)
}

/// The revivals the tests use: at most 2, an hour's backoff doubling per revival.
const REVIVE: Revive = Revive {
    cap: 2,
    period: Duration::from_hours(1),
};

/// One committed revisit of `tenant`, measured: one statement in one round trip.
async fn revisit(db: &Db, tenant: i64) -> Result<Revisited> {
    let tx = db.begin(TenantId(tenant)).await?;
    let (got, sent) = measure(tx.cascade_revisit(3, REVIVE)).await;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a revisit", sent)?;
    let got = got?;
    tx.commit().await?;
    Ok(got)
}

/// Queue job `queue` dead again, `hours` ago.
async fn died(owner: &Client, queue: i64, hours: i64) -> Result {
    owner
        .batch_execute(&format!(
            "UPDATE zn_job SET state = 'dead', attempts = 3, \
             finished_at = now() - interval '{hours} hours' WHERE id = {queue};"
        ))
        .await?;
    Ok(())
}

/// The revisit refuses a dead job before its point of no return and makes the dead queue jobs of
/// refused and finished jobs ready again, at most the lock cap a statement, oldest queue row first;
/// a job past its point of no return and another tenant's are left; a row another transaction
/// locks is skipped until it is released; a full page of revivals never reads as full (the next
/// hourly revisit takes the rest, nothing chains); the counts follow the commit.
#[tokio::test]
async fn revisit_refuses_dead_live_jobs_and_requeues_ended_ones() -> Result {
    let (t, owner, db) = migrated(2).await?;
    let mut ended = Vec::new();
    for state in ["refused", "refused", "refused", "done"] {
        ended.push(ended_job(&owner, 1, state).await?);
    }
    let walking = job_in(&owner, 1, "walking", 0, Some("dead")).await?;
    let (_, deleting) = ended_job(&owner, 1, "deleting").await?;
    let (_, other) = ended_job(&owner, 2, "refused").await?;
    let before = db.cascade_refusals();
    let first = revisit(&db, 1).await?;
    assert_eq!(
        first,
        Revisited {
            refused: 1,
            requeued: 1,
            resumed: 2,
            abandoned: 0,
            full: false,
        },
        "a full page of revivals does not chain"
    );
    let state =
        |id: i64| format!("SELECT count(*) FROM zn_cascade WHERE id = {id} AND state = 'refused'");
    assert_eq!(int(&owner, &state(walking)).await?, 1);
    assert!(resumed(&owner, ended[0].1).await? && resumed(&owner, ended[1].1).await?);
    assert!(!resumed(&owner, ended[2].1).await?, "past the lock cap");
    assert_eq!(revisit(&db, 1).await?.resumed, 2);
    assert_eq!(
        revisit(&db, 1).await?,
        Revisited {
            refused: 0,
            requeued: 0,
            resumed: 0,
            abandoned: 0,
            full: false,
        },
        "nothing left: a second revisit changes nothing"
    );
    for (_, queue) in &ended {
        assert!(resumed(&owner, *queue).await?, "{queue}");
    }
    let dead = |q: i64| format!("SELECT count(*) FROM zn_job WHERE id = {q} AND state = 'dead'");
    assert_eq!(
        int(&owner, &dead(deleting)).await?,
        1,
        "past no return: left"
    );
    assert_eq!(int(&owner, &dead(other)).await?, 1, "another tenant: left");
    let after = db.cascade_refusals();
    assert_eq!(
        (
            after.dead - before.dead,
            after.requeued - before.requeued,
            after.resumed - before.resumed
        ),
        (1, 1, 4)
    );
    // A dead queue row another transaction holds is skipped, never waited for.
    let (_, held) = ended_job(&owner, 1, "refused").await?;
    let locker = connect(t.owner_url()).await?;
    locker
        .batch_execute(&format!(
            "BEGIN; SELECT 1 FROM zn_job WHERE id = {held} FOR UPDATE;"
        ))
        .await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 0, "skipped while held");
    locker.batch_execute("COMMIT").await?;
    // Rolled back, it counts nothing; committed, it counts once.
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.cascade_revisit(3, REVIVE).await?.resumed, 1);
    tx.rollback().await?;
    assert_eq!(db.cascade_refusals().resumed, after.resumed, "rolled back");
    assert!(!resumed(&owner, held).await?);
    assert_eq!(revisit(&db, 1).await?.resumed, 1);
    assert!(resumed(&owner, held).await?);
    assert_eq!(db.cascade_refusals().resumed, after.resumed + 1);
    Ok(())
}

/// A queue job that keeps dying is revived only after a backoff that doubles per revival (the
/// period times 2^n), at most the cap of times; past it the queue job stays dead, marked, and is
/// counted abandoned once. A revival cap above the largest is refused before anything is sent.
#[tokio::test]
async fn revisit_backs_off_and_abandons_a_queue_job_that_keeps_dying() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    let (_, queue) = ended_job(&owner, 1, "refused").await?;
    let revivals = |q: i64| {
        format!("SELECT coalesce((payload->>'revivals')::int8, 0) FROM zn_job WHERE id = {q}")
    };
    // Dead a moment ago: inside the first backoff (one period).
    died(&owner, queue, 0).await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 0, "inside its backoff");
    died(&owner, queue, 2).await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 1);
    assert_eq!(int(&owner, &revivals(queue)).await?, 1);
    // Revived once, it waits two periods: dead for one is not enough, for three is.
    died(&owner, queue, 1).await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 0, "the backoff doubled");
    died(&owner, queue, 3).await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 1);
    assert_eq!(int(&owner, &revivals(queue)).await?, 2);
    // At the cap (2): left dead and counted abandoned, once.
    died(&owner, queue, 0).await?;
    let before = db.cascade_refusals().abandoned;
    let third = revisit(&db, 1).await?;
    assert_eq!((third.resumed, third.abandoned), (0, 1));
    assert_eq!(revisit(&db, 1).await?.abandoned, 0, "counted once");
    assert_eq!(db.cascade_refusals().abandoned, before + 1);
    let dead = format!(
        "SELECT count(*) FROM zn_job WHERE id = {queue} AND state = 'dead' \
         AND payload->>'abandoned' = 'true'"
    );
    assert_eq!(int(&owner, &dead).await?, 1);
    // A malformed payload is never cast: its row is not revived, nothing fails.
    owner
        .batch_execute("INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at, state) \
             VALUES (1, 'zn.cascade.delete', '{\"job\": \"x\", \"revivals\": \"y\"}', 3, now(), 'dead');")
        .await?;
    assert_eq!(revisit(&db, 1).await?.resumed, 0);
    let tx = db.begin(TenantId(1)).await?;
    let (got, sent) = measure(tx.cascade_revisit(
        3,
        Revive {
            cap: MAX_REVIVALS + 1,
            ..REVIVE
        },
    ))
    .await;
    assert_eq!(sent.statements, 0);
    assert_eq!(got.err().map(|e| e.code()), Some("ZN-S399"));
    tx.rollback().await?;
    Ok(())
}

/// The phase move and the start leave an ended job's dead queue job to the sweep: only the hourly
/// revisit revives it, under its backoff and cap.
#[tokio::test]
async fn phase_move_and_start_leave_an_ended_jobs_dead_queue_job() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    let (_, refused) = ended_job(&owner, 1, "refused").await?;
    let mine = job_in(&owner, 1, "fencing", 1, Some("running")).await?;
    assert_eq!(phase(&db, 1, mine).await?, PhaseMove::Moved);
    start(&db, 1, "zt_project", &[1]).await?;
    assert!(!resumed(&owner, refused).await?);
    assert_eq!(revisit(&db, 1).await?.resumed, 1);
    Ok(())
}

// ── a refused start's dead refusals, alone in a fresh transaction (#954) ──

/// A start the live job cap refuses answers how many dead jobs its statement refused; rolled back,
/// those refusals go with the caller's writes, and `Tx::cascade_refuse_dead` in a fresh transaction
/// refuses them again alone: one statement, counted once committed, a dead queue job ready again and
/// a purged one enqueued anew. A second one finds nothing left.
#[tokio::test]
async fn a_refused_start_rolls_back_and_its_dead_refusals_go_alone() -> Result {
    let (_t, owner, db) = migrated(100).await?;
    owner
        .batch_execute("INSERT INTO zt_project VALUES (1, 1);")
        .await?;
    // A cap of 1, full with a live job once the dead one and the purged one are refused.
    job_in(&owner, 1, "walking", 0, Some("ready")).await?;
    let dead = job_in(&owner, 1, "checking", 1, Some("dead")).await?;
    let lost = job_in(&owner, 1, "walking", 2, Some("dead")).await?;
    let old = int(
        &owner,
        &format!("SELECT queue_job FROM zn_cascade WHERE id = {lost}"),
    )
    .await?;
    owner
        .batch_execute(&format!("DELETE FROM zn_job WHERE id = {old};"))
        .await?;
    let refused = format!(
        "SELECT count(*) FROM zn_cascade AS c JOIN zn_job AS q ON q.id = c.queue_job \
         WHERE c.id IN ({dead}, {lost}) AND c.state = 'refused' AND q.state = 'ready' \
         AND q.attempts = 0"
    );
    let before = db.cascade_refusals().dead;
    let tx = db.begin(TenantId(1)).await?;
    let got = start_live(&tx, 1, &strings(&EXPECTED)).await?;
    assert_eq!(got, Started::Full { dead: 2 });
    tx.rollback().await?;
    assert_eq!(
        int(&owner, &refused).await?,
        0,
        "rolled back with the start"
    );
    assert_eq!(db.cascade_refusals().dead, before, "not counted");
    let tx = db.begin(TenantId(1)).await?;
    let (got, sent) = measure(tx.cascade_refuse_dead(3)).await;
    one("the dead refusal", sent)?;
    assert_eq!(
        got?,
        DeadRefused {
            refused: 2,
            requeued: 2
        }
    );
    tx.commit().await?;
    assert_eq!(int(&owner, &refused).await?, 2, "refused, queue jobs ready");
    assert_eq!(
        db.cascade_refusals().dead,
        before + 2,
        "counted once committed"
    );
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(
        tx.cascade_refuse_dead(3).await?,
        DeadRefused {
            refused: 0,
            requeued: 0
        }
    );
    tx.rollback().await?;
    Ok(())
}
