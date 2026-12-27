//! Parameters declared with the type of their cast (`zn_sql::param`, docs/decisions.md 3 "Values
//! travel as text parameters with declared types", #824), against Postgres 18 through the binding
//! production uses (`common::executed_plan` binds with `zn_sql::param::typed`):
//!
//! 1. a day in a zone (`Cond::Local`) on an unindexed column is a Filter over two instant constants
//!    in a custom plan: `timezone()` is folded while planning, no text left to parse per row;
//! 2. a date list and an id list in a Filter are array constants, no text cast left per row;
//! 3. the same statements prepared with the declared types and run on a generic plan answer the
//!    same rows as the custom plan;
//! 4. a one-day range on a table partitioned by month is pruned while planning: one partition in the
//!    plan, none removed at executor start;
//! 5. a value its type refuses (a 30 February, a thirteenth month) fails at Bind with the same code
//!    as before and the value in no text of the error.
mod common;

use std::error::Error;
use std::fmt::Write as _;
use std::sync::Arc;

use common::{col, firsts, items, setup, table};
use zn_sql::query::{CmpOp, Cond, Dir, LocalTime, OrderBy, Select, Statement, TenantId, Value};
use zn_sql::render::scoped_select;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// What a text cast left in a plan looks like: the input function's argument.
const TEXT_CAST: &str = "::cstring";

/// The setup with `rows` more items of tenant 1, an hour apart from 2026-06-01 (`seen`) and a day
/// apart (`due`, cycling over 60 days), alternating groups 1 and 2, nothing indexed but the keys;
/// and `demo_log`, partitioned by month over 2026 with the tenant policy, a row a day.
fn schema(rows: u32) -> String {
    let mut sql = setup();
    let _ = write!(
        sql,
        "INSERT INTO demo_item (tenant_id, name, seen, due, \"group\") SELECT 1, 'n' || g, \
         timestamptz '2026-06-01 00:00:00+00' + g * interval '1 hour', \
         date '2026-06-01' + (g % 60), 1 + g % 2 FROM generate_series(1, {rows}) g;\n\
         ANALYZE demo_item;\n\
         CREATE TABLE demo_log (tenant_id bigint NOT NULL, id bigint NOT NULL, \
         at timestamptz NOT NULL, PRIMARY KEY (tenant_id, at, id)) PARTITION BY RANGE (at);\n"
    );
    for m in 1..=12 {
        let next = if m == 12 {
            "2027-01-01".to_owned()
        } else {
            format!("2026-{:02}-01", m + 1)
        };
        let _ = writeln!(
            sql,
            "CREATE TABLE demo_log_{m:02} PARTITION OF demo_log \
             FOR VALUES FROM ('2026-{m:02}-01') TO ('{next}');"
        );
    }
    let _ = write!(
        sql,
        "ALTER TABLE demo_log ENABLE ROW LEVEL SECURITY;\n\
         ALTER TABLE demo_log FORCE ROW LEVEL SECURITY;\n\
         CREATE POLICY tenant ON demo_log USING ({p}) WITH CHECK ({p});\n\
         INSERT INTO demo_log SELECT 1, g, timestamptz '2026-01-01 12:00:00+00' + g * interval '1 day' \
         FROM generate_series(0, 360) g;\n\
         ANALYZE demo_log;\n",
        p = zn_sql::TENANT_POLICY_EXPR
    );
    sql
}

/// `l.seen` within the day `day` to `next` in Berlin.
fn berlin_day(day: &str, next: &str) -> Cond {
    let at = |local: &str| LocalTime {
        local: local.to_owned(),
        zone: Arc::from("Europe/Berlin"),
    };
    Cond::And(vec![
        Cond::Local {
            col: col("l", "seen"),
            op: CmpOp::Ge,
            at: at(day),
        },
        Cond::Local {
            col: col("l", "seen"),
            op: CmpOp::Lt,
            at: at(next),
        },
    ])
}

/// `l.due` one of three days and `l.group` one of 1 and 3.
fn listed() -> Cond {
    Cond::And(vec![
        Cond::In {
            col: col("l", "due"),
            values: ["2026-06-02", "2026-06-10", "2026-07-01"]
                .map(|d| Value::Date(d.to_owned()))
                .to_vec(),
            negated: false,
        },
        Cond::In {
            col: col("l", "group"),
            values: vec![Value::Int(1), Value::Int(3)],
            negated: false,
        },
    ])
}

/// The Filter lines of `plan`, joined.
fn filters(plan: &[String]) -> String {
    plan.iter()
        .filter(|l| l.contains("Filter"))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_day_in_a_zone_is_folded_to_two_instants_in_a_custom_plan() -> Result {
    let t = TestDb::new("sql", &schema(2_000)).await?;
    let st = scoped_select(&items(1, &["name"], berlin_day("2026-06-10", "2026-06-11")))?;
    let plan = common::executed_plan(t.app_url(), Some(TenantId(1)), &st).await?;
    let text = plan.join("\n");
    let filter = filters(&plan);
    assert!(
        filter.contains("seen >= '2026-06-09 22:00:00+00'::timestamp with time zone")
            && filter.contains("seen < '2026-06-10 22:00:00+00'::timestamp with time zone"),
        "{text}"
    );
    assert!(!text.contains("timezone("), "{text}");
    assert!(!text.contains(TEXT_CAST), "{text}");
    // And it answers the day: 24 hours of rows.
    let rows = t
        .db()
        .select(&items(1, &["name"], berlin_day("2026-06-10", "2026-06-11")))
        .await?;
    assert_eq!(rows.len(), 24);
    Ok(())
}

#[tokio::test]
async fn lists_in_a_filter_are_array_constants() -> Result {
    let t = TestDb::new("sql", &schema(2_000)).await?;
    let st = scoped_select(&items(1, &["name"], listed()))?;
    let plan = common::executed_plan(t.app_url(), Some(TenantId(1)), &st).await?;
    let text = plan.join("\n");
    let filter = filters(&plan);
    assert!(
        filter.contains("'{2026-06-02,2026-06-10,2026-07-01}'::date[]"),
        "{text}"
    );
    assert!(filter.contains("'{1,3}'::bigint[]"), "{text}");
    assert!(!text.contains(TEXT_CAST), "{text}");
    Ok(())
}

/// `st` prepared with the types the production binder declares and run on a generic plan in a
/// transaction for tenant 1: the first column of every row.
async fn generic(url: &str, st: &Statement) -> Result<Vec<Option<String>>> {
    let (mut c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let tx = c.transaction().await?;
    tx.batch_execute(&format!(
        "SELECT set_config('{}', '1', true), \
         set_config('plan_cache_mode', 'force_generic_plan', true)",
        zn_sql::TENANT_SETTING
    ))
    .await?;
    let bound = zn_sql::param::texts(&st.params);
    let types: Vec<_> = zn_sql::param::typed(&bound, &st.sql)
        .into_iter()
        .map(|(_, ty)| ty)
        .collect();
    let prepared = tx.prepare_typed(&st.sql, &types).await?;
    assert_eq!(prepared.params(), types.as_slice());
    let rows = tx.query(&prepared, &zn_sql::param::untyped(&bound)).await?;
    let names = rows
        .iter()
        .map(|r| r.try_get::<_, Option<String>>(0))
        .collect::<std::result::Result<_, _>>()?;
    tx.rollback().await?;
    Ok(names)
}

#[tokio::test]
async fn a_generic_plan_answers_what_the_custom_plan_answers() -> Result {
    let t = TestDb::new("sql", &schema(2_000)).await?;
    for filter in [berlin_day("2026-06-10", "2026-06-11"), listed()] {
        let select = items(1, &["name"], filter);
        let custom = firsts(t.db().select(&select).await?);
        assert_ne!(custom, Vec::<Option<Value>>::new());
        let st = scoped_select(&select)?;
        let generic = generic(t.app_url(), &st).await?;
        let custom: Vec<Option<String>> = custom
            .into_iter()
            .map(|v| match v {
                Some(Value::Text(s)) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(generic, custom, "{}", st.sql);
    }
    Ok(())
}

#[tokio::test]
async fn a_one_day_range_is_pruned_to_one_partition_while_planning() -> Result {
    let t = TestDb::new("sql", &schema(0)).await?;
    let at = |s: &str| Value::Timestamp(s.to_owned());
    let select = Select {
        tenant: TenantId(1),
        from: table("demo_log", "g"),
        columns: vec![col("g", "id")],
        filter: Cond::And(vec![
            Cond::Cmp {
                col: col("g", "at"),
                op: CmpOp::Ge,
                value: at("2026-03-15T00:00:00Z"),
            },
            Cond::Cmp {
                col: col("g", "at"),
                op: CmpOp::Lt,
                value: at("2026-03-16T00:00:00Z"),
            },
        ]),
        order: vec![OrderBy {
            col: col("g", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    };
    let st = scoped_select(&select)?;
    let plan = common::executed_plan(t.app_url(), Some(TenantId(1)), &st).await?;
    let text = plan.join("\n");
    assert!(!text.contains("Subplans Removed"), "{text}");
    // The partitions the plan names, whatever its scan nodes (an index scan, or a bitmap heap scan
    // over a bitmap index scan, names the partition once and its index `demo_log_NN_..` apart).
    let scanned: std::collections::BTreeSet<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| {
            w.strip_prefix("demo_log_")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    assert_eq!(
        scanned,
        std::collections::BTreeSet::from(["demo_log_03"]),
        "{text}"
    );
    let rows = t.db().select(&select).await?;
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_value_its_type_refuses_fails_at_bind_with_the_same_code_and_never_shows() -> Result {
    let t = TestDb::new("sql", &schema(0)).await?;
    for (filter, canary, code) in [
        (
            Cond::Cmp {
                col: col("l", "due"),
                op: CmpOp::Eq,
                value: Value::Date("2026-02-30".to_owned()),
            },
            "2026-02-30",
            "22008",
        ),
        (
            Cond::Cmp {
                col: col("l", "seen"),
                op: CmpOp::Lt,
                value: Value::Timestamp("2026-13-01T00:00:00Z".to_owned()),
            },
            "2026-13-01",
            "22008",
        ),
        (
            Cond::Cmp {
                col: col("l", "due"),
                op: CmpOp::Eq,
                value: Value::Date("zq-not-a-date".to_owned()),
            },
            "zq-not-a-date",
            "22007",
        ),
        // An `int8` value is an `i64` and always well formed; a malformed number is a decimal.
        (
            Cond::Cmp {
                col: col("l", "amount"),
                op: CmpOp::Gt,
                value: Value::Decimal("12zq9".to_owned()),
            },
            "12zq9",
            "22P02",
        ),
    ] {
        let err = t
            .db()
            .select(&items(1, &["name"], filter))
            .await
            .err()
            .ok_or("a refused value answered")?;
        let shown = format!("{err} {err:?}");
        assert!(shown.contains(code), "{shown}");
        assert!(!shown.contains(canary), "{shown}");
    }
    Ok(())
}
