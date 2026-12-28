//! The delete job's query model against Postgres 18, run as `zn_app` (docs/decisions.md 2.2 "The
//! query model of the delete job", #833 step 2):
//!
//! 1. the overlay's encoding round-trips every column type a stored compute can have, through the
//!    encoding and the overlay read, unchanged (JSON `null` apart from SQL `NULL`, an absent key and
//!    another job's value read the live column); the float strings read back exactly;
//! 2. the hiding term leaves out a job's records and the rows pointing at them, for one job in any
//!    state, and for outside writes the tenant's `deleting` and `blocked` jobs only, never another
//!    tenant's; one statement each;
//! 3. with no job to hide or rely on, only the gates run: the probes are never executed;
//! 4. the `ZN-H446` probe refuses a write to a row another job in the phase relies on and nothing
//!    else, reading the value table's primary key beside 100,000 rows of a finished job, with its
//!    buffers bounded the same at 100 rows and at 100,000 (one index level at most); the overlay
//!    read joins its value row by all four key columns;
//! 5. an overlaid `numeric(p,s)` reads back at its column's scale;
//! 6. both gates read the jobs by the partial index of live jobs, `zn_cascade__live__ix`;
//! 7. the reliance read (#833 step 4) flags only the rows a job in the phase holds, with that job.
mod common;

use std::error::Error;

use common::{col, id, table};
use tokio_postgres::{Client, NoTls};
use zn_sql::admin::Admin;
use zn_sql::cascade::{encode, vals};
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, ColumnType};
use zn_sql::query::{
    CascadeTerm, Cond, Dir, Jobs, NotRelied, OrderBy, Overlay, OverlaySelect, Reliance, Select,
    Statement, TenantId, Update, Value, Without,
};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Three module tables of two tenants, row-level security forced as the planner does.
const SCHEMA: &str = r#"
CREATE TABLE zt_order (
  tenant_id bigint NOT NULL, id bigint GENERATED ALWAYS AS IDENTITY, total numeric(14,4),
  PRIMARY KEY (tenant_id, id));
CREATE TABLE zt_line (
  tenant_id bigint NOT NULL, id bigint GENERATED ALWAYS AS IDENTITY, "order" bigint,
  PRIMARY KEY (tenant_id, id));
CREATE TABLE zt_vec (
  tenant_id bigint NOT NULL, id bigint GENERATED ALWAYS AS IDENTITY, b boolean, i int8,
  d numeric(20,4), dt date, ts timestamptz, tx text, j jsonb, PRIMARY KEY (tenant_id, id));
ALTER TABLE zt_order ENABLE ROW LEVEL SECURITY;
ALTER TABLE zt_order FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON zt_order USING ({policy}) WITH CHECK ({policy});
ALTER TABLE zt_line ENABLE ROW LEVEL SECURITY;
ALTER TABLE zt_line FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON zt_line USING ({policy}) WITH CHECK ({policy});
ALTER TABLE zt_vec ENABLE ROW LEVEL SECURITY;
ALTER TABLE zt_vec FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON zt_vec USING ({policy}) WITH CHECK ({policy});
"#;

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// The tables above, then the delete jobs' migrations as the server applies them.
async fn migrated() -> Result<(TestDb, Admin)> {
    let t = TestDb::new(
        "sql",
        &SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?;
    let app = app_role()?;
    let across = AppRole::new(id(zn_sql::across::DEFAULT_ACROSS_ROLE))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for entry in zn_sql::cascade::framework_migrations(&app)?
        .into_iter()
        .chain(zn_sql::cascade::tenant_migrations(&app, &across)?)
    {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    Ok((t, owner))
}

/// A delete job of `tenant` on `model` in `state`; jobs are numbered from 1 in insert order.
fn job(tenant: i64, model: &str, state: &str) -> String {
    format!(
        "INSERT INTO zn_cascade (tenant_id, model, state, edges) \
         VALUES ({tenant}, '{model}', '{state}', decode(repeat('00', 32), 'hex'));"
    )
}

fn set_state(job: i64, state: &str) -> String {
    format!("UPDATE zn_cascade SET state = '{state}' WHERE id = {job};")
}

fn work(tenant: i64, model: &str, id: i64, job: i64) -> String {
    format!(
        "INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
         VALUES ({tenant}, '{model}', {id}, {job});"
    )
}

/// A value row of `job` on the record `id` of `model` holding `vals` (JSON text).
fn value(tenant: i64, model: &str, id: i64, job: i64, vals: &str) -> String {
    format!(
        "INSERT INTO zn_cascade_value (tenant_id, job, model, id, vals) \
         VALUES ({tenant}, {job}, '{model}', {id}, '{}'::jsonb);",
        vals.replace('\'', "''")
    )
}

fn term(t: CascadeTerm) -> Cond {
    Cond::Cascade(Box::new(t))
}

fn by_id(alias: &str) -> Vec<OrderBy> {
    vec![OrderBy {
        col: col(alias, "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }]
}

fn ints(rows: &[Vec<Option<Value>>]) -> Vec<i64> {
    rows.iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect()
}

async fn raw(url: &str, tenant: i64) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false)"
        ))
        .await?;
    Ok(client)
}

/// The statement with each parameter written in as a literal, for `EXPLAIN`: every parameter is
/// cast in the text, so a quoted literal takes the same type.
fn inline(st: &Statement) -> Result<String> {
    let mut sql = st.sql.clone();
    for (i, p) in st.params.iter().enumerate().rev() {
        let text = match p {
            Some(Value::Int(n)) => n.to_string(),
            Some(Value::Text(s) | Value::Decimal(s)) => s.replace('\'', "''"),
            other => return Err(format!("no literal for {other:?}").into()),
        };
        sql = sql.replace(&format!("${}::", i + 1), &format!("'{text}'::"));
    }
    Ok(sql)
}

/// `EXPLAIN (ANALYZE, BUFFERS)` of `sql` inside a transaction rolled back after, as text lines.
async fn explain(c: &Client, sql: &str) -> Result<Vec<String>> {
    c.batch_execute("BEGIN").await?;
    let rows = c
        .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), &[])
        .await;
    c.batch_execute("ROLLBACK").await?;
    Ok(rows?.iter().map(|r| r.get::<_, String>(0)).collect())
}

/// The plan node reading `relation` under `alias`, and the buffers (shared hits and reads) on
/// the lines of that node, up to the next node.
fn node(plan: &[String], relation: &str, alias: &str) -> Option<(String, u64)> {
    let at = plan
        .iter()
        .position(|l| l.contains(&format!(" on {relation} \"{alias}\"")))?;
    let mut buffers = 0;
    for line in &plan[at + 1..] {
        if line.contains("->") || line.contains("InitPlan") || line.contains("SubPlan") {
            break;
        }
        if let Some(rest) = line.trim_start().strip_prefix("Buffers:") {
            for part in rest.split_whitespace() {
                if let Some(n) = part
                    .strip_prefix("hit=")
                    .or_else(|| part.strip_prefix("read="))
                {
                    buffers += n.trim_end_matches(',').parse::<u64>().ok()?;
                }
            }
        }
    }
    Some((plan[at].clone(), buffers))
}

const VEC_COLUMNS: [(&str, ColumnType); 7] = [
    ("b", ColumnType::Boolean),
    ("i", ColumnType::Bigint),
    ("d", ColumnType::Numeric(Some((20, 4)))),
    ("dt", ColumnType::Date),
    ("ts", ColumnType::Timestamptz),
    ("tx", ColumnType::Text),
    ("j", ColumnType::Jsonb),
];

fn vec_select(tenant: i64) -> Select {
    let mut columns = vec![col("t0", "id")];
    columns.extend(VEC_COLUMNS.iter().map(|(c, _)| col("t0", c)));
    Select {
        tenant: TenantId(tenant),
        from: table("zt_vec", "t0"),
        columns,
        filter: Cond::True,
        order: by_id("t0"),
        limit: None,
        offset: None,
    }
}

#[tokio::test]
async fn overlay_encoding_vectors_round_trip_unchanged() -> Result {
    let (t, owner) = migrated().await?;
    // Rows 1 to 3 hold the vectors; rows 4 to 6 get them through the overlay; row 7 has an empty
    // overlay row and row 8 another job's value only.
    owner
        .script(
            "INSERT INTO zt_vec (tenant_id, b, i, d, dt, ts, tx, j) VALUES \
             (1, true, 9007199254740993, -12.3400, '2026-12-28', '2026-12-28 10:11:12.123456+05:30', \
              E'a \"q\" ''b'' \\\\ \\u00fc', '{\"a\": [1, {\"b\": null}], \"c\": \"x\"}'), \
             (1, false, -9223372036854775808, 0.0001, '0001-01-01', '1970-01-01 00:00:00+00', '', 'null'), \
             (1, NULL, NULL, NULL, NULL, NULL, NULL, NULL), \
             (1, true, 1, 1, '2000-01-01', '2000-01-01 00:00:00+00', 'live', '1'), \
             (1, true, 1, 1, '2000-01-01', '2000-01-01 00:00:00+00', 'live', '1'), \
             (1, true, 1, 1, '2000-01-01', '2000-01-01 00:00:00+00', 'live', '1'), \
             (1, true, 7, 7, '2007-07-07', '2007-07-07 07:07:07+00', 'kept', '[7]'), \
             (1, false, 8, 8, '2008-08-08', '2008-08-08 08:08:08+00', 'own', '8');",
        )
        .await?;
    owner
        .script(&format!(
            "{}{}",
            job(1, "zt_vec", "checking"),
            job(1, "zt_vec", "checking")
        ))
        .await?;
    let live = t.db().select(&vec_select(1)).await?;
    assert_eq!(ints(&live), (1..=8).collect::<Vec<_>>());
    let names: Vec<zn_sql::Ident> = VEC_COLUMNS.iter().map(|(c, _)| id(c)).collect();
    let mut script = String::new();
    for (k, row) in live[..3].iter().enumerate() {
        let encoded = vals(names.iter().zip(row[1..].iter().map(Option::as_ref)));
        let record = i64::try_from(k)? + 4;
        script.push_str(&value(1, "zt_vec", record, 1, &encoded.to_string()));
    }
    script.push_str(&value(1, "zt_vec", 7, 1, "{}"));
    script.push_str(&value(
        1,
        "zt_vec",
        8,
        2,
        r#"{"i": "99", "tx": "other job"}"#,
    ));
    owner.script(&script).await?;
    let read = OverlaySelect {
        select: vec_select(1),
        overlay: Overlay {
            job: 1,
            columns: VEC_COLUMNS.iter().map(|(c, ty)| (id(c), *ty)).collect(),
        },
    };
    let tx = t.db().begin(TenantId(1)).await?;
    let (got, sent) = measure(tx.overlay_select(&read)).await;
    let got = got?;
    tx.rollback().await?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("the overlay read", sent)?;
    assert_eq!(got.len(), 8);
    for k in 0..3 {
        assert_eq!(got[k + 3][1..], live[k][1..], "vector row {}", k + 1);
        assert_eq!(got[k], live[k], "a row without an overlay row reads live");
    }
    assert_eq!(
        got[4][7],
        Some(Value::Json(serde_json::Value::Null)),
        "a JSON null value stays apart from SQL NULL"
    );
    assert_eq!(got[5][7], None);
    assert!(
        got[5][1..].iter().all(Option::is_none),
        "SQL NULL in every type"
    );
    assert_eq!(got[6], live[6], "an absent key reads the live column");
    assert_eq!(got[7], live[7], "another job's values are not this job's");
    Ok(())
}

#[tokio::test]
async fn the_float_strings_read_back_exactly() -> Result {
    let (_t, owner) = migrated().await?;
    for f in [
        0.1,
        -2.5,
        0.0,
        -0.0,
        1e300,
        5e-324,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let doc = serde_json::json!({ "f": encode(Some(&Value::Float(f))) }).to_string();
        let want = match (f.is_nan(), f.is_infinite(), f.is_sign_positive()) {
            (true, _, _) => "NaN".to_owned(),
            (false, true, true) => "Infinity".to_owned(),
            (false, true, false) => "-Infinity".to_owned(),
            (false, false, _) => format!("{f:?}"),
        };
        // Compared as float8 and as its text, so -0 is told from 0.
        owner
            .script(&format!(
                "DO $zn$ BEGIN IF (('{doc}'::jsonb ->> 'f')::float8)::text IS DISTINCT FROM \
                 ('{want}'::float8)::text THEN RAISE EXCEPTION 'float {want} read back as %', \
                 '{doc}'::jsonb ->> 'f'; END IF; END $zn$"
            ))
            .await?;
    }
    Ok(())
}

fn lines(tenant: i64, filter: Cond) -> Select {
    Select {
        tenant: TenantId(tenant),
        from: table("zt_line", "t0"),
        columns: vec![col("t0", "id")],
        filter,
        order: by_id("t0"),
        limit: None,
        offset: None,
    }
}

/// The hiding term of a line: its own record and its reference to an order.
fn hide(jobs: Jobs) -> Cond {
    term(CascadeTerm::Without(Without {
        jobs,
        row: Some((id("zt_line"), col("t0", "id"))),
        refs: vec![(col("t0", "order"), id("zt_order"))],
    }))
}

#[tokio::test]
async fn the_hiding_term_leaves_out_a_jobs_records_and_the_rows_pointing_at_them() -> Result {
    let (t, owner) = migrated().await?;
    // Tenant 1: orders 1 to 3; lines 1 to 3 on them, line 4 on none. Tenant 2: order 4, line 5.
    owner
        .script(
            "INSERT INTO zt_order (tenant_id) VALUES (1), (1), (1), (2); \
             INSERT INTO zt_line (tenant_id, \"order\") VALUES (1, 1), (1, 2), (1, 3), (1, NULL), (2, 4);",
        )
        .await?;
    // Job 1 checking (order 2, line 3), job 2 deleting (order 3), job 3 walking (order 1), job 4
    // tenant 2's, done for now (order 4).
    owner
        .script(
            &[
                job(1, "zt_order", "checking"),
                job(1, "zt_order", "deleting"),
                job(1, "zt_order", "walking"),
                job(2, "zt_order", "done"),
                work(1, "zt_order", 2, 1),
                work(1, "zt_line", 3, 1),
                work(1, "zt_order", 3, 2),
                work(1, "zt_order", 1, 3),
                work(2, "zt_order", 4, 4),
            ]
            .concat(),
        )
        .await?;
    let db = t.db();
    let one = Budget {
        statements: 1,
        round_trips: 1,
    };
    let visible = |tenant, jobs| async move {
        let (rows, sent) = measure(db.select(&lines(tenant, hide(jobs)))).await;
        one.check("a read with the hiding term", sent)?;
        Ok::<_, Box<dyn Error>>(ints(&rows?))
    };
    // A job's own term, whatever its state: its records and the rows pointing at them.
    assert_eq!(visible(1, Jobs::One(1)).await?, [1, 4]);
    assert_eq!(visible(1, Jobs::One(3)).await?, [2, 3, 4]);
    // Outside writes: deleting and blocked jobs only.
    assert_eq!(visible(1, Jobs::Hiding).await?, [1, 2, 4]);
    owner.script(&set_state(2, "blocked")).await?;
    assert_eq!(visible(1, Jobs::Hiding).await?, [1, 2, 4]);
    owner.script(&set_state(2, "done")).await?;
    assert_eq!(visible(1, Jobs::Hiding).await?, [1, 2, 3, 4]);
    // Another tenant's deleting job hides nothing here, and its own rows there.
    owner.script(&set_state(4, "deleting")).await?;
    assert_eq!(visible(1, Jobs::Hiding).await?, [1, 2, 3, 4]);
    assert_eq!(visible(2, Jobs::Hiding).await?, Vec::<i64>::new());
    assert_eq!(
        visible(2, Jobs::One(1)).await?,
        [5],
        "tenant 1's job is not tenant 2's"
    );
    Ok(())
}

fn relied(own_job: Option<i64>) -> Cond {
    term(CascadeTerm::NotRelied(NotRelied {
        table: id("zt_order"),
        id: col("t0", "id"),
        own_job,
    }))
}

#[tokio::test]
async fn with_no_job_to_hide_or_rely_on_only_the_gates_run() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(
            "INSERT INTO zt_order (tenant_id) SELECT 1 FROM generate_series(1, 1000); \
             INSERT INTO zt_line (tenant_id, \"order\") SELECT 1, g FROM generate_series(1, 1000) AS g; \
             ANALYZE zt_order; ANALYZE zt_line;",
        )
        .await?;
    // A walking job holds every order: neither term may run a probe for it.
    owner
        .script(&format!(
            "{} INSERT INTO zn_cascade_work (tenant_id, model, id, job) \
             SELECT 1, 'zt_order', g, 1 FROM generate_series(1, 1000) AS g;",
            job(1, "zt_order", "walking")
        ))
        .await?;
    let c = raw(t.app_url(), 1).await?;
    let hidden = inline(&zn_sql::render::select(&lines(1, hide(Jobs::Hiding)))?)?;
    let plan = explain(&c, &hidden).await?;
    let text = plan.join("\n");
    let (gate, _) = node(&plan, "zn_cascade", "zn$g").ok_or(text.clone())?;
    assert!(gate.contains("loops=1)"), "the gate runs once: {text}");
    let (probe, _) = node(&plan, "zn_cascade_work", "zn$w").ok_or(text.clone())?;
    assert!(probe.contains("never executed"), "{text}");
    let mut orders = lines(1, relied(None));
    orders.from = table("zt_order", "t0");
    let plan = explain(&c, &inline(&zn_sql::render::select(&orders)?)?).await?;
    let text = plan.join("\n");
    let (gate, _) = node(&plan, "zn_cascade", "zn$g").ok_or(text.clone())?;
    assert!(gate.contains("loops=1)"), "{text}");
    let (probe, _) = node(&plan, "zn_cascade_value", "zn$v").ok_or(text.clone())?;
    assert!(probe.contains("never executed"), "{text}");
    // Once the job deletes, the hiding probe runs: one work-key probe per line, never a scan or a
    // hashed read of every work row of the tenant.
    owner.script(&set_state(1, "deleting")).await?;
    let plan = explain(&c, &hidden).await?;
    let text = plan.join("\n");
    let (probe, _) = node(&plan, "zn_cascade_work", "zn$w").ok_or(text.clone())?;
    assert!(
        probe.contains("Index") && probe.contains("loops=1000)"),
        "{text}"
    );
    assert!(
        !text.contains("Seq Scan on zn_cascade_work") && !text.contains("hashed"),
        "{text}"
    );
    Ok(())
}

/// The recompute-shaped write of the orders `ids` under the probe, as the job `own_job` or
/// outside one.
fn write(ids: &[i64], own_job: Option<i64>) -> Update {
    Update {
        tenant: TenantId(1),
        from: table("zt_order", "t0"),
        columns: vec![id("total")],
        computed: vec![],
        rows: ids
            .iter()
            .map(|&i| (i, vec![Some(Value::Decimal("5".to_owned()))]))
            .collect(),
        filter: relied(own_job),
        old: vec![],
        money: Vec::new(),
    }
}

#[tokio::test]
async fn the_h446_probe_reads_the_value_key_beside_100k_finished_rows() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script("INSERT INTO zt_order (tenant_id, total) SELECT 1, 1 FROM generate_series(1, 5);")
        .await?;
    // Job 1 done, its clearing cut short: rows on orders 1 to 100 (order 2 holds only that). Job 2
    // checking, with one row on order 3 and one on order 4; job 3 walking, with one on order 5.
    owner
        .script(&format!(
            "{}{}{} INSERT INTO zn_cascade_value (tenant_id, job, model, id, vals) \
             SELECT 1, 1, 'zt_order', g, '{{}}' FROM generate_series(1, 100) AS g; {}{}{} \
             ANALYZE zn_cascade_value;",
            job(1, "zt_order", "done"),
            job(1, "zt_order", "checking"),
            job(1, "zt_order", "walking"),
            value(1, "zt_order", 3, 2, "{}"),
            value(1, "zt_order", 4, 2, "{}"),
            value(1, "zt_order", 5, 3, "{}"),
        ))
        .await?;
    let all = [1, 2, 3, 4, 5];
    let db = t.db();
    // Orders 3 and 4 belong to the checking job: an outside write falls short by two, its own
    // write does not, a done or walking job's rows refuse nothing.
    assert_eq!(written(db, &all, None).await?, 3);
    assert_eq!(written(db, &all, Some(2)).await?, 5);
    assert_eq!(written(db, &all, Some(3)).await?, 3);
    for state in ["deleting", "blocked"] {
        owner.script(&set_state(2, state)).await?;
        assert_eq!(written(db, &all, None).await?, 3, "{state}");
    }
    owner.script(&set_state(2, "done")).await?;
    assert_eq!(written(db, &all, None).await?, 5);
    owner.script(&set_state(2, "checking")).await?;
    // The probe on order 1 (a done job's row there, the gate open) by the key, its buffers bounded
    // and the same at 100 rows as at 100,000.
    let c = raw(t.app_url(), 1).await?;
    let sql = inline(&zn_sql::render::update(&write(&[1], None))?)?;
    let small = probe_buffers(&c, &sql).await?;
    owner
        .script(
            "INSERT INTO zn_cascade_value (tenant_id, job, model, id, vals) \
             SELECT 1, 1, 'zt_order', g, '{}' FROM generate_series(101, 100000) AS g; \
             ANALYZE zn_cascade_value;",
        )
        .await?;
    let large = probe_buffers(&c, &sql).await?;
    assert!(small <= 8 && large <= 8, "{small} then {large} buffers");
    assert!(
        large <= small + 1,
        "{small} then {large} buffers: one index level at most"
    );
    // The overlay read joins the same key.
    let read = OverlaySelect {
        select: Select {
            tenant: TenantId(1),
            from: table("zt_order", "t0"),
            columns: vec![col("t0", "id"), col("t0", "total")],
            filter: Cond::In {
                col: col("t0", "id"),
                values: vec![Value::Int(3)],
                negated: false,
            },
            order: by_id("t0"),
            limit: None,
            offset: None,
        },
        overlay: Overlay {
            job: 2,
            columns: vec![(id("total"), ColumnType::Numeric(Some((14, 4))))],
        },
    };
    let plan = explain(&c, &inline(&zn_sql::render::overlay_select(&read)?)?).await?;
    let text = plan.join("\n");
    let (join, _) = node(&plan, "zn_cascade_value", "zn$x").ok_or(text.clone())?;
    assert!(join.contains("Index"), "{text}");
    assert!(!text.contains("Seq Scan on zn_cascade_value"), "{text}");
    // All four key columns are index conditions: the primary key or the job index, one row.
    let cond = plan
        .iter()
        .skip_while(|l| !l.contains("\"zn$x\""))
        .find(|l| l.contains("Index Cond"))
        .ok_or(text.clone())?;
    for column in ["tenant_id", "job", "model", "id = t0.id"] {
        assert!(cond.contains(column), "{column}: {text}");
    }
    Ok(())
}

/// The buffers of the probe's read of the value table in `EXPLAIN (ANALYZE, BUFFERS) <sql>`,
/// after checking it reads the primary key `zn_cascade_value__key__pk` (`tenant_id, model, id,
/// job`) by its prefix, the tenant, model and id each an equality, never a sequential scan.
async fn probe_buffers(c: &Client, sql: &str) -> Result<u64> {
    let plan = explain(c, sql).await?;
    let text = plan.join("\n");
    let (probe, buffers) = node(&plan, "zn_cascade_value", "zn$v").ok_or(text.clone())?;
    assert!(
        probe.contains("Index") && probe.contains("zn_cascade_value__key__pk"),
        "{text}"
    );
    assert!(!text.contains("Seq Scan on zn_cascade_value"), "{text}");
    let cond = plan
        .iter()
        .skip_while(|l| !l.contains("\"zn$v\""))
        .find(|l| l.contains("Index Cond"))
        .ok_or(text.clone())?;
    // The key's prefix, (tenant_id, model, id), each an equality: one row's entries, whatever the
    // job (the key's last column).
    for column in ["(tenant_id = ", "(model = ", "(id = "] {
        assert!(cond.contains(column), "{column}: {text}");
    }
    Ok(buffers)
}

/// The rows [`write`] of `ids` changes as `own` (rolled back after), in one statement.
async fn written(db: &zn_sql::Db, ids: &[i64], own: Option<i64>) -> Result<u64> {
    let tx = db.begin(TenantId(1)).await?;
    let (n, sent) = measure(tx.update(&write(ids, own))).await;
    tx.rollback().await?;
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a write with the probe", sent)?;
    Ok(n?)
}

/// A `numeric(p,s)` column overlaid reads back at its own scale, as the live column does: the
/// encoding of `5` is `"5"`, and the overlay casts it to `numeric(14,4)`, so it reads `5.0000`.
#[tokio::test]
async fn an_overlaid_numeric_reads_back_at_its_columns_scale() -> Result {
    let (t, owner) = migrated().await?;
    let five = encode(Some(&Value::Decimal("5".to_owned())));
    assert_eq!(five, serde_json::json!("5"));
    owner
        .script(&format!(
            "INSERT INTO zt_order (tenant_id, total) VALUES (1, 1); {}{}",
            job(1, "zt_order", "checking"),
            value(
                1,
                "zt_order",
                1,
                1,
                &serde_json::json!({ "total": five }).to_string()
            ),
        ))
        .await?;
    let read = OverlaySelect {
        select: Select {
            tenant: TenantId(1),
            from: table("zt_order", "t0"),
            columns: vec![col("t0", "id"), col("t0", "total")],
            filter: Cond::True,
            order: by_id("t0"),
            limit: None,
            offset: None,
        },
        overlay: Overlay {
            job: 1,
            columns: vec![(id("total"), ColumnType::Numeric(Some((14, 4))))],
        },
    };
    let tx = t.db().begin(TenantId(1)).await?;
    let got = tx.overlay_select(&read).await;
    tx.rollback().await?;
    let live = t.db().select(&read.select).await?;
    assert_eq!(live[0][1], Some(Value::Decimal("1.0000".to_owned())));
    assert_eq!(got?[0][1], Some(Value::Decimal("5.0000".to_owned())));
    Ok(())
}

/// `EXPLAIN (ANALYZE, BUFFERS)` of `sql` with sequential scans off, inside a transaction rolled
/// back after: the plan Postgres takes once a table is past a few pages.
async fn explain_indexed(c: &Client, sql: &str) -> Result<Vec<String>> {
    c.batch_execute("BEGIN; SET LOCAL enable_seqscan = off")
        .await?;
    let rows = c
        .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), &[])
        .await;
    c.batch_execute("ROLLBACK").await?;
    Ok(rows?.iter().map(|r| r.get::<_, String>(0)).collect())
}

/// Both gates, the hiding term's (`HIDING`) and the `ZN-H446` probe's (`PHASE`), read the jobs
/// table by its partial index of live jobs, `zn_cascade__live__ix`, never by a scan of the jobs.
#[tokio::test]
async fn both_gates_read_the_partial_index_of_live_jobs() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(&format!(
            "INSERT INTO zt_order (tenant_id) VALUES (1); \
             INSERT INTO zt_line (tenant_id, \"order\") VALUES (1, 1); {}{} ANALYZE zn_cascade;",
            job(1, "zt_order", "done"),
            job(1, "zt_order", "walking"),
        ))
        .await?;
    let c = raw(t.app_url(), 1).await?;
    let mut orders = lines(1, relied(None));
    orders.from = table("zt_order", "t0");
    for (name, read) in [("hiding", lines(1, hide(Jobs::Hiding))), ("phase", orders)] {
        let plan = explain_indexed(&c, &inline(&zn_sql::render::select(&read)?)?).await?;
        let text = plan.join("\n");
        let (gate, _) = node(&plan, "zn_cascade", "zn$g").ok_or(text.clone())?;
        assert!(gate.contains("zn_cascade__live__ix"), "{name}: {text}");
    }
    Ok(())
}

// ── which rows a job relies on (#833 step 4) ──

/// The reliance read of the orders `ids` of `tenant`, as the job `own_job` or outside one.
fn reliance(tenant: i64, ids: &[i64], own_job: Option<i64>, filter: Cond) -> Reliance {
    Reliance {
        tenant: TenantId(tenant),
        from: table("zt_order", "t0"),
        columns: vec![col("t0", "total")],
        ids: ids.to_vec(),
        own_job,
        filter,
    }
}

/// `tx.reliance` of `r` in a transaction of its tenant, in one statement (none for no ids): each
/// row's id and job, after checking it read the total.
async fn relied_on(db: &zn_sql::Db, r: &Reliance) -> Result<Vec<(i64, Option<i64>)>> {
    let tx = db.begin(r.tenant).await?;
    let (rows, sent) = measure(tx.reliance(r)).await;
    tx.rollback().await?;
    let statements = u64::from(!r.ids.is_empty());
    Budget {
        statements,
        round_trips: statements,
    }
    .check("a reliance read", sent)?;
    rows?
        .into_iter()
        .map(|row| {
            if row.values == [Some(Value::Decimal("1.0000".to_owned()))] {
                Ok((row.id, row.job))
            } else {
                Err(format!("{row:?}").into())
            }
        })
        .collect()
}

/// The reliance read flags the rows a job in the phase holds a value of, with that job, and no
/// other: not a walking or done job's, not the asking job's own, never another tenant's; the
/// filter and the ids bound the rows answered; one statement, none for no ids; and its probe reads
/// the value table's primary key by its prefix, as the `ZN-H446` probe does.
#[tokio::test]
async fn the_reliance_read_flags_only_the_rows_a_job_in_the_phase_holds() -> Result {
    let (t, owner) = migrated().await?;
    owner
        .script(
            "INSERT INTO zt_order (tenant_id, total) SELECT 1, 1 FROM generate_series(1, 5); \
             INSERT INTO zt_order (tenant_id, total) VALUES (2, 1);",
        )
        .await?;
    // Job 1 checking (values on orders 2 and 3), job 2 walking (order 4), job 3 done (order 5),
    // job 4 tenant 2's, checking (order 6).
    owner
        .script(
            &[
                job(1, "zt_order", "checking"),
                job(1, "zt_order", "walking"),
                job(1, "zt_order", "done"),
                job(2, "zt_order", "checking"),
                value(1, "zt_order", 2, 1, "{}"),
                value(1, "zt_order", 3, 1, "{}"),
                value(1, "zt_order", 4, 2, "{}"),
                value(1, "zt_order", 5, 3, "{}"),
                value(2, "zt_order", 6, 4, "{}"),
            ]
            .concat(),
        )
        .await?;
    let db = t.db();
    let all = [1, 2, 3, 4, 5, 6];
    let flagged = [(1, None), (2, Some(1)), (3, Some(1)), (4, None), (5, None)];
    assert_eq!(
        relied_on(db, &reliance(1, &all, None, Cond::True)).await?,
        flagged,
        "tenant 2's order 6 is not tenant 1's"
    );
    assert_eq!(
        relied_on(db, &reliance(1, &all, Some(1), Cond::True)).await?,
        [(1, None), (2, None), (3, None), (4, None), (5, None)],
        "the asking job's own values never count"
    );
    let not_three = Cond::In {
        col: col("t0", "id"),
        values: vec![Value::Int(3)],
        negated: true,
    };
    assert_eq!(
        relied_on(db, &reliance(1, &[2, 3], None, not_three)).await?,
        [(2, Some(1))]
    );
    for state in ["deleting", "blocked"] {
        owner.script(&set_state(1, state)).await?;
        assert_eq!(
            relied_on(db, &reliance(1, &all, None, Cond::True)).await?,
            flagged,
            "{state}"
        );
    }
    owner.script(&set_state(1, "done")).await?;
    assert_eq!(
        relied_on(db, &reliance(1, &[2, 3], None, Cond::True)).await?,
        [(2, None), (3, None)]
    );
    assert_eq!(
        relied_on(db, &reliance(1, &[], None, Cond::True)).await?,
        []
    );
    assert_eq!(
        relied_on(db, &reliance(2, &all, None, Cond::True)).await?,
        [(6, Some(4))]
    );
    // The probe reads the value table's primary key by its prefix (the gate open: job 4 is
    // tenant 2's, so open tenant 1's again).
    owner.script(&set_state(1, "checking")).await?;
    let c = raw(t.app_url(), 1).await?;
    let sql = inline(&zn_sql::render::reliance(&reliance(
        1,
        &[2],
        None,
        Cond::True,
    ))?)?;
    assert!(probe_buffers(&c, &sql).await? <= 8);
    Ok(())
}
