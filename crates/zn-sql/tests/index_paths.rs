//! The index path gate (docs/decisions.md 5 "Indexes for declared paths", *Leakproof comparisons*, #982): under
//! forced row-level security Postgres takes a condition as an index condition only when its comparison is
//! leakproof, so an index on a declared path serves a type only when the type's comparisons are. Every column type
//! gets a table with the path's index `(tenant_id, column, id)`, and every condition the query model compares that
//! column with is rendered by zn-sql and explained as the application role: the column must be in `Index Cond`.
//!
//! A type, an operator, a condition or a value kind added to zn-sql does not compile here until it is placed: every
//! list below comes from a `match` without `_`.
mod common;

use std::error::Error;

use common::{col, id, table};
use tokio_postgres::{Client, NoTls};
use zn_sql::ddl::{
    AppRole, Column, ColumnType, CreateTable, DdlOp, Index, PrimaryKey, TableColumn,
};
use zn_sql::query::{CmpOp, Cond, Exists, LocalTime, Select, Statement, TenantId, Value};
use zn_sql::render::scoped_select;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

// ── The lists ──

/// To fix: a declared path over these reads every row of the tenant, though its index holds the column. Each with
/// the issue that fixes it. A type here whose comparisons reach the index fails the test, so an entry never
/// outlives its reason.
const OPEN: [(ColumnType, &str); 2] = [
    (ColumnType::Numeric(None), "#982"),
    (ColumnType::Numeric(Some((12, 2))), "#982"),
];

/// Never a path, each with the reason. Nothing to fix, but held to it like [`OPEN`].
const NEVER: [(ColumnType, &str); 2] = [
    (
        ColumnType::Jsonb,
        "jsonb comparisons are not leakproof, and the planner indexes no json or file field",
    ),
    (
        ColumnType::Int4Array,
        "array comparisons are not leakproof, and no field kind maps to int4[]: framework tables read it by row",
    ),
];

/// A function answering every entry of a list, and one naming an entry's variant, both from the same rows: the
/// `match` has no `_`, so a new variant of the type needs a row, and a row is an entry.
macro_rules! every {
    ($(#[$doc:meta])* $list:ident, $name:ident: $of:ty => $entry:ty {
        $($variant:pat => [$($e:expr),+ $(,)?]),+ $(,)?
    }) => {
        $(#[$doc])*
        fn $list() -> Vec<$entry> {
            vec![$($($e),+),+]
        }

        fn $name(of: $of) -> &'static str {
            match of {
                $($variant => stringify!($variant)),+
            }
        }
    };
}

every! {
    /// Every operator of a comparison.
    ops, op_name: CmpOp => CmpOp {
        CmpOp::Eq => [CmpOp::Eq],
        CmpOp::Ne => [CmpOp::Ne],
        CmpOp::Lt => [CmpOp::Lt],
        CmpOp::Le => [CmpOp::Le],
        CmpOp::Gt => [CmpOp::Gt],
        CmpOp::Ge => [CmpOp::Ge],
    }
}

/// A column type with the rows its table holds and the values its column is compared with.
struct Sample {
    ty: ColumnType,
    /// The value of row `g` (from 1), as SQL.
    row: &'static str,
    /// Two values some row holds; `None` for a type no [`Value`] binds to, whose column is compared only with
    /// another column.
    values: Option<[Value; 2]>,
}

fn sample(ty: ColumnType, row: &'static str, values: Option<[Value; 2]>) -> Sample {
    Sample { ty, row, values }
}

every! {
    /// Every column type.
    samples, type_name: ColumnType => Sample {
        ColumnType::Text => [sample(
            ColumnType::Text,
            "'v' || g",
            Some(["v7", "v9"].map(|v| Value::Text(v.to_owned()))),
        )],
        ColumnType::Boolean => [sample(
            ColumnType::Boolean,
            "g % 2 = 0",
            Some([false, true].map(Value::Bool)),
        )],
        ColumnType::Bigint => [sample(ColumnType::Bigint, "g", Some([7, 9].map(Value::Int)))],
        ColumnType::Numeric(_) => [
            sample(
                ColumnType::Numeric(None),
                "g + 0.5",
                Some(["7.5", "9.5"].map(|v| Value::Decimal(v.to_owned()))),
            ),
            sample(
                ColumnType::Numeric(Some((12, 2))),
                "g + 0.25",
                Some(["7.25", "9.25"].map(|v| Value::Decimal(v.to_owned()))),
            ),
        ],
        ColumnType::Date => [sample(
            ColumnType::Date,
            "date '2020-01-01' + g",
            Some(["2020-01-08", "2020-01-10"].map(|v| Value::Date(v.to_owned()))),
        )],
        ColumnType::Timestamptz => [sample(
            ColumnType::Timestamptz,
            "timestamptz '2020-01-01T00:00:00Z' + g * interval '1 hour'",
            Some(
                ["2020-01-01T07:00:00Z", "2020-01-01T09:00:00Z"]
                    .map(|v| Value::Timestamp(v.to_owned())),
            ),
        )],
        ColumnType::Jsonb => [sample(
            ColumnType::Jsonb,
            "to_jsonb(g)",
            Some([7_i64, 9].map(|v| Value::Json(v.into()))),
        )],
        ColumnType::Bytea => [sample(ColumnType::Bytea, "int8send(g)", None)],
        ColumnType::Int4Array => [sample(ColumnType::Int4Array, "ARRAY[g]", None)],
    }
}

/// The type of the columns a value of this kind is compared with; `None` for `float8`, which no column type holds.
/// No `_`: a new value kind is placed here, and in the sample of its type.
fn column_of(value: &Value) -> Option<ColumnType> {
    match value {
        Value::Bool(_) => Some(ColumnType::Boolean),
        Value::Int(_) => Some(ColumnType::Bigint),
        Value::Float(_) => None,
        Value::Text(_) => Some(ColumnType::Text),
        Value::Decimal(_) => Some(ColumnType::Numeric(None)),
        Value::Date(_) => Some(ColumnType::Date),
        Value::Timestamp(_) => Some(ColumnType::Timestamptz),
        Value::Json(_) => Some(ColumnType::Jsonb),
    }
}

/// What an index gives a condition on its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// A comparison: an index condition when the type's comparison is leakproof.
    Compares,
    /// A null test: an index condition for every type, since it calls no function of the type.
    NullTest,
    /// Never an index condition, whatever the type.
    Never,
}

/// No `_`: a new operator or condition is placed here, and a new condition gets its case in [`cases`].
fn want(cond: &Cond) -> Want {
    match cond {
        Cond::Cmp { op, .. } | Cond::Row { op, .. } | Cond::Local { op, .. } => match op {
            CmpOp::Eq | CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => Want::Compares,
            // `IS DISTINCT FROM`, which no index serves.
            CmpOp::Ne => Want::Never,
        },
        Cond::In { negated: false, .. } | Cond::RowIn { .. } | Cond::Exists(_) => Want::Compares,
        Cond::IsNull { .. } => Want::NullTest,
        // `<> ALL`; and `LIKE`, whose function is not leakproof, a prefix included.
        Cond::In { negated: true, .. } | Cond::Like { .. } => Want::Never,
        // Made of other conditions, or the delete jobs' own statement, whose plans tests/cascade_job.rs holds.
        Cond::True | Cond::False | Cond::And(_) | Cond::Or(_) | Cond::Not(_) | Cond::Cascade(_) => {
            panic!("no comparison of a column: {cond:?}")
        }
    }
}

/// Every condition on the column `stored` of `name` that the query model writes for the sample's type.
fn cases(name: &str, sample: &Sample) -> Vec<(String, Cond)> {
    let stored = || col("p", "stored");
    let mut out = Vec::new();
    for negated in [false, true] {
        out.push((
            format!("IsNull negated={negated}"),
            Cond::IsNull {
                col: stored(),
                negated,
            },
        ));
    }
    out.push((
        "Exists".to_owned(),
        Cond::Exists(Box::new(Exists {
            from: table(name, "s"),
            join: vec![(col("s", "stored"), stored())],
            filter: Cond::True,
        })),
    ));
    let Some([value, other]) = &sample.values else {
        return out;
    };
    for op in ops() {
        out.push((
            format!("Cmp {}", op_name(op)),
            Cond::Cmp {
                col: stored(),
                op,
                value: value.clone(),
            },
        ));
        out.push((
            format!("Row {}", op_name(op)),
            Cond::Row {
                terms: vec![(stored(), value.clone()), (col("p", "id"), Value::Int(7))],
                op,
            },
        ));
        if sample.ty == ColumnType::Timestamptz {
            out.push((
                format!("Local {}", op_name(op)),
                Cond::Local {
                    col: stored(),
                    op,
                    at: LocalTime {
                        local: "2020-01-02".to_owned(),
                        zone: std::sync::Arc::from("Europe/Berlin"),
                    },
                },
            ));
        }
    }
    for negated in [false, true] {
        out.push((
            format!("In negated={negated}"),
            Cond::In {
                col: stored(),
                values: vec![value.clone(), other.clone()],
                negated,
            },
        ));
    }
    out.push((
        "RowIn".to_owned(),
        Cond::RowIn {
            cols: vec![stored(), col("p", "id")],
            rows: vec![
                vec![value.clone(), Value::Int(7)],
                vec![other.clone(), Value::Int(9)],
            ],
        },
    ));
    if sample.ty == ColumnType::Text {
        out.push((
            "Like".to_owned(),
            Cond::Like {
                col: stored(),
                pattern: "v7%".to_owned(),
                case_insensitive: false,
                negated: false,
            },
        ));
    }
    out
}

// ── The tables and the plans ──

/// The planner's choices that would hide whether a condition can be an index condition: a scan or a join that needs
/// no index. The path's index is the only one of its table.
const INDEX_ONLY: &str = "SET enable_seqscan = off; SET enable_bitmapscan = off; \
     SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off";

struct Paths {
    /// The application role, which row-level security filters.
    app: Client,
    /// The owner: in development and CI a superuser, which it does not.
    owner: Client,
    /// Each sample with its table.
    tables: Vec<(String, Sample)>,
    /// Dropped last: it drops the database.
    _db: TestDb,
}

async fn connect(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

/// A table per sample, `path_<n>`: `(tenant_id, id, stored)` as the schema planner creates a tenant table
/// (row-level security forced, the tenant policy, the application role's grants), 1,000 rows in each of two tenants,
/// and `path_<n>__px` on `(tenant_id, stored, id)`. Without its primary key, so a plan that leaves `stored` out of
/// the index condition says that the condition cannot be one, never that another index was cheaper.
async fn paths() -> Result<Paths> {
    let db = TestDb::new("sql", "SELECT 1").await?;
    let owner = connect(db.owner_url()).await?;
    let app_role = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app_role = AppRole::new(id(&app_role))?;
    let mut tables = Vec::new();
    for (n, sample) in samples().into_iter().enumerate() {
        let name = format!("path_{n}");
        let key = PrimaryKey {
            name: id(&format!("{name}__pk")),
            columns: vec![id("tenant_id"), id("id")],
        };
        let column = |name: &str, ty: ColumnType, not_null: bool| {
            TableColumn::Plain(Column {
                name: id(name),
                ty,
                not_null,
                default: None,
            })
        };
        let ops = [
            DdlOp::CreateTable(CreateTable {
                table: id(&name),
                columns: vec![
                    column("tenant_id", ColumnType::Bigint, true),
                    column("id", ColumnType::Bigint, true),
                    column("stored", sample.ty, false),
                ],
                primary_key: key.clone(),
                checks: Vec::new(),
                app_role: app_role.clone(),
            }),
            DdlOp::DropConstraint {
                table: id(&name),
                name: key.name,
            },
            DdlOp::CreateIndex(Index {
                name: id(&format!("{name}__px")),
                table: id(&name),
                columns: vec![id("tenant_id"), id("stored"), id("id")],
                unique: false,
                desc_nulls_last: Vec::new(),
            }),
        ];
        for op in ops {
            owner.batch_execute(&op.unit()).await?;
        }
        owner
            .batch_execute(&format!(
                "INSERT INTO {name} (tenant_id, id, stored) \
                 SELECT 1 + g % 2, g, {} FROM generate_series(1, 2000) g; ANALYZE {name}",
                sample.row
            ))
            .await?;
        tables.push((name, sample));
    }
    let app = connect(db.app_url()).await?;
    for client in [&app, &owner] {
        client.batch_execute(INDEX_ONLY).await?;
    }
    Ok(Paths {
        app,
        owner,
        tables,
        _db: db,
    })
}

/// The scoped read of tenant 1's rows of `name` that `filter` matches.
fn read(name: &str, filter: Cond) -> Result<Statement> {
    Ok(scoped_select(&Select {
        tenant: TenantId(1),
        from: table(name, "p"),
        columns: vec![col("p", "id")],
        filter,
        order: Vec::new(),
        limit: None,
        offset: None,
    })?)
}

/// The plan of `st`, its parameters bound as the handle binds them.
async fn plan(c: &Client, st: &Statement) -> Result<Vec<String>> {
    let sql = format!("EXPLAIN (COSTS OFF) {}", st.sql);
    let params = zn_sql::param::texts(&st.params);
    Ok(c.query_typed(&sql, &zn_sql::param::typed(&params, &sql))
        .await?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?)
}

/// Whether the plan has the path's column in an index condition.
fn on_index(plan: &[String]) -> bool {
    plan.iter()
        .any(|l| l.trim_start().starts_with("Index Cond:") && l.contains("stored"))
}

/// Why `ty` is not a path: its entry in [`OPEN`] or [`NEVER`], with the list's name.
fn exempt(ty: ColumnType) -> Option<(&'static str, &'static str)> {
    let of = |list: &'static str, entries: &[(ColumnType, &'static str)]| {
        entries
            .iter()
            .find(|(t, _)| *t == ty)
            .map(|(_, why)| (list, *why))
    };
    of("OPEN", &OPEN).or_else(|| of("NEVER", &NEVER))
}

// ── The gate ──

/// Every comparison of a type is an index condition for the application role, whether Postgres plans for the values
/// or once for all of them, unless the type is in [`OPEN`] or [`NEVER`], and then none is.
#[tokio::test]
async fn every_comparison_of_a_type_is_an_index_condition_or_the_type_is_listed() -> Result {
    let paths = paths().await?;
    let mut problems = Vec::new();
    for mode in ["force_custom_plan", "force_generic_plan"] {
        paths
            .app
            .batch_execute(&format!("SET plan_cache_mode = {mode}"))
            .await?;
        for (name, sample) in &paths.tables {
            let listed = exempt(sample.ty);
            for (case, cond) in cases(name, sample) {
                let expected = match want(&cond) {
                    Want::Compares => listed.is_none(),
                    Want::NullTest => true,
                    Want::Never => false,
                };
                let plan = plan(&paths.app, &read(name, cond)?).await?;
                if on_index(&plan) == expected {
                    continue;
                }
                let why = match (expected, listed) {
                    (true, _) => {
                        "is no index condition: a declared path over it reads the whole tenant"
                            .to_owned()
                    }
                    (false, Some((list, why))) => {
                        format!(
                            "is an index condition now, so its entry in {list} ({why}) is stale"
                        )
                    }
                    (false, None) => "is an index condition now: place it in `want`".to_owned(),
                };
                problems.push(format!(
                    "{:?}, {case}, {mode}: {why}\n{}",
                    sample.ty,
                    plan.join("\n")
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    Ok(())
}

/// The listed types miss their index because of row-level security alone: the owner, which it does not filter here,
/// gets every comparison of every type from the index. So a plan the gate reads as "not a path" is never a statement
/// or an index that could not have worked.
#[tokio::test]
async fn without_row_level_security_every_comparison_is_an_index_condition() -> Result {
    let paths = paths().await?;
    let bypasses: bool = paths
        .owner
        .query_one(
            "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user",
            &[],
        )
        .await?
        .try_get(0)?;
    assert!(
        bypasses,
        "the test server's owner is a superuser (dev/compose.yaml, CI)"
    );
    for (name, sample) in &paths.tables {
        for (case, cond) in cases(name, sample) {
            let expected = want(&cond) != Want::Never;
            let plan = plan(&paths.owner, &read(name, cond)?).await?;
            assert_eq!(
                on_index(&plan),
                expected,
                "{:?}, {case}:\n{}",
                sample.ty,
                plan.join("\n")
            );
        }
    }
    Ok(())
}

/// The functions behind an index's comparisons, per key column of every path index: the five operators of its
/// operator family and its compare function, which a row comparison uses.
const COMPARISONS: &str = "\
SELECT t.relname::text, a.attname::text, f.proc::regprocedure::text, p.proleakproof \
FROM pg_index x \
JOIN pg_class i ON i.oid = x.indexrelid \
JOIN pg_class t ON t.oid = x.indrelid \
CROSS JOIN LATERAL unnest(x.indclass::oid[], x.indkey::int2[]) AS k (class, attnum) \
JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
JOIN pg_opclass o ON o.oid = k.class \
CROSS JOIN LATERAL ( \
  SELECT op.oprcode::oid AS proc FROM pg_amop m JOIN pg_operator op ON op.oid = m.amopopr \
  WHERE m.amopfamily = o.opcfamily AND m.amoppurpose = 's' \
    AND m.amoplefttype = o.opcintype AND m.amoprighttype = o.opcintype \
  UNION ALL \
  SELECT m.amproc::oid FROM pg_amproc m \
  WHERE m.amprocfamily = o.opcfamily AND m.amprocnum = 1 \
    AND m.amproclefttype = o.opcintype AND m.amprocrighttype = o.opcintype \
) f \
JOIN pg_proc p ON p.oid = f.proc \
WHERE i.relname LIKE 'path\\_%\\_\\_px' \
ORDER BY 1, 2, 3";

/// The catalog says the same as the plans, function by function, so a Postgres upgrade that changes one is named.
#[tokio::test]
async fn the_catalog_marks_every_comparison_of_a_path_leakproof() -> Result {
    let paths = paths().await?;
    let rows = paths.app.query(COMPARISONS, &[]).await?;
    for (name, sample) in &paths.tables {
        for column in ["tenant_id", "stored", "id"] {
            let mut functions = Vec::new();
            for r in &rows {
                if r.try_get::<_, &str>(0)? == name && r.try_get::<_, &str>(1)? == column {
                    functions.push((r.try_get::<_, String>(2)?, r.try_get::<_, bool>(3)?));
                }
            }
            assert_eq!(
                functions.len(),
                6,
                "{:?}, {column}: five operators and one compare function: {functions:?}",
                sample.ty
            );
            let expected = column != "stored" || exempt(sample.ty).is_none();
            for (function, leakproof) in functions {
                assert_eq!(
                    leakproof, expected,
                    "{:?}, {column}: {function} leakproof",
                    sample.ty
                );
            }
        }
    }
    Ok(())
}

/// Every entry of the two lists is a type the gate explains, in one list only and with its reason, and every value
/// is compared with the type its kind is placed on.
#[test]
fn the_lists_name_types_the_gate_explains() {
    let samples = samples();
    for (ty, why) in OPEN.iter().chain(&NEVER) {
        assert!(!why.trim().is_empty(), "{ty:?} has no reason");
        assert!(samples.iter().any(|s| s.ty == *ty), "{ty:?} has no sample");
        let entries = OPEN.iter().chain(&NEVER).filter(|(t, _)| t == ty).count();
        assert_eq!(entries, 1, "{ty:?} is listed twice");
    }
    for s in &samples {
        for value in s.values.iter().flatten() {
            assert_eq!(
                column_of(value).map(type_name),
                Some(type_name(s.ty)),
                "{value:?}"
            );
        }
    }
}
