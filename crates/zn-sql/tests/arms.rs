//! A list read as one ordered branch per arm (docs/decisions.md section 5 "Indexes for declared
//! paths", *One branch per rule*), against Postgres 18 as `zn_app`: the arms of `seller = 1 OR
//! state = 'draft'` (two sole record rules) on a table shaped like an order, with the order's index
//! and each rule's list index.
//!
//! 1. Walked page by page with sizes 1 to 7 and keyset split budgets 1, 3 and 9, over rows with
//!    ties, nulls and rows both arms hold, two and three arms return exactly the rows of the plain
//!    filter in its order, each once; the capped count is the plain filter's.
//! 2. The plan: each arm is one index scan of its own list index, reading at most the page, with no
//!    row removed by a filter, a first page and a page deep after a cursor alike; with both arms
//!    only among the oldest rows (#652's shape), still each on its own list index with no row
//!    removed, where the plain `or` removes the newer rows.
mod common;

use std::error::Error;

use common::{col, table};
use zn_sql::query::{CmpOp, Cond, Dir, Keyset, Names, OrderBy, Read, Select, TenantId, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// `ordered DESC NULLS LAST, number, id`, the order's index and both rules' list indexes, with
/// `{rows}` rows in tenant 1 (and a fifth as many in tenant 2): `ordered` rises with `g` in ties of
/// three and is null on every 23rd row, `number` repeats every seven rows, seller 1 holds every
/// third of the oldest `{old}` rows and `draft` every fifth of them, so every fifteenth is in both
/// arms and both arms are among the last rows of the order.
const ROWS: &str = r"
CREATE TABLE ar_order (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  seller bigint,
  state text NOT NULL,
  ordered bigint,
  number text NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE ar_order ENABLE ROW LEVEL SECURITY;
ALTER TABLE ar_order FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON ar_order USING ({policy}) WITH CHECK ({policy});
CREATE INDEX ar_order__ordered__0desc__number__px
  ON ar_order (tenant_id, ordered DESC NULLS LAST, number, id);
CREATE INDEX ar_order__seller__ordered__0desc__number__px
  ON ar_order (tenant_id, seller, ordered DESC NULLS LAST, number, id);
CREATE INDEX ar_order__state__ordered__0desc__number__px
  ON ar_order (tenant_id, state, ordered DESC NULLS LAST, number, id);
INSERT INTO ar_order (tenant_id, seller, state, ordered, number)
  SELECT 1 + (g % 6 = 0)::int,
    CASE WHEN g <= {old} AND g % 3 = 0 THEN 1 WHEN g <= {old} AND g % 4 = 0 THEN 2 ELSE 3 + g % 40 END,
    CASE WHEN g <= {old} AND g % 5 = 0 THEN 'draft' ELSE 'confirmed' END,
    CASE WHEN g % 23 = 0 THEN NULL ELSE g / 3 END,
    'N' || (g % 7)
  FROM generate_series(1, {rows}) g;
ANALYZE ar_order;
";

async fn fixture(rows: u32, old: u32) -> Result<TestDb> {
    let schema = ROWS
        .replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
        .replace("{rows}", &rows.to_string())
        .replace("{old}", &old.to_string());
    Ok(TestDb::new("sql", &format!("{}{schema}", common::setup())).await?)
}

fn order() -> Vec<OrderBy> {
    let term = |name: &str, dir: Dir| OrderBy {
        col: col("o", name),
        dir,
        nulls_first: false,
    };
    vec![
        term("ordered", Dir::Desc),
        term("number", Dir::Asc),
        term("id", Dir::Asc),
    ]
}

/// Whether each term of [`order`] may hold nulls.
const NULLABLE: [bool; 3] = [true, false, false];

fn eq(column: &str, value: Value) -> Cond {
    Cond::Cmp {
        col: col("o", column),
        op: CmpOp::Eq,
        value,
    }
}

fn seller(n: i64) -> Cond {
    eq("seller", Value::Int(n))
}

fn draft() -> Cond {
    eq("state", Value::Text("draft".into()))
}

/// A page of tenant 1 under the `OR` of `arms`, read as those arms, after `keyset`: `(ordered,
/// number, id)`, `limit` rows.
fn page(arms: &[Cond], keyset: Option<Keyset>, limit: u32, count: Option<u32>) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("ar_order", "o"),
            columns: vec![col("o", "ordered"), col("o", "number"), col("o", "id")],
            filter: Cond::Or(arms.to_vec()),
            order: order(),
            limit: Some(limit),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count,
        names: Names::default(),
        keyset: keyset.map(Box::new),
        arms: arms.to_vec(),
        masks: Vec::new(),
    }
}

/// `read` without its arms: the plain filter.
fn plain(mut read: Read) -> Read {
    read.arms = Vec::new();
    read
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Int(n)) => Some(*n),
        _ => None,
    }
}

#[tokio::test]
async fn every_walk_of_the_arms_is_the_plain_filter_once() -> Result {
    let t = fixture(840, 600).await?;
    let db = t.db();
    let two = [seller(1), draft()];
    // Three arms, one of them (seller 2) disjoint from the others, one (draft) overlapping both.
    let three = [seller(1), seller(2), draft()];
    let mut pages = 0_u32;
    for arms in [&two[..], &three[..]] {
        let whole = db.read(&plain(page(arms, None, 1000, None))).await?;
        let want: Vec<i64> = whole
            .rows
            .iter()
            .filter_map(|r| int(r.columns[2].as_ref()))
            .collect();
        // Both arms hold every fifteenth old row; the plain filter has each once.
        assert!(want.len() > 100, "{}", want.len());
        let mut unique = want.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), want.len());
        // One page holding every row is the same rows, in the same order.
        let all = db.read(&page(arms, None, 1000, None)).await?;
        assert_eq!(all.rows, whole.rows);
        for size in 1..=7_u32 {
            for budget in [1, 3, 9] {
                let mut found = Vec::new();
                let mut keyset = None;
                loop {
                    let rows = db.read(&page(arms, keyset.take(), size, None)).await?.rows;
                    pages += 1;
                    found.extend(rows.iter().filter_map(|r| int(r.columns[2].as_ref())));
                    let Some(last) = rows.last() else {
                        break;
                    };
                    if rows.len() < usize::try_from(size)? {
                        break;
                    }
                    let after: Vec<Option<Value>> = last.columns.clone();
                    keyset = Some(zn_sql::keyset::split(
                        &order(),
                        &after,
                        &NULLABLE,
                        3,
                        budget,
                    ));
                }
                assert_eq!(found, want, "{} arms by {size} at {budget}", arms.len());
            }
        }
    }
    assert!(pages > 1_000, "{pages}");
    Ok(())
}

#[tokio::test]
async fn the_count_beside_arms_counts_each_row_once() -> Result {
    let t = fixture(840, 600).await?;
    let db = t.db();
    let arms = [seller(1), draft()];
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let exact: i64 = owner
        .query_one(
            "SELECT count(*) FROM ar_order WHERE tenant_id = 1 AND (seller = 1 OR state = 'draft')",
            &[],
        )
        .await?
        .try_get(0)?;
    let both: i64 = owner
        .query_one(
            "SELECT count(*) FROM ar_order WHERE tenant_id = 1 AND seller = 1 AND state = 'draft'",
            &[],
        )
        .await?
        .try_get(0)?;
    assert!(both > 10, "rows both arms hold: {both}");
    // Under the cap: the exact count, not the sum of the arms.
    let counted = db.read(&page(&arms, None, 5, Some(1000))).await?;
    let Some(c) = counted.count else {
        return Err("no count".into());
    };
    assert_eq!((c.n, c.capped), (exact, false));
    assert_eq!(counted.rows.len(), 5);
    // At the cap: capped, as the plain filter is.
    let cap = u32::try_from(exact - 1)?;
    let capped = db.read(&page(&arms, None, 5, Some(cap))).await?.count;
    let plain_capped = db
        .read(&plain(page(&arms, None, 5, Some(cap))))
        .await?
        .count;
    assert_eq!(capped, plain_capped);
    assert_eq!(capped.map(|c| c.capped), Some(true));
    // After a cursor: the rows from it on, once each.
    let first = db.read(&page(&arms, None, 40, None)).await?.rows;
    let Some(last) = first.last() else {
        return Err("no rows".into());
    };
    let k = zn_sql::keyset::split(&order(), &last.columns, &NULLABLE, 3, 9);
    let after = db
        .read(&page(&arms, Some(k.clone()), 5, Some(1000)))
        .await?;
    let plain_after = db.read(&plain(page(&arms, Some(k), 5, Some(1000)))).await?;
    assert_eq!(after.count, plain_after.count);
    assert_eq!(after.count.map(|c| c.n), Some(exact - 40));
    assert_eq!(after.rows, plain_after.rows);
    Ok(())
}

/// The executed plan of `read`, scoped, as one text.
async fn plan_of(t: &TestDb, read: &Read) -> Result<String> {
    let st = zn_sql::render::scoped_read(read)?;
    Ok(common::executed_plan(t.app_url(), None, &st)
        .await?
        .join("\n"))
}

/// The actual rows of each index scan in `plan` (0 for one never executed), with the index it
/// reads.
fn scans(plan: &str) -> Vec<(String, f64)> {
    plan.lines()
        .filter(|l| l.contains("Index Scan") || l.contains("Index Only Scan"))
        .map(|l| {
            let index = l
                .split(" using ")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .unwrap_or("")
                .to_owned();
            if l.contains("never executed") {
                return (index, 0.0);
            }
            let rows = l
                .split("rows=")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .and_then(|r| r.parse::<f64>().ok())
                .unwrap_or(f64::MAX);
            (index, rows)
        })
        .collect()
}

#[tokio::test]
async fn each_arm_reads_its_own_list_index_in_the_order() -> Result {
    // 60,000 rows in tenant 1, 10,000 to 12,000 in each arm spread over the whole table, so a
    // branch that read its arm whole (a bitmap of it, then a sort) would read hundreds of pages.
    let t = fixture(72_000, 72_000).await?;
    let arms = [seller(1), draft()];
    let first = page(&arms, None, 50, None);
    // `parts` scans an arm: one, or one per branch of a keyset read as a chain.
    let served = |plan: &str, parts: usize| {
        let scans = scans(plan);
        assert_eq!(scans.len(), 2 * parts, "{parts} scans an arm:\n{plan}");
        assert!(
            scans
                .iter()
                .any(|(i, _)| i == "ar_order__seller__ordered__0desc__number__px")
                && scans
                    .iter()
                    .any(|(i, _)| i == "ar_order__state__ordered__0desc__number__px"),
            "each arm on its own list index:\n{plan}"
        );
        assert!(
            scans.iter().all(|(_, rows)| *rows <= 50.0),
            "no scan reads past the page:\n{plan}"
        );
        assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
        assert!(!plan.contains("Seq Scan"), "{plan}");
        assert!(!plan.contains("Bitmap"), "{plan}");
    };
    served(&plan_of(&t, &first).await?, 1);
    // Deep in the arms, after a cursor in a tie group: each arm reads from the cursor on.
    let rows = t
        .db()
        .read(&plain(page(&arms, None, 700, None)))
        .await?
        .rows;
    let Some(last) = rows.last() else {
        return Err("no rows".into());
    };
    let k = zn_sql::keyset::split(&order(), &last.columns, &NULLABLE, 3, 9);
    let parts = k.branches.len();
    assert!(parts > 1, "{:?}", k.branches);
    served(&plan_of(&t, &page(&arms, Some(k), 50, None)).await?, parts);
    Ok(())
}

/// Shaped like #652: both arms only among the oldest rows, so the plain `or` read in the order
/// walks the order's index past every newer row. Each arm still reads its own list index and no
/// row is removed by a filter, so a branch that fell back to the order's index would show here as
/// the rows it removes.
#[tokio::test]
async fn sparse_arms_among_the_oldest_rows_remove_no_row() -> Result {
    // 60,000 rows in tenant 1; 600 of seller 1 and 600 drafts among its oldest 3,000.
    let t = fixture(72_000, 3_600).await?;
    let arms = [seller(1), draft()];
    let first = page(&arms, None, 50, None);
    let plan = plan_of(&t, &first).await?;
    let scans = scans(&plan);
    let lists = [
        "ar_order__seller__ordered__0desc__number__px",
        "ar_order__state__ordered__0desc__number__px",
    ];
    assert_eq!(scans.len(), 2, "one scan an arm:\n{plan}");
    assert!(
        lists
            .iter()
            .all(|list| scans.iter().any(|(i, _)| i == list)),
        "each arm on its own list index:\n{plan}"
    );
    assert!(
        !plan.contains("ar_order__ordered__0desc__number__px"),
        "{plan}"
    );
    assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
    assert!(!plan.contains("Seq Scan"), "{plan}");
    // The same page read as the plain `or` walks the order's index past the newer rows.
    let whole = plan_of(&t, &plain(first)).await?;
    let removed: f64 = whole
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Rows Removed by Filter: "))
        .filter_map(|n| n.parse::<f64>().ok())
        .sum();
    assert!(removed > 10_000.0, "{whole}");
    Ok(())
}

/// Arms beside `in` lists, a row membership and seven arms' worth of lists read the plain
/// filter's rows, each list bound once for every arm and chain part (#666): Postgres takes one
/// array parameter in every branch of the union.
#[tokio::test]
async fn arms_beside_lists_bind_each_once_and_read_the_plain_rows() -> Result {
    let t = fixture(840, 600).await?;
    let db = t.db();
    let arms = [seller(1), seller(2), draft()];
    let lists = |read: &mut Read| {
        let either = read.root.filter.clone();
        let mut conjuncts: Vec<Cond> = (0..300)
            .map(|i| Cond::In {
                col: col("o", "number"),
                values: vec![Value::Text(format!("X{i}")), Value::Text(format!("Y{i}"))],
                negated: true,
            })
            .collect();
        conjuncts.push(Cond::In {
            col: col("o", "number"),
            values: vec![Value::Text("N3".into())],
            negated: true,
        });
        conjuncts.push(Cond::Not(Box::new(Cond::RowIn {
            cols: vec![col("o", "seller"), col("o", "state")],
            rows: vec![vec![Value::Int(1), Value::Text("draft".into())]],
        })));
        conjuncts.push(either);
        read.root.filter = Cond::And(conjuncts);
    };
    let mut whole = plain(page(&arms, None, 1000, None));
    lists(&mut whole);
    let want = db.read(&whole).await?.rows;
    assert!(want.len() > 100, "{}", want.len());
    let mut armed = page(&arms, None, 1000, None);
    lists(&mut armed);
    let statement = zn_sql::render::read(&armed)?;
    assert!(statement.sql.contains("UNION ALL"), "read as arms");
    assert_eq!(
        statement.params.len(),
        zn_sql::render::read(&whole)?.params.len()
    );
    assert_eq!(db.read(&armed).await?.rows, want);
    // After a cursor split into a chain inside each arm, the rows from it on.
    let first = &want[..40];
    let Some(last) = first.last() else {
        return Err("no rows".into());
    };
    let k = zn_sql::keyset::split(&order(), &last.columns, &NULLABLE, 3, 9);
    assert!(k.branches.len() > 1, "{:?}", k.branches);
    let mut after = page(&arms, Some(k.clone()), 30, None);
    lists(&mut after);
    let mut plain_after = plain(page(&arms, Some(k), 30, None));
    lists(&mut plain_after);
    assert_eq!(
        db.read(&after).await?.rows,
        db.read(&plain_after).await?.rows
    );
    assert_eq!(db.read(&after).await?.rows[..], want[40..70]);
    Ok(())
}

/// At `MAX_ARM_NODES` arms times filter nodes the page reads its arms, one node past it the filter
/// whole: the same rows either way, nothing refused (#666).
#[tokio::test]
async fn arms_at_their_node_bound_and_past_it_read_the_plain_rows() -> Result {
    let t = fixture(840, 600).await?;
    let db = t.db();
    let arms = [seller(1), draft()];
    // `lists` lists that hold every row, beside the `OR`: `lists + 4` nodes with two arms.
    let read = |lists: usize| {
        let mut q = page(&arms, None, 1000, None);
        let mut conjuncts: Vec<Cond> = (0..lists)
            .map(|i| Cond::In {
                col: col("o", "number"),
                values: vec![Value::Text(format!("X{i}"))],
                negated: true,
            })
            .collect();
        conjuncts.push(Cond::Or(arms.to_vec()));
        q.root.filter = Cond::And(conjuncts);
        q
    };
    let at = zn_sql::render::MAX_ARM_NODES / 2 - 4;
    let want = db.read(&plain(read(at))).await?.rows;
    assert!(want.len() > 100, "{}", want.len());
    let armed = zn_sql::render::read(&read(at))?;
    assert!(armed.sql.contains("UNION ALL"), "read as arms at the bound");
    assert_eq!(db.read(&read(at)).await?.rows, want);
    let past = read(at + 1);
    assert_eq!(
        zn_sql::render::read(&past)?,
        zn_sql::render::read(&plain(past.clone()))?
    );
    assert_eq!(db.read(&past).await?.rows, want);
    Ok(())
}
