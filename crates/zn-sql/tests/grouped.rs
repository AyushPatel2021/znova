//! The grouped records read against Postgres 18 as `zn_app` (docs/decisions.md 4.2 part 3): one
//! statement answers each group's exact count, its measures and its first records in order, the
//! null group read by its own branch; the page's keyset and limit cut groups, never records; a
//! `ref` key names its target only under its scope; another tenant's rows are never seen; the byte
//! budget ends the page at a whole group and fits a first group alone; the plans read each group's
//! records as one index range in order (no sort, the null branch included), the group page by its
//! index (no hash aggregate), a twin order backwards; a read trusting the relaxed view goes out
//! only before its instant.
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{col, id, setup, table, text};
use tokio_postgres::NoTls;
use tokio_postgres::types::{ToSql, Type};
use zn_sql::db::{GroupedRows, MIN_ANSWER_BYTES, Sent, Trust};
use zn_sql::query::{
    Agg, Aggregate, CmpOp, Cond, Dir, GroupRecords, GroupedRead, OrderBy, RefJoin, Statement,
    TenantId, Value,
};
use zn_sql::render::scoped_grouped_read;
use zn_sql::{Db, DbConfig};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Cards on a board and the people who own them, row-level security forced on both. Tenant 1:
/// 57 `open` cards (sequence 0 to 18, three cards each, so the order needs `id` to break ties), 3
/// `won`, 4 with no state; Ada owns the open ones, Hid (whom a scope hides) the won ones. Tenant 2:
/// 5 `open` cards nobody in tenant 1 may see.
const CARDS: &str = r"
CREATE TABLE person (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE card (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  state text,
  kind text NOT NULL,
  owner bigint,
  seq int4 NOT NULL,
  name text,
  amount numeric(14,2),
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, owner) REFERENCES person (tenant_id, id)
);
CREATE INDEX card_board ON card (tenant_id, state, seq, id);
ALTER TABLE person ENABLE ROW LEVEL SECURITY;
ALTER TABLE person FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON person USING ({policy}) WITH CHECK ({policy});
ALTER TABLE card ENABLE ROW LEVEL SECURITY;
ALTER TABLE card FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON card USING ({policy}) WITH CHECK ({policy});
INSERT INTO person (tenant_id, name) VALUES (1, 'Ada'), (1, 'Hid'), (2, 'Zed');
INSERT INTO card (tenant_id, state, kind, owner, seq, name, amount)
  SELECT 1, 'open', 'task', 1, g / 3, 'o' || g, 1.25 FROM generate_series(0, 56) g;
INSERT INTO card (tenant_id, state, kind, owner, seq, name, amount)
  SELECT 1, 'won', 'deal', 2, g, 'w' || g, 10 FROM generate_series(0, 2) g;
INSERT INTO card (tenant_id, state, kind, owner, seq, name, amount)
  SELECT 1, NULL, 'task', NULL, g, 'n' || g, NULL FROM generate_series(0, 3) g;
INSERT INTO card (tenant_id, state, kind, owner, seq, name, amount)
  SELECT 2, 'open', 'task', 3, g, 'z' || g, 99 FROM generate_series(0, 4) g;
ANALYZE person;
ANALYZE card;
";

fn schema() -> String {
    format!(
        "{}{}",
        setup(),
        CARDS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
    )
}

fn asc(alias: &str, column: &str) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

/// Tenant 1's cards grouped by `keys` (each `(column, nullable)`), counted and summed, `limit`
/// groups of `cap` records (name, owner) by sequence then id.
fn cards(keys: &[(&str, bool)], limit: u32, cap: u32) -> GroupedRead {
    GroupedRead {
        groups: Aggregate {
            tenant: TenantId(1),
            from: table("card", "t0"),
            group_by: keys.iter().map(|(k, _)| col("t0", k)).collect(),
            measures: vec![(Agg::Count, None), (Agg::Sum, Some(col("t0", "amount")))],
            filter: Cond::True,
            limit: Some(limit),
        },
        key_refs: vec![],
        records: GroupRecords {
            from: table("card", "g1"),
            columns: vec![col("g1", "id"), col("g1", "name"), col("g1", "seq")],
            keys: keys.iter().map(|(k, n)| (col("g1", k), *n)).collect(),
            filter: Cond::True,
            refs: vec![],
            files: vec![],
            order: vec![asc("g1", "seq"), asc("g1", "id")],
            cap,
            names: vec![],
            path: zn_sql::query::KeyPath::Index,
        },
    }
}

/// One group as the tests compare it: its keys, its count, the names of its records and `more`.
type Shown = (Vec<Option<Value>>, Option<Value>, Vec<String>, bool);

/// Per group: its keys, its count, and the names of the records it lists, with `more`.
fn shown(found: &GroupedRows) -> Vec<Shown> {
    found
        .groups
        .iter()
        .map(|g| {
            let names = g
                .records
                .rows
                .iter()
                .map(|r| match r.columns.get(1) {
                    Some(Some(Value::Text(n))) => n.clone(),
                    other => format!("{other:?}"),
                })
                .collect();
            (
                g.keys.clone(),
                g.values.first().cloned().flatten(),
                names,
                g.records.more,
            )
        })
        .collect()
}

fn names(prefix: &str, range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|i| format!("{prefix}{i}")).collect()
}

#[tokio::test]
async fn each_group_answers_its_exact_count_its_measures_and_its_first_records() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let found = t.db().grouped(&cards(&[("state", true)], 20, 20)).await?;
    assert!(!found.cut);
    assert_eq!(
        shown(&found),
        vec![
            (
                vec![text("open")],
                Some(Value::Int(57)),
                names("o", 0..20),
                true
            ),
            (
                vec![text("won")],
                Some(Value::Int(3)),
                names("w", 0..3),
                false
            ),
            (vec![None], Some(Value::Int(4)), names("n", 0..4), false),
        ],
        "tenant 2's open cards are neither counted nor listed"
    );
    let sums: Vec<Option<Value>> = found
        .groups
        .iter()
        .map(|g| g.values.get(1).cloned().flatten())
        .collect();
    assert_eq!(
        sums,
        vec![
            Some(Value::Decimal("71.25".into())),
            Some(Value::Decimal("30.00".into())),
            None
        ]
    );
    // One group and no grouping: one group of every card, its count exact.
    let found = t.db().grouped(&cards(&[], 20, 2)).await?;
    assert_eq!(
        shown(&found),
        vec![(
            vec![],
            Some(Value::Int(64)),
            vec!["o0".to_owned(), "o1".to_owned()],
            true
        )]
    );
    // A required key: one `=` branch reads the same groups.
    let found = t.db().grouped(&cards(&[("kind", false)], 20, 1)).await?;
    assert_eq!(
        shown(&found),
        vec![
            (
                vec![text("deal")],
                Some(Value::Int(3)),
                vec!["w0".to_owned()],
                true
            ),
            (
                vec![text("task")],
                Some(Value::Int(61)),
                vec!["o0".to_owned()],
                true
            ),
        ]
    );
    // Two nullable keys (four gated branches) and past the gated terms (one null-safe branch)
    // read the same groups and records.
    let two = t
        .db()
        .grouped(&cards(&[("state", true), ("owner", true)], 20, 3))
        .await?;
    let three = t
        .db()
        .grouped(&cards(
            &[("state", true), ("owner", true), ("amount", true)],
            20,
            3,
        ))
        .await?;
    let records = |f: &GroupedRows| -> Vec<Vec<String>> {
        shown(f).into_iter().map(|(_, _, names, _)| names).collect()
    };
    assert_eq!(
        records(&two),
        vec![names("o", 0..3), names("w", 0..3), names("n", 0..3)]
    );
    assert_eq!(records(&three), records(&two));
    // Nothing matches: no group.
    let mut none = cards(&[("state", true)], 20, 5);
    none.groups.filter = Cond::False;
    none.records.filter = Cond::False;
    assert_eq!(shown(&t.db().grouped(&none).await?), Vec::<Shown>::new());
    Ok(())
}

#[tokio::test]
async fn the_keyset_and_the_limit_cut_groups_never_records() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let found = t.db().grouped(&cards(&[("state", true)], 1, 5)).await?;
    assert_eq!(found.groups.len(), 1);
    assert_eq!(found.groups[0].keys, vec![text("open")]);
    // After `open`: `won` then the null group, whose records the null branch reads.
    let mut after = cards(&[("state", true)], 20, 5);
    after.groups.filter = zn_sql::keyset(&[asc("t0", "state")], &[text("open")], &[true]);
    let found = t.db().grouped(&after).await?;
    assert_eq!(
        shown(&found),
        vec![
            (
                vec![text("won")],
                Some(Value::Int(3)),
                names("w", 0..3),
                false
            ),
            (vec![None], Some(Value::Int(4)), names("n", 0..4), false),
        ]
    );
    // The records' filter alone narrows the lists, never the counts (the caller passes the same
    // filter to both halves): here only sequence 0.
    let mut narrowed = cards(&[("state", true)], 20, 5);
    narrowed.records.filter = Cond::Cmp {
        col: col("g1", "seq"),
        op: CmpOp::Eq,
        value: Value::Int(0),
    };
    let found = t.db().grouped(&narrowed).await?;
    assert_eq!(found.groups[0].records.rows.len(), 3);
    assert!(!found.groups[0].records.more);
    Ok(())
}

#[tokio::test]
async fn a_ref_key_names_its_target_only_under_its_scope() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let mut q = cards(&[("owner", true)], 20, 1);
    q.key_refs = vec![RefJoin {
        column: col("t0", "owner"),
        from: table("person", "k1"),
        filter: Cond::Cmp {
            col: col("k1", "name"),
            op: CmpOp::Ne,
            value: Value::Text("Hid".into()),
        },
        display: Some(id("name")),
        inner: false,
    }];
    let found = t.db().grouped(&q).await?;
    let refs: Vec<(Option<i64>, Option<Value>)> = found
        .groups
        .iter()
        .map(|g| (g.key_refs[0].id, g.key_refs[0].display.clone()))
        .collect();
    // Ada's group names her; Hid's keeps its raw key but no name; the null group names nobody.
    assert_eq!(
        refs,
        vec![(Some(1), text("Ada")), (None, None), (None, None)]
    );
    assert_eq!(found.groups[1].keys, vec![Some(Value::Int(2))]);
    Ok(())
}

/// Tenant 1's `wide` cards: `b` holds one small card, `c` 30 cards of 4,000 bytes each.
const WIDE: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name) VALUES (1, 'b', 'wide', 0, 'small');
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 1, 'c', 'wide', g, repeat('x', 4000) FROM generate_series(0, 29) g;
";

#[tokio::test]
async fn the_byte_budget_ends_the_page_at_a_whole_group_and_fits_a_first_group_alone() -> Result {
    let t = TestDb::new("sql", &format!("{}{WIDE}", schema())).await?;
    let mut c = DbConfig::requests(t.app_url());
    c.answer_bytes = MIN_ANSWER_BYTES;
    let db = Db::connect(&c).await?;
    let mut q = cards(&[("state", true)], 20, 20);
    q.groups.filter = Cond::Cmp {
        col: col("t0", "kind"),
        op: CmpOp::Eq,
        value: Value::Text("wide".into()),
    };
    q.records.filter = q.groups.filter.rebase(&id("t0"), &id("g1"));
    // `b` fits; `c`'s 20 cards (80 KB) do not fit beside it: the page ends at `b`, a whole group.
    let found = db.grouped(&q).await?;
    assert_eq!(found.groups.len(), 1, "{:?}", shown(&found));
    assert_eq!(found.groups[0].keys, vec![text("b")]);
    assert!(found.cut);
    // After `b`, `c` passes the 64 KB budget alone: it keeps the cards that fit and says it holds
    // more.
    q.groups.filter = Cond::And(vec![
        q.groups.filter.clone(),
        zn_sql::keyset(&[asc("t0", "state")], &[text("b")], &[true]),
    ]);
    let found = db.grouped(&q).await?;
    assert_eq!(found.groups.len(), 1, "{:?}", shown(&found));
    let c = &found.groups[0];
    assert_eq!(c.keys, vec![text("c")]);
    assert_eq!(c.values.first(), Some(&Some(Value::Int(30))));
    assert!(
        (1..20).contains(&c.records.rows.len()),
        "{}",
        c.records.rows.len()
    );
    assert!(c.records.more);
    assert!(found.bytes <= MIN_ANSWER_BYTES, "{}", found.bytes);
    Ok(())
}

// ── Plans: one index range per group, in order ──

/// 12,000 cards with no state and 3,000 `open` ones in tenant 1 beside the fixture.
const MANY: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 1, NULL, 'task', g % 500, 'm' || g FROM generate_series(1, 12000) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 1, 'open', 'task', g % 500, 'p' || g FROM generate_series(1, 3000) g;
ANALYZE card;
";

/// 20,000 cards in 1,000 states of 20 cards each in tenant 1 beside the fixture.
const STATES: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 1, 's' || lpad((g % 1000)::text, 4, '0'), 'task', g / 1000, 'm' || g
  FROM generate_series(1, 20000) g;
ANALYZE card;
";

/// The parameters as the handle binds them: every one `text`.
fn texts(st: &Statement) -> Result<Vec<Option<String>>> {
    st.params
        .iter()
        .map(|p| match p {
            None => Ok(None),
            Some(Value::Int(i)) => Ok(Some(i.to_string())),
            Some(Value::Text(s)) => Ok(Some(s.clone())),
            Some(other) => Err(format!("unexpected parameter {other:?}").into()),
        })
        .collect()
}

async fn plan(t: &TestDb, st: &Statement) -> Result<Vec<String>> {
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let params = texts(st)?;
    let refs: Vec<(&(dyn ToSql + Sync), Type)> = params
        .iter()
        .map(|p| (p as &(dyn ToSql + Sync), Type::TEXT))
        .collect();
    Ok(
        c.query_typed(&format!("EXPLAIN (COSTS OFF, VERBOSE) {}", st.sql), &refs)
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?,
    )
}

/// The records of a group of 12,004 cards with no state: each branch reads one range of the
/// board's index in order and stops at its limit, with no sort between the scan and the limit, the
/// null branch included (Postgres does not take `state IS NULL` as fixing `state`, so only the
/// key-first order makes it a range in order); a twin order reads backwards.
#[tokio::test]
async fn each_group_reads_one_index_range_in_order_the_null_group_too() -> Result {
    let t = TestDb::new("sql", &format!("{}{MANY}", schema())).await?;
    let mut q = cards(&[("state", true)], 20, 20);
    q.groups.measures = vec![(Agg::Count, None)];
    for twin in [false, true] {
        if twin {
            q.records.order = vec![
                OrderBy {
                    col: col("g1", "seq"),
                    dir: Dir::Desc,
                    nulls_first: true,
                },
                OrderBy {
                    col: col("g1", "id"),
                    dir: Dir::Desc,
                    nulls_first: true,
                },
            ];
        }
        let lines = plan(&t, &scoped_grouped_read(&q)?).await?;
        let shown = lines.join("\n");
        for (i, line) in lines.iter().enumerate() {
            if line.contains("Index Scan") && line.contains(" g1_") {
                assert_eq!(
                    up_to_limit(&lines, i),
                    Some(false),
                    "twin {twin}: a limit right above the scan, no sort between\n{shown}"
                );
            }
        }
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Index Cond:") && l.contains("state IS NULL")),
            "twin {twin}: the null branch is an index range\n{shown}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("Index Scan")
                    && l.contains("card_board")
                    && l.contains(" g1_"))
                .count(),
            2,
            "twin {twin}: both branches read the board's index\n{shown}"
        );
        if twin {
            assert!(
                lines
                    .iter()
                    .filter(|l| l.contains(" g1_"))
                    .any(|l| l.contains("Index Scan Backward")),
                "the twin order reads the index backwards\n{shown}"
            );
        }
    }
    // And the answer: the null group's first records by sequence then id.
    q.records.order = vec![asc("g1", "seq"), asc("g1", "id")];
    let found = t.db().grouped(&q).await?;
    let null = found.groups.last().ok_or("no null group")?;
    assert_eq!(null.keys, vec![None]);
    assert_eq!(null.values.first(), Some(&Some(Value::Int(12_004))));
    assert_eq!(null.records.rows.len(), 20);
    Ok(())
}

/// Whether a sort lies between plan node `at` and the nearest `Limit` above it; `None` when no
/// limit is above it.
fn up_to_limit(lines: &[String], at: usize) -> Option<bool> {
    let indent = |l: &str| l.len() - l.trim_start_matches([' ', '-', '>']).len();
    let node = |l: &str| l.trim_start().starts_with("->") || !l.starts_with(' ');
    let mut depth = indent(&lines[at]);
    let mut sorted = false;
    for line in lines[..at].iter().rev() {
        if !node(line) || indent(line) >= depth {
            continue;
        }
        depth = indent(line);
        let name = line.trim_start_matches([' ', '-', '>']);
        if name.starts_with("Limit") {
            return Some(sorted);
        }
        sorted |= name.starts_with("Sort") || name.starts_with("Incremental Sort");
    }
    None
}

/// A page of 20 groups among 1,000: the group page reads the board's index in key order and stops
/// after its 20 groups (a group aggregate under the limit), never a hash aggregate and a sort over
/// every row.
#[tokio::test]
async fn the_group_page_reads_its_index_in_key_order() -> Result {
    let t = TestDb::new("sql", &format!("{}{STATES}", schema())).await?;
    let mut q = cards(&[("state", true)], 20, 20);
    q.groups.measures = vec![(Agg::Count, None)];
    let lines = plan(&t, &scoped_grouped_read(&q)?).await?;
    let shown = lines.join("\n");
    assert!(
        lines.iter().any(|l| l.contains("GroupAggregate")),
        "{shown}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("HashAggregate")),
        "{shown}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("card_board") && l.contains(" t0")),
        "{shown}"
    );
    let found = t.db().grouped(&q).await?;
    assert_eq!(found.groups.len(), 20);
    assert_eq!(found.groups[0].keys, vec![text("open")]);
    assert_eq!(found.groups[1].keys, vec![text("s0000")]);
    assert_eq!(found.groups[1].values.first(), Some(&Some(Value::Int(20))));
    Ok(())
}

// ── A read trusting the relaxed view (docs/decisions.md section 3) ──

/// A clone of the cards with the guard and the relaxed tables, and the database's instant `g_ms`
/// from now, as `tests/relaxed.rs` builds it.
async fn guarded(g_ms: i64) -> Result<(TestDb, String)> {
    use zn_sql::control::{self, Control, Migrator};
    use zn_sql::ddl::FrameworkMigration;
    let t = TestDb::new("sql", &schema()).await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = zn_sql::ddl::AppRole::new(zn_sql::Ident::new(&app)?)?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "test-0001-relaxed",
        ops: [
            control::relaxed_tables()?,
            vec![control::relaxed_guard(&app)?],
        ]
        .concat(),
    })
    .await?;
    m.unlock().await?;
    m.set_relaxed_mark(1, g_ms).await?;
    let page = Control::connect(t.owner_url())
        .await?
        .relaxed_columns(None, 1, g_ms, 0)
        .await?;
    let until = page.until.ok_or("an instant")?;
    Ok((t, until))
}

#[tokio::test]
async fn a_trusted_grouped_read_goes_out_only_before_its_instant() -> Result {
    let (t, until) = guarded(60_000).await?;
    // The trusted read takes `kind` as never null (one `=` branch); the closed one gates it.
    let trusted = cards(&[("kind", false)], 20, 2);
    let closed = cards(&[("kind", true)], 20, 2);
    let ahead = Trust {
        until: Instant::now() + Duration::from_secs(60),
        until_db: &until,
    };
    let (rows, sent) = t.db().grouped_trusting(&trusted, &closed, ahead).await?;
    assert_eq!(sent, Sent::Trusted);
    assert_eq!(rows.groups.len(), 2);
    let passed = Trust {
        until: Instant::now(),
        until_db: &until,
    };
    let (closed_rows, sent) = t.db().grouped_trusting(&trusted, &closed, passed).await?;
    assert_eq!(sent, Sent::Closed);
    assert_eq!(shown(&closed_rows), shown(&rows));
    // The database's instant passed: its guard refuses the trusted read, the closed one goes out.
    let (t, until) = guarded(1).await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let ahead = Trust {
        until: Instant::now() + Duration::from_secs(60),
        until_db: &until,
    };
    let (refused, sent) = t.db().grouped_trusting(&trusted, &closed, ahead).await?;
    assert_eq!(sent, Sent::Refused);
    assert_eq!(shown(&refused), shown(&rows));
    Ok(())
}

#[tokio::test]
async fn a_read_over_the_cell_bound_is_refused_before_it_is_sent() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let mut c = DbConfig::requests(t.app_url());
    let q = cards(&[("state", true)], 20, 20);
    c.answer_cells = q.cells() - 1;
    let db = Db::connect(&c).await?;
    let e = db.grouped(&q).await.err().ok_or("refused")?;
    assert_eq!(e.code(), "ZN-S332");
    c.answer_cells = q.cells();
    assert_eq!(Db::connect(&c).await?.grouped(&q).await?.groups.len(), 3);
    Ok(())
}

// ── A ref key read only after the tenant is set, whatever the join method | #848 ──

/// Each group's key id and display as one read answers them.
type Keys = Vec<(Option<i64>, Option<String>)>;

/// The owner key of [`a_ref_key_names_its_target_only_under_its_scope`], read scoped on one
/// connection as `zn_app` after `methods` (`SET` statements telling the planner which joins to
/// avoid): each group's key id and display, and the statement's plan.
async fn keys_avoiding(t: &TestDb, methods: &str) -> Result<(Keys, Vec<String>)> {
    let mut q = cards(&[("owner", true)], 20, 1);
    q.key_refs = vec![RefJoin {
        column: col("t0", "owner"),
        from: table("person", "k1"),
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }];
    let st = scoped_grouped_read(&q)?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    c.batch_execute(methods).await?;
    let params = texts(&st)?;
    let refs: Vec<(&(dyn ToSql + Sync), Type)> = params
        .iter()
        .map(|p| (p as &(dyn ToSql + Sync), Type::TEXT))
        .collect();
    let lines = c
        .query_typed(&format!("EXPLAIN (COSTS OFF, VERBOSE) {}", st.sql), &refs)
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?;
    let keys = c
        .query_typed(&st.sql, &refs)
        .await?
        .iter()
        .map(|r| Ok((r.try_get("j0")?, r.try_get("j1")?)))
        .collect::<std::result::Result<_, tokio_postgres::Error>>()?;
    Ok((keys, lines))
}

/// The name of the nearest join node above plan node `at`; `None` when no join is above it.
fn join_above(lines: &[String], at: usize) -> Option<&str> {
    let indent = |l: &str| l.len() - l.trim_start_matches([' ', '-', '>']).len();
    let node = |l: &str| l.trim_start().starts_with("->") || !l.starts_with(' ');
    let mut depth = indent(&lines[at]);
    for line in lines[..at].iter().rev() {
        if !node(line) || indent(line) >= depth {
            continue;
        }
        depth = indent(line);
        let name = line.trim_start_matches([' ', '-', '>']);
        if name.starts_with("Nested Loop") || name.contains(" Join") {
            return Some(name);
        }
    }
    None
}

/// Told to avoid a nested loop (so free to pick a hash or merge join), then a hash join too, then
/// a merge join instead: the plan shape is the proof. The key's target is still read per group, by
/// a nested loop under the tenant lateral, behind a gate holding the tenant setting's `set_config`,
/// so its row level policy (an init plan reading the setting) cannot run before the setting is set
/// (#848: a plain join beside the lateral, or a lateral Postgres pulls up into one, could become a
/// merge or hash join whose target side read the policy with no gate before it). The values are
/// checked too, but prove nothing alone: the old renderer still returned them in this fixture.
#[tokio::test]
async fn a_ref_key_keeps_its_display_under_every_join_method() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let named = vec![
        (Some(1), Some("Ada".to_owned())),
        (Some(2), Some("Hid".to_owned())),
        (None, None),
    ];
    for methods in [
        "SET enable_nestloop = off",
        "SET enable_nestloop = off; SET enable_hashjoin = off",
        "SET enable_nestloop = off; SET enable_mergejoin = off",
    ] {
        let (keys, lines) = keys_avoiding(&t, methods).await?;
        let shown = lines.join("\n");
        assert_eq!(keys, named, "{methods}\n{shown}");
        let at = lines
            .iter()
            .position(|l| l.contains("public.person k1"))
            .ok_or_else(|| format!("{methods}: no scan of the key's target\n{shown}"))?;
        assert!(
            join_above(&lines, at).is_some_and(|j| j.starts_with("Nested Loop")),
            "{methods}: the key's target is read per group\n{shown}"
        );
        let gate = lines[..at]
            .iter()
            .rev()
            .find(|l| l.contains("One-Time Filter:"))
            .ok_or_else(|| format!("{methods}: no gate above the key's target\n{shown}"))?;
        assert!(
            gate.contains("set_config"),
            "{methods}: the key's target waits behind the tenant setting: {gate}\n{shown}"
        );
    }
    Ok(())
}
