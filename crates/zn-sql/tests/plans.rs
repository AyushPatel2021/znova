//! The scoped read under every planner choice: with thousands of rows and `enable_seqscan`,
//! `enable_nestloop` and `enable_hashjoin` toggled, isolation holds, the order is the requested one,
//! and the plan keeps the `set_config` subquery on the outer side of the top nested loop.
mod common;

use std::error::Error;

use common::{col, setup, table};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, NoTls};
use zn_sql::query::{CmpOp, Cond, Dir, Exists, OrderBy, Select, Statement, TenantId, Value};
use zn_sql::render::scoped_select;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// 4,000 more items: even numbers in tenant 1 (groups 1, 2), odd ones in tenant 2 (groups 3, 4).
const MORE_ROWS: &str = r#"
INSERT INTO demo_item (tenant_id, name, "group", amount)
  SELECT 1 + g % 2, 'n' || g, CASE WHEN g % 2 = 0 THEN 1 + (g / 2) % 2 ELSE 3 + (g / 2) % 2 END, g
  FROM generate_series(1, 4000) g;
ANALYZE demo_item;
ANALYZE demo_group;
"#;

/// Policy-only read: no compiled tenant predicate anywhere, so only row-level security filters.
const POLICY_ONLY: &str = "SELECT q.* FROM (SELECT set_config('zn.tenant_id', $1::text, true) AS t) AS z \
     CROSS JOIN LATERAL (SELECT l.tenant_id FROM demo_item AS l WHERE z.t IS NOT NULL AND EXISTS \
     (SELECT 1 FROM demo_group AS s WHERE s.id = l.\"group\" AND s.name = 'blue') OFFSET 0) AS q";

/// Items in the group named blue, newest id first, at most 500.
fn blue_items(tenant: i64) -> Select {
    Select {
        tenant: TenantId(tenant),
        from: table("demo_item", "l"),
        columns: vec![col("l", "tenant_id"), col("l", "id")],
        filter: Cond::Exists(Box::new(Exists {
            from: table("demo_group", "s"),
            join: vec![(col("s", "id"), col("l", "group"))],
            filter: Cond::Cmp {
                col: col("s", "name"),
                op: CmpOp::Eq,
                value: Value::Text("blue".into()),
            },
        })),
        order: vec![OrderBy {
            col: col("l", "id"),
            dir: Dir::Desc,
            nulls_first: false,
        }],
        limit: Some(500),
        offset: None,
    }
}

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

async fn query(
    c: &Client,
    sql: &str,
    params: &[Option<String>],
) -> Result<Vec<tokio_postgres::Row>> {
    let refs: Vec<(&(dyn ToSql + Sync), Type)> = params
        .iter()
        .map(|p| (p as &(dyn ToSql + Sync), Type::TEXT))
        .collect();
    Ok(c.query_typed(sql, &refs).await?)
}

#[tokio::test]
async fn isolation_and_order_hold_under_every_plan() -> Result {
    let t = TestDb::new("sql", &format!("{}{MORE_ROWS}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut plans = std::collections::HashSet::new();
    for combo in 0..8_u8 {
        let flag = |bit: u8| if combo & bit == 0 { "on" } else { "off" };
        let settings = format!(
            "SET enable_seqscan = {}; SET enable_nestloop = {}; SET enable_hashjoin = {}",
            flag(1),
            flag(2),
            flag(4)
        );
        c.batch_execute(&settings).await?;
        for (tenant, blue_total) in [(1_i64, 1002_usize), (2, 1001)] {
            let st = scoped_select(&blue_items(tenant))?;
            let params = texts(&st)?;
            let rows = query(&c, &st.sql, &params).await?;
            let ids: Vec<i64> = rows
                .iter()
                .map(|r| r.try_get(1))
                .collect::<std::result::Result<_, _>>()?;
            assert_eq!(ids.len(), 500, "{settings}");
            assert!(
                ids.windows(2).all(|w| w[0] > w[1]),
                "{settings}: not ordered"
            );
            for r in &rows {
                assert_eq!(r.try_get::<_, i64>(0)?, tenant, "{settings}");
            }
            let policy = query(&c, POLICY_ONLY, &[Some(tenant.to_string())]).await?;
            assert_eq!(policy.len(), blue_total, "{settings}");
            for r in &policy {
                assert_eq!(r.try_get::<_, i64>(0)?, tenant, "{settings}: policy leaked");
            }
            let plan: Vec<String> = query(
                &c,
                &format!("EXPLAIN (COSTS OFF, VERBOSE) {}", st.sql),
                &params,
            )
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?;
            assert_outer_set_config(&plan, &settings);
            plans.insert(plan.join("\n"));
        }
    }
    assert!(
        plans.len() > 1,
        "the toggles must change the plan: {plans:?}"
    );
    Ok(())
}

/// The top node is a nested loop whose first (outer) child is the `Result` computing `set_config`.
fn assert_outer_set_config(plan: &[String], settings: &str) {
    let shown = plan.join("\n");
    assert!(
        plan.first().is_some_and(|l| l.starts_with("Nested Loop")),
        "{settings}\n{shown}"
    );
    let outer = plan.iter().position(|l| l.trim_start().starts_with("->"));
    let outer = outer.and_then(|i| plan.get(i..));
    let Some([node, output, ..]) = outer else {
        panic!("{settings}: no outer child\n{shown}");
    };
    assert!(node.contains("->  Result"), "{settings}\n{shown}");
    assert!(
        output.contains("Output: set_config("),
        "{settings}\n{shown}"
    );
}

// ── Keyset pages start at their cursor in the index (`zn_sql::keyset`) ──

/// 50,000 rows in tenant 1 with a never-null sort key `n` (50 rows per value) and an index on the
/// order `(n, id)`, as the planner builds for a declared order.
const PAGE_ROWS: &str = r"
CREATE TABLE page_row (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  n int4 NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
CREATE INDEX page_row_n ON page_row (tenant_id, n, id);
ALTER TABLE page_row ENABLE ROW LEVEL SECURITY;
ALTER TABLE page_row FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON page_row USING ({policy}) WITH CHECK ({policy});
INSERT INTO page_row (tenant_id, n) SELECT 1, g % 1000 FROM generate_series(1, 50000) g;
ANALYZE page_row;
";

/// A page of 7 rows of `page_row` by `(n, id)` after the row `(n, id)`.
fn page_after(n: i64, id: i64) -> Select {
    let order = vec![
        OrderBy {
            col: col("p", "n"),
            dir: Dir::Asc,
            nulls_first: false,
        },
        OrderBy {
            col: col("p", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        },
    ];
    let after = [Some(Value::Int(n)), Some(Value::Int(id))];
    Select {
        tenant: TenantId(1),
        from: table("page_row", "p"),
        columns: vec![col("p", "n"), col("p", "id")],
        filter: zn_sql::keyset(&order, &after, &[false, false]),
        order,
        limit: Some(7),
        offset: None,
    }
}

/// A deep keyset page reads its rows from the cursor on: the leading key's range is an index
/// condition (`n >= ...`), not a filter applied to every row before the cursor, and the page is the
/// seven rows right after it.
#[tokio::test]
async fn a_deep_keyset_page_starts_at_its_cursor_in_the_index() -> Result {
    let schema = PAGE_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    // The cursor: the 49,000th row in (n, id) order, read as tenant 1 like every scoped read.
    let st = scoped_select(&Select {
        tenant: TenantId(1),
        from: table("page_row", "p"),
        columns: vec![col("p", "n"), col("p", "id")],
        filter: Cond::True,
        order: page_after(0, 0).order,
        limit: Some(1),
        offset: Some(48_999),
    })?;
    let rows = query(&c, &st.sql, &texts(&st)?).await?;
    let anchor: Vec<i64> = match rows.first() {
        Some(r) => vec![i64::from(r.try_get::<_, i32>(0)?), r.try_get(1)?],
        None => return Err("no anchor row".into()),
    };
    let st = scoped_select(&page_after(anchor[0], anchor[1]))?;
    let params = texts(&st)?;
    let rows = query(&c, &st.sql, &params).await?;
    let page: Vec<(i64, i64)> = rows
        .iter()
        .map(|r| Ok((i64::from(r.try_get::<_, i32>(0)?), r.try_get(1)?)))
        .collect::<Result<_>>()?;
    let st_next = scoped_select(&Select {
        tenant: TenantId(1),
        from: table("page_row", "p"),
        columns: vec![col("p", "n"), col("p", "id")],
        filter: Cond::True,
        order: page_after(0, 0).order,
        limit: Some(7),
        offset: Some(49_000),
    })?;
    let want: Vec<(i64, i64)> = query(&c, &st_next.sql, &texts(&st_next)?)
        .await?
        .iter()
        .map(|r| Ok((i64::from(r.try_get::<_, i32>(0)?), r.try_get(1)?)))
        .collect::<Result<_>>()?;
    assert_eq!(page, want, "the seven rows after the cursor");
    let plan: Vec<String> = query(&c, &format!("EXPLAIN (COSTS OFF) {}", st.sql), &params)
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?;
    let shown = plan.join("\n");
    assert!(
        plan.iter()
            .any(|l| l.contains("Index Cond:") && l.contains("n >=")),
        "the leading key's range is an index condition:\n{shown}"
    );
    assert!(!shown.contains("Seq Scan"), "{shown}");
    Ok(())
}

// ── A screen's read cut before its joins (decisions 3 "The page first") ──

/// Items of `tenant` by `amount` (no index serves it), highest first, then id; `limit` of them, each
/// with its group joined (display `name`) and nested (as a one-row array), cut before both.
fn items_by_amount(tenant: i64, limit: u32) -> zn_sql::query::Read {
    use zn_sql::query::{Names, Nested, Read, RefJoin};
    let ident = |s: &str| zn_sql::Ident::new(s).map_err(|e| format!("{e:?}"));
    Read {
        root: Select {
            tenant: TenantId(tenant),
            from: table("demo_item", "t0"),
            columns: vec![col("t0", "tenant_id"), col("t0", "id")],
            filter: Cond::True,
            order: vec![
                OrderBy {
                    col: col("t0", "amount"),
                    dir: Dir::Desc,
                    nulls_first: false,
                },
                OrderBy {
                    col: col("t0", "id"),
                    dir: Dir::Asc,
                    nulls_first: false,
                },
            ],
            limit: Some(limit),
            offset: None,
        },
        refs: vec![RefJoin {
            column: col("t0", "group"),
            from: table("demo_group", "r1"),
            filter: Cond::True,
            display: ident("name").ok(),
            inner: false,
        }],
        nested: vec![Nested {
            from: table("demo_group", "n1"),
            columns: vec![col("n1", "id"), col("n1", "name")],
            join: (col("n1", "id"), col("t0", "group")),
            filter: Cond::True,
            refs: vec![],
            order: vec![OrderBy {
                col: col("n1", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            cap: 1,
        }],
        count: None,
        names: Names::default(),
    }
}

/// Under every planner choice the cut read keeps `set_config` on the outer side, answers only the
/// tenant's rows and the same rows in the same order.
#[tokio::test]
async fn a_read_cut_first_holds_isolation_and_order_under_every_plan() -> Result {
    let t = TestDb::new("sql", &format!("{}{MORE_ROWS}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut first = std::collections::HashMap::<i64, Vec<(i64, i64)>>::new();
    for combo in 0..8_u8 {
        let flag = |bit: u8| if combo & bit == 0 { "on" } else { "off" };
        let settings = format!(
            "SET enable_seqscan = {}; SET enable_nestloop = {}; SET enable_hashjoin = {}",
            flag(1),
            flag(2),
            flag(4)
        );
        c.batch_execute(&settings).await?;
        for tenant in [1_i64, 2] {
            let st = zn_sql::render::scoped_read(&items_by_amount(tenant, 50))?;
            assert!(st.sql.contains(r#"(SELECT "t0".* FROM"#), "the cut form");
            let params = texts(&st)?;
            let rows = query(&c, &st.sql, &params).await?;
            let page: Vec<(i64, i64)> = rows
                .iter()
                .map(|r| Ok((r.try_get("c0")?, r.try_get("c1")?)))
                .collect::<Result<_>>()?;
            assert_eq!(page.len(), 50, "{settings}");
            assert!(page.iter().all(|(t, _)| *t == tenant), "{settings}: leaked");
            let want = first.entry(tenant).or_insert_with(|| page.clone());
            assert_eq!(&page, want, "{settings}: another page or order");
            let plan: Vec<String> = query(
                &c,
                &format!("EXPLAIN (COSTS OFF, VERBOSE) {}", st.sql),
                &params,
            )
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?;
            assert_outer_set_config(&plan, &settings);
        }
    }
    Ok(())
}

/// The nested array and the join run once per row of the page, never once per row the filter
/// matches: with 2,000 rows of the tenant and an order no index serves, a page of 5 scans the nested
/// table at most 5 times (the one-level form ran it for every row before the sort; measured 400,000
/// times for a page of 50 on a large tenant).
#[tokio::test]
async fn a_cut_read_runs_its_nested_rows_once_per_row_of_the_page() -> Result {
    let t = TestDb::new("sql", &format!("{}{MORE_ROWS}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let st = zn_sql::render::scoped_read(&items_by_amount(1, 5))?;
    let params = texts(&st)?;
    let plan: Vec<String> = query(
        &c,
        &format!(
            "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF) {}",
            st.sql
        ),
        &params,
    )
    .await?
    .iter()
    .map(|r| r.try_get(0))
    .collect::<std::result::Result<_, _>>()?;
    let shown = plan.join("\n");
    let loops: Vec<u64> = plan
        .iter()
        .filter(|l| l.contains(" n1 ") || l.ends_with(" n1"))
        .filter_map(|l| l.split("loops=").nth(1))
        .filter_map(|l| l.trim_end_matches(')').parse().ok())
        .collect();
    assert!(!loops.is_empty(), "no scan of the nested table:\n{shown}");
    assert!(loops.iter().all(|n| *n <= 5), "{loops:?}\n{shown}");
    Ok(())
}
