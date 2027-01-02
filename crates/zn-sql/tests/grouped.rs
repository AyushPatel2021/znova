//! The grouped records read against Postgres 18 as `zn_app` (docs/decisions.md 4.2 part 3): one
//! statement answers each group's exact count, its measures and its first records in order, the
//! null group read by its own branch; the page's keyset and limit cut groups, never records; a
//! `ref` key names its target only under its scope; another tenant's rows are never seen; the byte
//! budget ends the page at a whole group and fits a first group alone; the plans read each group's
//! records as one index range in order (no sort, the null branch included), the group page by its
//! index (no hash aggregate), a twin order backwards; a read trusting the relaxed view goes out
//! only before its instant; an unindexed grouping split by group count (the small groups by one
//! partitioned scan, the large ones by gated laterals) answers what the laterals answer at every
//! split, reads the small groups' records once behind the tenant gate, skips the scan when no
//! group is small, sends a group of exactly the split by the scan alone, in one statement (#841);
//! with no index for the records' order a large group takes its lateral only past an eighth of the
//! page, so a page runs fewer than eight laterals whatever its groups (#891).
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{col, id, setup, table, text};
use tokio_postgres::NoTls;
use tokio_postgres::types::{ToSql, Type};
use zn_sql::db::{GroupedRows, MIN_ANSWER_BYTES, Sent, Trust};
use zn_sql::query::{
    Agg, Aggregate, CmpOp, Cond, Dir, GroupRecords, GroupedRead, KeyPath, OrderBy, RefJoin, Seek,
    Statement, TenantId, Value, Walk,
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
            masks: Vec::new(),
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
            path: KeyPath::Index,
            masks: Vec::new(),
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

// ── One partitioned scan for an unindexed grouping | #841 ──

/// `q` read along `path`.
fn along(q: &GroupedRead, path: KeyPath) -> GroupedRead {
    let mut q = q.clone();
    q.records.path = path;
    q
}

/// Every read the laterals answer, as the scan must answer it: groups by one nullable, one
/// required, two and three nullable keys and none; a page of one and the page after a cursor (the
/// null group last); a narrowed records filter; no match; a twin order; a `ref` key under its
/// scope, and the records' own `ref` with its display.
fn variants() -> Vec<(&'static str, GroupedRead)> {
    let mut out = vec![
        ("state", cards(&[("state", true)], 20, 20)),
        ("state, two a group", cards(&[("state", true)], 20, 2)),
        ("kind (required)", cards(&[("kind", false)], 20, 1)),
        (
            "state, owner",
            cards(&[("state", true), ("owner", true)], 20, 3),
        ),
        (
            "state, owner, amount",
            cards(&[("state", true), ("owner", true), ("amount", true)], 20, 3),
        ),
        ("no grouping", cards(&[], 20, 2)),
        ("a page of one", cards(&[("state", true)], 1, 5)),
    ];
    let mut after = cards(&[("state", true)], 20, 5);
    after.groups.filter = zn_sql::keyset(&[asc("t0", "state")], &[text("open")], &[true]);
    out.push(("after open", after));
    // A filter that drops each group's head (its sequence 0 cards): numbered before the filter, a
    // group would keep fewer than its cap.
    let mut narrowed = cards(&[("state", true)], 20, 5);
    narrowed.records.filter = Cond::Cmp {
        col: col("g1", "seq"),
        op: CmpOp::Gt,
        value: Value::Int(0),
    };
    out.push(("narrowed records", narrowed));
    let mut none = cards(&[("state", true)], 20, 5);
    none.groups.filter = Cond::False;
    none.records.filter = Cond::False;
    out.push(("no match", none));
    let mut twin = cards(&[("state", true)], 20, 4);
    twin.records.order = vec![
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
    out.push(("twin order", twin));
    let mut named = cards(&[("owner", true)], 20, 2);
    named.key_refs = vec![RefJoin {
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
    named.records.columns.push(col("g1", "owner"));
    named.records.refs = vec![RefJoin {
        column: col("g1", "owner"),
        from: table("person", "r1"),
        filter: Cond::Cmp {
            col: col("r1", "name"),
            op: CmpOp::Ne,
            value: Value::Text("Hid".into()),
        },
        display: Some(id("name")),
        inner: false,
    }];
    out.push(("ref key and record refs", named));
    out
}

/// Every group read by the scan (no count passes it).
const ALL_SCANNED: KeyPath = KeyPath::Scan {
    rows: u32::MAX,
    walk: Walk::Laterals,
};

/// The splits the answers are compared at: every group large (by its lateral past an eighth of the
/// page, #891, by the scan below it), the pages mixed (the 3 `won` cards, or every group of the
/// fixture, by the scan, the larger groups of the 15,000 by their laterals when they hold more than
/// an eighth of the page, by the scan otherwise), and every group by the scan.
const SPLITS: [KeyPath; 4] = [
    KeyPath::Scan {
        rows: 0,
        walk: Walk::Laterals,
    },
    KeyPath::Scan {
        rows: 3,
        walk: Walk::Laterals,
    },
    KeyPath::Scan {
        rows: 100,
        walk: Walk::Laterals,
    },
    ALL_SCANNED,
];

/// Every split answers the same groups, counts, measures, key names and records in the same order,
/// with the same `more` on every group, as the laterals, over the fixture and over 15,000 more cards
/// (where the null group holds 12,004 and each list is cut at its cap).
#[tokio::test]
async fn the_scan_answers_exactly_what_the_laterals_answer() -> Result {
    for fixture in [schema(), format!("{}{MANY}", schema())] {
        let t = TestDb::new("sql", &fixture).await?;
        for (what, q) in variants() {
            let laterals = t.db().grouped(&along(&q, KeyPath::Index)).await?;
            for split in SPLITS {
                let scan = t.db().grouped(&along(&q, split)).await?;
                assert_eq!(scan.groups, laterals.groups, "{what}, {split:?}");
                assert_eq!(scan.cut, laterals.cut, "{what}, {split:?}");
                assert_eq!(scan.bytes, laterals.bytes, "{what}, {split:?}");
            }
        }
        // The narrowed records hold their cap of sequences past 0: the filter runs before the
        // numbering.
        let narrowed = variants()
            .into_iter()
            .find(|v| v.0 == "narrowed records")
            .ok_or("no narrowed variant")?
            .1;
        let open = t.db().grouped(&along(&narrowed, ALL_SCANNED)).await?;
        let first = shown(&open).first().map(|s| s.2.clone());
        assert_eq!(
            first,
            Some(if fixture.contains("'m' || g") {
                // Sequence 1 holds 3 of the fixture's open cards and 6 of the 3,000 (`p1`, `p501`,
                // ...): the first five by id are the fixture's three, then `p1` and `p501`.
                vec!["o3", "o4", "o5", "p1", "p501"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            } else {
                names("o", 3..8)
            })
        );
        // The answers themselves, not two equal mistakes: the first variant as the laterals'
        // own test reads it.
        let found = t
            .db()
            .grouped(&along(&cards(&[("state", true)], 20, 2), ALL_SCANNED))
            .await?;
        let counts: Vec<Option<Value>> = shown(&found).into_iter().map(|s| s.1).collect();
        let many = fixture.contains("'m' || g");
        assert_eq!(
            counts,
            if many {
                vec![
                    Some(Value::Int(3_057)),
                    Some(Value::Int(3)),
                    Some(Value::Int(12_004)),
                ]
            } else {
                vec![
                    Some(Value::Int(57)),
                    Some(Value::Int(3)),
                    Some(Value::Int(4)),
                ]
            }
        );
        let open = shown(&found).first().map(|s| s.2.clone());
        assert_eq!(
            open,
            Some(if many {
                vec!["o0".to_owned(), "o1".to_owned()]
            } else {
                names("o", 0..2)
            })
        );
        assert!(
            shown(&found).iter().all(|s| s.3),
            "every group holds more than two"
        );
        // The null group keeps its records: the page's keys meet the rows null-safely.
        let null = shown(&found).pop().ok_or("no null group")?;
        assert_eq!(null.0, vec![None]);
        assert_eq!(null.2.len(), 2, "{null:?}");
        // Two nullable keys: the null pairs keep theirs too.
        let pairs = t
            .db()
            .grouped(&along(
                &cards(&[("state", true), ("owner", true)], 20, 2),
                ALL_SCANNED,
            ))
            .await?;
        let both_null = shown(&pairs).pop().ok_or("no group")?;
        assert_eq!(both_null.0, vec![None, None]);
        assert_eq!(both_null.2.len(), 2, "{both_null:?}");
    }
    Ok(())
}

/// The scan of a read, `EXPLAIN (ANALYZE)` after `methods` as `zn_app`: its plan lines.
async fn analyzed(t: &TestDb, st: &Statement, methods: &str) -> Result<Vec<String>> {
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    c.batch_execute(methods).await?;
    let params = texts(st)?;
    let refs: Vec<(&(dyn ToSql + Sync), Type)> = params
        .iter()
        .map(|p| (p as &(dyn ToSql + Sync), Type::TEXT))
        .collect();
    Ok(c.query_typed(
        &format!(
            "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {}",
            st.sql
        ),
        &refs,
    )
    .await?
    .iter()
    .map(|r| r.try_get(0))
    .collect::<std::result::Result<_, _>>()?)
}

/// The loops of each plan node that reads the records' table (`card g1`) and ran.
fn record_scans(lines: &[String]) -> Vec<(usize, u64)> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            l.contains(" card g1") && l.contains("Scan") && !l.contains("never executed")
        })
        .map(|(i, l)| {
            let loops = l
                .split("loops=")
                .nth(1)
                .and_then(|r| r.split(')').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            (i, loops)
        })
        .collect()
}

/// A page of 20 groups by `seq` (no index leads with it) over 15,000 more cards: the laterals read
/// the table once per group (20 loops) along the filter, the scan side once, numbered by one
/// window, with each join method avoided in turn (meeting the keys by a nested loop, the planner
/// may probe an index per key instead, each loop one group's rows), and always behind the gate
/// that holds the tenant setting's `set_config`, so the row level policy never runs before the
/// setting.
#[tokio::test]
async fn the_scan_reads_the_records_once_not_once_per_group() -> Result {
    let t = TestDb::new("sql", &format!("{}{MANY}", schema())).await?;
    let mut q = cards(&[("seq", false)], 20, 5);
    q.groups.measures = vec![(Agg::Count, None)];
    let laterals = analyzed(&t, &scoped_grouped_read(&along(&q, KeyPath::Index))?, "").await?;
    // The split at its default sends these groups of about 33 cards to the scan.
    let scan = KeyPath::Scan {
        rows: 2000,
        walk: Walk::Laterals,
    };
    let shown = laterals.join("\n");
    assert!(
        record_scans(&laterals)
            .iter()
            .all(|&(_, loops)| loops == 20)
            && !record_scans(&laterals).is_empty(),
        "the laterals read the records per group\n{shown}"
    );
    for methods in [
        "RESET ALL",
        "SET enable_hashjoin = off",
        "SET enable_mergejoin = off",
        "SET enable_nestloop = off",
    ] {
        let lines = analyzed(&t, &scoped_grouped_read(&along(&q, scan))?, methods).await?;
        let shown = lines.join("\n");
        let scans = record_scans(&lines);
        assert_eq!(
            scans.len(),
            1,
            "{methods}: one scan of the records\n{shown}"
        );
        let (at, loops) = scans[0];
        // Read once, or, where the planner meets the page's keys by a nested loop (with the hash
        // join avoided, and also by default since the semi join reads only the small groups' keys),
        // by an index probe per key (Postgres 18 skips over the index's leading column): then each
        // loop reads one group's own rows by an index condition on the key, never the filter's
        // whole range.
        let node = &lines[at..];
        let cond = node
            .iter()
            .skip(1)
            .take_while(|l| !l.contains("->"))
            .find(|l| l.contains("Index Cond:"));
        assert!(
            loops == 1 || (loops == 20 && cond.is_some_and(|c| c.contains("seq = "))),
            "{methods}: read once, or one group's rows a loop\n{shown}"
        );
        assert!(
            window_ran(&lines),
            "{methods}: one window numbers every group, and it ran\n{shown}"
        );
        let gate = lines[..at]
            .iter()
            .rev()
            .find(|l| l.contains("One-Time Filter:"))
            .ok_or_else(|| format!("{methods}: no gate above the records\n{shown}"))?;
        assert!(gate.contains("set_config"), "{methods}: {gate}\n{shown}");
    }
    // The window check fails on a regression to the laterals: at 0 on a page of 5 groups, each
    // about a fifth of the page and so past the share (#891), every group goes by its lateral and
    // the window, still in the plan, numbers nothing.
    let mut five = q.clone();
    five.groups.limit = Some(5);
    let none = analyzed(
        &t,
        &scoped_grouped_read(&along(
            &five,
            KeyPath::Scan {
                rows: 0,
                walk: Walk::Laterals,
            },
        ))?,
        "RESET ALL",
    )
    .await?;
    assert!(
        !window_ran(&none) && none.iter().any(|l| l.contains("WindowAgg")),
        "at 0 the window numbers nothing\n{}",
        none.join("\n")
    );
    // And one statement, one round trip (rule 17), after a first read warms the connection.
    let scan = along(&q, scan);
    t.db().grouped(&scan).await?;
    let (found, sent) = zn_sql::meter::measure(t.db().grouped(&scan)).await;
    assert_eq!(found?.groups.len(), 20);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    Ok(())
}

// ── A few large groups go by their laterals, and the scan reads nothing | #841 ──

/// 1,000,000 cards of tenant 1 in five kinds of 200,000 (`k0` to `k4`, between the fixture's
/// `deal` and `task`), with an index for the records' order, as the planner builds one for every
/// model's order: a grouping by `kind` (which no index leads with) of very few values.
const BIG: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 1, 'open', 'k' || (g % 5), g, 'b' || g FROM generate_series(1, 1000000) g;
CREATE INDEX card_order ON card (tenant_id, seq, id);
ANALYZE card;
";

/// Five groups of 200,000 split at the default: each by its own lateral, which stops at the cap
/// (`cap + 1` rows a loop), while the scan side's semi join finds no small group and reads no more
/// than the one row the hash join fetches before it builds; a page of the five with the small
/// `deal` and `task` beside them answers as the laterals do and as the scan alone does, in one
/// statement.
#[tokio::test]
async fn a_few_large_groups_go_by_their_laterals_and_the_scan_reads_nothing() -> Result {
    let t = TestDb::new("sql", &format!("{}{BIG}", schema())).await?;
    let split = KeyPath::Scan {
        rows: 2000,
        walk: Walk::Laterals,
    };
    // The page after `deal` of five: the five kinds, `task` on the next page.
    let mut big = cards(&[("kind", false)], 5, 5);
    big.groups.measures = vec![(Agg::Count, None)];
    big.groups.filter = zn_sql::keyset(&[asc("t0", "kind")], &[text("deal")], &[false]);
    let lines = analyzed(&t, &scoped_grouped_read(&along(&big, split))?, "RESET ALL").await?;
    let shown_plan = lines.join("\n");
    let window = lines
        .iter()
        .position(|l| l.contains("WindowAgg"))
        .ok_or_else(|| format!("no window\n{shown_plan}"))?;
    assert!(
        lines[window].contains("actual rows=0.00"),
        "the scan numbers no row\n{shown_plan}"
    );
    let semi = lines
        .iter()
        .position(|l| l.contains("Semi Join"))
        .ok_or_else(|| format!("no semi join\n{shown_plan}"))?;
    assert!(
        lines[semi].contains("actual rows=0.00"),
        "no small group\n{shown_plan}"
    );
    // Every read of the cards ran at most one row (the scan side's first fetch) or one lateral
    // branch per group, each loop at most `cap + 1` rows.
    for (at, loops) in record_scans(&lines) {
        let rows: f64 = lines[at]
            .split("actual rows=")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| format!("no rows on {}", lines[at]))?;
        assert!(
            (loops == 1 && rows <= 1.0) || (loops == 5 && rows <= 6.0),
            "{}\n{shown_plan}",
            lines[at]
        );
    }
    assert!(
        record_scans(&lines).iter().any(|&(_, loops)| loops == 5),
        "a lateral per large group\n{shown_plan}"
    );
    let found = t.db().grouped(&along(&big, split)).await?;
    let groups = shown(&found);
    assert_eq!(
        groups.iter().map(|g| g.1.clone()).collect::<Vec<_>>(),
        vec![Some(Value::Int(200_000)); 5]
    );
    assert!(groups.iter().all(|g| g.2.len() == 5 && g.3), "{groups:?}");
    // `k0` holds the multiples of 5, read by sequence.
    assert_eq!(
        groups.first().map(|g| g.2.clone()),
        Some(
            ["b5", "b10", "b15", "b20", "b25"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    // A mixed page: `deal` (3) and `task` (61) by the scan, the five kinds by their laterals.
    let mut mixed = cards(&[("kind", false)], 20, 5);
    mixed.groups.measures = vec![(Agg::Count, None)];
    let laterals = t.db().grouped(&along(&mixed, KeyPath::Index)).await?;
    let split_found = t.db().grouped(&along(&mixed, split)).await?;
    assert_eq!(split_found.groups, laterals.groups);
    assert_eq!(split_found.groups.len(), 7);
    let scanned = t.db().grouped(&along(&mixed, ALL_SCANNED)).await?;
    assert_eq!(scanned.groups, laterals.groups);
    // One statement, one round trip (rule 17).
    let (again, sent) = zn_sql::meter::measure(t.db().grouped(&along(&mixed, split))).await;
    assert_eq!(again?.groups, laterals.groups);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    Ok(())
}

// ── The split's edges in the plan | #841 ──

/// The `actual rows` of a plan line, when it ran.
fn actual_rows(line: &str) -> Option<f64> {
    line.split("actual rows=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|n| n.parse().ok())
}

/// Whether the plan holds exactly one window and it numbered at least one row: the scan side read
/// the small groups' records (a lateral that skip-scans the records' table per key would match the
/// loops alone).
fn window_ran(lines: &[String]) -> bool {
    let windows: Vec<&String> = lines.iter().filter(|l| l.contains("WindowAgg")).collect();
    windows.len() == 1
        && windows
            .iter()
            .all(|l| !l.contains("never executed") && actual_rows(l).is_some_and(|rows| rows > 0.0))
}

/// The reads of the records' table that ran inside a lateral branch: those whose nearest gate above
/// holds the large-group condition on the page's count (`"zn$p".c1 > $s`).
fn lateral_reads(lines: &[String]) -> usize {
    record_scans(lines)
        .into_iter()
        .filter(|&(at, _)| {
            lines[..at]
                .iter()
                .rev()
                .find(|l| l.contains("One-Time Filter:"))
                .is_some_and(|gate| gate.contains("\"zn$p\".c1 > "))
        })
        .count()
}

/// A group of exactly `rows` records is small: the scan side reads it and no lateral branch runs
/// (a gate of `>=` would send it down both sides, and the answer, preferring the scan's, would not
/// show it). The page after `open` holds only `won`, 3 cards: at 3 the scan side numbers them and
/// every lateral branch is never executed; at 2 the group is large and its lateral reads it.
#[tokio::test]
async fn a_group_of_exactly_the_split_runs_no_lateral() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let mut q = cards(&[("state", true)], 1, 5);
    q.groups.filter = zn_sql::keyset(&[asc("t0", "state")], &[text("open")], &[true]);
    let at = analyzed(
        &t,
        &scoped_grouped_read(&along(
            &q,
            KeyPath::Scan {
                rows: 3,
                walk: Walk::Laterals,
            },
        ))?,
        "RESET ALL",
    )
    .await?;
    let shown_at = at.join("\n");
    assert_eq!(lateral_reads(&at), 0, "no lateral at 3\n{shown_at}");
    assert!(window_ran(&at), "the scan reads won at 3\n{shown_at}");
    let below = analyzed(
        &t,
        &scoped_grouped_read(&along(
            &q,
            KeyPath::Scan {
                rows: 2,
                walk: Walk::Laterals,
            },
        ))?,
        "RESET ALL",
    )
    .await?;
    let shown_below = below.join("\n");
    assert_eq!(lateral_reads(&below), 1, "a lateral at 2\n{shown_below}");
    assert!(!window_ran(&below), "no scan at 2\n{shown_below}");
    // Both answer `won` with its three cards.
    for rows in [2, 3] {
        let found = t
            .db()
            .grouped(&along(
                &q,
                KeyPath::Scan {
                    rows,
                    walk: Walk::Laterals,
                },
            ))
            .await?;
        assert_eq!(
            shown(&found),
            vec![(
                vec![text("won")],
                Some(Value::Int(3)),
                names("w", 0..3),
                false
            )],
            "{rows}"
        );
    }
    Ok(())
}

// ── The bounded walk | #881 ──

/// The records' order index, as the planner builds one for every model's order, and four layouts
/// of 2,000 cards (plus outliers) in tenants 3 to 6, each `kind` a group, `state` the same but null
/// for the last group, and `amount` null on every seventh card (a nullable first order term with
/// nulls inside the groups):
/// - 3: the key follows the order, eight groups of 250 in sequence order (`f0` to `f7`);
/// - 4: as 3, plus one early card per group (an outlier whose key is a later group's);
/// - 5: eight groups spread along the order (`g % 8`);
/// - 6: two huge groups in sequence order and forty tiny ones spread after them.
const WALKS: &str = r"
CREATE INDEX card_order ON card (tenant_id, seq, id);
INSERT INTO card (tenant_id, state, kind, seq, name, amount)
  SELECT t, CASE WHEN g / 250 = 7 THEN NULL ELSE 's' || (g / 250) END, 'f' || (g / 250), g + 100,
    'f' || g, CASE WHEN g % 7 = 0 THEN NULL ELSE g % 250 END
  FROM generate_series(0, 1999) g CROSS JOIN (VALUES (3), (4)) AS v(t);
INSERT INTO card (tenant_id, state, kind, seq, name, amount)
  SELECT 4, CASE WHEN k = 7 THEN NULL ELSE 's' || k END, 'f' || k, k, 'e' || k, 1
  FROM generate_series(0, 7) k;
INSERT INTO card (tenant_id, state, kind, seq, name, amount)
  SELECT 5, CASE WHEN g % 8 = 7 THEN NULL ELSE 's' || (g % 8) END, 'p' || (g % 8), g, 'p' || g,
    CASE WHEN g % 7 = 0 THEN NULL ELSE g % 250 END
  FROM generate_series(0, 1999) g;
INSERT INTO card (tenant_id, state, kind, seq, name, amount)
  SELECT 6, CASE WHEN g / 900 = 1 THEN NULL ELSE 'h' || (g / 900) END, 'h' || (g / 900), g,
    'h' || g, CASE WHEN g % 7 = 0 THEN NULL ELSE g % 250 END
  FROM generate_series(0, 1799) g;
INSERT INTO card (tenant_id, state, kind, seq, name, amount)
  SELECT 6, 't' || (g % 40), 't' || lpad((g % 40)::text, 2, '0'), 1800 + g, 't' || g, g % 250
  FROM generate_series(0, 199) g;
ANALYZE card;
";

fn walk_schema() -> String {
    format!("{}{WALKS}", schema())
}

/// [`cards`] of tenant `t`.
fn of(t: i64, keys: &[(&str, bool)], cap: u32) -> GroupedRead {
    let mut q = cards(keys, 20, cap);
    q.groups.tenant = TenantId(t);
    q
}

fn ordered(alias: &str, column: &str, dir: Dir, nulls_first: bool) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir,
        nulls_first,
    }
}

/// Both filters (the page's and the records') set to `make(alias)`, as the server sets them.
fn filtered(mut q: GroupedRead, make: impl Fn(&str) -> Cond) -> GroupedRead {
    q.groups.filter = make("t0");
    q.records.filter = make("g1");
    q
}

/// The reads of one layout tenant the walk must answer as the laterals do: a required and a
/// nullable key (the null group last), a nullable first order term ascending and descending, a twin
/// order, a filter that drops each group's head, a filter clustered along the order, and no
/// grouping.
fn walk_variants(t: i64) -> Vec<(String, GroupedRead)> {
    let mut out = vec![
        (format!("{t}: kind"), of(t, &[("kind", false)], 5)),
        (format!("{t}: state"), of(t, &[("state", true)], 5)),
        (format!("{t}: no grouping"), of(t, &[], 5)),
    ];
    let mut amount = of(t, &[("kind", false)], 4);
    amount.records.order = vec![
        ordered("g1", "amount", Dir::Asc, false),
        ordered("g1", "id", Dir::Asc, false),
    ];
    out.push((format!("{t}: amount ascending"), amount.clone()));
    amount.records.order = vec![
        ordered("g1", "amount", Dir::Desc, false),
        ordered("g1", "id", Dir::Desc, false),
    ];
    out.push((format!("{t}: amount descending"), amount));
    let mut twin = of(t, &[("state", true)], 4);
    twin.records.order = vec![
        ordered("g1", "seq", Dir::Desc, true),
        ordered("g1", "id", Dir::Desc, true),
    ];
    out.push((format!("{t}: twin"), twin));
    let head = filtered(of(t, &[("kind", false)], 5), |a| Cond::Cmp {
        col: col(a, "amount"),
        op: CmpOp::Gt,
        value: Value::Int(0),
    });
    out.push((format!("{t}: heads dropped"), head));
    let clustered = filtered(of(t, &[("kind", false)], 5), |a| {
        Cond::Or(vec![
            Cond::Cmp {
                col: col(a, "seq"),
                op: CmpOp::Lt,
                value: Value::Int(180),
            },
            Cond::Cmp {
                col: col(a, "seq"),
                op: CmpOp::Ge,
                value: Value::Int(1900),
            },
        ])
    });
    out.push((format!("{t}: clustered filter"), clustered));
    out
}

/// The walk at every split, from the seek and without one, answers what the laterals answer over
/// the four layouts and the fixture's own reads (whose order no index of the fixture holds: the
/// walk is right without one, only slower).
#[tokio::test]
async fn the_walk_answers_exactly_what_the_laterals_answer() -> Result {
    let t = TestDb::new("sql", &walk_schema()).await?;
    let mut all: Vec<(String, GroupedRead)> = variants()
        .into_iter()
        .map(|(what, q)| (what.to_owned(), q))
        .collect();
    for tenant in 3..=6 {
        all.extend(walk_variants(tenant));
    }
    for (what, q) in all {
        let laterals = t.db().grouped(&along(&q, KeyPath::Index)).await?;
        assert!(
            !laterals.groups.is_empty() || what.contains("no match"),
            "{what}"
        );
        for rows in [0, 3, 100, u32::MAX] {
            for seek in [Seek::Extreme, Seek::None] {
                let path = KeyPath::Scan {
                    rows,
                    walk: Walk::Order { seek },
                };
                let walked = t.db().grouped(&along(&q, path)).await?;
                assert_eq!(walked.groups, laterals.groups, "{what}, {path:?}");
                assert_eq!(walked.cut, laterals.cut, "{what}, {path:?}");
            }
        }
    }
    // The answers themselves: the key-follows-order layout's groups list their first five.
    let found = t
        .db()
        .grouped(&along(
            &of(3, &[("kind", false)], 5),
            KeyPath::Scan {
                rows: 100,
                walk: Walk::Order {
                    seek: Seek::Extreme,
                },
            },
        ))
        .await?;
    let first = shown(&found).into_iter().nth(2).ok_or("no third group")?;
    assert_eq!(first.0, vec![text("f2")]);
    assert_eq!(first.1, Some(Value::Int(250)));
    assert_eq!(first.2, names("f", 500..505));
    assert!(first.3);
    Ok(())
}

/// 40 groups of 500 cards of tenant 7 in sequence order (the #881 case), and the same in tenant 8
/// with one early card per group.
const WALK_PLANS: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT t, 'open', 'g' || lpad((g / 500)::text, 2, '0'), g + 100, 'q' || g
  FROM generate_series(0, 19999) g CROSS JOIN (VALUES (7), (8)) AS v(t);
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 8, 'open', 'g' || lpad(k::text, 2, '0'), k, 'e' || k FROM generate_series(0, 39) k;
ANALYZE card;
";

/// The read of the walk's innermost scan: the plan line of the order index's scan whose index
/// condition holds the seek, with its rows a loop and its loops.
fn walk_scan(lines: &[String]) -> Option<(usize, f64, f64)> {
    lines.iter().enumerate().find_map(|(i, l)| {
        let seeks = lines
            .get(i + 1)
            .is_some_and(|c| c.contains("Index Cond:") && c.contains("seq >= "));
        (l.contains("card_order") && l.contains("Scan") && seeks).then(|| {
            let loops = l
                .split("loops=")
                .nth(1)
                .and_then(|r| r.split(')').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0.0);
            (i, actual_rows(l).unwrap_or(f64::MAX), loops)
        })
    })
}

/// The rows the window numbered: the sort under it, the scan side's input after its semi join (the
/// window's own output stops at the cap by its run condition).
fn windowed(lines: &[String]) -> Option<f64> {
    let at = lines.iter().position(|l| l.contains("WindowAgg"))?;
    lines[at..]
        .iter()
        .find(|l| l.contains("->  Sort "))
        .and_then(|l| actual_rows(l))
}

/// The #881 proof, by rows, never by time: on the key-follows-order page each of the 20 walks is a
/// `Limit` over the order index's scan from its seek (no sort between them) and reads at most
/// `cap + 1` rows, and the scan side fetches at most one row; on the early-card page each walk
/// reads at most its group's count (the seek is the outlier), all but the first come back short,
/// and the scan side numbers exactly those groups' rows; one statement either way.
#[tokio::test]
async fn each_walk_reads_from_its_seek_at_most_its_count_and_the_short_ones_go_to_the_scan()
-> Result {
    let t = TestDb::new("sql", &format!("{}{WALK_PLANS}", walk_schema())).await?;
    let path = KeyPath::Scan {
        rows: 100,
        walk: Walk::Order {
            seek: Seek::Extreme,
        },
    };
    let follows = along(&of(7, &[("kind", false)], 5), path);
    let lines = analyzed(&t, &scoped_grouped_read(&follows)?, "RESET ALL").await?;
    let shown_lines = lines.join("\n");
    let (at, rows, loops) = walk_scan(&lines).ok_or_else(|| format!("no walk\n{shown_lines}"))?;
    assert_eq!(loops, 20.0, "{shown_lines}");
    assert!(
        rows <= 6.0,
        "each walk reads at most cap + 1\n{shown_lines}"
    );
    let above = lines[..at]
        .iter()
        .rev()
        .find(|l| l.contains("->") && !l.contains("Result"))
        .ok_or("nothing above the walk")?;
    assert!(above.contains("Limit"), "{above}\n{shown_lines}");
    assert!(
        windowed(&lines).is_none_or(|n| n == 0.0),
        "every walk complete: the scan side numbers nothing\n{shown_lines}"
    );
    let side: Vec<(usize, u64)> = record_scans(&lines)
        .into_iter()
        .filter(|&(i, _)| i != at)
        .collect();
    for (i, _) in &side {
        assert!(
            actual_rows(&lines[*i]).is_some_and(|n| n <= 1.0),
            "the scan side fetches at most one row\n{shown_lines}"
        );
    }
    let found = t.db().grouped(&follows).await?;
    assert_eq!(found.groups.len(), 20);
    let (again, sent) = zn_sql::meter::measure(t.db().grouped(&follows)).await;
    assert_eq!(again?.groups, found.groups);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    // The early card of each group is its seek: each walk but the first reads its count (501) and
    // comes back short, so the scan numbers those 19 groups' 9,519 rows and answers them. The first
    // group's early card sits just before its own run, so its walk fills its cap after 45 rows.
    let early = along(&of(8, &[("kind", false)], 5), path);
    let lines = analyzed(&t, &scoped_grouped_read(&early)?, "RESET ALL").await?;
    let shown_lines = lines.join("\n");
    let (_, rows, loops) = walk_scan(&lines).ok_or_else(|| format!("no walk\n{shown_lines}"))?;
    assert_eq!(loops, 20.0, "{shown_lines}");
    assert!(
        rows <= 501.0,
        "each walk reads at most its count\n{shown_lines}"
    );
    assert_eq!(windowed(&lines), Some(9_519.0), "{shown_lines}");
    assert!(
        (rows * loops).round() <= 19.0 * 501.0 + 45.0,
        "{shown_lines}"
    );
    let laterals = t.db().grouped(&along(&early, KeyPath::Index)).await?;
    assert_eq!(t.db().grouped(&early).await?.groups, laterals.groups);
    Ok(())
}

/// A group of exactly `rows` records is small: the scan reads it and its walk never runs (a gate
/// of `>=` would walk it too and the answer, preferring the scan's, would not show it).
#[tokio::test]
async fn a_group_of_exactly_the_split_is_not_walked() -> Result {
    let t = TestDb::new("sql", &walk_schema()).await?;
    let q = of(3, &[("kind", false)], 5);
    for (rows, walks) in [(250, 0.0), (249, 8.0)] {
        let path = KeyPath::Scan {
            rows,
            walk: Walk::Order {
                seek: Seek::Extreme,
            },
        };
        let lines = analyzed(&t, &scoped_grouped_read(&along(&q, path))?, "RESET ALL").await?;
        let shown_lines = lines.join("\n");
        let loops = walk_scan(&lines).map_or(0.0, |(_, _, loops)| loops);
        let ran = walk_scan(&lines).is_some_and(|(at, _, _)| !lines[at].contains("never executed"));
        assert_eq!(
            if ran { loops } else { 0.0 },
            walks,
            "rows {rows}\n{shown_lines}"
        );
    }
    Ok(())
}

/// Rule 9: rows the caller's scope hides take no place. A large group whose head is 600 hidden
/// cards (at its first sequence, after its first visible card: the walk reads them inside its count
/// of 250, drops them and comes back short, so the scan answers the group) answers exactly as it
/// does once those cards are gone.
#[tokio::test]
async fn hidden_rows_inside_a_walk_answer_as_if_they_were_gone() -> Result {
    let hidden = r"
INSERT INTO person (tenant_id, id, name) OVERRIDING SYSTEM VALUE VALUES (3, 2, 'Hid');
INSERT INTO card (tenant_id, state, kind, owner, seq, name, amount)
  SELECT 3, 's3', 'f3', 2, 850, 'x' || g, 1 FROM generate_series(0, 599) g;
ANALYZE card;
";
    let t = TestDb::new("sql", &format!("{}{hidden}", walk_schema())).await?;
    let scope = |a: &str| {
        Cond::Or(vec![
            Cond::IsNull {
                col: col(a, "owner"),
                negated: false,
            },
            Cond::Cmp {
                col: col(a, "owner"),
                op: CmpOp::Ne,
                value: Value::Int(2),
            },
        ])
    };
    let q = filtered(of(3, &[("kind", false)], 5), scope);
    let mut answers = Vec::new();
    for rows in [0, 100] {
        let path = KeyPath::Scan {
            rows,
            walk: Walk::Order {
                seek: Seek::Extreme,
            },
        };
        answers.push(t.db().grouped(&along(&q, path)).await?.groups);
    }
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    owner
        .batch_execute("DELETE FROM card WHERE tenant_id = 3 AND owner = 2")
        .await?;
    for (rows, before) in [0, 100].into_iter().zip(&answers) {
        let path = KeyPath::Scan {
            rows,
            walk: Walk::Order {
                seek: Seek::Extreme,
            },
        };
        let after = t.db().grouped(&along(&q, path)).await?.groups;
        assert_eq!(&after, before, "rows {rows}");
    }
    let f3 = shown(&t.db().grouped(&along(&q, KeyPath::Index)).await?)
        .into_iter()
        .nth(3)
        .ok_or("no f3")?;
    assert_eq!((f3.1, f3.2), (Some(Value::Int(250)), names("f", 750..755)));
    Ok(())
}

// ── A lateral only past an eighth of the page | #891 ──

/// Layouts of the share in tenants 11 to 16, each `kind` a group spread along the sequence, `state`
/// the same but null for one group (the null group on the laterals' side in 11 and 13, on the
/// scan's in 12), no index for the records' order (`seq, id`) nor one leading with either key:
/// - 11: few huge, 5 groups of 100;
/// - 12: many medium, 20 groups of 30;
/// - 13: a mix, 2 groups of 100 (each over an eighth of 370) beside 8 of 20 and 5 of 2;
/// - 14: exactly at the share, 8 groups of 10 (`10 x 8 = 80`, the page's total);
/// - 15: one past it, as 14 with one more card in `s0` (`11 x 8 = 88 > 81`, the others `80 <= 81`);
/// - 16: 80 groups of 5.
const SHARES: &str = r"
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 11, CASE WHEN g % 5 = 0 THEN NULL ELSE 'h' || (g % 5) END, 'h' || (g % 5), g, 'a' || g
  FROM generate_series(0, 499) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 12, CASE WHEN g % 20 = 0 THEN NULL ELSE 'm' || lpad((g % 20)::text, 2, '0') END,
    'm' || lpad((g % 20)::text, 2, '0'), g, 'b' || g
  FROM generate_series(0, 599) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 13, CASE WHEN g % 2 = 0 THEN NULL ELSE 'x' || (g % 2) END, 'x' || (g % 2), g, 'c' || g
  FROM generate_series(0, 199) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 13, 'y' || (g % 8), 'y' || (g % 8), g, 'd' || g FROM generate_series(0, 159) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 13, 'z' || (g % 5), 'z' || (g % 5), g, 'e' || g FROM generate_series(0, 9) g;
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT t, 's' || (g % 8), 's' || (g % 8), g, 'f' || g
  FROM generate_series(0, 79) g CROSS JOIN (VALUES (14), (15)) AS v(t);
INSERT INTO card (tenant_id, state, kind, seq, name) VALUES (15, 's0', 's0', 80, 'f80');
INSERT INTO card (tenant_id, state, kind, seq, name)
  SELECT 16, 'q' || lpad((g % 80)::text, 2, '0'), 'q' || lpad((g % 80)::text, 2, '0'), g, 'g' || g
  FROM generate_series(0, 399) g;
ANALYZE card;
";

/// Groups of more than this many records are large in the share tests (every group of the
/// layouts but 13's five of 2).
const SHARE_ROWS: u32 = 3;

/// The share tests' split: groups over [`SHARE_ROWS`] are large, read along the laterals.
const SHARE_SPLIT: KeyPath = KeyPath::Scan {
    rows: SHARE_ROWS,
    walk: Walk::Laterals,
};

/// [`cards`] of tenant `t`, a page of 100 groups of `cap` records.
fn shares_of(t: i64, keys: &[(&str, bool)], cap: u32) -> GroupedRead {
    let mut q = cards(keys, 100, cap);
    q.groups.tenant = TenantId(t);
    q
}

/// The reads of one share tenant: a required and a nullable key (the null group last), a filter
/// that drops each group's first cards, and no grouping.
fn share_variants(t: i64) -> Vec<(String, GroupedRead)> {
    vec![
        (format!("{t}: kind"), shares_of(t, &[("kind", false)], 2)),
        (format!("{t}: state"), shares_of(t, &[("state", true)], 3)),
        (format!("{t}: no grouping"), shares_of(t, &[], 2)),
        (
            format!("{t}: heads dropped"),
            filtered(shares_of(t, &[("kind", false)], 2), |a| Cond::Cmp {
                col: col(a, "seq"),
                op: CmpOp::Ge,
                value: Value::Int(20),
            }),
        ),
    ]
}

/// Every share layout at splits of 0, [`SHARE_ROWS`] and every group by the scan answers what the
/// laterals answer: the same groups, counts, measures, records in order and `more`. A group of the
/// share's two sides takes exactly one: dropping the share from the scan side's condition leaves
/// the groups between `rows` and the share with no records, and `<` there leaves a group of
/// exactly the share with none.
#[tokio::test]
async fn the_share_answers_exactly_what_the_laterals_answer() -> Result {
    let t = TestDb::new("sql", &format!("{}{SHARES}", schema())).await?;
    for tenant in 11..=16 {
        for (what, q) in share_variants(tenant) {
            let laterals = t.db().grouped(&along(&q, KeyPath::Index)).await?;
            assert!(!laterals.groups.is_empty(), "{what}");
            for split in [
                KeyPath::Scan {
                    rows: 0,
                    walk: Walk::Laterals,
                },
                SHARE_SPLIT,
                ALL_SCANNED,
            ] {
                let found = t.db().grouped(&along(&q, split)).await?;
                assert_eq!(found.groups, laterals.groups, "{what}, {split:?}");
                assert_eq!(found.cut, laterals.cut, "{what}, {split:?}");
            }
        }
    }
    // The answers themselves, not two equal mistakes: the mix lists every group's first two by
    // sequence, the two large ones read by their laterals and the rest by the scan.
    let mix = t
        .db()
        .grouped(&along(&shares_of(13, &[("kind", false)], 2), SHARE_SPLIT))
        .await?;
    let groups = shown(&mix);
    assert_eq!(groups.len(), 15);
    assert_eq!(
        groups.first(),
        Some(&(
            vec![text("x0")],
            Some(Value::Int(100)),
            vec!["c0".to_owned(), "c2".to_owned()],
            true
        ))
    );
    assert_eq!(
        groups.get(2),
        Some(&(
            vec![text("y0")],
            Some(Value::Int(20)),
            vec!["d0".to_owned(), "d8".to_owned()],
            true
        ))
    );
    assert!(groups.iter().all(|g| g.2.len() == 2), "{groups:?}");
    Ok(())
}

/// The loops of every read of the records' table inside a lateral branch (those whose nearest gate
/// above holds the large-group condition): one loop per group that passed the gate.
fn lateral_loops(lines: &[String]) -> u64 {
    record_scans(lines)
        .into_iter()
        .filter(|&(at, _)| {
            lines[..at]
                .iter()
                .rev()
                .find(|l| l.contains("One-Time Filter:"))
                .is_some_and(|gate| gate.contains("\"zn$p\".c1 > "))
        })
        .map(|(_, loops)| loops)
        .sum()
}

/// The #891 proof, by loops and rows, never by time: a group reads its lateral only when it holds
/// more than `rows` records and more than an eighth of the page. Few huge groups run exactly their
/// five laterals and the scan numbers nothing; many medium groups and a page of 80 run none
/// (fewer than `LATERAL_SHARE` in any page) and the scan numbers them all; the mix runs exactly its
/// two large groups' laterals; a group of exactly an eighth runs none and one past it exactly one;
/// one statement each.
#[tokio::test]
async fn a_lateral_runs_only_for_a_group_past_an_eighth_of_the_page() -> Result {
    let t = TestDb::new("sql", &format!("{}{SHARES}", schema())).await?;
    for (tenant, laterals, scanned) in [
        (11, 5, false),
        (12, 0, true),
        (13, 2, true),
        (14, 0, true),
        (15, 1, true),
        (16, 0, true),
    ] {
        let q = along(&shares_of(tenant, &[("kind", false)], 2), SHARE_SPLIT);
        let lines = analyzed(&t, &scoped_grouped_read(&q)?, "RESET ALL").await?;
        let plan = lines.join("\n");
        assert_eq!(lateral_loops(&lines), laterals, "{tenant}\n{plan}");
        assert!(
            lateral_loops(&lines) < u64::from(zn_sql::render::LATERAL_SHARE),
            "{tenant}\n{plan}"
        );
        assert_eq!(window_ran(&lines), scanned, "{tenant}\n{plan}");
        // The share is read once per condition, never per group.
        let shares: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains("CTE Scan on \"zn$p\" \"zn$q"))
            .collect();
        assert!(
            shares.iter().any(|l| l.contains("loops=1)"))
                && shares
                    .iter()
                    .all(|l| l.contains("loops=1)") || l.contains("never executed")),
            "{tenant}\n{plan}"
        );
        let (found, sent) = zn_sql::meter::measure(t.db().grouped(&q)).await;
        assert!(!found?.groups.is_empty(), "{tenant}");
        assert_eq!(
            (sent.statements, sent.round_trips),
            (1, 1),
            "{tenant}: {sent}"
        );
    }
    // The null group of the few huge (`h0`, 100 cards) is past the share too: its null branch
    // reads it while the others take their `=` branch.
    let q = along(&shares_of(11, &[("state", true)], 2), SHARE_SPLIT);
    let lines = analyzed(&t, &scoped_grouped_read(&q)?, "RESET ALL").await?;
    assert_eq!(lateral_loops(&lines), 5, "{}", lines.join("\n"));
    Ok(())
}

/// A grouped page whose groups are all large and whose records' order no index holds is answered
/// whole in one statement, never refused for its size: 80 groups of 5 cards, every group above the
/// split, each with its first two cards and `more`.
#[tokio::test]
async fn a_page_of_large_groups_in_an_unindexed_order_answers_whole_in_one_statement() -> Result {
    let t = TestDb::new("sql", &format!("{}{SHARES}", schema())).await?;
    for rows in [0, SHARE_ROWS] {
        let q = along(
            &shares_of(16, &[("kind", false)], 2),
            KeyPath::Scan {
                rows,
                walk: Walk::Laterals,
            },
        );
        t.db().grouped(&q).await?;
        let (found, sent) = zn_sql::meter::measure(t.db().grouped(&q)).await;
        let groups = shown(&found?);
        assert_eq!(
            (sent.statements, sent.round_trips),
            (1, 1),
            "{rows}: {sent}"
        );
        assert_eq!(groups.len(), 80, "{rows}");
        assert!(
            groups
                .iter()
                .all(|g| g.1 == Some(Value::Int(5)) && g.2.len() == 2 && g.3),
            "{rows}: {groups:?}"
        );
        assert_eq!(
            groups.first().map(|g| g.2.clone()),
            Some(vec!["g0".to_owned(), "g80".to_owned()]),
            "{rows}"
        );
    }
    Ok(())
}
