//! Keyset pages split by runs, walked live (docs/decisions.md section 3 "Keyset pages split by
//! runs"): over random data with ties and nulls in three columns, orders of every class are walked
//! page by page with page sizes 1 to 7 and split budgets 1 (the nested form), 3 and 61 (every run
//! split), each walk returning exactly the ids of one `ORDER BY` of the whole tenant, the unsplit
//! SQL. One order declares a column never null that holds nulls: the walk from a null cursor value
//! sorted first reaches every value after it.
mod common;

use std::error::Error;

use common::{col, table};
use zn_sql::query::{Cond, Dir, Names, OrderBy, Read, Select, TenantId, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// 140 rows of tenant 1 and 20 of tenant 2: `a`, `b`, `c` each null or one of three values,
/// spread by a fixed scramble so ties and nulls fall everywhere.
const ROWS: &str = r"
CREATE TABLE kw_row (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  a int4,
  b int4,
  c int4,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE kw_row ENABLE ROW LEVEL SECURITY;
ALTER TABLE kw_row FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON kw_row USING ({policy}) WITH CHECK ({policy});
INSERT INTO kw_row (tenant_id, a, b, c)
  SELECT 1 + (g % 8 = 0)::int,
    NULLIF((g * 7919) % 4, 3), NULLIF((g * 104729) % 4, 0), NULLIF((g * 1299709 + g / 5) % 4, 1)
  FROM generate_series(1, 160) g;
";

fn term(name: &str, dir: Dir, nulls_first: bool) -> OrderBy {
    OrderBy {
        col: col("k", name),
        dir,
        nulls_first,
    }
}

/// The orders walked, with each term's nullability as the reader declares it: one nullable term,
/// a mixed order, nullable terms in both directions, a run of two then a turn, all three nullable,
/// and the all-descending order of a column declared never null that holds nulls (sorted nulls
/// first, as the compiler writes such an order).
fn orders() -> Vec<(Vec<OrderBy>, Vec<bool>)> {
    let (asc, desc) = (Dir::Asc, Dir::Desc);
    vec![
        (
            vec![term("a", desc, false), term("id", asc, false)],
            vec![true, false],
        ),
        (
            vec![
                term("a", asc, false),
                term("b", desc, false),
                term("id", asc, false),
            ],
            vec![true, true, false],
        ),
        (
            vec![
                term("c", desc, false),
                term("b", desc, false),
                term("id", desc, false),
            ],
            vec![true, true, false],
        ),
        (
            vec![
                term("a", asc, false),
                term("b", asc, false),
                term("c", asc, false),
                term("id", asc, false),
            ],
            vec![true, true, true, false],
        ),
        (
            vec![term("a", desc, true), term("id", desc, true)],
            vec![false, false],
        ),
    ]
}

/// A page of tenant 1 in `order` after `keyset`, `limit` rows of `(a, b, c, id)`.
fn page(order: &[OrderBy], keyset: Option<zn_sql::query::Keyset>, limit: u32) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("kw_row", "k"),
            columns: vec![col("k", "a"), col("k", "b"), col("k", "c"), col("k", "id")],
            filter: Cond::True,
            order: order.to_vec(),
            limit: Some(limit),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: Names::default(),
        keyset: keyset.map(Box::new),
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Int(n)) => Some(*n),
        _ => None,
    }
}

#[tokio::test]
async fn every_walk_of_every_split_is_the_whole_order_once() -> Result {
    let schema = ROWS.replace("{policy}", zn_sql::TENANT_POLICY_EXPR);
    let t = TestDb::new("sql", &format!("{}{schema}", common::setup())).await?;
    let db = t.db();
    let at = |name: &str| match name {
        "a" => 0,
        "b" => 1,
        "c" => 2,
        _ => 3,
    };
    let mut pages = 0_u32;
    for (order, nullable) in orders() {
        let whole = db.read(&page(&order, None, 1000)).await?;
        let want: Vec<i64> = whole
            .rows
            .iter()
            .filter_map(|r| int(r.columns[3].as_ref()))
            .collect();
        assert_eq!(want.len(), 140, "{order:?}");
        for size in 1..=7_u32 {
            for budget in [1, 3, 61] {
                let mut found = Vec::new();
                let mut keyset = None;
                loop {
                    let rows = db.read(&page(&order, keyset.take(), size)).await?.rows;
                    pages += 1;
                    found.extend(rows.iter().filter_map(|r| int(r.columns[3].as_ref())));
                    let Some(last) = rows.last() else {
                        break;
                    };
                    if rows.len() < usize::try_from(size)? {
                        break;
                    }
                    let after: Vec<Option<Value>> = order
                        .iter()
                        .map(|o| last.columns[at(o.col.column.as_str())].clone())
                        .collect();
                    keyset = Some(zn_sql::keyset::split(
                        &order,
                        &after,
                        &nullable,
                        order.len(),
                        budget,
                    ));
                }
                assert_eq!(found, want, "{order:?} by {size} at {budget}");
            }
        }
    }
    assert!(pages > 5_000, "{pages}");
    Ok(())
}
