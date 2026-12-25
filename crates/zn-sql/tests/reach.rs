//! What a delete reaches, as `zn_app` (docs/decisions.md 2.2 "On the write path, as built"): one
//! recursive statement over every edge, through several levels, reaches each row once (a diamond
//! counts once and a cycle in the data ends), reads an emptied reference one level deep and never
//! another tenant's rows; capped it stops at its cap, and behind a cursor it is read page by page,
//! one statement a page, each row once, whatever the page size, then closed in one more; each walk
//! of a transaction takes a new cursor, also after a savepoint's rollback closed the one before.
mod common;

use std::collections::BTreeSet;
use std::error::Error;

use common::id;
use zn_sql::query::{Col, Cond, Reach, ReachEdge, RowLock, Select, TableRef, TenantId, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Four tables with forced row-level security: `walk_b` cascades from `walk_a`; `walk_c` cascades
/// from `walk_a` and `walk_b` (a diamond) and from itself (`parent`, a cycle in the data); `walk_d`
/// empties its reference to `walk_b`. Tenant 2 holds rows pointing at the same ids.
const SCHEMA: &str = r"
CREATE TABLE walk_a (tenant_id bigint NOT NULL, id bigint NOT NULL, PRIMARY KEY (tenant_id, id));
CREATE TABLE walk_b (tenant_id bigint NOT NULL, id bigint NOT NULL, a_id bigint NOT NULL,
  PRIMARY KEY (tenant_id, id));
CREATE TABLE walk_c (tenant_id bigint NOT NULL, id bigint NOT NULL, a_id bigint, b_id bigint,
  parent bigint, PRIMARY KEY (tenant_id, id));
CREATE TABLE walk_d (tenant_id bigint NOT NULL, id bigint NOT NULL, b_id bigint,
  PRIMARY KEY (tenant_id, id));
CREATE INDEX ON walk_b (tenant_id, a_id);
CREATE INDEX ON walk_c (tenant_id, a_id);
CREATE INDEX ON walk_c (tenant_id, b_id);
CREATE INDEX ON walk_c (tenant_id, parent);
CREATE INDEX ON walk_d (tenant_id, b_id);
ALTER TABLE walk_a ENABLE ROW LEVEL SECURITY; ALTER TABLE walk_a FORCE ROW LEVEL SECURITY;
ALTER TABLE walk_b ENABLE ROW LEVEL SECURITY; ALTER TABLE walk_b FORCE ROW LEVEL SECURITY;
ALTER TABLE walk_c ENABLE ROW LEVEL SECURITY; ALTER TABLE walk_c FORCE ROW LEVEL SECURITY;
ALTER TABLE walk_d ENABLE ROW LEVEL SECURITY; ALTER TABLE walk_d FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON walk_a USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON walk_b USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON walk_c USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON walk_d USING ({policy}) WITH CHECK ({policy});
INSERT INTO walk_a VALUES (1, 1), (1, 2), (2, 1);
INSERT INTO walk_b VALUES (1, 10, 1), (1, 11, 1), (1, 12, 2), (2, 13, 1);
INSERT INTO walk_c VALUES (1, 100, 1, 10, NULL), (1, 101, 1, 11, 100), (1, 102, 2, 12, 101),
  (2, 103, 1, 13, NULL);
UPDATE walk_c SET parent = 102 WHERE tenant_id = 1 AND id = 100;
INSERT INTO walk_d VALUES (1, 1000, 10), (1, 1001, 11), (1, 1002, 12), (2, 1003, 13);
";

fn setup() -> String {
    SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
}

fn edge(from: i64, table: &str, column: &str, tag: i64) -> ReachEdge {
    ReachEdge {
        from,
        table: id(table),
        column: id(column),
        pick: id("id"),
        tag,
    }
}

/// A delete of `walk_a` row 1 in tenant 1: `walk_a` is tag 0, `walk_b` 1, `walk_c` 2, and the
/// emptied `walk_d` references 3.
fn reach() -> Reach {
    Reach {
        tenant: TenantId(1),
        roots: vec![1],
        edges: vec![
            edge(Reach::ROOT, "walk_b", "a_id", 1),
            edge(Reach::ROOT, "walk_c", "a_id", 2),
            edge(1, "walk_c", "b_id", 2),
            edge(2, "walk_c", "parent", 2),
            edge(1, "walk_d", "b_id", 3),
        ],
    }
}

/// Row 1, its `walk_b` rows 10 and 11, `walk_c` 100 and 101 (each by two paths) and 102 (through
/// the cycle only), and the `walk_d` references to 10 and 11; never row 12 of root 2, nor tenant
/// 2's rows.
fn expected() -> BTreeSet<(i64, i64)> {
    BTreeSet::from([
        (0, 1),
        (1, 10),
        (1, 11),
        (2, 100),
        (2, 101),
        (2, 102),
        (3, 1000),
        (3, 1001),
    ])
}

#[tokio::test]
async fn one_statement_reaches_every_level_each_row_once_within_its_tenant() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let (rows, counts) = zn_sql::meter::measure(tx.reach(&reach(), 100)).await;
    let rows = rows?;
    assert_eq!(counts.statements, 1, "{counts}");
    let got: BTreeSet<(i64, i64)> = rows.iter().copied().collect();
    assert_eq!(got.len(), rows.len(), "a row came twice: {rows:?}");
    assert_eq!(got, expected());
    // At its cap Postgres stops: no more rows than asked.
    assert_eq!(tx.reach(&reach(), 3).await?.len(), 3);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn behind_a_cursor_the_walk_is_read_page_by_page_each_row_once() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    for page in [1_u32, 3, 8, 9] {
        let tx = t.db().begin(TenantId(1)).await?;
        let walk = tx.declare_reach(&reach()).await?;
        let mut all = Vec::new();
        let mut fetches = 0;
        let (done, counts) = zn_sql::meter::measure(async {
            loop {
                let rows = tx.fetch_reach(&walk, page).await?;
                fetches += 1;
                assert!(rows.len() <= page as usize);
                let last = rows.len() < page as usize;
                all.extend(rows);
                if last {
                    return Ok::<_, zn_sql::DbError>(());
                }
            }
        })
        .await;
        done?;
        // One statement a page: the pages that held a full page and the one after them.
        assert_eq!(counts.statements, fetches, "page {page}: {counts}");
        assert_eq!(fetches as usize, 8 / page as usize + 1, "page {page}");
        let got: BTreeSet<(i64, i64)> = all.iter().copied().collect();
        assert_eq!(got.len(), all.len(), "page {page}: a row came twice");
        assert_eq!(got, expected(), "page {page}");
        // Closing it is one statement more.
        let (closed, counts) = zn_sql::meter::measure(tx.close_reach(walk)).await;
        closed?;
        assert_eq!(counts.statements, 1, "{counts}");
        // Each walk of the transaction takes the next cursor: two are open at once, each read on
        // its own.
        let second = tx.declare_reach(&reach()).await?;
        let third = tx.declare_reach(&reach()).await?;
        assert_ne!(second, third);
        assert_eq!(tx.fetch_reach(&third, 100).await?.len(), 8);
        assert_eq!(tx.fetch_reach(&second, 3).await?.len(), 3);
        tx.close_reach(third).await?;
        assert_eq!(tx.fetch_reach(&second, 100).await?.len(), 5);
        tx.close_reach(second).await?;
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn another_tenants_walk_reaches_only_its_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(2)).await?;
    let other = Reach {
        tenant: TenantId(2),
        ..reach()
    };
    let got: BTreeSet<(i64, i64)> = tx.reach(&other, 100).await?.into_iter().collect();
    assert_eq!(got, BTreeSet::from([(0, 1), (1, 13), (2, 103), (3, 1003)]));
    // A statement for another tenant than the transaction's is refused before it is sent.
    assert!(tx.reach(&reach(), 100).await.is_err());
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_walk_declared_after_a_savepoint_goes_with_its_rollback_and_the_next_one_is_new() -> Result
{
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let lock = Select {
        tenant: TenantId(1),
        from: TableRef {
            table: id("walk_a"),
            alias: id("r"),
        },
        columns: vec![Col {
            alias: id("r"),
            column: id("id"),
        }],
        filter: Cond::In {
            col: Col {
                alias: id("r"),
                column: id("id"),
            },
            values: vec![Value::Int(1)],
            negated: false,
        },
        order: vec![],
        limit: None,
        offset: None,
    };
    let point = id("zn_run");
    let locked = tx
        .savepoint_then_select_skip_locked(&point, &lock, RowLock::Update)
        .await?;
    assert_eq!(locked.map(|rows| rows.len()), Some(1));
    let undone = tx.declare_reach(&reach()).await?;
    tx.rollback_to_savepoint(&point).await?;
    // The rollback closed it (fetching it now fails the transaction, so it is left alone); the
    // walk after it takes a new cursor and reads everything.
    let walk = tx.declare_reach(&reach()).await?;
    assert_ne!(walk, undone);
    let all: BTreeSet<(i64, i64)> = tx.fetch_reach(&walk, 100).await?.into_iter().collect();
    assert_eq!(all, expected());
    tx.close_reach(walk).await?;
    tx.rollback().await?;
    Ok(())
}
