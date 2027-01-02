//! The scoped read under every planner choice: with thousands of rows and `enable_seqscan`,
//! `enable_nestloop` and `enable_hashjoin` toggled, isolation holds, the order is the requested one,
//! and the plan keeps the `set_config` subquery on the outer side of the top nested loop.
mod common;

use std::error::Error;

use common::{col, setup, table};
use tokio_postgres::{Client, NoTls};
use zn_sql::param::Bound;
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

/// The parameters as the handle binds them (`zn_sql::param`): text forms, each declared with the
/// type of its cast in the SQL.
fn texts(st: &Statement) -> Vec<Option<Bound>> {
    zn_sql::param::texts(&st.params)
}

async fn query(
    c: &Client,
    sql: &str,
    params: &[Option<Bound>],
) -> Result<Vec<tokio_postgres::Row>> {
    Ok(c.query_typed(sql, &zn_sql::param::typed(params, sql))
        .await?)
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
            let params = texts(&st);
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
            let tenant_text = zn_sql::param::texts(&[Some(Value::Text(tenant.to_string()))]);
            let policy = query(&c, POLICY_ONLY, &tenant_text).await?;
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
    let rows = query(&c, &st.sql, &texts(&st)).await?;
    let anchor: Vec<i64> = match rows.first() {
        Some(r) => vec![i64::from(r.try_get::<_, i32>(0)?), r.try_get(1)?],
        None => return Err("no anchor row".into()),
    };
    let st = scoped_select(&page_after(anchor[0], anchor[1]))?;
    let params = texts(&st);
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
    let want: Vec<(i64, i64)> = query(&c, &st_next.sql, &texts(&st_next))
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
    let lines: Vec<String> = query(c, &format!("EXPLAIN (COSTS OFF) {}", st.sql), &texts(&st))
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?;
    Ok(lines.join("\n"))
}

/// The `(n, id)` pairs `select` returns as `zn_app`.
async fn px_rows(c: &Client, select: &Select) -> Result<Vec<(i64, i64)>> {
    let st = scoped_select(select)?;
    query(c, &st.sql, &texts(&st))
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
    let tail = query(&c, &st.sql, &texts(&st)).await?;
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
/// group the page is one branch of the split (docs/decisions.md section 3 "Keyset pages split by
/// runs"), `m IS NULL AND (n, id) > (..)`, the whole of it the index condition, so the scan starts
/// at the cursor itself. Without the order's index, a single-column one on `m` leaves `n, id` to an
/// `Incremental Sort`.
#[tokio::test]
async fn a_many_term_order_index_serves_a_nullable_first_term_without_a_sort() -> Result {
    let (_t, owner, c) = px_many_term().await?;

    // The first page: the highest `m`, read straight off the index.
    let first = px_many_select(Cond::True, None);
    px_served_without_sort(&px_plan(&c, &first).await?, PX_MANY_INDEX);
    let top = px_triples(&c, &first).await?;
    assert_eq!(top.len(), 7);
    assert!(top.iter().all(|r| r.0.is_some()), "values first: {top:?}");

    // A deep page inside the null group: the cursor is the 49,000th row, a null `m`, so the rows
    // after it are one branch, `m IS NULL AND (n, id) > (..)`, the whole of it the index condition.
    let (k, plan) = px_split_page(
        &c,
        &px_many_order(),
        &Cond::True,
        &[true, false, false],
        48_999,
        3,
    )
    .await?;
    assert_eq!(k.branches.len(), 1, "{:?}", k.branches);
    assert!(matches!(&k.branches[0], Cond::And(parts) if matches!(parts[0], Cond::IsNull { .. })));
    px_served_without_sort(&plan, PX_MANY_INDEX);
    assert!(
        plan.lines().any(|l| l.contains("Index Cond:")
            && l.contains("m IS NULL")
            && l.contains("ROW(n, id) > ROW(")),
        "the null group and the cursor are the index condition:\n{plan}"
    );
    assert!(
        !plan.contains("Filter:") || !plan.contains("Rows Removed"),
        "{plan}"
    );
    assert!(!plan.contains("zn$b"), "one branch, no chain:\n{plan}");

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
    query(c, &st.sql, &texts(&st))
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
        files: Vec::new(),
        nested: vec![Nested {
            from: table("demo_group", "n1"),
            columns: vec![col("n1", "id"), col("n1", "name")],
            join: (col("n1", "id"), col("t0", "group")),
            filter: Cond::True,
            refs: vec![],
            files: Vec::new(),
            order: vec![OrderBy {
                col: col("n1", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            cap: 1,
            masks: Vec::new(),
        }],
        count: None,
        names: Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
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
            let params = texts(&st);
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
    let params = texts(&st);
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

/// A cursor among the values of a nullable first term (docs/decisions.md section 3 "Keyset pages
/// split by runs"): the rows after it are three branches, `m = v AND (n, id) > (..)`, then `m < v`,
/// then `m IS NULL`, each one range of the order's index, read as a chain whose parts are each
/// limited to what the parts before left: a full page never runs the null branch, no scan removes
/// a row by a filter or reads more than the page, and nothing sorts below a branch (only the page
/// itself, seven rows, is ordered again). Before the split the scan started at the tenant's first
/// row and filtered every row before the cursor.
#[tokio::test]
async fn a_cursor_among_the_values_reads_one_range_per_branch() -> Result {
    let (_t, _owner, c) = px_many_term().await?;
    let nullable = [true, false, false];
    let (k, plan) = px_split_page(&c, &px_many_order(), &Cond::True, &nullable, 19_999, 3).await?;
    assert_eq!(k.branches.len(), 3, "{:?}", k.branches);
    px_split_served(&plan, 3);
    let scans = px_scans(&plan);
    assert_eq!(
        scans.last(),
        Some(&None),
        "the null branch never runs:\n{plan}"
    );
    assert!(
        plan.lines().any(|l| l.contains("Index Cond:")
            && l.contains("(m = ")
            && l.contains("ROW(n, id) > ROW(")),
        "the cursor's group from the cursor on:\n{plan}"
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

// ── Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// Seven `(m, n, id)` rows of tenant 1 in `order` under `filter`, after `keyset`, as the page cut
/// first of a screen's read.
fn px_split_read(
    order: &[OrderBy],
    filter: Cond,
    keyset: Option<zn_sql::query::Keyset>,
) -> zn_sql::query::Read {
    zn_sql::query::Read {
        root: Select {
            tenant: TenantId(1),
            from: table("px_row", "p"),
            columns: vec![col("p", "m"), col("p", "n"), col("p", "id")],
            filter,
            order: order.to_vec(),
            limit: Some(7),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: zn_sql::query::Names::default(),
        keyset: keyset.map(Box::new),
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// The executed plan of `read` as `zn_app` (`EXPLAIN (ANALYZE, BUFFERS)`), one line per row.
async fn px_split_plan(c: &Client, read: &zn_sql::query::Read) -> Result<String> {
    let st = zn_sql::render::scoped_read(read)?;
    let sql = format!(
        "EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) {}",
        st.sql
    );
    let lines: Vec<String> = query(c, &sql, &texts(&st))
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?;
    Ok(lines.join("\n"))
}

/// The `(m, n, id)` triples `read` returns as `zn_app`.
async fn px_split_triples(
    c: &Client,
    read: &zn_sql::query::Read,
) -> Result<Vec<(Option<i64>, i64, i64)>> {
    let st = zn_sql::render::scoped_read(read)?;
    query(c, &st.sql, &texts(&st))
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

/// The page after the row at `offset` of `order` (with `filter`), split with the whole order held
/// and the default budget: its rows checked against `OFFSET` and its executed plan.
async fn px_split_page(
    c: &Client,
    order: &[OrderBy],
    filter: &Cond,
    nullable: &[bool],
    offset: u32,
    held: usize,
) -> Result<(zn_sql::query::Keyset, String)> {
    let mut whole = px_split_read(order, filter.clone(), None);
    whole.root.offset = Some(offset);
    let anchor = px_split_triples(c, &whole).await?;
    let Some(&(m, n, id)) = anchor.first() else {
        return Err("no anchor row".into());
    };
    let value = |name: &str| match name {
        "m" => m.map(Value::Int),
        "n" => Some(Value::Int(n)),
        _ => Some(Value::Int(id)),
    };
    let after: Vec<Option<Value>> = order.iter().map(|o| value(o.col.column.as_str())).collect();
    let k = zn_sql::keyset::split(order, &after, nullable, held, 9);
    let page = px_split_read(order, filter.clone(), Some(k.clone()));
    whole.root.offset = Some(offset + 1);
    assert_eq!(
        px_split_triples(c, &page).await?,
        px_split_triples(c, &whole).await?,
        "the seven rows after the cursor"
    );
    Ok((k, px_split_plan(c, &page).await?))
}

/// The actual rows of each index scan in `plan`, in plan order, `None` for one never executed.
fn px_scans(plan: &str) -> Vec<Option<f64>> {
    plan.lines()
        .filter(|l| l.contains("Index Scan") || l.contains("Index Only Scan"))
        .map(|l| {
            if l.contains("never executed") {
                return None;
            }
            l.split("rows=")
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
                .and_then(|r| r.parse::<f64>().ok())
        })
        .collect()
}

/// `plan` is a chain of `branches` parts, each an index scan of the order's index read once that
/// returns at most the page, with no row removed by a filter, no sequential scan, and no sort but
/// the page's own.
fn px_split_served(plan: &str, branches: usize) {
    let scans = px_scans(plan);
    assert_eq!(scans.len(), branches, "one scan a branch:\n{plan}");
    assert!(
        plan.lines()
            .filter(|l| l.contains("Index Scan") || l.contains("Index Only Scan"))
            .all(|l| l.contains(PX_MANY_INDEX)
                && (l.contains("never executed") || l.contains("loops=1)"))),
        "the order's index, each part read once:\n{plan}"
    );
    assert!(
        scans.iter().flatten().all(|&rows| rows <= 7.0),
        "no scan reads past the page:\n{plan}"
    );
    assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
    assert!(!plan.contains("Seq Scan"), "{plan}");
    assert!(!plan.contains("Incremental Sort"), "{plan}");
    assert_eq!(
        plan.matches("Sort Key:").count(),
        1,
        "only the page is ordered again:\n{plan}"
    );
}

/// A next page's joins are planned for the page's rows: the chain's union carries the page's limit,
/// so the planner does not take the parts, limited by subqueries, for a large share of the table and
/// hash a ref target in full.
#[tokio::test]
async fn a_next_page_reads_its_ref_target_by_key() -> Result {
    let (t, owner, c) = px_many_term().await?;
    let target = "CREATE TABLE px_ref (tenant_id bigint NOT NULL, id bigint NOT NULL, \
         name text NOT NULL, PRIMARY KEY (tenant_id, id)); \
         ALTER TABLE px_ref ENABLE ROW LEVEL SECURITY; \
         ALTER TABLE px_ref FORCE ROW LEVEL SECURITY; \
         CREATE POLICY tenant ON px_ref USING ({policy}) WITH CHECK ({policy}); \
         INSERT INTO px_ref (tenant_id, id, name) \
         SELECT tenant_id, id, 'r' || id FROM px_row; \
         ANALYZE px_ref";
    owner
        .batch_execute(&target.replace("{policy}", zn_sql::TENANT_POLICY_EXPR))
        .await?;
    let order = px_many_order();
    let mut whole = px_split_read(&order, Cond::True, None);
    whole.root.offset = Some(1_000);
    let anchor = px_split_triples(&c, &whole).await?;
    let Some(&(first, second, id)) = anchor.first() else {
        return Err("no anchor row".into());
    };
    let after = [
        first.map(Value::Int),
        Some(Value::Int(second)),
        Some(Value::Int(id)),
    ];
    let k = zn_sql::keyset::split(&order, &after, &[true, false, false], 3, 9);
    let mut page = px_split_read(&order, Cond::True, Some(k));
    page.refs = vec![zn_sql::query::RefJoin {
        column: col("p", "id"),
        from: table("px_ref", "r1"),
        filter: Cond::True,
        display: Some(px_ident("name")),
        inner: false,
    }];
    let plan = px_split_plan(&c, &page).await?;
    assert!(plan.contains("px_ref_pkey"), "{plan}");
    assert!(!plan.contains("Seq Scan"), "{plan}");
    drop(t);
    Ok(())
}

/// A page crossing from the last values into the null group fills from each branch in turn, and a
/// filter that keeps no row of the null branch never reads the null group while the page fills
/// before it (a plain `UNION ALL` under one `ORDER BY ... LIMIT` read the first row of every branch,
/// the whole null group here).
#[tokio::test]
async fn a_split_page_crosses_into_the_null_group_and_skips_what_it_does_not_need() -> Result {
    let (t, owner, c) = px_many_term().await?;
    let nullable = [true, false, false];
    let valued: i64 = owner
        .query_one(
            "SELECT count(*) FROM px_row WHERE tenant_id = 1 AND m IS NOT NULL",
            &[],
        )
        .await?
        .try_get(0)?;
    let offset = u32::try_from(valued - 4)?;
    let (k, plan) = px_split_page(&c, &px_many_order(), &Cond::True, &nullable, offset, 3).await?;
    assert_eq!(k.branches.len(), 3);
    px_split_served(&plan, 3);
    assert_eq!(
        px_scans(&plan).last(),
        Some(&Some(4.0)),
        "three values, then four nulls:\n{plan}"
    );
    // `state = 3` holds no null `m` (those rows have state 0 or 10).
    let filter = Cond::Cmp {
        col: col("p", "state"),
        op: CmpOp::Eq,
        value: Value::Int(3),
    };
    let (_, plan) = px_split_page(&c, &px_many_order(), &filter, &nullable, 1_000, 3).await?;
    assert_eq!(
        px_scans(&plan).last(),
        Some(&None),
        "the null branch never runs:\n{plan}"
    );
    drop(t);
    Ok(())
}

/// A mixed order on required terms (`n DESC NULLS LAST, id`) over its path index `(n DESC NULLS
/// LAST, id)`: a cursor inside a tie group reads `n = v AND id > i`, then `n < v`, each a range,
/// never the group up to the cursor.
#[tokio::test]
async fn a_mixed_order_reads_its_tie_group_from_the_cursor() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    path_index(&owner, "n", true).await?;
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let order = px_order("n", Dir::Desc);
    let (k, plan) = px_split_page(&c, &order, &Cond::True, &[false, false], 20_020, 2).await?;
    assert_eq!(k.branches.len(), 2, "{:?}", k.branches);
    assert!(
        plan.lines()
            .any(|l| l.contains("Index Cond:") && l.contains("(n = ") && l.contains("(id > ")),
        "the tie group from the cursor on:\n{plan}"
    );
    assert!(plan.contains("px_row__n__0desc__px"), "{plan}");
    assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
    assert!(
        px_scans(&plan).iter().flatten().all(|&r| r <= 7.0),
        "{plan}"
    );
    Ok(())
}

/// A declared order the planner cuts (`m DESC NULLS LAST, n, id` over `(m DESC NULLS LAST, id)`,
/// as for an unindexable `n`): the held run `m` is split, and `n, id` stay nested inside the last
/// branch, which reads the cursor's group of `m` alone and sorts it, never the rows before it.
#[tokio::test]
async fn a_cut_order_splits_its_held_run_and_sorts_one_group() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    path_index(&owner, "m", true).await?;
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let (k, plan) = px_split_page(
        &c,
        &px_many_order(),
        &Cond::True,
        &[true, false, false],
        19_999,
        1,
    )
    .await?;
    assert_eq!(k.branches.len(), 3, "{:?}", k.branches);
    let first = plan
        .lines()
        .position(|l| l.contains("Index Scan") || l.contains("Index Only Scan"))
        .ok_or("no index scan")?;
    let lines: Vec<&str> = plan.lines().collect();
    assert!(lines[first].contains("px_row__m__0desc__px"), "{plan}");
    assert!(
        lines[first + 1].contains("Index Cond:") && lines[first + 1].contains("(m = "),
        "the cursor's group of m:\n{plan}"
    );
    // The group of one `m` (about 50 rows), never the 20,000 before the cursor.
    let read = px_scans(&plan)
        .first()
        .copied()
        .flatten()
        .ok_or("not executed")?;
    assert!(read <= 60.0, "{read} rows:\n{plan}");
    Ok(())
}

/// An all-descending order of never-null terms (`n DESC NULLS FIRST, id DESC NULLS FIRST`) on its
/// ascending twin `(n, id)`, held only read backward: a cursor whose `n` is null (an instance that
/// reads `n` as optional wrote rows the old one sorts first) splits into `n IS NULL AND id < i`,
/// then `n IS NOT NULL`, both read backward, and the page goes on through the values.
#[tokio::test]
async fn a_reversed_twin_is_split_on_its_index_read_backward() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    path_index(&owner, "n", false).await?;
    owner.batch_execute("ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let order = px_reversed(&["n", "id"]);
    let after = [None, Some(Value::Int(1))];
    let k = zn_sql::keyset::split(&order, &after, &[false, false], 2, 9);
    assert_eq!(
        k.branches.last(),
        Some(&Cond::IsNull {
            col: col("p", "n"),
            negated: true
        })
    );
    let page = px_split_read(&order, Cond::True, Some(k));
    let first = px_split_read(&order, Cond::True, None);
    assert_eq!(
        px_split_triples(&c, &page).await?,
        px_split_triples(&c, &first).await?,
        "after a null sorted first, every value"
    );
    let plan = px_split_plan(&c, &page).await?;
    assert!(
        plan.contains("Index Scan Backward using px_row__n__px")
            || plan.contains("Index Only Scan Backward using px_row__n__px"),
        "{plan}"
    );
    assert!(
        !plan.contains("Sort Key: p.n DESC NULLS FIRST, p.id DESC NULLS FIRST\n        ->  Seq"),
        "{plan}"
    );
    assert!(!plan.contains("Seq Scan"), "{plan}");
    Ok(())
}

/// A generic plan (the cursor and the page's size as parameters, `EXPLAIN (GENERIC_PLAN)`) keeps
/// every branch an index scan of the order's index with its range in the index condition.
#[tokio::test]
async fn a_generic_plan_keeps_every_branch_a_range() -> Result {
    let (_t, _owner, c) = px_many_term().await?;
    let after = [
        Some(Value::Int(5)),
        Some(Value::Int(1)),
        Some(Value::Int(9)),
    ];
    let k = zn_sql::keyset::split(&px_many_order(), &after, &[true, false, false], 3, 9);
    let st = zn_sql::render::scoped_read(&px_split_read(&px_many_order(), Cond::True, Some(k)))?;
    let lines: Vec<String> = c
        .simple_query(&format!("EXPLAIN (GENERIC_PLAN, COSTS OFF) {}", st.sql))
        .await?
        .into_iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => r.get(0).map(str::to_owned),
            _ => None,
        })
        .collect();
    let plan = lines.join("\n");
    let scans: Vec<&String> = lines.iter().filter(|l| l.contains("Index")).collect();
    assert!(
        lines
            .iter()
            .filter(|l| l.contains(&format!("using {PX_MANY_INDEX}")))
            .count()
            == 3,
        "{plan}"
    );
    for cond in ["(m = $", "(m < $", "(m IS NULL)"] {
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Index Cond:") && l.contains(cond)),
            "{cond}:\n{plan}"
        );
    }
    assert!(!scans.is_empty() && !plan.contains("Seq Scan"), "{plan}");
    Ok(())
}

/// Items of `tenant` whose `(id, group)` pair is one of `pairs`, by id: the version guard's shape
/// (docs/decisions.md 3.1, build step 1) on a column every item has.
fn items_at(tenant: i64, pairs: &[(i64, i64)]) -> Select {
    Select {
        tenant: TenantId(tenant),
        from: table("demo_item", "l"),
        columns: vec![col("l", "id"), col("l", "group")],
        filter: Cond::RowIn {
            cols: vec![col("l", "id"), col("l", "group")],
            rows: pairs
                .iter()
                .map(|(i, g)| vec![Value::Int(*i), Value::Int(*g)])
                .collect(),
        },
        order: vec![OrderBy {
            col: col("l", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    }
}

#[tokio::test]
async fn a_row_membership_reads_a_page_of_pairs_through_the_key() -> Result {
    // 100,000 more items in tenant 1, so a page of 1,000 pairs is 1% of its rows, as an import's
    // page is of a large table.
    let more = "INSERT INTO demo_item (tenant_id, name, \"group\") \
         SELECT 1, 'm' || g, 1 + g % 2 FROM generate_series(1, 100000) g; ANALYZE demo_item;";
    let t = TestDb::new("sql", &format!("{}{MORE_ROWS}{more}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    // Tenant 1's pairs as they are, read as tenant 1 like every scoped read.
    let all = scoped_select(&items_at(1, &[]))?;
    assert!(all.sql.contains("FALSE"), "{}", all.sql);
    let st = scoped_select(&Select {
        filter: Cond::True,
        ..items_at(1, &[])
    })?;
    let pairs: Vec<(i64, i64)> = query(&c, &st.sql, &texts(&st))
        .await?
        .iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get::<_, Option<i64>>(1)?.unwrap_or(0))))
        .collect::<Result<_>>()?;
    assert_eq!(pairs.len(), 102_003);
    for n in [10_usize, 1000] {
        let mut asked: Vec<(i64, i64)> = pairs.iter().step_by(2).take(n).copied().collect();
        let want = asked.clone();
        // A stale pair (its group moved) and tenant 2's first item: neither comes back.
        asked.push((pairs[1].0, pairs[1].1 + 10));
        asked.push((4, 3));
        let st = scoped_select(&items_at(1, &asked))?;
        let params = texts(&st);
        let got: Vec<(i64, i64)> = query(&c, &st.sql, &params)
            .await?
            .iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
            .collect::<Result<_>>()?;
        assert_eq!(got, want, "{n} pairs");
        let plan: Vec<String> = query(&c, &format!("EXPLAIN (COSTS OFF) {}", st.sql), &params)
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?;
        let plan = plan.join("\n");
        assert!(plan.contains("using demo_item_pkey"), "{n} pairs:\n{plan}");
        assert!(
            !plan.contains("Seq Scan on demo_item"),
            "{n} pairs:\n{plan}"
        );
    }
    Ok(())
}

/// The list index of an `=` condition (docs/decisions.md section 5 "Indexes for declared paths",
/// *Filter in the default order*): the matching rows sit at the end of the default order
/// (`n DESC NULLS LAST, id`), so its own index is walked past every other row, and
/// `(tenant_id, column, id)` cannot give the order. `(tenant_id, column, n DESC NULLS LAST, id)`
/// reads the page alone. `state` stands for a declared filter and `m` for a rule's column.
#[tokio::test]
async fn a_list_index_reads_a_skewed_equality_filter_without_walking_the_order() -> Result {
    let schema = PX_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    owner
        .batch_execute("UPDATE px_row SET state = 100, m = 5000 WHERE n < 50")
        .await?;
    let listed = |column: &str| {
        zn_sql::ddl::DdlOp::CreateIndex(zn_sql::ddl::Index {
            name: px_ident(&format!("px_row__{column}__n__0desc__px")),
            table: px_ident("px_row"),
            columns: ["tenant_id", column, "n", "id"].map(px_ident).to_vec(),
            unique: false,
            desc_nulls_last: vec![px_ident("n")],
        })
    };
    path_index(&owner, "n", true).await?;
    for column in ["state", "m"] {
        path_index(&owner, column, false).await?;
    }
    owner.batch_execute("VACUUM ANALYZE px_row").await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let explain = async |column: &str, value: i64| -> Result<String> {
        let rule = Cond::Cmp {
            col: col("p", column),
            op: CmpOp::Eq,
            value: Value::Int(value),
        };
        let st = scoped_select(&px_select(rule, px_order("n", Dir::Desc), None))?;
        let sql = format!(
            "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {}",
            st.sql
        );
        let lines: Vec<String> = query(&c, &sql, &texts(&st))
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?;
        Ok(lines.join("\n"))
    };
    // The most rows any filter of the plan threw away.
    let removed = |plan: &str| {
        plan.lines()
            .filter_map(|l| l.trim().strip_prefix("Rows Removed by Filter: "))
            .filter_map(|n| n.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
    };
    for (column, value) in [("state", 100), ("m", 5000)] {
        let before = explain(column, value).await?;
        assert!(
            removed(&before) > 10_000,
            "{column}: without the list index the order is walked:\n{before}"
        );
        for statement in listed(column).statements() {
            owner.batch_execute(&statement).await?;
        }
        owner.batch_execute("ANALYZE px_row").await?;
        let after = explain(column, value).await?;
        let index = format!("px_row__{column}__n__0desc__px");
        assert!(
            after.contains(&format!("Index Scan using {index} on px_row"))
                || after.contains(&format!("Index Only Scan using {index} on px_row")),
            "{column}:\n{after}"
        );
        assert!(!after.contains("Sort"), "no sort:\n{after}");
        assert_eq!(removed(&after), 0, "{column}:\n{after}");
    }
    Ok(())
}

// ── A negated `EXISTS` of a read is an anti join (docs/decisions.md section 4 "Filters", #989) ──

/// 50,000 rows pointing at 20,000 targets, a tenth of the rows at none; every eleventh of both is
/// tenant 2's, and every odd target has state 1. A row of tenant 1 pointing at a target id of tenant 2
/// points at nothing it can see, so the tables have no foreign key.
const NEGATED_ROWS: &str = r"
CREATE TABLE ng_target (
  tenant_id bigint NOT NULL,
  id bigint NOT NULL,
  state int4 NOT NULL,
  PRIMARY KEY (tenant_id, id)
);
CREATE TABLE ng_row (
  tenant_id bigint NOT NULL,
  id bigint NOT NULL,
  target bigint,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE ng_target ENABLE ROW LEVEL SECURITY;
ALTER TABLE ng_target FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON ng_target USING ({policy}) WITH CHECK ({policy});
ALTER TABLE ng_row ENABLE ROW LEVEL SECURITY;
ALTER TABLE ng_row FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON ng_row USING ({policy}) WITH CHECK ({policy});
INSERT INTO ng_target SELECT 1 + (g % 11 = 0)::int, g, g % 2 FROM generate_series(1, 20000) g;
INSERT INTO ng_row
  SELECT 1 + (g % 11 = 0)::int, g, CASE WHEN g % 10 = 0 THEN NULL ELSE 1 + g % 20000 END
  FROM generate_series(1, 50000) g;
ANALYZE ng_target;
ANALYZE ng_row;
";

/// A page whose filter is `Not` around an `Exists` probes the target of each row it reads by the
/// target's key and reads no other target. As `(EXISTS (...)) IS NOT TRUE` it was a hashed subplan over
/// every matching target (9,091 here) before the first row. Without a limit it is an anti join too, and
/// both answer the rows whose target is empty, unseen or in another state.
#[tokio::test]
async fn a_negated_exists_is_an_anti_join_that_reads_no_target_it_does_not_need() -> Result {
    let schema = NEGATED_ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", setup())).await?;
    let (c, conn) = tokio_postgres::connect(t.app_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let rows = |limit: Option<u32>| Select {
        tenant: TenantId(1),
        from: table("ng_row", "r"),
        columns: vec![col("r", "id")],
        filter: Cond::Not(Box::new(Cond::Exists(Box::new(Exists {
            from: table("ng_target", "s"),
            join: vec![(col("s", "id"), col("r", "target"))],
            filter: Cond::Cmp {
                col: col("s", "state"),
                op: CmpOp::Eq,
                value: Value::Int(1),
            },
        })))),
        order: vec![OrderBy {
            col: col("r", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit,
        offset: None,
    };
    let want: Vec<i64> = (1..=50_000_i64)
        .filter(|g| g % 11 != 0)
        .filter(|g| {
            let target = 1 + g % 20_000;
            g % 10 == 0 || target % 11 == 0 || target % 2 == 0
        })
        .collect();
    assert_eq!(want.len(), 29_091);
    for (limit, take) in [(Some(50), 50), (None, want.len())] {
        let st = scoped_select(&rows(limit))?;
        let got: Vec<i64> = query(&c, &st.sql, &texts(&st))
            .await?
            .iter()
            .map(|r| r.try_get(0))
            .collect::<std::result::Result<_, _>>()?;
        assert_eq!(got, want[..take], "limit {limit:?}");
        let plan = px_plan(&c, &rows(limit)).await?;
        assert!(plan.contains("Anti Join"), "limit {limit:?}:\n{plan}");
        assert!(!plan.contains("SubPlan"), "limit {limit:?}:\n{plan}");
        if limit.is_some() {
            assert!(
                plan.contains("using ng_target_pkey on ng_target"),
                "the page probes the key:\n{plan}"
            );
            assert!(!plan.contains("Seq Scan"), "{plan}");
        }
    }
    Ok(())
}
