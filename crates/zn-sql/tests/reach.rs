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
//! back. Before the walk is declared its lock takes the roots, every row something hangs from and
//! every row of a tag a link can point at (#741): a row another transaction attaches below the walk
//! afterwards waits and is refused, so what the walk notes is what the delete removes; one attached
//! while the lock waits shows in the lock's count, and the next walk settles (or, grown past the
//! lock cap, is read unlocked); a delete with no edges locks its roots alone.
mod common;

use std::collections::BTreeSet;
use std::error::Error;

use common::id;
use zn_sql::query::{
    Col, Cond, Delete, Reach, ReachEdge, RowLock, Select, TableRef, TenantId, Value,
};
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
        root: id("walk_a"),
        locked: vec![],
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
        // The lock, the declare and the first fetch, sent together.
        assert_eq!(
            (counts.statements, counts.round_trips),
            (3, 1),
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
            // The lock and the declare with the first page, one statement a page after it, and
            // the close.
            assert_eq!(fetches as usize, n / page as usize, "{shape}, page {page}");
            assert_eq!(
                counts.statements,
                3 + fetches + 1,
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
        // The parked walk's close, the lock, the declare and its first page, sent together: the
        // close of a cursor that is not open would fail the declare, so it was open and is closed
        // now.
        assert_eq!(
            (counts.statements, counts.round_trips),
            (4, 1),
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
    assert_eq!((counts.statements, counts.round_trips), (4, 1), "{counts}");
    tx.close_reach(last?.0).await?;
    // Closed by hand, nothing is parked: the next declare is three statements.
    let (after, counts) = zn_sql::meter::measure(tx.declare_reach(&tree(), 100)).await;
    assert_eq!((counts.statements, counts.round_trips), (3, 1), "{counts}");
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
            (3, 1),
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
    assert_eq!((counts.statements, counts.round_trips), (4, 1), "{counts}");
    tx.park_reach(next?.0).await?;
    // It renders (the names are well formed) but the column does not exist, so Postgres refuses
    // the lock sent in the round trip of the parked walk's close.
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

// ── a row attached below the walk by another transaction | delete walk race (#741) ──

/// Four tables with real foreign keys and forced row-level security: `race_b` cascades from
/// `race_a`, `race_c` from `race_b` (two levels below a root), and `race_d` empties its reference to
/// `race_c` (`SET NULL (c_id)`). Root 1 holds child 10, grandchild 100 and its reference 1000; root
/// 2 holds child 20, grandchild 200 and its reference 2000.
const RACE: &str = r"
CREATE TABLE race_a (tenant_id bigint NOT NULL, id bigint NOT NULL, PRIMARY KEY (tenant_id, id));
CREATE TABLE race_b (tenant_id bigint NOT NULL, id bigint NOT NULL, a_id bigint NOT NULL,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, a_id) REFERENCES race_a (tenant_id, id) ON DELETE CASCADE);
CREATE TABLE race_c (tenant_id bigint NOT NULL, id bigint NOT NULL, b_id bigint NOT NULL,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, b_id) REFERENCES race_b (tenant_id, id) ON DELETE CASCADE);
CREATE TABLE race_d (tenant_id bigint NOT NULL, id bigint NOT NULL, c_id bigint,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, c_id) REFERENCES race_c (tenant_id, id) ON DELETE SET NULL (c_id));
CREATE INDEX ON race_b (tenant_id, a_id);
CREATE INDEX ON race_c (tenant_id, b_id);
CREATE INDEX ON race_d (tenant_id, c_id);
ALTER TABLE race_a ENABLE ROW LEVEL SECURITY; ALTER TABLE race_a FORCE ROW LEVEL SECURITY;
ALTER TABLE race_b ENABLE ROW LEVEL SECURITY; ALTER TABLE race_b FORCE ROW LEVEL SECURITY;
ALTER TABLE race_c ENABLE ROW LEVEL SECURITY; ALTER TABLE race_c FORCE ROW LEVEL SECURITY;
ALTER TABLE race_d ENABLE ROW LEVEL SECURITY; ALTER TABLE race_d FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON race_a USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON race_b USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON race_c USING ({policy}) WITH CHECK ({policy});
CREATE POLICY tenant ON race_d USING ({policy}) WITH CHECK ({policy});
INSERT INTO race_a VALUES (1, 1), (1, 2);
INSERT INTO race_b VALUES (1, 10, 1), (1, 20, 2);
INSERT INTO race_c VALUES (1, 100, 10), (1, 200, 20);
INSERT INTO race_d VALUES (1, 1000, 100), (1, 2000, 200);
";

/// The delete of `race_a` row 1: `race_a` is tag 0, `race_b` 1, `race_c` 2 and the emptied `race_d`
/// references 3.
fn race() -> Reach {
    Reach {
        tenant: TenantId(1),
        roots: vec![1],
        edges: vec![
            edge(Reach::ROOT, "race_b", "a_id", 1),
            edge(1, "race_c", "b_id", 2),
            edge(2, "race_d", "c_id", 3),
        ],
        root: id("race_a"),
        locked: vec![],
    }
}

/// `SELECT id FROM <table> WHERE <filter>` of tenant 1, as `zn_app`.
fn ids_of(table: &str, filter: Cond) -> Select {
    Select {
        tenant: TenantId(1),
        from: TableRef {
            table: id(table),
            alias: id("r"),
        },
        columns: vec![Col {
            alias: id("r"),
            column: id("id"),
        }],
        filter,
        order: vec![],
        limit: None,
        offset: None,
    }
}

/// Every `(tag, id)` of tenant 1 a delete of root 1 can remove or empty, as committed now: the rows
/// of `race_a`, `race_b` and `race_c` under their tags and the `race_d` rows whose reference is set.
async fn present(db: &zn_sql::Db) -> Result<BTreeSet<(i64, i64)>> {
    let tx = db.begin(TenantId(1)).await?;
    let set = Cond::IsNull {
        col: Col {
            alias: id("r"),
            column: id("c_id"),
        },
        negated: true,
    };
    let mut out = BTreeSet::new();
    for (tag, table, filter) in [
        (0, "race_a", Cond::True),
        (1, "race_b", Cond::True),
        (2, "race_c", Cond::True),
        (3, "race_d", set),
    ] {
        for row in tx.select(&ids_of(table, filter)).await? {
            if let [Some(Value::Int(n))] = row.as_slice() {
                out.insert((tag, *n));
            }
        }
    }
    tx.rollback().await?;
    Ok(out)
}

/// How another transaction attaches a row below the walk while the delete of root 1 is open: a
/// new grandchild of child 10 (with a reference to that grandchild), root 2's grandchild 200 moved
/// under child 10, or a new child of root 1 itself (with a grandchild).
const ATTACH: [(&str, &str); 3] = [
    (
        "a new grandchild",
        "INSERT INTO race_c VALUES (1, 101, 10); INSERT INTO race_d VALUES (1, 1010, 101)",
    ),
    (
        "a moved grandchild",
        "UPDATE race_c SET b_id = 10 WHERE tenant_id = 1 AND id = 200",
    ),
    (
        "a new child of the root",
        "INSERT INTO race_b VALUES (1, 11, 1); INSERT INTO race_c VALUES (1, 110, 11)",
    ),
];

/// T1 walks the delete of root 1 in pages of `page` (no lock of its own first: the walk's lock
/// takes the root) and notes every row; T2 (the owner's own
/// session, committing at once) attaches a row below the reached child 10 once the walk is read
/// (`after_page`: after the first page only, the rest read after T2); T1 then deletes the root and
/// commits. What the walk noted must be exactly what the database removed or emptied: a row the
/// cascade takes that the walk never noted keeps a stale stored compute and loses its change note.
/// T2 either commits before T1 deletes (and the walk must have seen its row) or is refused (its
/// key lock waits behind T1's lock past its `lock_timeout`); either way nothing goes unnoted.
async fn attach_during_the_walk(t: &TestDb, attach: &str, page: u32, after_page: bool) -> Result {
    let tx = t.db().begin(TenantId(1)).await?;
    let (walk, mut rows) = tx.declare_reach(&race(), page).await?;
    let mut noted: BTreeSet<(i64, i64)> = BTreeSet::new();
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let mut attached = None;
    loop {
        let last = rows.len() < page as usize;
        noted.extend(rows);
        if after_page && attached.is_none() {
            attached = Some(
                owner
                    .script(&format!("SET lock_timeout = '200ms'; {attach}"))
                    .await,
            );
        }
        if last {
            break;
        }
        rows = tx.fetch_reach(&walk, page).await?;
    }
    tx.close_reach(walk).await?;
    if attached.is_none() {
        attached = Some(
            owner
                .script(&format!("SET lock_timeout = '200ms'; {attach}"))
                .await,
        );
    }
    let before = present(t.db()).await?;
    let deleted = tx
        .delete(&Delete {
            tenant: TenantId(1),
            from: TableRef {
                table: id("race_a"),
                alias: id("r"),
            },
            ids: vec![1],
            filter: Cond::True,
        })
        .await?;
    assert_eq!(deleted, 1);
    tx.commit().await?;
    let after = present(t.db()).await?;
    let removed: BTreeSet<(i64, i64)> = before.difference(&after).copied().collect();
    let refused = attached
        .ok_or("never attached")?
        .err()
        .and_then(|e| e.sqlstate().map(str::to_owned));
    assert_eq!(
        noted, removed,
        "page {page}, attached after the first page {after_page}, T2 refused with {refused:?}: \
         the walk noted {noted:?}, the database removed or emptied {removed:?}"
    );
    // The lock went with the declare, so T2's key check waited for T1 and gave up.
    assert_eq!(refused.as_deref(), Some("55P03"), "page {page}");
    Ok(())
}

#[tokio::test]
async fn a_row_another_transaction_attaches_below_the_walk_is_noted_or_refused() -> Result {
    for (shape, attach) in ATTACH {
        for (page, after_page) in [(100, false), (1, false), (1, true)] {
            let t =
                TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
            attach_during_the_walk(&t, attach, page, after_page)
                .await
                .map_err(|e| format!("{shape}: {e}"))?;
        }
    }
    Ok(())
}

/// Waits until a session of `t`'s database other than `watcher`'s waits for a lock while running a
/// walk's lock statement: polls `pg_stat_activity`, one round trip a poll, at most 100,000 polls.
async fn lock_waits(watcher: &tokio_postgres::Client) -> Result {
    for _ in 0..100_000 {
        let waiting: bool = watcher
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND pid <> pg_backend_pid() AND wait_event_type = 'Lock' \
                 AND query LIKE 'WITH \"zn$w\"%')",
                &[],
            )
            .await?
            .get(0);
        if waiting {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err("the walk's lock never waited".into())
}

#[tokio::test]
async fn a_row_attached_while_the_lock_waits_shows_in_the_count_and_the_next_walk_settles() -> Result
{
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    // T2 attaches a grandchild below child 10 (with a reference to it) and holds its key lock on
    // child 10 open.
    let (t2, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let t2_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    t2.batch_execute(
        "BEGIN; INSERT INTO race_c VALUES (1, 101, 10); INSERT INTO race_d VALUES (1, 1010, 101)",
    )
    .await?;
    let (watcher, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let watcher_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    // T1's lock reads the walk before T2 commits and waits on child 10; T2 commits while it waits,
    // so the declare after it (a new snapshot) reads the grandchild the lock never counted.
    let tx = t.db().begin(TenantId(1)).await?;
    let q = race();
    let (walked, committed) = tokio::join!(tx.declare_reach(&q, 100), async {
        lock_waits(&watcher).await?;
        t2.batch_execute("COMMIT").await?;
        Ok::<(), Box<dyn Error>>(())
    });
    committed?;
    let (walk, rows) = walked?;
    let first: BTreeSet<(i64, i64)> = rows.iter().copied().collect();
    assert_eq!(
        first,
        BTreeSet::from([(0, 1), (1, 10), (2, 100), (2, 101), (3, 1000), (3, 1010)])
    );
    // The lock counted the root, child 10 and grandchild 100 (it leaves the references below
    // unlocked); the walk after it counts grandchild 101 too.
    assert_eq!(
        walk.reached().map(|r| r.rows),
        Some(3),
        "the lock counted the walk before T2 committed"
    );
    assert_eq!(walk.counted(&rows).rows, 4);
    tx.park_reach(walk).await?;
    // Walked again, the lock reads what the walk reads: settled, and every row is locked now.
    let (again, rows) = tx.declare_reach(&race(), 100).await?;
    assert_eq!(again.reached(), Some(again.counted(&rows)));
    assert_eq!(rows.into_iter().collect::<BTreeSet<_>>(), first);
    tx.close_reach(again).await?;
    tx.rollback().await?;
    drop(t2);
    drop(watcher);
    t2_conn.await?;
    watcher_conn.await?;
    Ok(())
}

#[tokio::test]
async fn a_row_moved_away_while_another_attaches_keeps_the_count_but_not_the_mark() -> Result {
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    // T2 attaches child 11 (with grandchild 110) to root 1, holding its key lock on root 1 open,
    // and moves child 10 (with grandchild 100) to root 2: one row of each locked tag away, one in.
    let (t2, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let t2_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    t2.batch_execute(
        "BEGIN; INSERT INTO race_b VALUES (1, 11, 1); INSERT INTO race_c VALUES (1, 110, 11); \
         UPDATE race_b SET a_id = 2 WHERE tenant_id = 1 AND id = 10",
    )
    .await?;
    let (watcher, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let watcher_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    // T1's lock reads root 1, child 10 and grandchild 100, then waits on root 1; T2 commits, and
    // the walk after the lock reads root 1, child 11 and grandchild 110: three rows each, so only
    // the mark tells the walks apart, and child 11, which the lock never took, is walked again.
    let tx = t.db().begin(TenantId(1)).await?;
    let q = race();
    let (walked, committed) = tokio::join!(tx.declare_reach(&q, 100), async {
        lock_waits(&watcher).await?;
        t2.batch_execute("COMMIT").await?;
        Ok::<(), Box<dyn Error>>(())
    });
    committed?;
    let (walk, rows) = walked?;
    let first: BTreeSet<(i64, i64)> = rows.iter().copied().collect();
    assert_eq!(first, BTreeSet::from([(0, 1), (1, 11), (2, 110)]));
    assert_eq!(
        walk.reached().map(|r| r.rows),
        Some(walk.counted(&rows).rows)
    );
    assert!(!walk.settled(walk.counted(&rows)), "the mark differs");
    tx.park_reach(walk).await?;
    let (again, rows) = tx.declare_reach(&race(), 100).await?;
    assert_eq!(again.reached(), Some(again.counted(&rows)));
    assert_eq!(rows.into_iter().collect::<BTreeSet<_>>(), first);
    tx.close_reach(again).await?;
    tx.rollback().await?;
    drop(t2);
    drop(watcher);
    t2_conn.await?;
    watcher_conn.await?;
    Ok(())
}

// ── like for like, and the lock cap | rows attached during a walk (#741) ──

#[tokio::test]
async fn a_calm_walk_tallies_what_its_lock_tallied_in_every_form_and_page() -> Result {
    // The lock's walk is the declare's restricted to the locked tags, and the cursor counts only
    // those tags: the same rows on both sides, so a walk nothing changes under settles at once,
    // in either form, read in one page or row by row (and the server's hash is the mark's).
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    for (shape, q, want) in shapes() {
        let locked: BTreeSet<i64> = q
            .edges
            .iter()
            .map(|e| e.from)
            .chain([Reach::ROOT])
            .collect();
        for recursive in [false, true] {
            for page in [100, 1] {
                let (walk, mut rows) = if recursive {
                    tx.declare_reach_recursive(&q, page).await?
                } else {
                    tx.declare_reach(&q, page).await?
                };
                let mut read = zn_sql::render::Tally::default();
                let mut all = BTreeSet::new();
                loop {
                    let last = rows.len() < page as usize;
                    read += walk.counted(&rows);
                    all.extend(rows);
                    if last {
                        break;
                    }
                    rows = tx.fetch_reach(&walk, page).await?;
                }
                let what = format!("{shape}, recursive {recursive}, page {page}");
                assert_eq!(all, want, "{what}");
                let mut mine = zn_sql::render::Tally::default();
                for (tag, id) in want.iter().filter(|(tag, _)| locked.contains(tag)) {
                    mine += zn_sql::render::Tally::of(*tag, *id);
                }
                assert_eq!(walk.reached(), Some(mine), "{what}");
                assert!(walk.settled(read), "{what}");
                tx.close_reach(walk).await?;
            }
        }
    }
    tx.rollback().await?;
    Ok(())
}

/// Whether `client` (the owner, outside the walk's transaction) can lock `race_a` row 1 and
/// `race_b` row 10 at once: `Ok(true)` when it can, `Ok(false)` when another transaction holds one.
async fn free(client: &tokio_postgres::Client) -> Result<bool> {
    let took = client
        .batch_execute(
            "BEGIN; SELECT 1 FROM race_a WHERE tenant_id = 1 AND id = 1 FOR UPDATE NOWAIT; \
             SELECT 1 FROM race_b WHERE tenant_id = 1 AND id = 10 FOR UPDATE NOWAIT",
        )
        .await;
    client.batch_execute("ROLLBACK").await?;
    match took {
        Ok(()) => Ok(true),
        Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) => {
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

#[tokio::test]
async fn the_lock_takes_its_rows_up_to_the_cap_and_none_past_it() -> Result {
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let owner_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    let everything = BTreeSet::from([(0, 1), (1, 10), (2, 100), (3, 1000)]);
    // The lock's tags hold three rows: root 1, child 10 and grandchild 100.
    for (cap, locks) in [
        (3, true),
        (zn_sql::db::LOCK_CAP, true),
        (2, false),
        (1, false),
    ] {
        let mut config = zn_sql::DbConfig::requests(t.app_url());
        config.lock_cap = cap;
        let db = zn_sql::Db::connect(&config).await?;
        let tx = db.begin(TenantId(1)).await?;
        let (walk, rows) = tx.declare_reach(&race(), 100).await?;
        assert_eq!(
            rows.iter().copied().collect::<BTreeSet<_>>(),
            everything,
            "cap {cap}: the walk reads every row either way"
        );
        assert_eq!(walk.reached().is_some(), locks, "cap {cap}");
        assert_eq!(free(&owner).await?, !locks, "cap {cap}");
        if locks {
            assert_eq!(walk.reached().map(|r| r.rows), Some(3), "cap {cap}");
        } else {
            // Nothing locked, nothing to compare: any walk is settled.
            assert!(walk.settled(zn_sql::render::Tally::default()), "cap {cap}");
        }
        tx.close_reach(walk).await?;
        tx.rollback().await?;
    }
    drop(owner);
    owner_conn.await?;
    Ok(())
}

#[tokio::test]
async fn past_the_cap_a_row_attached_after_the_walk_goes_unnoted_the_gap_left_for_big_deletes()
-> Result {
    // Past the cap the walk is today's, unlocked (docs/decisions.md 2.2 "Rows attached during a
    // walk": closing it is handed to deletes too big for one request): a grandchild attached below
    // child 10 after the walk is not refused, and the cascade removes it unnoted.
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    let mut config = zn_sql::DbConfig::requests(t.app_url());
    config.lock_cap = 2;
    let db = zn_sql::Db::connect(&config).await?;
    let tx = db.begin(TenantId(1)).await?;
    let (walk, rows) = tx.declare_reach(&race(), 100).await?;
    let noted: BTreeSet<(i64, i64)> = rows.into_iter().collect();
    assert_eq!(walk.reached(), None);
    tx.close_reach(walk).await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    owner
        .script("SET lock_timeout = '200ms'; INSERT INTO race_c VALUES (1, 101, 10)")
        .await?;
    let before = present(t.db()).await?;
    tx.delete(&Delete {
        tenant: TenantId(1),
        from: TableRef {
            table: id("race_a"),
            alias: id("r"),
        },
        ids: vec![1],
        filter: Cond::True,
    })
    .await?;
    tx.commit().await?;
    let after = present(t.db()).await?;
    let removed: BTreeSet<(i64, i64)> = before.difference(&after).copied().collect();
    assert_eq!(
        removed.difference(&noted).copied().collect::<Vec<_>>(),
        [(2, 101)]
    );
    Ok(())
}

/// Whether `client` (the owner) can lock row `id` of `table` (tenant 1) at once.
async fn row_free(client: &tokio_postgres::Client, table: &str, id: i64) -> Result<bool> {
    let took = client
        .batch_execute(&format!(
            "BEGIN; SELECT 1 FROM {table} WHERE tenant_id = 1 AND id = {id} FOR UPDATE NOWAIT"
        ))
        .await;
    client.batch_execute("ROLLBACK").await?;
    match took {
        Ok(()) => Ok(true),
        Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) => {
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

#[tokio::test]
async fn a_tag_a_link_targets_is_locked_and_counted_and_roots_alone_lock_with_no_edges() -> Result {
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let owner_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    // Without the emptied references, grandchild 100 is a leaf of the walk: left unlocked, unless a
    // link targets its tag.
    for (locked, held) in [(vec![], false), (vec![2], true)] {
        let tx = t.db().begin(TenantId(1)).await?;
        let q = Reach {
            locked: locked.clone(),
            edges: race().edges.into_iter().take(2).collect(),
            ..race()
        };
        let (walk, rows) = tx.declare_reach(&q, 100).await?;
        assert_eq!(
            walk.reached().map(|r| r.rows),
            Some(if held { 3 } else { 2 }),
            "locked {locked:?}"
        );
        assert!(walk.settled(walk.counted(&rows)), "locked {locked:?}");
        assert_eq!(row_free(&owner, "race_c", 100).await?, !held, "{locked:?}");
        assert!(!row_free(&owner, "race_b", 10).await?);
        tx.close_reach(walk).await?;
        tx.rollback().await?;
    }
    // No edges: the roots alone, one statement in one round trip.
    let tx = t.db().begin(TenantId(1)).await?;
    let alone = Reach {
        edges: vec![],
        ..race()
    };
    let (locked, counts) = zn_sql::meter::measure(tx.lock_reach(&alone)).await;
    locked?;
    assert_eq!((counts.statements, counts.round_trips), (1, 1), "{counts}");
    assert!(!row_free(&owner, "race_a", 1).await?);
    assert!(row_free(&owner, "race_a", 2).await?);
    tx.rollback().await?;
    // Past the cap, nothing.
    let mut config = zn_sql::DbConfig::requests(t.app_url());
    config.lock_cap = 1;
    let db = zn_sql::Db::connect(&config).await?;
    let tx = db.begin(TenantId(1)).await?;
    tx.lock_reach(&Reach {
        roots: vec![1, 2],
        ..alone
    })
    .await?;
    assert!(row_free(&owner, "race_a", 1).await?);
    tx.rollback().await?;
    drop(owner);
    owner_conn.await?;
    Ok(())
}

#[tokio::test]
async fn a_redo_grown_past_the_cap_by_the_rows_attached_meanwhile_is_read_unlocked() -> Result {
    // The lock's tags hold three rows (root 1, child 10, grandchild 100) at a cap of three: the
    // first walk is locked and checked. A grandchild attached while its lock waits makes the walk
    // after it four rows: the redo's lock is past the cap, takes nothing and compares nothing, and
    // the walk settles unchecked (docs/decisions.md 2.2 "Rows attached during a walk", the gap
    // handed to deletes too big for one request).
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    let (t2, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let t2_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    t2.batch_execute("BEGIN; INSERT INTO race_c VALUES (1, 101, 10)")
        .await?;
    let (watcher, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let watcher_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut config = zn_sql::DbConfig::requests(t.app_url());
    config.lock_cap = 3;
    let db = zn_sql::Db::connect(&config).await?;
    let tx = db.begin(TenantId(1)).await?;
    let q = race();
    let (walked, committed) = tokio::join!(tx.declare_reach(&q, 100), async {
        lock_waits(&watcher).await?;
        t2.batch_execute("COMMIT").await?;
        Ok::<(), Box<dyn Error>>(())
    });
    committed?;
    let (walk, rows) = walked?;
    assert_eq!(walk.reached().map(|r| r.rows), Some(3));
    assert!(
        !walk.settled(walk.counted(&rows)),
        "the first walk met the attach"
    );
    tx.park_reach(walk).await?;
    let (again, rows) = tx.declare_reach(&race(), 100).await?;
    assert_eq!(again.reached(), None, "four rows to lock, past the cap");
    assert!(again.settled(again.counted(&rows)));
    assert!(rows.contains(&(2, 101)));
    tx.close_reach(again).await?;
    tx.rollback().await?;
    drop(t2);
    drop(watcher);
    t2_conn.await?;
    watcher_conn.await?;
    Ok(())
}

/// The rows a caller judges (here the emptied references) are locked beside the walk's own while both
/// fit the cap; more of them than the cap leave the walk's own locks as they are, the root's too, so a
/// row attached below it still waits.
#[tokio::test]
async fn judged_rows_past_the_cap_leave_the_walks_own_locks() -> Result {
    let t = TestDb::new("sql", &RACE.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    let owner_conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    // Six references to grandchild 100, beside the three rows the lock always takes.
    owner
        .batch_execute("INSERT INTO race_d SELECT 1, n, 100 FROM generate_series(1001, 1005) n")
        .await?;
    for (cap, own, judged) in [
        (9, true, true),
        (8, true, false),
        (3, true, false),
        (2, false, false),
    ] {
        let mut config = zn_sql::DbConfig::requests(t.app_url());
        config.lock_cap = cap;
        let db = zn_sql::Db::connect(&config).await?;
        let tx = db.begin(TenantId(1)).await?;
        let (walked, counts) =
            zn_sql::meter::measure(tx.declare_reach_judged(&race(), &[3], 100)).await;
        let (walk, rows) = walked?;
        assert_eq!(
            rows.len(),
            9,
            "cap {cap}: the walk reads every row either way"
        );
        assert_eq!((counts.statements, counts.round_trips), (3, 1), "{counts}");
        let counted = match (own, judged) {
            (true, true) => Some(9),
            (true, false) => Some(3),
            _ => None,
        };
        assert_eq!(walk.reached().map(|r| r.rows), counted, "cap {cap}");
        assert!(walk.settled(walk.counted(&rows)), "cap {cap}");
        for (table, id, held) in [
            ("race_a", 1, own),
            ("race_b", 10, own),
            ("race_c", 100, own),
            ("race_d", 1000, judged),
            ("race_d", 1005, judged),
            ("race_d", 2000, false),
        ] {
            assert_eq!(
                row_free(&owner, table, id).await?,
                !held,
                "cap {cap}: {table} {id}"
            );
        }
        // A row attached below the root waits for the delete, or is refused, while the root is held.
        let attached = owner
            .batch_execute(
                "BEGIN; SET LOCAL lock_timeout = '200ms'; INSERT INTO race_b VALUES (1, 11, 1)",
            )
            .await;
        owner.batch_execute("ROLLBACK").await?;
        assert_eq!(attached.is_err(), own, "cap {cap}");
        tx.close_reach(walk).await?;
        tx.rollback().await?;
    }
    drop(owner);
    owner_conn.await?;
    Ok(())
}
