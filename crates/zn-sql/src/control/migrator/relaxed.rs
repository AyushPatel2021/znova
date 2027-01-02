//! The columns a schema run made nullable, for servers still running the release before it
//! (`docs/decisions.md` section 3 "A field made optional during a rolling deploy").
//!
//! A server reads a column's nullability from the manifests it started with, and a keyset page over
//! a column it believes never null has no `IS NULL` arm (and may use a row comparison, which drops
//! nulls). When a run drops a column's `NOT NULL` while such a server still serves, rows the new
//! release writes with a null there would fall out of the old server's pages. So the install run
//! records each column it relaxes in `zn_relaxed_column` before it drops the constraint, and waits
//! the relax wait G after that record's commit, timed on the database's clock
//! ([`Migrator::database_clock`], [`Migrator::relax_wait_left`]). Every server reads the table at
//! start and on a jittered refresh ([`Control::relaxed_columns`], one keyset page of
//! [`MAX_RELAXED_LIMIT`] rows per statement), with the instant until which the view may be trusted,
//! computed by the database from the read's own transaction start; a page trusting the view carries
//! that instant into its statement, where [`GUARD_FUNCTION`] compares it with the statement's start
//! and raises [`GUARD_STATE`] once it passed. One clock, the database's, so a connection pooler's
//! queue or a host's clock cannot widen the window.
//!
//! `zn_relaxed_mark` holds one row: the newest release when a framework with the view last ran, and
//! the G that run used (`wait_ms`). Servers trust at most the stored G; a run waits at least it, and
//! a lowered G keeps the one before as `previous_ms` for that long after `changed_at`
//! ([`floor`]), so no view read under the larger one outlives a run's shorter wait. A run whose
//! newest release is not the marked one comes after a run of a framework without the view, whose
//! servers may still serve: it refuses to relax a column until the framework is deployed alone.
//!
//! Both are control tables: no tenant column, no row-level security, `REVOKE ALL FROM PUBLIC`,
//! written by the owner only. The control role reads both (granted by the server's
//! `server-0005-relaxed-reads`, which also creates [`GUARD_FUNCTION`] for the application role).

use super::instances::{Seen, seen, seen_columns};
use super::{Migrator, OLDER_SERVER_APPLICATION, Release, ReleasePhase, stmt};
use crate::control::Control;
use crate::db::{execute, run};
use crate::ddl::{
    self, AppRole, Check, ColumnType, CreateControlTable, DdlOp, DefaultExpr, Function,
    FunctionError, FunctionSpec, Language, Literal, NamedCheck, PrimaryKey, Returns, Security,
    SqlText, SqlType, TableColumn, Volatility,
};
use crate::error::DbError;
use crate::ident::{Ident, IdentError};
use crate::query::{Statement, Value};

/// `zn_relaxed_column (table_name, column_name, release_id, recorded_at)`: one row per column a run
/// made nullable, until the contract of its release (or a later one) ran.
pub const RELAXED_TABLE: &str = "zn_relaxed_column";
/// `zn_relaxed_mark (name, release_id, wait_ms, previous_ms, changed_at, marked_at)`: the newest
/// release when a framework with the view last ran, and its G.
pub const RELAXED_MARK_TABLE: &str = "zn_relaxed_mark";
/// The one name of a mark row.
const MARK_NAME: &str = "framework";
/// The most rows one [`Control::relaxed_columns`] call returns.
pub const MAX_RELAXED_LIMIT: u32 = 10_000;
/// `zn_relaxed_guard(until text) RETURNS int4`: 0 while the statement started before `until` (an
/// instant as [`RelaxedPage::until`] gives it), else it raises [`GUARD_STATE`]; a null `until` raises
/// too.
pub const GUARD_FUNCTION: &str = "zn_relaxed_guard";
/// Its arguments, in order: the one list its op ([`relaxed_guard`]) and the application role's
/// function set ([`crate::control::functions`]) are both built from.
pub const GUARD_ARGS: [(&str, SqlType); 1] = [("until", SqlType::Text)];
/// The SQLSTATE of a trusted page whose view's trust ran out before its statement started: the
/// page is sent again closed. A class Postgres never uses.
pub const GUARD_STATE: &str = "ZNR01";
/// What a lowered G keeps beyond its previous value (ms): the time between the change's `now()` and
/// its commit. With what a server takes off every trust (`keep_ms` of [`Control::relaxed_columns`]:
/// the range statement timeout plus 1 s), a view read under the previous G just before the change
/// commits has aged out before a run waits only the lowered one, for commit delays up to the
/// statement timeout plus 2 s.
const LOWERED_MARGIN_MS: i64 = 1000;

/// Records the columns of `$1` (a JSON array of `{"t": table, "c": column}`, without repeats) as
/// relaxed by release `$2`; a column recorded before takes the newer release.
const RECORD: &str = r#"INSERT INTO "zn_relaxed_column" ("table_name", "column_name", "release_id")
 SELECT "u"."t", "u"."c", $2::int8 FROM jsonb_to_recordset($1::jsonb) AS "u" ("t" text, "c" text)
 ON CONFLICT ("table_name", "column_name")
 DO UPDATE SET "release_id" = EXCLUDED."release_id", "recorded_at" = now()"#;
/// Forgets the columns of releases up to `$1`, whose contract ran: no server of the release before
/// them serves any more. The ones of `$2` (a JSON array as [`RECORD`] reads) stay, whatever release
/// recorded them: in the same statement, so a server's read never finds them gone.
const PRUNE: &str = r#"DELETE FROM "zn_relaxed_column" AS "x" WHERE "x"."release_id" <= $1::int8
 AND NOT EXISTS (SELECT 1 FROM jsonb_to_recordset($2::jsonb) AS "k" ("t" text, "c" text)
  WHERE "k"."t" = "x"."table_name" AND "k"."c" = "x"."column_name")"#;
/// The database's clock now, read after a commit was acknowledged.
const CLOCK: &str = "SELECT clock_timestamp()";
/// How many ms the database's clock still needs to pass `$1 + $2 ms`; 0 once it did. The first
/// column of [`Migrator::relax_wait_left`].
const REMAINING: &str = "SELECT GREATEST(0, ceil(EXTRACT(epoch FROM ($1::timestamptz \
     + $2::int8 * interval '1 millisecond' - clock_timestamp())) * 1000))::int8";
/// The newest `$1` releases, newest first, beside the mark (one row with nulls when there is no
/// release): its release, its G and the floor a run's wait keeps ([`floor`]).
const LATEST_MARKED_HEAD: &str = r#"SELECT "r"."id", "r"."phase", "r"."plan_sha256", "r"."state",
 "r"."numbered_indexes", "r"."ids_always", "r"."steps", "r"."held", "r"."loose",
 "m"."release_id", "m"."wait_ms", "#;
/// After the releases of [`super::release::LATEST`].
const LATEST_MARKED_TAIL: &str = r#") AS "r" ON true
 LEFT JOIN "zn_relaxed_mark" AS "m" ON "m"."name" = 'framework'
 ORDER BY "r"."id" DESC"#;
/// One keyset page of the relaxed columns after `($1, $2)`, in key order, at most `$3`, beside the
/// instant until which a view read by this statement is trusted: its transaction's start plus the
/// lesser of `$4` (the server's G) and the stored G, less `$5` (the statement timeout and the
/// margin), and that trust in ms; both null without a mark. One row with null columns when the page
/// is empty. The first page starts after `('', '')`, below every name.
const PAGE: &str = r#"SELECT transaction_timestamp() + "g"."ms" * interval '1 millisecond', "g"."ms",
 "c"."table_name", "c"."column_name"
 FROM (SELECT CASE WHEN "m"."wait_ms" IS NULL THEN NULL
   ELSE LEAST($4::int8, "m"."wait_ms") - $5::int8 END AS "ms"
  FROM (SELECT 1) AS "one" LEFT JOIN "zn_relaxed_mark" AS "m" ON "m"."name" = 'framework') AS "g"
 LEFT JOIN LATERAL (SELECT "table_name", "column_name" FROM "zn_relaxed_column"
  WHERE ("table_name", "column_name") > ($1::text, $2::text)
  ORDER BY "table_name", "column_name" LIMIT $3::int8) AS "c" ON true
 ORDER BY "c"."table_name", "c"."column_name""#;
/// The guard's body: 0 while the statement started before `until`.
const GUARD_BODY: &str = "BEGIN
  IF until IS NOT NULL AND statement_timestamp() < until::timestamptz THEN
    RETURN 0;
  END IF;
  RAISE EXCEPTION USING ERRCODE = 'ZNR01', MESSAGE = 'zn relaxed view past its trust';
END;";

/// The least G a run waits under the mark of alias `m`: its G, or the G before it while a lowered
/// one is younger than that G and the margin.
fn floor(m: &str) -> String {
    format!(
        "CASE WHEN clock_timestamp() < \"{m}\".\"changed_at\" + (\"{m}\".\"previous_ms\" \
         + {LOWERED_MARGIN_MS}) * interval '1 millisecond' \
         THEN GREATEST(\"{m}\".\"wait_ms\", \"{m}\".\"previous_ms\") ELSE \"{m}\".\"wait_ms\" END"
    )
}

/// The `ON CONFLICT` of a mark write: the release and G of `EXCLUDED`; a changed G keeps the floor
/// before it as `previous_ms` from now on.
fn mark_upsert() -> String {
    let t = RELAXED_MARK_TABLE;
    format!(
        " ON CONFLICT (\"name\") DO UPDATE SET \"release_id\" = EXCLUDED.\"release_id\", \
         \"previous_ms\" = CASE WHEN \"{t}\".\"wait_ms\" = EXCLUDED.\"wait_ms\" \
         THEN \"{t}\".\"previous_ms\" ELSE {floor} END, \
         \"changed_at\" = CASE WHEN \"{t}\".\"wait_ms\" = EXCLUDED.\"wait_ms\" \
         THEN \"{t}\".\"changed_at\" ELSE now() END, \
         \"wait_ms\" = EXCLUDED.\"wait_ms\", \"marked_at\" = now()",
        floor = floor(t)
    )
}

/// Marks release `$1` with G `$2`.
fn mark_set() -> String {
    format!(
        "INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\", \"wait_ms\") \
         VALUES ('framework', $1::int8, $2::int8){}",
        mark_upsert()
    )
}

/// Appends a release and marks it with G `$4` in one statement, so a run that stops right after can
/// resume it.
fn insert_marked() -> String {
    format!(
        "WITH \"r\" AS (INSERT INTO \"zn_schema_release\" \
         (\"phase\", \"plan_sha256\", \"state\", \"numbered_indexes\", \"ids_always\", \"sync_sha256\", \
         \"steps\", \"held\", \"loose\") VALUES ($1::text, $2::text, $3::jsonb, true, true, $5::text, \
         $6::jsonb, $7::jsonb, $8::jsonb) RETURNING \"id\"), \
         \"m\" AS (INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\", \"wait_ms\") \
         SELECT 'framework', \"id\", $4::int8 FROM \"r\"{}) SELECT \"id\" FROM \"r\"",
        mark_upsert()
    )
}

/// Moves release `$1` to phase `$2` and marks release `$3` with G `$4`, in one statement: a run's
/// finish. A contracted release loses its steps, as in `Migrator::set_release_phase`.
fn set_phase_marked() -> String {
    format!(
        "WITH \"p\" AS (UPDATE \"zn_schema_release\" SET \"phase\" = $2::text, \
         \"steps\" = CASE WHEN $2::text = 'contracted' THEN NULL ELSE \"steps\" END \
         WHERE \"id\" = $1::int8) \
         INSERT INTO \"zn_relaxed_mark\" (\"name\", \"release_id\", \"wait_ms\") \
         VALUES ('framework', $3::int8, $4::int8){}",
        mark_upsert()
    )
}

/// A column a run made nullable: its table and its column, as the database names them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelaxedColumn {
    pub table: String,
    pub column: String,
}

/// The mark as a run reads it ([`Migrator::latest_releases_marked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    /// The newest release when a framework with the view last ran.
    pub release: i64,
    /// The G that run used (ms): servers trust at most this.
    pub wait_ms: i64,
    /// The least G a run waits now (ms): `wait_ms`, or the larger G before it while a lowered one
    /// is young.
    pub floor_ms: i64,
}

/// One page of the relaxed columns ([`Control::relaxed_columns`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaxedPage {
    /// The database's instant until which a page may trust the view (RFC 3339, as the database
    /// wrote it); `None` without a mark.
    pub until: Option<String>,
    /// That trust in ms from the read's start (negative when G is too short); `None` without a
    /// mark.
    pub trust_ms: Option<i64>,
    pub columns: Vec<RelaxedColumn>,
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
            column("wait_ms", ColumnType::Bigint, None)?,
            column(
                "previous_ms",
                ColumnType::Bigint,
                Some(DefaultExpr::Value(Literal::Int(0))),
            )?,
            column(
                "changed_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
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

/// The guard a trusted page calls ([`GUARD_FUNCTION`]), executable by `app_role` only: plpgsql,
/// `SECURITY INVOKER`, the fixed search path.
///
/// # Errors
/// Never in practice: the names and the body are constants the tests prove valid.
pub fn relaxed_guard(app_role: &AppRole) -> Result<DdlOp, FunctionError> {
    let id = |name: &str| Ident::new(name).map_err(|e| FunctionError::name(GUARD_FUNCTION, &e));
    Function::new(FunctionSpec {
        name: id(GUARD_FUNCTION)?,
        args: GUARD_ARGS
            .iter()
            .map(|(name, ty)| Ok((id(name)?, *ty)))
            .collect::<Result<_, FunctionError>>()?,
        returns: Returns::Scalar(SqlType::Int4),
        body: GUARD_BODY,
        language: Language::Plpgsql,
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: false,
    })
    .map(DdlOp::Function)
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

/// The mark of a [`Migrator::latest_releases_marked`] row (its last three cells).
fn mark_of(cells: &[Option<Value>]) -> Result<Option<Mark>, DbError> {
    match cells {
        [None, None, None] => Ok(None),
        [
            Some(Value::Int(release)),
            Some(Value::Int(wait_ms)),
            Some(Value::Int(floor_ms)),
        ] => Ok(Some(Mark {
            release: *release,
            wait_ms: *wait_ms,
            floor_ms: *floor_ms,
        })),
        _ => Err(DbError::Decode(
            "the relaxed mark has another shape".to_owned(),
        )),
    }
}

/// The documents a new release records, each the install executor's and opaque here
/// ([`Release`] says what each holds).
#[derive(Debug, Clone, PartialEq)]
pub struct NewRelease {
    pub state: serde_json::Value,
    pub steps: serde_json::Value,
    pub held: serde_json::Value,
    pub loose: serde_json::Value,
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

    /// Forgets the columns recorded by releases up to `release`, once its contract ran, but for the
    /// ones of `keep`: columns that may still hold empty values although their field is required.
    /// One statement, so there is no moment without them.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn prune_relaxed(&self, release: i64, keep: &[RelaxedColumn]) -> Result<(), DbError> {
        let params = vec![Value::Int(release), records(keep)];
        execute(&self.client, &stmt(PRUNE, params)).await.map(drop)
    }

    /// Marks `release` (0 before any) with G `wait_ms` as the newest release when this framework
    /// ran.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn set_relaxed_mark(&self, release: i64, wait_ms: i64) -> Result<(), DbError> {
        let params = vec![Value::Int(release), Value::Int(wait_ms)];
        execute(&self.client, &stmt(&mark_set(), params))
            .await
            .map(drop)
    }

    /// [`Migrator::insert_release`] and [`Migrator::set_relaxed_mark`] of the new id with G
    /// `wait_ms`, in one statement, the release recording `sync_sha256`, the key of the target its
    /// run moves tenants to (`RELEASE_SYNC_COLUMN`, #849), and the documents of `new`; returns the
    /// id.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no id comes back.
    pub async fn insert_release_marked(
        &self,
        (phase, plan_sha256, sync_sha256): (ReleasePhase, &str, &str),
        new: NewRelease,
        wait_ms: i64,
    ) -> Result<i64, DbError> {
        let params = vec![
            Value::Text(phase.as_str().to_owned()),
            Value::Text(plan_sha256.to_owned()),
            Value::Json(new.state),
            Value::Int(wait_ms),
            Value::Text(sync_sha256.to_owned()),
            Value::Json(new.steps),
            Value::Json(new.held),
            Value::Json(new.loose),
        ];
        let rows = run(&self.client, &stmt(&insert_marked(), params)).await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(*id),
            _ => Err(DbError::Decode(
                "recording a release returned no id".to_owned(),
            )),
        }
    }

    /// [`Migrator::set_release_phase`] of `id` and [`Migrator::set_relaxed_mark`] of `mark` with G
    /// `wait_ms`, in one statement: a run's finish, so a run that stops before it leaves neither.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn set_release_phase_marked(
        &self,
        id: i64,
        phase: ReleasePhase,
        mark: i64,
        wait_ms: i64,
    ) -> Result<(), DbError> {
        let params = vec![
            Value::Int(id),
            Value::Text(phase.as_str().to_owned()),
            Value::Int(mark),
            Value::Int(wait_ms),
        ];
        execute(&self.client, &stmt(&set_phase_marked(), params))
            .await
            .map(drop)
    }

    /// [`Migrator::latest_releases`] of `n` and the mark ([`Mark`], `None` before any run of a
    /// framework with the view), in one statement.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the mark table exists); `ZN-S322` for a row of another shape.
    pub async fn latest_releases_marked(
        &self,
        n: i64,
    ) -> Result<(Vec<Release>, Option<Mark>), DbError> {
        let sql = format!(
            "{LATEST_MARKED_HEAD}{} FROM (SELECT 1) AS \"one\" \
             LEFT JOIN LATERAL ({}{LATEST_MARKED_TAIL}",
            floor("m"),
            super::release::LATEST
        );
        let rows = run(&self.client, &stmt(&sql, vec![Value::Int(n)])).await?;
        let mut mark = None;
        let mut releases = Vec::with_capacity(rows.len());
        for row in rows {
            let (release, marked) = row
                .split_at_checked(super::release::RELEASE_COLUMNS)
                .ok_or_else(|| {
                    DbError::Decode("a marked release row has another shape".to_owned())
                })?;
            mark = mark_of(marked)?;
            if release.iter().all(Option::is_none) {
                continue;
            }
            releases.push(super::release::release_of(release)?);
        }
        Ok((releases, mark))
    }

    /// The database's clock now (`clock_timestamp()`, RFC 3339): read after a commit was
    /// acknowledged, it is no earlier than that commit.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no instant comes back.
    pub async fn database_clock(&self) -> Result<String, DbError> {
        let rows = run(&self.client, &stmt(CLOCK, vec![])).await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Timestamp(at))]) => Ok(at.clone()),
            _ => Err(DbError::Decode(
                "the database clock has another shape".to_owned(),
            )),
        }
    }

    /// How many ms the database's clock still needs to pass `from` (from
    /// [`Migrator::database_clock`]) plus `wait_ms` (0 once it did), with what the run sees of the
    /// servers ([`Seen`], as [`Migrator::older_servers_seen`]), in one statement: a server of a
    /// framework without the view that connected during the wait is found before `NOT NULL` goes.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for an answer of another shape.
    pub async fn relax_wait_left(&self, from: &str, wait_ms: i64) -> Result<(i64, Seen), DbError> {
        let sql = format!("{REMAINING}, {}", seen_columns(3, 4));
        let params = vec![
            Value::Timestamp(from.to_owned()),
            Value::Int(wait_ms),
            Value::Text(OLDER_SERVER_APPLICATION.to_owned()),
            Value::Int(super::MIGRATION_LOCK),
        ];
        let rows = run(&self.client, &stmt(&sql, params)).await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Int(ms)), cells @ ..]) => Ok((*ms, seen(cells)?)),
            _ => Err(DbError::Decode(
                "the remaining wait has another shape".to_owned(),
            )),
        }
    }
}

impl Control {
    /// One page of the relaxed columns after `after` (`None`: from the first), in key order, at
    /// most `limit` (1 to [`MAX_RELAXED_LIMIT`]), with the instant until which a page may trust
    /// this read: its start plus the lesser of `wait_ms` (this server's G) and the stored G, less
    /// `keep_ms` (the range statement timeout and the margin). One statement; a full page means
    /// another may follow.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_RELAXED_LIMIT`]; otherwise as
    /// [`Control::tenant_ids`], and `ZN-S322` for a row of another shape.
    pub async fn relaxed_columns(
        &self,
        after: Option<&RelaxedColumn>,
        limit: u32,
        wait_ms: i64,
        keep_ms: i64,
    ) -> Result<RelaxedPage, DbError> {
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
                Some(Value::Int(wait_ms)),
                Some(Value::Int(keep_ms)),
            ],
        };
        let shape = || DbError::Decode("a relaxed column row has another shape".to_owned());
        let mut page = RelaxedPage {
            until: None,
            trust_ms: None,
            columns: Vec::new(),
        };
        for row in self.read(&st).await? {
            let [until, trust, table, column] = row.as_slice() else {
                return Err(shape());
            };
            (page.until, page.trust_ms) = match (until, trust) {
                (Some(Value::Timestamp(at)), Some(Value::Int(ms))) => (Some(at.clone()), Some(*ms)),
                (None, None) => (None, None),
                _ => return Err(shape()),
            };
            match (table, column) {
                (Some(Value::Text(table)), Some(Value::Text(column))) => {
                    page.columns.push(RelaxedColumn {
                        table: table.clone(),
                        column: column.clone(),
                    });
                }
                (None, None) => {}
                _ => return Err(shape()),
            }
        }
        Ok(page)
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
        // Both carry the control mark, so a server's own set check reads them from the catalog.
        for table in [RELAXED_TABLE, RELAXED_MARK_TABLE] {
            let mark = format!(
                "COMMENT ON TABLE \"{table}\" IS '{}'",
                crate::control::CONTROL_MARK
            );
            assert!(all.contains(&mark), "{all}");
        }
    }

    #[test]
    fn records_are_sorted_without_repeats() {
        let v = records(&[col("b", "x"), col("a", "y"), col("b", "x")]);
        assert_eq!(
            v,
            Value::Json(serde_json::json!([{"t": "a", "c": "y"}, {"t": "b", "c": "x"}]))
        );
    }

    #[test]
    fn the_guard_is_an_invoker_with_the_fixed_path_executable_by_the_app_role_only() {
        let app = AppRole::new(Ident::new("zn_app").unwrap_or_else(|e| panic!("{e}")))
            .unwrap_or_else(|e| panic!("{e}"));
        let op = relaxed_guard(&app).unwrap_or_else(|e| panic!("{e}"));
        let DdlOp::Function(f) = &op else {
            panic!("a function op");
        };
        assert!(!f.is_definer());
        assert_eq!(f.signature(), "\"zn_relaxed_guard\"(text)");
        let sql = op.unit();
        assert!(sql.contains("RETURNS int4"), "{sql}");
        assert!(
            sql.contains("LANGUAGE plpgsql VOLATILE SECURITY INVOKER"),
            "{sql}"
        );
        assert!(
            sql.contains("SET search_path = pg_catalog, pg_temp"),
            "{sql}"
        );
        assert!(
            sql.contains("statement_timestamp() < until::timestamptz"),
            "{sql}"
        );
        assert!(sql.contains(&format!("ERRCODE = '{GUARD_STATE}'")), "{sql}");
        assert!(
            sql.contains("REVOKE ALL ON FUNCTION \"zn_relaxed_guard\"(text) FROM PUBLIC"),
            "{sql}"
        );
        assert!(
            sql.contains("GRANT EXECUTE ON FUNCTION \"zn_relaxed_guard\"(text) TO \"zn_app\""),
            "{sql}"
        );
    }

    #[test]
    fn a_mark_decodes_from_its_three_cells_or_none() {
        assert_eq!(mark_of(&[None, None, None]), Ok(None));
        assert_eq!(
            mark_of(&[
                Some(Value::Int(4)),
                Some(Value::Int(30_000)),
                Some(Value::Int(60_000))
            ]),
            Ok(Some(Mark {
                release: 4,
                wait_ms: 30_000,
                floor_ms: 60_000
            }))
        );
        for bad in [
            vec![Some(Value::Int(4)), None, None],
            vec![
                Some(Value::Text("4".into())),
                Some(Value::Int(1)),
                Some(Value::Int(1)),
            ],
            vec![None, None],
        ] {
            assert!(mark_of(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_mark_write_keeps_the_floor_of_a_changed_wait_and_reads_it_back() {
        let upsert = mark_upsert();
        // An unchanged G keeps its floor and its change time; a changed one keeps the floor before.
        assert!(
            upsert.contains(
                "\"previous_ms\" = CASE WHEN \"zn_relaxed_mark\".\"wait_ms\" = EXCLUDED.\"wait_ms\" \
                 THEN \"zn_relaxed_mark\".\"previous_ms\" ELSE CASE WHEN clock_timestamp()"
            ),
            "{upsert}"
        );
        assert!(upsert.contains("ELSE now() END"), "{upsert}");
        assert!(floor("m").contains("+ 1000) * interval '1 millisecond'"));
        for sql in [mark_set(), insert_marked(), set_phase_marked()] {
            assert!(sql.contains(&upsert), "{sql}");
        }
        assert!(set_phase_marked().starts_with("WITH \"p\" AS (UPDATE \"zn_schema_release\""));
    }
}
