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

/// A deep keyset page reads its rows from the cursor on: `(n, id)` ascending, neither ever null, is
/// one row comparison and the whole of it is the index condition (`ROW(n, id) > ROW(...)`), so the
/// scan starts at the cursor itself with no filter left over the cursor's `n` group, and the page
/// is the seven rows right after it.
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
            .any(|l| l.contains("Index Cond:") && l.contains("ROW(n, id) > ROW(")),
        "the row comparison is the index condition:\n{shown}"
    );
    // The scoped read's one-time tenant check aside, no row filter is left.
    assert!(
        !plan.iter().any(|l| l.trim_start().starts_with("Filter:")),
        "nothing left to filter:\n{shown}"
    );
    assert!(!shown.contains("Seq Scan"), "{shown}");
    Ok(())
}

// ── The planner's path indexes serve the reads they are built for (docs/decisions.md section 5
// "Indexes for declared paths") ──

/// 50,000 rows in tenant 1 and 5,000 in tenant 2 with no index but the key: `n` never null (50 rows
/// per value), `m` null in a tenth of the rows, `state` one of 20 values.
const PX_ROWS: &str = r"
CREATE TABLE px_row (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  n int4 NOT NULL,
  m int4,
  state int4 NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE px_row ENABLE ROW LEVEL SECURITY;
ALTER TABLE px_row FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON px_row USING ({policy}) WITH CHECK ({policy});
INSERT INTO px_row (tenant_id, n, m, state)
  SELECT 1 + (g % 11 = 0)::int, g % 1000, CASE WHEN g % 10 = 0 THEN NULL ELSE g % 997 END, g % 20
  FROM generate_series(1, 55000) g;
";

fn px_ident(s: &str) -> zn_sql::Ident {
    zn_sql::Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
}

/// The path index the schema planner builds: `(tenant_id, column, id)`, the column
/// `DESC NULLS LAST` when `desc`, rendered by `zn_sql::ddl` and run concurrently as the migrator
/// does.
async fn path_index(owner: &Client, column: &str, desc: bool) -> Result {
    let name = if desc {
        format!("px_row__{column}__0desc__px")
    } else {
        format!("px_row__{column}__px")
    };
    let op = zn_sql::ddl::DdlOp::CreateIndex(zn_sql::ddl::Index {
        name: px_ident(&name),
        table: px_ident("px_row"),
        columns: vec![px_ident("tenant_id"), px_ident(column), px_ident("id")],
        unique: false,
        desc_nulls_last: if desc {
            vec![px_ident(column)]
        } else {
            Vec::new()
        },
    });
    for statement in op.statements() {
        owner.batch_execute(&statement).await?;
    }
    Ok(())
}

/// `column` in `dir` (nulls last, as the compiler orders every term), then `id`.
fn px_order(column: &str, dir: Dir) -> Vec<OrderBy> {
    vec![
        OrderBy {
            col: col("p", column),
            dir,
            nulls_first: false,
        },
        OrderBy {
            col: col("p", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        },
    ]
}

fn px_select(filter: Cond, order: Vec<OrderBy>, offset: Option<u32>) -> Select {
    Select {
        tenant: TenantId(1),
        from: table("px_row", "p"),
        columns: vec![col("p", "n"), col("p", "id")],
        filter,
        order,
        limit: Some(7),
        offset,
    }
}

/// The plan of `select` as `zn_app`, one line per row.
async fn px_plan(c: &Client, select: &Select) -> Result<String> {
    let st = scoped_select(select)?;
    let lines: Vec<String> = query(c, &format!("EXPLAIN (COSTS OFF) {}", st.sql), &texts(&st)?)
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?;
    Ok(lines.join("\n"))
}

/// The `(n, id)` pairs `select` returns as `zn_app`.
async fn px_rows(c: &Client, select: &Select) -> Result<Vec<(i64, i64)>> {
    let st = scoped_select(select)?;
    query(c, &st.sql, &texts(&st)?)
        .await?
        .iter()
        .map(|r| Ok((i64::from(r.try_get::<_, i32>(0)?), r.try_get(1)?)))
        .collect()
}

/// A deep keyset page in `order` after the 49,000th row, its rows checked against `OFFSET`.
async fn px_deep_page(c: &Client, order: &[OrderBy]) -> Result<Select> {
    let anchor = px_rows(c, &px_select(Cond::True, order.to_vec(), Some(48_999))).await?;
    let Some(&(n, id)) = anchor.first() else {
        return Err("no anchor row".into());
    };
    let after = [Some(Value::Int(n)), Some(Value::Int(id))];
    let page = px_select(
        zn_sql::keyset(order, &after, &[false, false]),
        order.to_vec(),
        None,
    );
    let want = px_rows(c, &px_select(Cond::True, order.to_vec(), Some(49_000))).await?;
    assert_eq!(
        px_rows(c, &page).await?,
        want,
        "the seven rows after the cursor"
    );
    Ok(page)
}

#[tokio::test]
async fn path_indexes_serve_their_order_and_filter_without_a_sort() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    for (column, desc) in [("n", false), ("n", true), ("m", true), ("state", false)] {
        path_index(&owner, column, desc).await?;
    }
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let served = |plan: &str, index: &str| {
        // Forwards (never `Backward`), plain or index-only.
        assert!(
            plan.contains(&format!("Index Scan using {index} on px_row"))
                || plan.contains(&format!("Index Only Scan using {index} on px_row")),
            "{index}:\n{plan}"
        );
        assert!(!plan.contains("Sort"), "no sort:\n{plan}");
        assert!(!plan.contains("Seq Scan"), "{plan}");
    };

    // An ascending default order, deep in: one row comparison, the index condition, starts at the
    // cursor.
    let page = px_deep_page(&c, &px_order("n", Dir::Asc)).await?;
    let plan = px_plan(&c, &page).await?;
    served(&plan, "px_row__n__px");
    assert!(
        plan.contains("ROW(n, id) > ROW("),
        "the row comparison is an index condition:\n{plan}"
    );

    // A descending one: `n DESC NULLS LAST, id ASC` (mixed: the nested form, bounded by its lead)
    // reads its own index forwards.
    let page = px_deep_page(&c, &px_order("n", Dir::Desc)).await?;
    let plan = px_plan(&c, &page).await?;
    served(&plan, "px_row__n__0desc__px");
    assert!(
        plan.contains("n <="),
        "the range is an index condition:\n{plan}"
    );

    // On a nullable column too: the first page is the highest values, its nulls come last.
    let first = px_select(Cond::True, px_order("m", Dir::Desc), None);
    served(&px_plan(&c, &first).await?, "px_row__m__0desc__px");
    let last = px_select(Cond::True, px_order("m", Dir::Desc), Some(49_993));
    let st = scoped_select(&Select {
        columns: vec![col("p", "m")],
        ..last
    })?;
    let tail = query(&c, &st.sql, &texts(&st)?).await?;
    assert_eq!(tail.len(), 7);
    for r in &tail {
        assert_eq!(r.try_get::<_, Option<i32>>(0)?, None, "nulls last");
    }

    // A record rule's `=` condition with the default `id` order: one range, already in id order.
    let rule = Cond::Cmp {
        col: col("p", "state"),
        op: CmpOp::Eq,
        value: Value::Int(7),
    };
    let by_id = vec![OrderBy {
        col: col("p", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }];
    let plan = px_plan(&c, &px_select(rule, by_id, None)).await?;
    served(&plan, "px_row__state__px");

    // Without its own index a descending order sorts: the ascending one does not serve it.
    owner
        .batch_execute("DROP INDEX px_row__n__0desc__px; ANALYZE px_row")
        .await?;
    let plan = px_plan(&c, &px_select(Cond::True, px_order("n", Dir::Desc), None)).await?;
    assert!(plan.contains("Sort"), "{plan}");
    Ok(())
}

/// A default order of many terms (`m DESC NULLS LAST, n, id`) on its own path index
/// `(tenant_id, m DESC NULLS LAST, n, id)`, `m` nullable with a large null group (about 5,000 of
/// tenant 1's 50,000 rows, all at the end of the order): the first page and a deep keyset page
/// inside the null group both read the index forwards with no sort of any kind. Inside the null
/// group every arm of the keyset condition holds `m IS NULL`, which Postgres factors out of the `OR`
/// into the index condition, so the scan starts at the null group; the later terms (`n`, then `id`)
/// stay a filter over the null group up to the cursor, since the keyset gives a range only for a
/// never-null leading term. Asserted as it is, so a change on either side (a range on the second
/// term, the split scan) shows up here. Without the order's index, a single-column one on `m`
/// leaves `n, id` to an `Incremental Sort`.
#[tokio::test]
async fn a_many_term_order_index_serves_a_nullable_first_term_without_a_sort() -> Result {
    let (_t, owner, c) = px_many_term().await?;

    // The first page: the highest `m`, read straight off the index.
    let first = px_many_select(Cond::True, None);
    px_served_without_sort(&px_plan(&c, &first).await?, PX_MANY_INDEX);
    let top = px_triples(&c, &first).await?;
    assert_eq!(top.len(), 7);
    assert!(top.iter().all(|r| r.0.is_some()), "values first: {top:?}");

    // A deep page inside the null group: the cursor is the 49,000th row, a null `m`.
    let anchor = px_triples(&c, &px_many_select(Cond::True, Some(48_999))).await?;
    let Some(&(m, n, id)) = anchor.first() else {
        return Err("no anchor row".into());
    };
    assert_eq!(m, None, "the cursor is inside the null group");
    let after = [None, Some(Value::Int(n)), Some(Value::Int(id))];
    let page = px_many_select(
        zn_sql::keyset(&px_many_order(), &after, &[true, false, false]),
        None,
    );
    let want = px_triples(&c, &px_many_select(Cond::True, Some(49_000))).await?;
    assert_eq!(want.len(), 7);
    assert_eq!(
        px_triples(&c, &page).await?,
        want,
        "the seven rows after the cursor"
    );
    let plan = px_plan(&c, &page).await?;
    px_served_without_sort(&plan, PX_MANY_INDEX);
    assert!(
        plan.lines()
            .any(|l| l.contains("Index Cond:") && l.contains("m IS NULL")),
        "the null group is the index condition:\n{plan}"
    );
    assert!(
        plan.lines()
            .any(|l| l.contains("Filter:") && l.contains("n >")),
        "the later terms filter inside it:\n{plan}"
    );

    // The negative control: an index on the first term alone serves `m` and leaves `n, id` to a
    // sort of each group.
    owner
        .batch_execute("DROP INDEX px_row__m__0desc__n__px")
        .await?;
    path_index(&owner, "m", true).await?;
    owner.batch_execute("ANALYZE px_row").await?;
    let plan = px_plan(&c, &first).await?;
    assert!(plan.contains("Incremental Sort"), "{plan}");
    assert!(plan.contains("px_row__m__0desc__px"), "{plan}");
    Ok(())
}

/// The `(m, n, id)` triples `select` returns as `zn_app`.
async fn px_triples(c: &Client, select: &Select) -> Result<Vec<(Option<i64>, i64, i64)>> {
    let st = scoped_select(select)?;
    query(c, &st.sql, &texts(&st)?)
        .await?
        .iter()
        .map(|r| {
            Ok((
                r.try_get::<_, Option<i32>>(0)?.map(i64::from),
                i64::from(r.try_get::<_, i32>(1)?),
                r.try_get::<_, i64>(2)?,
            ))
        })
        .collect()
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
        keyset: None,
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

// ── The many-term order's index (docs/decisions.md section 5 "Indexes for declared paths") ──

/// The path index of the many-term order `m DESC NULLS LAST, n, id`.
const PX_MANY_INDEX: &str = "px_row__m__0desc__n__px";

/// `PX_ROWS` with the many-term order's index `(tenant_id, m DESC NULLS LAST, n, id)`, analysed:
/// the database, the owner's client and `zn_app`'s.
async fn px_many_term() -> Result<(TestDb, Client, Client)> {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let op = zn_sql::ddl::DdlOp::CreateIndex(zn_sql::ddl::Index {
        name: px_ident(PX_MANY_INDEX),
        table: px_ident("px_row"),
        columns: vec![
            px_ident("tenant_id"),
            px_ident("m"),
            px_ident("n"),
            px_ident("id"),
        ],
        unique: false,
        desc_nulls_last: vec![px_ident("m")],
    });
    for statement in op.statements() {
        owner.batch_execute(&statement).await?;
    }
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, owner, c))
}

/// `m DESC NULLS LAST, n, id`, as the compiler orders the terms.
fn px_many_order() -> Vec<OrderBy> {
    let term = |name: &str, dir: Dir| OrderBy {
        col: col("p", name),
        dir,
        nulls_first: false,
    };
    vec![
        term("m", Dir::Desc),
        term("n", Dir::Asc),
        term("id", Dir::Asc),
    ]
}

/// Seven `(m, n, id)` rows of tenant 1 in the many-term order, after `offset`.
fn px_many_select(filter: Cond, offset: Option<u32>) -> Select {
    Select {
        tenant: TenantId(1),
        from: table("px_row", "p"),
        columns: vec![col("p", "m"), col("p", "n"), col("p", "id")],
        filter,
        order: px_many_order(),
        limit: Some(7),
        offset,
    }
}

/// `plan` reads `index` forwards with no sort of any kind and no sequential scan.
fn px_served_without_sort(plan: &str, index: &str) {
    assert!(
        plan.contains(&format!("Index Scan using {index} on px_row"))
            || plan.contains(&format!("Index Only Scan using {index} on px_row")),
        "{index}:\n{plan}"
    );
    assert!(!plan.contains("Backward"), "forwards:\n{plan}");
    assert!(
        !plan.contains("Sort"),
        "no sort, incremental or full:\n{plan}"
    );
    assert!(!plan.contains("Seq Scan"), "{plan}");
}

/// The known cost left to `order-index` (docs/decisions.md section 5): a keyset cursor among the
/// values of a nullable first term keeps the `m IS NULL` rows after it too, which is not one range,
/// so the scan starts at the tenant's first row and filters, in index order with no sort. Pinned
/// as it is, so the split scan shows up here as a change.
#[tokio::test]
async fn a_cursor_among_the_values_filters_from_the_first_row_without_a_sort() -> Result {
    let (_t, _owner, c) = px_many_term().await?;
    let anchor = px_triples(&c, &px_many_select(Cond::True, Some(19_999))).await?;
    let Some(&(Some(m), n, id)) = anchor.first() else {
        return Err("no anchor row among the values".into());
    };
    let after = [
        Some(Value::Int(m)),
        Some(Value::Int(n)),
        Some(Value::Int(id)),
    ];
    let page = px_many_select(
        zn_sql::keyset(&px_many_order(), &after, &[true, false, false]),
        None,
    );
    let want = px_triples(&c, &px_many_select(Cond::True, Some(20_000))).await?;
    assert_eq!(want.len(), 7);
    assert_eq!(
        px_triples(&c, &page).await?,
        want,
        "the seven rows after the cursor"
    );
    let plan = px_plan(&c, &page).await?;
    px_served_without_sort(&plan, PX_MANY_INDEX);
    let cond: Vec<&str> = plan.lines().filter(|l| l.contains("Index Cond:")).collect();
    assert!(
        matches!(cond.as_slice(), [only] if only.trim() == "Index Cond: (tenant_id = '1'::bigint)"),
        "the range is the whole tenant:\n{plan}"
    );
    assert!(
        plan.lines().any(|l| l.contains("Filter:")
            && l.contains("m < ")
            && l.contains("m IS NULL")
            && l.contains("n > ")),
        "every term filters, the null group kept:\n{plan}"
    );
    Ok(())
}

// ── An all-descending order of never-null terms reads an ascending index backward
// (docs/decisions.md section 3 "Tie-break and nulls of a descending order") ──

/// `terms` all descending with nulls first, as the compiler orders an all-descending order of
/// never-null terms (`id` included).
fn px_reversed(terms: &[&str]) -> Vec<OrderBy> {
    terms
        .iter()
        .map(|name| OrderBy {
            col: col("p", name),
            dir: Dir::Desc,
            nulls_first: true,
        })
        .collect()
}

/// `plan` reads `index` backward with no sort of any kind, no sequential scan and no row filter.
fn px_served_backward(plan: &str, index: &str) {
    assert!(
        plan.contains(&format!("Index Scan Backward using {index} on px_row"))
            || plan.contains(&format!("Index Only Scan Backward using {index} on px_row")),
        "{index} backward:\n{plan}"
    );
    assert!(
        !plan.contains("Sort"),
        "no sort, incremental or full:\n{plan}"
    );
    assert!(!plan.contains("Seq Scan"), "{plan}");
    assert!(
        !plan.lines().any(|l| l.trim_start().starts_with("Filter:")),
        "nothing left to filter:\n{plan}"
    );
}

#[tokio::test]
async fn a_reversed_order_reads_the_ascending_index_and_the_key_backward() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    // Only the ascending path index of a filter on `n`: the order shares it.
    path_index(&owner, "n", false).await?;
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // `n DESC NULLS FIRST, id DESC NULLS FIRST`: the first page and a deep one, the row
    // comparison the whole index condition.
    let order = px_reversed(&["n", "id"]);
    let first = px_plan(&c, &px_select(Cond::True, order.clone(), None)).await?;
    px_served_backward(&first, "px_row__n__px");
    let page = px_deep_page(&c, &order).await?;
    let plan = px_plan(&c, &page).await?;
    px_served_backward(&plan, "px_row__n__px");
    assert!(
        plan.lines()
            .any(|l| l.contains("Index Cond:") && l.contains("ROW(n, id) < ROW(")),
        "the row comparison is the index condition:\n{plan}"
    );

    // `id DESC NULLS FIRST` alone: the primary key backward, first page and deep.
    let by_id = px_reversed(&["id"]);
    let first = px_plan(&c, &px_select(Cond::True, by_id.clone(), None)).await?;
    px_served_backward(&first, "px_row_pkey");
    let anchor = px_rows(&c, &px_select(Cond::True, by_id.clone(), Some(48_999))).await?;
    let Some(&(_, id)) = anchor.first() else {
        return Err("no anchor row".into());
    };
    let page = px_select(
        zn_sql::keyset(&by_id, &[Some(Value::Int(id))], &[false]),
        by_id.clone(),
        None,
    );
    let want = px_rows(&c, &px_select(Cond::True, by_id.clone(), Some(49_000))).await?;
    assert_eq!(px_rows(&c, &page).await?, want, "the rows after the cursor");
    let plan = px_plan(&c, &page).await?;
    px_served_backward(&plan, "px_row_pkey");
    assert!(
        plan.lines()
            .any(|l| l.contains("Index Cond:") && l.contains("id < ")),
        "the cursor is the index condition:\n{plan}"
    );

    // The placement is the gain: `NULLS LAST` on the same columns sorts.
    for terms in [&["n", "id"][..], &["id"][..]] {
        let last: Vec<OrderBy> = px_reversed(terms)
            .into_iter()
            .map(|o| OrderBy {
                nulls_first: false,
                ..o
            })
            .collect();
        let plan = px_plan(&c, &px_select(Cond::True, last, None)).await?;
        assert!(plan.contains("Sort"), "{terms:?} nulls last sorts:\n{plan}");
    }
    Ok(())
}
