//! The columns a schema run made nullable, for servers still running the release before it
//! (`docs/decisions.md` section 3 "A field made optional during a rolling deploy").
//!
//! A server reads a column's nullability from the manifests it started with, and a keyset page over
//! a column it believes never null has no `IS NULL` arm (and may use a row comparison, which drops
//! nulls). When a run drops a column's `NOT NULL` while such a server still serves, rows the new
//! release writes with a null there would fall out of the old server's pages. So the install run
//! records each column it relaxes in `zn_relaxed_column` before it drops the constraint, and waits
//! the relax wait (`ZN_RELAX_WAIT_MS`) after that record's commit was acknowledged; every server
//! reads the table at start and on a jittered refresh ([`Control::relaxed_columns`], one keyset page
//! of [`MAX_RELAXED_LIMIT`] rows per statement), and trusts its view only while it is young enough
//! that the constraint cannot have gone yet.
//!
//! `zn_relaxed_mark` holds one row, written by every run of a framework that knows this table: the
//! newest release when it last ran, recorded in the same statement as a release it records
//! ([`Migrator::insert_release_marked`]). A run whose newest release is not the marked one comes
//! after a run of a framework without the view, whose servers may still serve: it refuses to relax
//! a column until the framework is deployed alone first.
//!
//! Both are control tables: no tenant column, no row-level security, `REVOKE ALL FROM PUBLIC`,
//! written by the owner only. The control role reads `zn_relaxed_column` (granted by the server's
//! `server-0005-relaxed-reads`); nobody but the owner reads the mark.

use super::{Migrator, stmt};
use crate::control::Control;
use crate::db::{execute, run};
use crate::ddl::{
    self, Check, ColumnType, CreateControlTable, DdlOp, DefaultExpr, NamedCheck, PrimaryKey,
    SqlText, TableColumn,
};
use crate::error::DbError;
use crate::ident::{Ident, IdentError};
use crate::query::{Statement, Value};

/// `zn_relaxed_column (table_name, column_name, release_id, recorded_at)`: one row per column a run
/// made nullable, until the contract of its release (or a later one) ran.
pub const RELAXED_TABLE: &str = "zn_relaxed_column";
/// `zn_relaxed_mark (name, release_id, marked_at)`: the newest release when a framework with the
/// view last ran.
pub const RELAXED_MARK_TABLE: &str = "zn_relaxed_mark";
/// The one name of a mark row.
const MARK_NAME: &str = "framework";
/// The most rows one [`Control::relaxed_columns`] call returns.
pub const MAX_RELAXED_LIMIT: u32 = 10_000;

/// Records the columns of `$1` (a JSON array of `{"t": table, "c": column}`, without repeats) as
/// relaxed by release `$2`; a column recorded before takes the newer release.
const RECORD: &str = "INSERT INTO \"zn_relaxed_column\" (\"table_name\", \"column_name\", \
     \"release_id\") SELECT \"u\".\"t\", \"u\".\"c\", $2::int8 \
     FROM jsonb_to_recordset($1::jsonb) AS \"u\" (\"t\" text, \"c\" text) \
     ON CONFLICT (\"table_name\", \"column_name\") \
     DO UPDATE SET \"release_id\" = EXCLUDED.\"release_id\", \"recorded_at\" = now()";
/// Forgets the columns of releases up to `$1`, whose contract ran: no server of the release before
/// them serves any more.
const PRUNE: &str = "DELETE FROM \"zn_relaxed_column\" WHERE \"release_id\" <= $1::int8";
const MARK_READ: &str =
    "SELECT \"release_id\" FROM \"zn_relaxed_mark\" WHERE \"name\" = 'framework'";
const MARK_SET: &str = "INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\") \
     VALUES ('framework', $1::int8) ON CONFLICT (\"name\") \
     DO UPDATE SET \"release_id\" = EXCLUDED.\"release_id\", \"marked_at\" = now()";
/// Appends a release and marks it in one statement, so a run that stops right after can resume it.
const INSERT_MARKED: &str = "WITH \"r\" AS (INSERT INTO \"zn_schema_release\" \
     (\"phase\", \"plan_sha256\", \"state\") VALUES ($1::text, $2::text, $3::jsonb) RETURNING \"id\"), \
     \"m\" AS (INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\") \
     SELECT 'framework', \"id\" FROM \"r\" ON CONFLICT (\"name\") \
     DO UPDATE SET \"release_id\" = EXCLUDED.\"release_id\", \"marked_at\" = now()) \
     SELECT \"id\" FROM \"r\"";
/// Moves release `$1` to phase `$2` and marks release `$3`, in one statement: a run's finish.
const SET_PHASE_MARKED: &str = "WITH \"p\" AS (UPDATE \"zn_schema_release\" \
     SET \"phase\" = $2::text WHERE \"id\" = $1::int8) \
     INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\") VALUES ('framework', $3::int8) \
     ON CONFLICT (\"name\") \
     DO UPDATE SET \"release_id\" = EXCLUDED.\"release_id\", \"marked_at\" = now()";
/// One keyset page of the relaxed columns after `($1, $2)`, in key order, at most `$3`: one range
/// of the primary key. The first page starts after `('', '')`, below every name.
const PAGE: &str = "SELECT \"table_name\", \"column_name\" FROM \"zn_relaxed_column\" \
     WHERE (\"table_name\", \"column_name\") > ($1::text, $2::text) \
     ORDER BY \"table_name\", \"column_name\" LIMIT $3::int8";

/// A column a run made nullable: its table and its column, as the database names them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelaxedColumn {
    pub table: String,
    pub column: String,
}

/// The ops creating `zn_relaxed_column` and `zn_relaxed_mark`, owner only. The install executor's
/// framework migration list holds them.
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn relaxed_tables() -> Result<Vec<DdlOp>, IdentError> {
    let id = Ident::new;
    let column = |name: &str, ty, default| -> Result<TableColumn, IdentError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: id(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    let relaxed = CreateControlTable {
        table: id(RELAXED_TABLE)?,
        columns: vec![
            column("table_name", ColumnType::Text, None)?,
            column("column_name", ColumnType::Text, None)?,
            column("release_id", ColumnType::Bigint, None)?,
            column(
                "recorded_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_relaxed_column__key__pk")?,
            columns: vec![id("table_name")?, id("column_name")?],
        },
        checks: vec![],
        control_role: None,
    };
    let mark = CreateControlTable {
        table: id(RELAXED_MARK_TABLE)?,
        columns: vec![
            column("name", ColumnType::Text, None)?,
            column("release_id", ColumnType::Bigint, None)?,
            column("marked_at", ColumnType::Timestamptz, Some(DefaultExpr::Now))?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_relaxed_mark__name__pk")?,
            columns: vec![id("name")?],
        },
        checks: vec![NamedCheck {
            name: id("zn_relaxed_mark__name__ck")?,
            check: Check::OneOf {
                column: id("name")?,
                values: SqlText::new(MARK_NAME).into_iter().collect(),
            },
        }],
        control_role: None,
    };
    Ok(vec![
        DdlOp::CreateControlTable(relaxed),
        DdlOp::CreateControlTable(mark),
    ])
}

/// `columns` as the JSON array [`RECORD`] reads, sorted and without repeats.
fn records(columns: &[RelaxedColumn]) -> Value {
    let mut sorted: Vec<&RelaxedColumn> = columns.iter().collect();
    sorted.sort_unstable();
    sorted.dedup();
    Value::Json(serde_json::Value::Array(
        sorted
            .into_iter()
            .map(|c| serde_json::json!({ "t": c.table, "c": c.column }))
            .collect(),
    ))
}

impl Migrator {
    /// Records `columns` as made nullable by release `release`: one statement, none for no column.
    /// The record is committed when this returns (the owner connection runs it alone).
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists).
    pub async fn record_relaxed(
        &self,
        release: i64,
        columns: &[RelaxedColumn],
    ) -> Result<(), DbError> {
        if columns.is_empty() {
            return Ok(());
        }
        let params = vec![records(columns), Value::Int(release)];
        execute(&self.client, &stmt(RECORD, params)).await.map(drop)
    }

    /// Forgets the columns recorded by releases up to `release`, once its contract ran.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn prune_relaxed(&self, release: i64) -> Result<(), DbError> {
        execute(&self.client, &stmt(PRUNE, vec![Value::Int(release)]))
            .await
            .map(drop)
    }

    /// The release marked by the last run of a framework with the view; `None` when none ran.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists); `ZN-S322` for a row of another shape.
    pub async fn relaxed_mark(&self) -> Result<Option<i64>, DbError> {
        let rows = run(&self.client, &stmt(MARK_READ, vec![])).await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => match row.as_slice() {
                [Some(Value::Int(id))] => Ok(Some(*id)),
                _ => Err(DbError::Decode(
                    "the relaxed mark has another shape".to_owned(),
                )),
            },
            _ => Err(DbError::Decode(
                "the relaxed mark has more than one row".to_owned(),
            )),
        }
    }

    /// Marks `release` (0 before any) as the newest release when this framework ran.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn set_relaxed_mark(&self, release: i64) -> Result<(), DbError> {
        execute(&self.client, &stmt(MARK_SET, vec![Value::Int(release)]))
            .await
            .map(drop)
    }

    /// [`Migrator::insert_release`] and [`Migrator::set_relaxed_mark`] of the new id in one
    /// statement; returns the id.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no id comes back.
    pub async fn insert_release_marked(
        &self,
        phase: super::ReleasePhase,
        plan_sha256: &str,
        state: serde_json::Value,
    ) -> Result<i64, DbError> {
        let params = vec![
            Value::Text(phase.as_str().to_owned()),
            Value::Text(plan_sha256.to_owned()),
            Value::Json(state),
        ];
        let rows = run(&self.client, &stmt(INSERT_MARKED, params)).await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(*id),
            _ => Err(DbError::Decode(
                "recording a release returned no id".to_owned(),
            )),
        }
    }

    /// [`Migrator::set_release_phase`] of `id` and [`Migrator::set_relaxed_mark`] of `mark` in one
    /// statement: a run's finish, so a run that stops before it leaves neither.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn set_release_phase_marked(
        &self,
        id: i64,
        phase: super::ReleasePhase,
        mark: i64,
    ) -> Result<(), DbError> {
        let params = vec![
            Value::Int(id),
            Value::Text(phase.as_str().to_owned()),
            Value::Int(mark),
        ];
        execute(&self.client, &stmt(SET_PHASE_MARKED, params))
            .await
            .map(drop)
    }
}

impl Control {
    /// One page of the relaxed columns after `after` (`None`: from the first), in key order, at
    /// most `limit` (1 to [`MAX_RELAXED_LIMIT`]). One statement; a full page means another may
    /// follow.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_RELAXED_LIMIT`]; otherwise as
    /// [`Control::tenant_ids`], and `ZN-S322` for a row of another shape.
    pub async fn relaxed_columns(
        &self,
        after: Option<&RelaxedColumn>,
        limit: u32,
    ) -> Result<Vec<RelaxedColumn>, DbError> {
        if !(1..=MAX_RELAXED_LIMIT).contains(&limit) {
            return Err(DbError::Listing {
                what: "relaxed columns limit",
                asked: limit,
                min: 1,
                max: MAX_RELAXED_LIMIT,
            });
        }
        let (table, column) = after.map_or((String::new(), String::new()), |a| {
            (a.table.clone(), a.column.clone())
        });
        let st = Statement {
            sql: PAGE.to_owned(),
            params: vec![
                Some(Value::Text(table)),
                Some(Value::Text(column)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        self.read(&st)
            .await?
            .into_iter()
            .map(|r| match r.as_slice() {
                [Some(Value::Text(table)), Some(Value::Text(column))] => Ok(RelaxedColumn {
                    table: table.clone(),
                    column: column.clone(),
                }),
                _ => Err(DbError::Decode(
                    "a relaxed column row has another shape".to_owned(),
                )),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(table: &str, column: &str) -> RelaxedColumn {
        RelaxedColumn {
            table: table.to_owned(),
            column: column.to_owned(),
        }
    }

    #[test]
    fn both_tables_are_owner_only_control_tables() {
        let ops = relaxed_tables().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ops.len(), 2);
        let text: Vec<String> = ops.iter().flat_map(DdlOp::statements).collect();
        let all = text.join("\n");
        assert!(all.contains("CREATE TABLE \"zn_relaxed_column\""), "{all}");
        assert!(
            all.contains("PRIMARY KEY (\"table_name\", \"column_name\")"),
            "{all}"
        );
        assert!(all.contains("CREATE TABLE \"zn_relaxed_mark\""), "{all}");
        assert!(all.contains("IN (E'framework')"), "{all}");
        assert!(!all.contains("GRANT"), "owner only: {all}");
        assert_eq!(all.matches("REVOKE ALL ON").count(), 2, "{all}");
        assert!(!all.contains("ROW LEVEL SECURITY"), "{all}");
    }

    #[test]
    fn records_are_sorted_without_repeats() {
        let v = records(&[col("b", "x"), col("a", "y"), col("b", "x")]);
        assert_eq!(
            v,
            Value::Json(serde_json::json!([{"t": "a", "c": "y"}, {"t": "b", "c": "x"}]))
        );
    }
}
