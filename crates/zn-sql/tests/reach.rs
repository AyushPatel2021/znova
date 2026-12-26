//! What a delete reaches, as `zn_app` (docs/decisions.md 2.2 "On the write path, as built"): one
//! statement over every edge, through several levels, in either form (levels for a tree or a
//! diamond, recursive for a cycle), reaches each row once (a diamond counts once and a cycle in the
//! data ends), reads an emptied reference one level deep and never another tenant's rows; declared
//! with its first page in one round trip, it is read on page by page, one statement a page, each
//! row once, whatever the page size, then closed in one more, or parked and closed with the next
//! walk's declare in the same round trip; each walk of a transaction takes a new cursor, also after
//! a savepoint's rollback closed the one before, and a walk parked before that rollback is
//! forgotten, not closed again. The recursive form forced on a tree or a diamond reaches the same
//! rows as the level form. A declare the database refuses fails the transaction, which still rolls
//! back.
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

/// A delete of `walk_a` row 1 in tenant 1 with a cycle (`walk_c.parent`, the recursive form):
/// `walk_a` is tag 0, `walk_b` 1, `walk_c` 2, and the emptied `walk_d` references 3.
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

/// [`reach`] without the cycle: a diamond (`walk_c` from `walk_a` and from `walk_b`), the level
/// form.
fn diamond() -> Reach {
    Reach {
        edges: reach()
            .edges
            .into_iter()
            .filter(|e| e.column.as_str() != "parent")
            .collect(),
        ..reach()
    }
}

/// [`diamond`]'s rows: 102 is reached through the cycle only, so it is not here.
fn diamond_rows() -> BTreeSet<(i64, i64)> {
    expected().into_iter().filter(|r| *r != (2, 102)).collect()
}

/// `walk_b` and the `walk_d` references to it: a tree, the level form.
fn tree() -> Reach {
    Reach {
        edges: vec![
            edge(Reach::ROOT, "walk_b", "a_id", 1),
            edge(1, "walk_d", "b_id", 2),
        ],
        ..reach()
    }
}

fn tree_rows() -> BTreeSet<(i64, i64)> {
    BTreeSet::from([(0, 1), (1, 10), (1, 11), (2, 1000), (2, 1001)])
}

/// A shape's name, its walk and the `(tag, id)` rows it reaches.
type Shape = (&'static str, Reach, BTreeSet<(i64, i64)>);

/// Every shape with what it reaches.
fn shapes() -> [Shape; 3] {
    [
        ("cycle", reach(), expected()),
        ("diamond", diamond(), diamond_rows()),
        ("tree", tree(), tree_rows()),
    ]
}

/// Reads all of `q` from a cursor in pages of `page`: the rows, and the fetches after the first.
async fn read_all(
    tx: &zn_sql::Tx,
    q: &Reach,
    page: u32,
) -> std::result::Result<(Vec<(i64, i64)>, u32), zn_sql::DbError> {
    let (walk, mut rows) = tx.declare_reach(q, page).await?;
    let mut all = Vec::new();
    let mut fetches = 0;
    loop {
        assert!(rows.len() <= page as usize);
        let last = rows.len() < page as usize;
        all.extend(rows);
        if last {
            break;
        }
        rows = tx.fetch_reach(&walk, page).await?;
        fetches += 1;
    }
    tx.close_reach(walk).await?;
    Ok((all, fetches))
}

#[tokio::test]
async fn every_shape_is_declared_with_its_first_page_in_one_round_trip_each_row_once() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for (shape, q, want) in shapes() {
        let (first, counts) = zn_sql::meter::measure(tx.declare_reach(&q, 100)).await;
        let (walk, rows) = first?;
        // The declare and the first fetch, sent together.
        assert_eq!(
            (counts.statements, counts.round_trips),
            (2, 1),
            "{shape}: {counts}"
        );
        let got: BTreeSet<(i64, i64)> = rows.iter().copied().collect();
        assert_eq!(got.len(), rows.len(), "{shape}: a row came twice: {rows:?}");
        assert_eq!(got, want, "{shape}");
        tx.close_reach(walk).await?;
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn behind_a_cursor_the_walk_is_read_page_by_page_each_row_once() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    for (shape, q, want) in shapes() {
        let n = want.len();
        for page in [1_u32, 3, 8, 9] {
            let tx = t.db().begin(TenantId(1)).await?;
            let (done, counts) = zn_sql::meter::measure(read_all(&tx, &q, page)).await;
            let (all, fetches) = done?;
            // The declare with the first page, one statement a page after it, and the close.
            assert_eq!(fetches as usize, n / page as usize, "{shape}, page {page}");
            assert_eq!(
                counts.statements,
                2 + fetches + 1,
                "{shape}, page {page}: {counts}"
            );
            let got: BTreeSet<(i64, i64)> = all.iter().copied().collect();
            assert_eq!(
                got.len(),
                all.len(),
                "{shape}, page {page}: a row came twice"
            );
            assert_eq!(got, want, "{shape}, page {page}");
            tx.rollback().await?;
        }
    }
    // Each walk of a transaction takes the next cursor: two are open at once, each read on its own.
    let tx = t.db().begin(TenantId(1)).await?;
    let (second, rows) = tx.declare_reach(&reach(), 3).await?;
    assert_eq!(rows.len(), 3);
    let (third, rows) = tx.declare_reach(&reach(), 100).await?;
    assert_ne!(second, third);
    assert_eq!(rows.len(), 8);
    assert_eq!(tx.fetch_reach(&second, 100).await?.len(), 5);
    tx.close_reach(third).await?;
    tx.close_reach(second).await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn another_tenants_walk_reaches_only_its_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(2)).await?;
    for (shape, q, want) in [
        (
            "cycle",
            reach(),
            BTreeSet::from([(0, 1), (1, 13), (2, 103), (3, 1003)]),
        ),
        ("tree", tree(), BTreeSet::from([(0, 1), (1, 13), (2, 1003)])),
    ] {
        let other = Reach {
            tenant: TenantId(2),
            ..q
        };
        let (walk, rows) = tx.declare_reach(&other, 100).await?;
        let got: BTreeSet<(i64, i64)> = rows.into_iter().collect();
        assert_eq!(got, want, "{shape}");
        tx.close_reach(walk).await?;
    }
    // A statement for another tenant than the transaction's is refused before it is sent.
    assert!(tx.declare_reach(&reach(), 100).await.is_err());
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
    let (undone, _) = tx.declare_reach(&reach(), 1).await?;
    tx.rollback_to_savepoint(&point).await?;
    // The rollback closed it (fetching it now fails the transaction, so it is left alone); the
    // walk after it takes a new cursor and reads everything.
    let (walk, rows) = tx.declare_reach(&reach(), 100).await?;
    assert_ne!(walk, undone);
    let all: BTreeSet<(i64, i64)> = rows.into_iter().collect();
    assert_eq!(all, expected());
    tx.close_reach(walk).await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_parked_walk_is_closed_with_the_next_declare_in_its_round_trip() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let (first, rows) = tx.declare_reach(&tree(), 100).await?;
    assert_eq!(rows.len(), tree_rows().len());
    let (parked, counts) = zn_sql::meter::measure(tx.park_reach(first)).await;
    parked?;
    // Parking sends nothing.
    assert_eq!((counts.statements, counts.round_trips), (0, 0), "{counts}");
    for (shape, q, want) in shapes() {
        let (next, counts) = zn_sql::meter::measure(tx.declare_reach(&q, 100)).await;
        let (walk, rows) = next?;
        // The parked walk's close, the declare and its first page, sent together: the close of a
        // cursor that is not open would fail the declare, so it was open and is closed now.
        assert_eq!(
            (counts.statements, counts.round_trips),
            (3, 1),
            "{shape}: {counts}"
        );
        let got: BTreeSet<(i64, i64)> = rows.into_iter().collect();
        assert_eq!(got, want, "{shape}");
        tx.park_reach(walk).await?;
    }
    // Two walks open at once, parked one after the other: the second park closes the first
    // (one statement), so at most one stays parked.
    let (open, _) = tx.declare_reach(&reach(), 3).await?;
    let (other, _) = tx.declare_reach(&tree(), 100).await?;
    assert_eq!(tx.fetch_reach(&open, 100).await?.len(), 5);
    tx.park_reach(open).await?;
    let (closed, counts) = zn_sql::meter::measure(tx.park_reach(other)).await;
    closed?;
    assert_eq!((counts.statements, counts.round_trips), (1, 1), "{counts}");
    let (last, counts) = zn_sql::meter::measure(tx.declare_reach(&tree(), 100)).await;
    assert_eq!((counts.statements, counts.round_trips), (3, 1), "{counts}");
    tx.close_reach(last?.0).await?;
    // Closed by hand, nothing is parked: the next declare is two statements.
    let (after, counts) = zn_sql::meter::measure(tx.declare_reach(&tree(), 100)).await;
    assert_eq!((counts.statements, counts.round_trips), (2, 1), "{counts}");
    tx.close_reach(after?.0).await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_walk_parked_before_a_savepoints_rollback_is_forgotten_not_closed_again() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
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
            values: vec![Value::Int(2)],
            negated: false,
        },
        order: vec![],
        limit: None,
        offset: None,
    };
    let point = id("zn_run");
    // Rolled back alone, and rolled back with a read sent after it.
    for with_read in [false, true] {
        let tx = t.db().begin(TenantId(1)).await?;
        tx.savepoint_then_select_skip_locked(&point, &lock, RowLock::Update)
            .await?;
        let (walk, _) = tx.declare_reach(&tree(), 100).await?;
        tx.park_reach(walk).await?;
        if with_read {
            let rows = tx.rollback_to_savepoint_then_select(&point, &lock).await?;
            assert_eq!(rows.len(), 1);
        } else {
            tx.rollback_to_savepoint(&point).await?;
        }
        // The rollback closed the parked walk; a close of it now would fail the declare.
        let (next, counts) = zn_sql::meter::measure(tx.declare_reach(&tree(), 100)).await;
        let (walk, rows) = next?;
        assert_eq!(
            (counts.statements, counts.round_trips),
            (2, 1),
            "read {with_read}: {counts}"
        );
        assert_eq!(rows.into_iter().collect::<BTreeSet<_>>(), tree_rows());
        tx.close_reach(walk).await?;
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn the_recursive_form_forced_on_a_tree_or_a_diamond_reaches_the_same_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for (shape, q, want) in [
        ("tree", tree(), tree_rows()),
        ("diamond", diamond(), diamond_rows()),
    ] {
        let mut sets = Vec::new();
        for page in [1_u32, 100] {
            let (levels, _) = read_all(&tx, &q, page).await?;
            let (walk, mut rows) = tx.declare_reach_recursive(&q, page).await?;
            let mut recursive = Vec::new();
            loop {
                let last = rows.len() < page as usize;
                recursive.extend(rows);
                if last {
                    break;
                }
                rows = tx.fetch_reach(&walk, page).await?;
            }
            tx.close_reach(walk).await?;
            let set: BTreeSet<(i64, i64)> = recursive.iter().copied().collect();
            assert_eq!(set.len(), recursive.len(), "{shape}, page {page}: twice");
            assert_eq!(
                set,
                levels.into_iter().collect::<BTreeSet<_>>(),
                "{shape}, page {page}"
            );
            sets.push(set);
        }
        assert!(sets.iter().all(|s| *s == want), "{shape}: {sets:?}");
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_refused_declare_keeps_or_fails_the_transaction_as_it_should() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let (first, _) = tx.declare_reach(&tree(), 100).await?;
    tx.park_reach(first).await?;
    // Another tenant's walk is refused before it is sent and leaves the parked walk parked: the
    // next declare still closes it in its round trip.
    let other = Reach {
        tenant: TenantId(2),
        ..tree()
    };
    assert!(tx.declare_reach(&other, 100).await.is_err());
    let (next, counts) = zn_sql::meter::measure(tx.declare_reach(&tree(), 100)).await;
    assert_eq!((counts.statements, counts.round_trips), (3, 1), "{counts}");
    tx.park_reach(next?.0).await?;
    // It renders (the names are well formed) but the column does not exist, so Postgres refuses
    // the declare sent in the round trip of the parked walk's close.
    let broken = Reach {
        edges: vec![edge(Reach::ROOT, "walk_b", "no_such_column", 1)],
        ..tree()
    };
    assert!(tx.declare_reach(&broken, 100).await.is_err());
    // The transaction is failed: the next walk is refused, and the rollback still ends it.
    assert!(tx.declare_reach(&tree(), 100).await.is_err());
    tx.rollback().await?;
    // The connection is clean again for the next transaction.
    let tx = t.db().begin(TenantId(1)).await?;
    let (walk, rows) = tx.declare_reach(&tree(), 100).await?;
    let got: BTreeSet<(i64, i64)> = rows.into_iter().collect();
    assert_eq!(got, tree_rows());
    tx.close_reach(walk).await?;
    tx.rollback().await?;
    Ok(())
}
