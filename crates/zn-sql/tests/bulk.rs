//! The bulk insert against Postgres 18 as `zn_app` with FORCE row-level security (docs/decisions.md
//! 7.26 part 6, DD3): its rows equal what the `VALUES` insert writes for every value, a same-row
//! formula, a money fit, a series date fill and a cascade guard; children and grandchildren find
//! their parents by position under the composite foreign keys; a refused child row rolls the whole
//! page back; the id runs map every position, also when the ids skip, and the runs sink writes them
//! in the same statement; row-level security checks every row; another tenant's rows stay
//! untouched; a refused row's text never reaches the error; one statement at any size.
//!
//! Not applicable here, by design: tenant admission, held tenants and the one access path (a
//! `zn-sql` primitive under a tenant already chosen; its callers, the executor and `zn generate`,
//! admit the tenant and are tested there), constant time and rate limits (no token, no request).

#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

#[path = "common/formula.rs"]
mod fixture;

use std::error::Error;
use std::fmt::Write as _;

use fixture::{col, id, money_functions};
use tokio_postgres::{Client, NoTls};
use zn_sql::bulk::{Bulk, BulkModel, IdRun, Kind, Parent, RunsInto};
use zn_sql::cascade::InsertGuard;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{CurrencyTable, Expr, Fit, Insert, TenantId, Value};
use zn_sql::sequence::InsertFill;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Heads, their lines and the lines' parts (composite foreign keys), a currency table, a runs map
/// shaped like the generator's id map and a table whose ids skip (`INCREMENT BY 2`). Tenant 2
/// holds a head with a line and a part beforehand.
const SCHEMA: &str = r"
CREATE TABLE mcur (
  tenant_id bigint NOT NULL, id bigint NOT NULL, decimals bigint, PRIMARY KEY (tenant_id, id));
INSERT INTO mcur VALUES (1, 7, 3), (2, 7, 2);
CREATE TABLE bk_head (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text,
  amount numeric(14,4),
  due date,
  seen timestamptz,
  active bool,
  data jsonb,
  score float8,
  note text,
  currency bigint,
  price numeric,
  total numeric,
  contact bigint,
  PRIMARY KEY (tenant_id, id),
  CHECK (name IS NULL OR name NOT LIKE 'canary%')
);
CREATE TABLE bk_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  head bigint NOT NULL,
  qty int8 CHECK (qty >= 0),
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, head) REFERENCES bk_head (tenant_id, id)
);
CREATE TABLE bk_part (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  line bigint NOT NULL,
  label text,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, line) REFERENCES bk_line (tenant_id, id)
);
CREATE TABLE bk_ids (
  tenant_id bigint NOT NULL,
  run bigint NOT NULL,
  model text NOT NULL,
  first_item bigint NOT NULL,
  first_id bigint NOT NULL,
  length bigint NOT NULL,
  PRIMARY KEY (tenant_id, run, model, first_item)
);
CREATE TABLE bk_step (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY (INCREMENT BY 2),
  label text,
  PRIMARY KEY (tenant_id, id)
);
INSERT INTO bk_head (tenant_id, name) VALUES (2, 'theirs');
INSERT INTO bk_line (tenant_id, head, qty) VALUES (2, 1, 3);
INSERT INTO bk_part (tenant_id, line, label) VALUES (2, 1, 'theirs');
";

const TABLES: [&str; 6] = ["mcur", "bk_head", "bk_line", "bk_part", "bk_ids", "bk_step"];

fn schema() -> String {
    let mut sql = SCHEMA.to_owned();
    for t in TABLES {
        let p = zn_sql::TENANT_POLICY_EXPR;
        let _ = write!(
            sql,
            "ALTER TABLE {t} ENABLE ROW LEVEL SECURITY; ALTER TABLE {t} FORCE ROW LEVEL SECURITY; \
             CREATE POLICY tenant ON {t} USING ({p}) WITH CHECK ({p});"
        );
    }
    sql
}

/// The fixture with the money functions and the delete jobs' tables migrated, as the server's
/// start runs them.
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new("sql", &schema()).await?;
    money_functions(&t).await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = AppRole::new(id(&app))?;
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
    Ok(t)
}

async fn connect(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

/// Each row of `table` of `tenant` without its id, as JSON text, by id (read as the owner).
async fn rows_of(t: &TestDb, table: &str, tenant: i64) -> Result<Vec<String>> {
    let c = connect(t.owner_url()).await?;
    let rows = c
        .query(
            &format!(
                "SELECT (to_jsonb(t) - 'id')::text FROM {table} AS t WHERE tenant_id = $1 \
                 ORDER BY id"
            ),
            &[&tenant],
        )
        .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// How many rows `table` holds for `tenant`, and a digest of them all (ids included).
async fn digest(t: &TestDb, table: &str, tenant: i64) -> Result<(i64, String)> {
    let c = connect(t.owner_url()).await?;
    let row = c
        .query_one(
            &format!(
                "SELECT count(*), coalesce(md5(string_agg(to_jsonb(t)::text, ',' ORDER BY to_jsonb(t)::text)), '') \
                 FROM {table} AS t WHERE tenant_id = $1"
            ),
            &[&tenant],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

fn insert(table: &str, columns: &[&str], rows: Vec<Vec<Option<Value>>>) -> Insert {
    Insert {
        tenant: TenantId(1),
        table: id(table),
        alias: id("t0"),
        columns: columns.iter().map(|c| id(c)).collect(),
        computed: vec![],
        rows,
        returning: vec![],
        money: vec![],
    }
}

fn model(insert: Insert, kinds: Vec<Kind>) -> BulkModel {
    BulkModel {
        insert,
        kinds,
        fill: vec![],
        guard: vec![],
        parent: None,
        runs: None,
    }
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.to_owned()))
}

fn int(i: i64) -> Option<Value> {
    Some(Value::Int(i))
}

fn dec(s: &str) -> Option<Value> {
    Some(Value::Decimal(s.to_owned()))
}

/// Heads named `prefix<i>` for `i` in `0..n`.
fn heads(prefix: &str, n: usize) -> BulkModel {
    model(
        insert(
            "bk_head",
            &["name"],
            (0..n)
                .map(|i| vec![text(&format!("{prefix}{i}"))])
                .collect(),
        ),
        vec![Kind::Text],
    )
}

/// Children of `table` under model `parent` through `column`, one per position, each with `value`
/// in its own column `own` (an `Int` or a `Text` by `kind`).
fn children(
    table: &str,
    column: &str,
    parent: usize,
    positions: &[i64],
    own: (&str, Kind),
    value: impl Fn(usize) -> Option<Value>,
) -> BulkModel {
    let mut m = model(
        insert(
            table,
            &[own.0],
            (0..positions.len()).map(|i| vec![value(i)]).collect(),
        ),
        vec![own.1],
    );
    m.parent = Some(Parent {
        model: parent,
        column: id(column),
        positions: positions.to_vec(),
    });
    m
}

/// Six heads with every kind of value, NULLs and text that looks like array syntax, a formula
/// fitted to the row's currency, a filled due date and a guarded contact.
fn dressed() -> (Insert, Vec<Kind>, Vec<InsertFill>, Vec<InsertGuard>) {
    let json = |v: serde_json::Value| Some(Value::Json(v));
    let row = |name: Option<Value>,
               amount: Option<Value>,
               due: Option<Value>,
               data: Option<Value>,
               contact: Option<Value>| {
        vec![
            name,
            amount,
            due,
            Some(Value::Timestamp("2026-03-04T05:06:07.5+02:00".into())),
            Some(Value::Bool(true)),
            data,
            Some(Value::Float(1.25)),
            None,
            int(7),
            dec("1.234"),
            contact,
        ]
    };
    let mut ins = insert(
        "bk_head",
        &[
            "name", "amount", "due", "seen", "active", "data", "score", "note", "currency",
            "price", "contact",
        ],
        vec![
            row(
                text("NULL"),
                dec("1.5"),
                None,
                json(serde_json::json!({"a": null})),
                int(5),
            ),
            row(
                text("\"q\""),
                None,
                Some(Value::Date("2026-01-02".into())),
                json(serde_json::Value::Null),
                int(5),
            ),
            row(text("\\"), dec("-0.0001"), None, None, int(6)),
            row(
                text("{,}"),
                dec("2"),
                None,
                json(serde_json::json!([1, "x"])),
                None,
            ),
            row(
                text("é漢 x"),
                None,
                None,
                json(serde_json::json!("NULL")),
                int(5),
            ),
            row(None, None, None, None, None),
        ],
    );
    ins.computed = vec![(
        id("total"),
        Expr::Mul(
            Box::new(Expr::col(col("t0", "price"))),
            Box::new(Expr::Lit("2".into())),
        ),
    )];
    ins.money = vec![Fit {
        column: id("total"),
        currency: id("currency"),
        table: CurrencyTable {
            table: id("mcur"),
            decimals: id("decimals"),
        },
        at: 1,
    }];
    let kinds = vec![
        Kind::Text,
        Kind::Decimal,
        Kind::Date,
        Kind::Timestamp,
        Kind::Bool,
        Kind::Json,
        Kind::Float,
        Kind::Text,
        Kind::Int,
        Kind::Decimal,
        Kind::Int,
    ];
    let fill = vec![InsertFill {
        column: id("due"),
        rows: vec![true, true, false, true, false, true],
    }];
    let guard = vec![InsertGuard {
        column: id("contact"),
        target: id("bk_contact"),
        rows: vec![true, false, true, true, false, false],
    }];
    (ins, kinds, fill, guard)
}

#[tokio::test]
async fn the_rows_equal_what_the_values_insert_writes() -> Result {
    let t = migrated().await?;
    let owner = connect(t.owner_url()).await?;
    // Contact 5 of tenant 1 is being deleted: a guarded reference to it becomes 0, an unguarded
    // one stays.
    owner
        .batch_execute(
            "INSERT INTO zn_cascade (tenant_id, model, state, edges) \
               VALUES (1, 'bk_contact', 'checking', decode(repeat('00', 32), 'hex')); \
             INSERT INTO zn_cascade_work (tenant_id, model, id, job) VALUES (1, 'bk_contact', 5, 1);",
        )
        .await?;
    let (ins, kinds, fill, guard) = dressed();
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert_guarded(&ins, &fill, &guard).await?;
    let mut m = model(ins.clone(), kinds);
    m.fill = fill;
    m.guard = guard;
    let runs = tx
        .bulk_insert(&Bulk {
            tenant: TenantId(1),
            models: vec![m],
        })
        .await?;
    tx.commit().await?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    let rows = rows_of(&t, "bk_head", 1).await?;
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[..6], rows[6..]);
    // The answers themselves, not two equal mistakes.
    assert!(rows[0].contains(r#""name": "NULL""#), "{}", rows[0]);
    assert!(rows[0].contains(r#""contact": 0"#), "{}", rows[0]);
    assert!(rows[0].contains(r#""total": 2.468"#), "{}", rows[0]);
    assert!(rows[0].contains(r#""data": {"a": null}"#), "{}", rows[0]);
    assert!(rows[1].contains(r#""due": "2026-01-02""#), "{}", rows[1]);
    assert!(rows[1].contains(r#""data": null"#), "{}", rows[1]);
    assert!(rows[1].contains(r#""contact": 5"#), "{}", rows[1]);
    assert!(rows[3].contains(r#""name": "{,}""#), "{}", rows[3]);
    assert!(rows[3].contains(r#""contact": null"#), "{}", rows[3]);
    assert!(rows[4].contains(r#""data": "NULL""#), "{}", rows[4]);
    assert!(rows[5].contains(r#""name": null"#), "{}", rows[5]);
    assert!(rows[5].contains(r#""data": null"#), "{}", rows[5]);
    // A flagged NULL date is filled with today, an unflagged one stays NULL.
    assert!(!rows[0].contains(r#""due": null"#), "{}", rows[0]);
    assert!(rows[2].contains(r#""due": null"#), "{}", rows[2]);
    Ok(())
}

/// Three heads, lines at `[1, 1, 3]` (the second head has none) and parts at `[1, 3, 3]`.
fn tree() -> Bulk {
    Bulk {
        tenant: TenantId(1),
        models: vec![
            heads("h", 3),
            children("bk_line", "head", 0, &[1, 1, 3], ("qty", Kind::Int), |i| {
                int(i64::try_from(i).unwrap_or(0) + 10)
            }),
            children(
                "bk_part",
                "line",
                1,
                &[1, 3, 3],
                ("label", Kind::Text),
                |i| text(&format!("p{i}")),
            ),
        ],
    }
}

/// The id of each row of `model` by its position, from the runs.
fn ids(runs: &[IdRun], model: usize, rows: i64) -> Vec<i64> {
    (1..=rows)
        .map(|ord| {
            runs.iter()
                .filter(|r| r.model == model)
                .find_map(|r| r.id_of(ord))
                .unwrap()
        })
        .collect()
}

#[tokio::test]
async fn children_find_their_parents_by_position() -> Result {
    let t = migrated().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let (runs, sent) = zn_sql::meter::measure(tx.bulk_insert(&tree())).await;
    let runs = runs?;
    tx.commit().await?;
    assert_eq!(sent.statements, 1, "{sent}");
    let c = connect(t.owner_url()).await?;
    let pairs: Vec<(String, i64, String)> = c
        .query(
            "SELECT h.name, l.qty, p.label FROM bk_part p JOIN bk_line l ON l.tenant_id = p.tenant_id \
             AND l.id = p.line JOIN bk_head h ON h.tenant_id = l.tenant_id AND h.id = l.head \
             WHERE p.tenant_id = 1 ORDER BY p.label",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("h0".to_owned(), 10, "p0".to_owned()),
            ("h2".to_owned(), 12, "p1".to_owned()),
            ("h2".to_owned(), 12, "p2".to_owned()),
        ]
    );
    // The runs map each position to the id its row got.
    let heads: Vec<(i64, String)> = c
        .query(
            "SELECT id, name FROM bk_head WHERE tenant_id = 1 ORDER BY name",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        ids(&runs, 0, 3),
        heads.iter().map(|h| h.0).collect::<Vec<_>>()
    );
    let lines: Vec<i64> = c
        .query(
            "SELECT id FROM bk_line WHERE tenant_id = 1 ORDER BY qty",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(ids(&runs, 1, 3), lines);
    let parts: Vec<i64> = c
        .query(
            "SELECT id FROM bk_part WHERE tenant_id = 1 ORDER BY label",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(ids(&runs, 2, 3), parts);
    Ok(())
}

#[tokio::test]
async fn a_bad_position_is_refused_with_nothing_sent() -> Result {
    let t = migrated().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for bad in [0, 4] {
        let mut q = tree();
        if let Some(p) = q.models[1].parent.as_mut() {
            p.positions[2] = bad;
        }
        let (refused, sent) = zn_sql::meter::measure(tx.bulk_insert(&q)).await;
        assert_eq!(refused.map_err(|e| e.code()), Err("ZN-S318"));
        assert_eq!(sent.statements, 0, "{sent}");
    }
    let mut later = tree();
    if let Some(p) = later.models[1].parent.as_mut() {
        p.model = 2;
    }
    assert_eq!(
        tx.bulk_insert(&later).await.map_err(|e| e.code()),
        Err("ZN-S318")
    );
    // The transaction is still usable: nothing was sent.
    tx.bulk_insert(&tree()).await?;
    tx.commit().await?;
    assert_eq!(digest(&t, "bk_part", 1).await?.0, 3);
    Ok(())
}

#[tokio::test]
async fn a_refused_row_rolls_back_the_whole_page_and_its_text_stays_out_of_the_error() -> Result {
    let t = migrated().await?;
    let before: Vec<_> = digests(&t, 1).await?;
    // A line refused by its check: heads, lines, parts and runs go together.
    let mut q = tree();
    q.models[1].insert.rows[2] = vec![int(-1)];
    q.models[0].runs = Some(RunsInto {
        table: id("bk_ids"),
        keys: vec![
            (id("run"), Value::Int(1)),
            (id("model"), Value::Text("head".into())),
        ],
        first_item: 1,
    });
    let tx = t.db().begin(TenantId(1)).await?;
    let refused = tx.bulk_insert(&q).await.unwrap_err();
    assert_eq!(refused.sqlstate(), Some("23514"), "{refused}");
    drop(tx);
    assert_eq!(digests(&t, 1).await?, before);
    // A head refused for a canary text: the statement ran (the check fired), and neither the
    // error's text nor its debug form carries the value.
    let canary = "canary-7f3a9c1e";
    let mut q = tree();
    q.models[0].insert.rows[1] = vec![text(canary)];
    let tx = t.db().begin(TenantId(1)).await?;
    let refused = tx.bulk_insert(&q).await.unwrap_err();
    assert_eq!(refused.sqlstate(), Some("23514"), "{refused}");
    assert!(!refused.to_string().contains(canary), "{refused}");
    assert!(!format!("{refused:?}").contains(canary));
    drop(tx);
    assert_eq!(digests(&t, 1).await?, before);
    Ok(())
}

/// The digests of every written table of `tenant`.
async fn digests(t: &TestDb, tenant: i64) -> Result<Vec<(i64, String)>> {
    let mut out = Vec::new();
    for table in ["bk_head", "bk_line", "bk_part", "bk_ids", "bk_step"] {
        out.push(digest(t, table, tenant).await?);
    }
    Ok(out)
}

#[tokio::test]
async fn the_runs_map_every_position_when_ids_skip_and_the_sink_keeps_them() -> Result {
    let t = migrated().await?;
    let steps = model(
        insert(
            "bk_step",
            &["label"],
            (0..5).map(|i| vec![text(&format!("s{i}"))]).collect(),
        ),
        vec![Kind::Text],
    );
    let mut q = Bulk {
        tenant: TenantId(1),
        models: vec![heads("h", 4), steps],
    };
    let sink = |model: &str| RunsInto {
        table: id("bk_ids"),
        keys: vec![
            (id("run"), Value::Int(3)),
            (id("model"), Value::Text(model.into())),
        ],
        first_item: 1001,
    };
    q.models[0].runs = Some(sink("head"));
    q.models[1].runs = Some(sink("step"));
    let tx = t.db().begin(TenantId(1)).await?;
    let runs = tx.bulk_insert(&q).await?;
    tx.commit().await?;
    // Consecutive ids are one run; ids that skip make a run of each row.
    let heads_runs: Vec<&IdRun> = runs.iter().filter(|r| r.model == 0).collect();
    assert_eq!(heads_runs.len(), 1, "{runs:?}");
    assert_eq!(heads_runs[0].length, 4);
    let step_runs: Vec<&IdRun> = runs.iter().filter(|r| r.model == 1).collect();
    assert_eq!(step_runs.len(), 5, "{runs:?}");
    assert!(step_runs.iter().all(|r| r.length == 1));
    let c = connect(t.owner_url()).await?;
    let stored: Vec<i64> = c
        .query(
            "SELECT id FROM bk_step WHERE tenant_id = 1 ORDER BY label",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(ids(&runs, 1, 5), stored);
    assert!(stored.windows(2).all(|w| w[1] - w[0] == 2), "{stored:?}");
    // The sink holds the same runs, offset by the page's first item.
    let stored_runs: Vec<(String, i64, i64, i64)> = c
        .query(
            "SELECT model, first_item, first_id, length FROM bk_ids WHERE tenant_id = 1 AND run = 3 \
             ORDER BY model, first_item",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let mut expected: Vec<(String, i64, i64, i64)> = runs
        .iter()
        .map(|r| {
            let model = if r.model == 0 { "head" } else { "step" };
            (model.to_owned(), 1000 + r.first, r.first_id, r.length)
        })
        .collect();
    expected.sort();
    assert_eq!(stored_runs, expected);
    Ok(())
}

#[tokio::test]
async fn row_level_security_checks_every_row() -> Result {
    let t = migrated().await?;
    let mut q = tree();
    q.tenant = TenantId(2);
    for m in &mut q.models {
        m.insert.tenant = TenantId(2);
    }
    let st = zn_sql::render::bulk_insert(&q)?;
    let texts = zn_sql::param::texts(&st.params);
    let params = zn_sql::param::typed(&texts, &st.sql);
    let before = digest(&t, "bk_head", 2).await?;
    // Tenant 2's statement in tenant 1's scope: every row is refused, none written.
    let app = connect(t.app_url()).await?;
    app.batch_execute("BEGIN; SELECT set_config('zn.tenant_id', '1', true);")
        .await?;
    let refused = app.query_typed(&st.sql, &params).await.unwrap_err();
    assert_eq!(
        refused.code().map(tokio_postgres::error::SqlState::code),
        Some("42501")
    );
    app.batch_execute("ROLLBACK").await?;
    assert_eq!(digest(&t, "bk_head", 2).await?, before);
    // The same statement in tenant 2's own scope writes every row.
    app.batch_execute("BEGIN; SELECT set_config('zn.tenant_id', '2', true);")
        .await?;
    let answered = app.query_typed(&st.sql, &params).await?;
    app.batch_execute("COMMIT").await?;
    assert_eq!(answered.len(), 3, "one run per model");
    assert_eq!(digest(&t, "bk_head", 2).await?.0, before.0 + 3);
    assert_eq!(digest(&t, "bk_line", 2).await?.0, 4);
    assert_eq!(digest(&t, "bk_part", 2).await?.0, 4);
    Ok(())
}

#[tokio::test]
async fn another_tenant_is_left_byte_for_byte() -> Result {
    let t = migrated().await?;
    let theirs = digests(&t, 2).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.bulk_insert(&tree()).await?;
    tx.commit().await?;
    assert_eq!(digests(&t, 2).await?, theirs);
    assert_eq!(digest(&t, "bk_part", 1).await?.0, 3);
    Ok(())
}

#[tokio::test]
async fn one_statement_at_any_size() -> Result {
    let t = migrated().await?;
    for n in [1_usize, 100, 50_000] {
        // Root only.
        let tx = t.db().begin(TenantId(1)).await?;
        let page = Bulk {
            tenant: TenantId(1),
            models: vec![heads(&format!("r{n}-"), n)],
        };
        let (runs, sent) = zn_sql::meter::measure(tx.bulk_insert(&page)).await;
        assert_eq!(
            runs?.iter().map(|r| r.length).sum::<i64>(),
            i64::try_from(n)?
        );
        assert_eq!(sent.statements, 1, "{n} roots: {sent}");
        tx.commit().await?;
        // Two levels of children and a runs sink: a line per head, a part per line.
        let positions: Vec<i64> = (1..=i64::try_from(n)?).collect();
        let mut page = Bulk {
            tenant: TenantId(1),
            models: vec![
                heads(&format!("t{n}-"), n),
                children("bk_line", "head", 0, &positions, ("qty", Kind::Int), |_| {
                    int(1)
                }),
                children(
                    "bk_part",
                    "line",
                    1,
                    &positions,
                    ("label", Kind::Text),
                    |_| None,
                ),
            ],
        };
        page.models[2].runs = Some(RunsInto {
            table: id("bk_ids"),
            keys: vec![
                (id("run"), Value::Int(i64::try_from(n)?)),
                (id("model"), Value::Text("part".into())),
            ],
            first_item: 1,
        });
        let tx = t.db().begin(TenantId(1)).await?;
        let (runs, sent) = zn_sql::meter::measure(tx.bulk_insert(&page)).await;
        let runs = runs?;
        assert_eq!(sent.statements, 1, "{n} trees: {sent}");
        tx.commit().await?;
        let parts: i64 = runs.iter().filter(|r| r.model == 2).map(|r| r.length).sum();
        assert_eq!(parts, i64::try_from(n)?);
    }
    Ok(())
}
