//! A screen's read in one statement ([`Read`]), against Postgres as `zn_app` (row-level security
//! applies): references joined under their scope, nested rows capped, the capped count beside the
//! page, both forms (scoped on a reader, plain in a transaction).
//!
//! Row-level security inside the joins: every joined and nested table's policy reads the tenant
//! setting through an init plan. Were one evaluated before the lateral `set_config`, that table would
//! show no rows and the joins below would come back empty; they come back full, for each tenant.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;

use common::{col, id, setup, table, text};
use zn_sql::db::{Counted, Joined, ReadRows};
use zn_sql::query::{
    CmpOp, Cond, Dir, Exists, Insert, Nested, OrderBy, Read, RefJoin, Select, TenantId, Value,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn asc(alias: &str, column: &str) -> OrderBy {
    OrderBy {
        col: col(alias, column),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

fn eq(alias: &str, column: &str, v: Value) -> Cond {
    Cond::Cmp {
        col: col(alias, column),
        op: CmpOp::Eq,
        value: v,
    }
}

/// Items of `tenant` with their group joined (display `name`) under `scope` (on `t0`).
fn items_with_groups(tenant: i64, scope: &Cond) -> Read {
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table("demo_item", "t0"),
            columns: vec![col("t0", "id"), col("t0", "name")],
            filter: Cond::True,
            order: vec![asc("t0", "id")],
            // Every read is bounded (the answer budget, `ZN-S332`).
            limit: Some(10),
            offset: None,
        },
        refs: vec![RefJoin {
            column: col("t0", "group"),
            from: table("demo_group", "r1"),
            filter: scope.rebase(&id("t0"), &id("r1")),
            display: Some(id("name")),
            inner: false,
        }],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// Groups of `tenant` with their items nested (at most `cap`), each item's group joined back.
fn groups_with_items(tenant: i64, cap: u32) -> Read {
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table("demo_group", "t0"),
            columns: vec![col("t0", "id"), col("t0", "name")],
            filter: Cond::True,
            order: vec![asc("t0", "id")],
            // Every read is bounded (the answer budget, `ZN-S332`).
            limit: Some(10),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![Nested {
            from: table("demo_item", "n1"),
            columns: vec![col("n1", "id"), col("n1", "amount")],
            join: (col("n1", "group"), col("t0", "id")),
            filter: Cond::True,
            refs: vec![RefJoin {
                column: col("n1", "group"),
                from: table("demo_group", "r2"),
                filter: Cond::True,
                display: Some(id("name")),
                inner: true,
            }],
            files: Vec::new(),
            order: vec![asc("n1", "id")],
            cap,
            masks: Vec::new(),
        }],
        count: Some(10),
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// `(id, display)` of every row's first join.
fn joins(found: &ReadRows) -> Vec<(Option<i64>, Option<Value>)> {
    found
        .rows
        .iter()
        .map(|r| (r.refs[0].id, r.refs[0].display.clone()))
        .collect()
}

#[tokio::test]
async fn references_come_back_with_their_display_only_when_readable() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let all = t.db().read(&items_with_groups(1, &Cond::True)).await?;
    assert_eq!(
        joins(&all),
        vec![
            (Some(1), text("red")),
            (Some(2), text("blue")),
            (Some(2), text("blue"))
        ]
    );
    assert_eq!(all.rows[0].columns, vec![Some(Value::Int(1)), text("ada")]);
    assert_eq!(all.count, None);
    // The other tenant sees its own groups through the same joins.
    let other = t.db().read(&items_with_groups(2, &Cond::True)).await?;
    assert_eq!(
        joins(&other),
        vec![(Some(3), text("red")), (Some(4), text("blue"))]
    );
    // A scope on the target hides the records it excludes: no id, no display.
    let red = t
        .db()
        .read(&items_with_groups(
            1,
            &eq("t0", "name", Value::Text("red".into())),
        ))
        .await?;
    assert_eq!(
        joins(&red),
        vec![(Some(1), text("red")), (None, None), (None, None)]
    );
    // An `Exists` inside the target's scope correlates with the joined table: groups with an item
    // named bob (group 2 only).
    let with_bob = Cond::Exists(Box::new(Exists {
        from: table("demo_item", "t1"),
        join: vec![(col("t1", "group"), col("t0", "id"))],
        filter: eq("t1", "name", Value::Text("bob".into())),
    }));
    let bob = t.db().read(&items_with_groups(1, &with_bob)).await?;
    assert_eq!(
        joins(&bob),
        vec![
            (None, None),
            (Some(2), text("blue")),
            (Some(2), text("blue"))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn nested_rows_are_capped_exact_and_counted() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let found = t.db().read(&groups_with_items(1, 1)).await?;
    assert_eq!(
        found.count,
        Some(Counted {
            n: 2,
            capped: false
        })
    );
    let red = &found.rows[0].nested[0];
    assert!(!red.more);
    assert_eq!(
        red.rows[0].columns,
        vec![Some(Value::Int(1)), Some(Value::Decimal("10.5000".into()))]
    );
    assert_eq!(
        red.rows[0].refs,
        vec![Joined {
            id: Some(1),
            display: text("red")
        }]
    );
    // Group blue has two items; the cap of one keeps the first and says there were more.
    let blue = &found.rows[1].nested[0];
    assert!(blue.more);
    assert_eq!(blue.rows.len(), 1);
    assert_eq!(blue.rows[0].columns[0], Some(Value::Int(2)));
    let all = t.db().read(&groups_with_items(1, 5)).await?;
    let ids: Vec<_> = all.rows[1].nested[0]
        .rows
        .iter()
        .map(|r| r.columns[0].clone())
        .collect();
    assert_eq!(ids, vec![Some(Value::Int(2)), Some(Value::Int(3))]);
    assert!(!all.rows[1].nested[0].more);
    // The other tenant: its own groups and items only.
    let other = t.db().read(&groups_with_items(2, 5)).await?;
    let per_group: Vec<usize> = other.rows.iter().map(|r| r.nested[0].rows.len()).collect();
    assert_eq!(per_group, vec![1, 1]);
    Ok(())
}

#[tokio::test]
async fn the_count_stops_at_its_cap_and_survives_an_empty_page() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut q = items_with_groups(1, &Cond::True);
    q.count = Some(2);
    q.root.limit = Some(1);
    let found = t.db().read(&q).await?;
    assert_eq!(found.count, Some(Counted { n: 2, capped: true }));
    assert_eq!(found.rows.len(), 1);
    q.count = Some(3);
    q.root.limit = Some(0);
    let empty = t.db().read(&q).await?;
    assert_eq!(
        empty.count,
        Some(Counted {
            n: 3,
            capped: false
        })
    );
    assert_eq!(empty.rows, vec![]);
    // The count follows the root filter, not the page.
    q.root.filter = eq("t0", "name", Value::Text("nobody".into()));
    q.root.limit = Some(10);
    let none = t.db().read(&q).await?;
    assert_eq!(
        none.count,
        Some(Counted {
            n: 0,
            capped: false
        })
    );
    assert_eq!(none.rows, vec![]);
    // A range read without a limit has no bound: refused before anything is sent.
    q.root.limit = None;
    let (unbounded, sent) = zn_testkit::measure(t.db().read(&q)).await;
    assert_eq!(unbounded.err().map(|e| e.code()), Some("ZN-S332"));
    assert_eq!((sent.statements, sent.round_trips), (0, 0));
    Ok(())
}

#[tokio::test]
async fn a_transaction_reads_its_own_writes_in_one_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&Insert {
        tenant: TenantId(1),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("name"), id("group")],
        computed: Vec::new(),
        rows: vec![vec![text("eve"), Some(Value::Int(1))]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    let mut q = groups_with_items(1, 5);
    q.root.limit = Some(1);
    let found = tx.read(&q).await?;
    tx.rollback().await?;
    assert_eq!(
        found.count,
        Some(Counted {
            n: 2,
            capped: false
        })
    );
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0].nested[0].rows.len(), 2);
    // Another tenant's read in this transaction is refused.
    let tx = t.db().begin(TenantId(1)).await?;
    let refused = tx.read(&groups_with_items(2, 5)).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S323"));
    // The answer budget is checked first, before the tenant, and sends nothing.
    let mut unbounded = groups_with_items(2, 5);
    unbounded.root.limit = None;
    let (refused, sent) = zn_testkit::measure(tx.read(&unbounded)).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S332"));
    assert_eq!((sent.statements, sent.round_trips), (0, 0));
    tx.rollback().await?;
    Ok(())
}

/// Point lookups (rows by id) are prepared once per reader and shape, in the same round trip as
/// their first run; range reads never are; a cached plan whose result type changed is prepared again.
#[tokio::test]
async fn point_lookups_are_prepared_without_an_extra_round_trip() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let db = t.db();
    let mut point = items_with_groups(1, &Cond::True);
    point.root.filter = Cond::And(vec![Cond::True, eq("t0", "id", Value::Int(1))]);
    let (first, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&first?), vec![(Some(1), text("red"))]);
    assert_eq!(
        (sent.statements, sent.prepares, sent.round_trips),
        (1, 1, 1)
    );
    assert_eq!(db.prepared(), 1);
    let (again, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&again?), vec![(Some(1), text("red"))]);
    assert_eq!(
        (sent.statements, sent.prepares, sent.round_trips),
        (1, 0, 1)
    );
    // Another id is the same text (folded, bound): nothing new to prepare.
    point.root.filter = eq("t0", "id", Value::Int(2));
    let (_, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(sent.prepares, 0);
    assert_eq!(db.prepared(), 1);
    // The same prepared text for another tenant reads that tenant's rows, and only those: the
    // tenant is a parameter, and the policies read the setting at each run.
    let mut theirs = point.clone();
    theirs.root.tenant = TenantId(2);
    theirs.root.filter = eq("t0", "id", Value::Int(4));
    let (found, sent) = zn_testkit::measure(db.read(&theirs)).await;
    assert_eq!(joins(&found?), vec![(Some(3), text("red"))]);
    assert_eq!(sent.prepares, 0);
    theirs.root.filter = eq("t0", "id", Value::Int(1));
    assert_eq!(db.read(&theirs).await?.rows, vec![]);
    // An id list is another shape.
    point.root.filter = Cond::In {
        col: col("t0", "id"),
        values: vec![Value::Int(2)],
        negated: false,
    };
    let (_, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(sent.prepares, 1);
    assert_eq!(db.prepared(), 2);
    // A range read is planned per call.
    let (_, sent) = zn_testkit::measure(db.read(&items_with_groups(1, &Cond::True))).await;
    assert_eq!(sent.prepares, 0);
    assert_eq!(db.prepared(), 2);
    // A migration changes a result type under the cached plan: the read is prepared again.
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    owner
        .script("ALTER TABLE demo_group ALTER COLUMN name TYPE varchar(80)")
        .await?;
    let (after, sent) = zn_testkit::measure(db.read(&point)).await;
    assert_eq!(joins(&after?), vec![(Some(2), text("blue"))]);
    assert_eq!(sent.prepares, 1);
    assert_eq!(db.prepared(), 2);
    Ok(())
}

fn wide(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

/// The values the statement of `q` sent for `found`, as the decoder read them: per row sent, the
/// count and page marker (with a count), the root columns, each join's id and display, each nested
/// array, and its rows: `cap + 1` when the list was cut (`more`), else the rows kept. With a count
/// an empty page is still one row sent.
fn decoded(q: &Read, found: &ReadRows) -> u64 {
    let join = |refs: &[RefJoin]| -> u64 {
        refs.iter()
            .map(|r| 1 + u64::from(r.display.is_some()))
            .sum()
    };
    let lead = if q.count.is_some() { 2 } else { 0 };
    let root = lead + wide(q.root.columns.len()) + join(&q.refs) + wide(q.nested.len());
    let mut cells = 0;
    for row in &found.rows {
        cells += root;
        for (n, rows) in q.nested.iter().zip(&row.nested) {
            let read = wide(rows.rows.len()) + u64::from(rows.more);
            cells += read * (wide(n.columns.len()) + join(&n.refs));
        }
    }
    if found.rows.is_empty() && q.count.is_some() {
        cells += root;
    }
    cells
}

/// `Read::cells` against what Postgres sends: a page whose every nested list is cut decodes exactly
/// the bound (each ref here has a display, so two per ref is exact), and an empty counted page
/// stays under it.
#[tokio::test]
async fn the_answer_budget_counts_what_the_statement_sends() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    owner
        .script(r#"INSERT INTO demo_item (tenant_id, name, "group") VALUES (1, 'eve', 1), (1, 'fay', 1)"#)
        .await?;
    // Both groups of tenant 1 have more than one item: each list sends cap + 1 = 2 rows.
    let mut q = groups_with_items(1, 1);
    q.root.limit = Some(2);
    let found = t.db().read(&q).await?;
    assert!(found.rows.iter().all(|r| r.nested[0].more), "{found:?}");
    assert_eq!(q.cells(), 2 * (2 + 2 + (1 + 2 * 4)));
    assert_eq!(decoded(&q, &found), q.cells());
    // An empty page with its count: one row sent, within the bound.
    q.root.limit = Some(0);
    let empty = t.db().read(&q).await?;
    assert_eq!(decoded(&q, &empty), 5);
    assert!(decoded(&q, &empty) <= q.cells());
    Ok(())
}

// ── The page first (decisions 3 "The page first") ──

/// Items of tenant 1 by amount, highest first and NULL first, then id; a page of 2 after `offset`
/// rows, with each item's group joined and the items of the same group nested.
fn items_by_amount(offset: Option<u32>) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("demo_item", "t0"),
            columns: vec![col("t0", "id")],
            filter: Cond::True,
            order: vec![
                OrderBy {
                    col: col("t0", "amount"),
                    dir: Dir::Desc,
                    nulls_first: true,
                },
                asc("t0", "id"),
            ],
            limit: Some(2),
            offset,
        },
        refs: vec![RefJoin {
            column: col("t0", "group"),
            from: table("demo_group", "r1"),
            filter: Cond::True,
            display: Some(id("name")),
            inner: false,
        }],
        files: Vec::new(),
        nested: vec![Nested {
            from: table("demo_item", "n1"),
            columns: vec![col("n1", "id")],
            join: (col("n1", "group"), col("t0", "group")),
            filter: Cond::True,
            refs: vec![],
            files: Vec::new(),
            order: vec![asc("n1", "id")],
            cap: 10,
            masks: Vec::new(),
        }],
        count: None,
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// A read whose page is cut before its joins answers the rows, in the order, a plain select of the
/// root alone answers, with an offset, a descending sort and NULLs first; its joins and nested rows
/// belong to those rows.
#[tokio::test]
async fn a_page_cut_first_is_the_page_of_the_root_alone() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    for offset in [None, Some(1), Some(2), Some(3)] {
        let q = items_by_amount(offset);
        let sql = zn_sql::render::scoped_read(&q)?.sql;
        assert!(
            sql.contains(r#"(SELECT "t0".* FROM"#),
            "the cut form: {sql}"
        );
        let found = t.db().read(&q).await?;
        let ids: Vec<Option<Value>> = found.rows.iter().map(|r| r.columns[0].clone()).collect();
        let root = t.db().select(&q.root).await?;
        assert_eq!(ids, common::firsts(root), "offset {offset:?}");
    }
    // Tenant 1: item 2 (NULL, group 2), item 1 (10.5, group 1), item 3 (3, group 2).
    let page = t.db().read(&items_by_amount(Some(1))).await?;
    let ids: Vec<Option<Value>> = page.rows.iter().map(|r| r.columns[0].clone()).collect();
    assert_eq!(ids, vec![Some(Value::Int(1)), Some(Value::Int(3))]);
    assert_eq!(
        joins(&page),
        vec![(Some(1), text("red")), (Some(2), text("blue"))]
    );
    let nested: Vec<Vec<Option<Value>>> = page
        .rows
        .iter()
        .map(|r| {
            r.nested[0]
                .rows
                .iter()
                .map(|n| n.columns[0].clone())
                .collect()
        })
        .collect();
    assert_eq!(
        nested,
        vec![
            vec![Some(Value::Int(1))],
            vec![Some(Value::Int(2)), Some(Value::Int(3))]
        ]
    );
    Ok(())
}

// ── Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// A continued page read as a chain of parts keeps its joins and nested rows: each part selects
/// only the root columns the statement names (here `group`, which the join and the nested read
/// name, and `amount`, the order's), never `"t0".*`, and every page of a walk by `amount DESC NULLS
/// LAST, id` (nullable, ties) answers the rows, joins and nested rows of the same page by offset.
#[tokio::test]
async fn a_split_page_keeps_its_joins_and_nested_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    owner
        .batch_execute(
            r#"INSERT INTO demo_item (tenant_id, name, amount, "group")
               SELECT 1, 'x' || g, CASE WHEN g % 3 = 0 THEN NULL ELSE g % 4 END, 1 + g % 2
               FROM generate_series(1, 30) AS g"#,
        )
        .await?;
    let order = vec![
        OrderBy {
            col: col("t0", "amount"),
            dir: Dir::Desc,
            nulls_first: false,
        },
        asc("t0", "id"),
    ];
    let read = |offset: Option<u32>, limit: u32, keyset: Option<zn_sql::query::Keyset>| {
        let mut q = items_by_amount(offset);
        q.root.columns = vec![col("t0", "id"), col("t0", "amount")];
        q.root.order.clone_from(&order);
        q.root.limit = Some(limit);
        q.keyset = keyset.map(Box::new);
        q
    };
    let mut chains = 0;
    for limit in 1..=4_u32 {
        let mut at = 0_u32;
        let mut keyset = None;
        loop {
            let q = read(None, limit, keyset.take());
            let sql = zn_sql::render::scoped_read(&q)?.sql;
            if sql.contains("\"zn$b1\"") {
                chains += 1;
                assert!(!sql.contains(r#""t0".*"#), "{sql}");
                assert!(
                    sql.contains(
                        r#"(SELECT "t0"."tenant_id", "t0"."id", "t0"."amount", "t0"."group" FROM"#
                    ),
                    "{sql}"
                );
            }
            let page = t.db().read(&q).await?;
            let want = t.db().read(&read(Some(at), limit, None)).await?;
            let rows = |r: &ReadRows| {
                r.rows
                    .iter()
                    .map(|row| {
                        let nested: Vec<Option<Value>> = row.nested[0]
                            .rows
                            .iter()
                            .map(|n| n.columns[0].clone())
                            .collect();
                        (row.columns.clone(), row.refs[0].id, nested)
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(rows(&page), rows(&want), "page at {at} by {limit}");
            let Some(last) = page.rows.last() else {
                break;
            };
            at += u32::try_from(page.rows.len())?;
            // The cursor's values in the order's terms: `amount`, then `id`.
            let after = [last.columns[1].clone(), last.columns[0].clone()];
            keyset = Some(zn_sql::keyset::split(&order, &after, &[true, false], 2, 9));
        }
        assert_eq!(at, 33, "every row of tenant 1 by {limit}");
    }
    assert!(chains > 20, "{chains}");
    Ok(())
}
