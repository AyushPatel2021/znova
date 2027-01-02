//! The schema release record and the database flags, on the owner connection (`docs/decisions.md`
//! sections 5 and 7.1).
//!
//! Module tables are shared by every tenant of a database, so the schema is planned and applied once
//! per database. Each applied plan appends one row to `zn_schema_release`: its phase (`expanding`
//! before its expand steps run, `expanded` once they all ran, `contracted` once the contract steps ran
//! too), the SHA-256 of its plan, the plan's steps until they all ran, and the install executor's
//! state (the installed manifests, the physical catalog, the target and the retired ids), each of the
//! two one JSON document this crate never looks into. The newest row is the installed
//! schema. `zn_flag` holds named switches of the database; `dev` marks a dev database, the only kind a
//! dev build (files switched off in `module.ts`) is ever applied to. Both are control tables: no
//! tenant column, no row-level security, `REVOKE ALL FROM PUBLIC`, written by the owner only;
//! the control role may read them (`SELECT`, granted by the server's `server-0002-control-reads`) for a
//! start's schema check, which `zn_sql::control::Control::schema_version` makes.

use super::{Migrator, stmt};
use crate::db::{execute, run};
use crate::ddl::{
    self, Check, ColumnType, CreateControlTable, DdlOp, DefaultExpr, Generated, Identity,
    NamedCheck, PrimaryKey, SqlText, TableColumn,
};
use crate::error::DbError;
use crate::ident::{Ident, IdentError};
use crate::query::Value;

/// `zn_schema_release (id, phase, plan_sha256, state, created_at)`: one row per applied schema plan.
pub const RELEASE_TABLE: &str = "zn_schema_release";
/// `zn_flag (name, set_at)`: named switches of the database.
pub const FLAG_TABLE: &str = "zn_flag";
/// The flag of a dev database.
pub const DEV: &str = "dev";

/// The newest `$1` releases, newest first. Each row's `loose` is its own, or, for a row an older
/// framework wrote without one, that of the newest release before it that has one
/// ([`Release::loose`]): every other row is found at the first step of the primary key.
pub(super) const LATEST: &str = "SELECT \"n\".\"id\", \"n\".\"phase\", \"n\".\"plan_sha256\", \
     \"n\".\"state\", \"n\".\"numbered_indexes\", \"n\".\"ids_always\", \"n\".\"steps\", \"n\".\"held\", \
     (SELECT \"o\".\"loose\" FROM \"zn_schema_release\" AS \"o\" WHERE \"o\".\"id\" <= \"n\".\"id\" \
     AND \"o\".\"loose\" IS NOT NULL ORDER BY \"o\".\"id\" DESC LIMIT 1) AS \"loose\" \
     FROM \"zn_schema_release\" AS \"n\" ORDER BY \"n\".\"id\" DESC LIMIT $1::int8";
const INSERT: &str = "INSERT INTO \"zn_schema_release\" \
     (\"phase\", \"plan_sha256\", \"state\", \"numbered_indexes\", \"ids_always\") \
     VALUES ($1::text, $2::text, $3::jsonb, true, true) RETURNING \"id\"";
/// A contracted release has no step left to run, so its steps go with the phase.
const SET_PHASE: &str = "UPDATE \"zn_schema_release\" SET \"phase\" = $2::text, \
     \"steps\" = CASE WHEN $2::text = 'contracted' THEN NULL ELSE \"steps\" END \
     WHERE \"id\" = $1::int8";
const HAS_FLAG: &str = "SELECT EXISTS (SELECT 1 FROM \"zn_flag\" WHERE \"name\" = $1::text)";
const SET_FLAG: &str =
    "INSERT INTO \"zn_flag\" (\"name\") VALUES ($1::text) ON CONFLICT (\"name\") DO NOTHING";

/// How far a release got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleasePhase {
    /// Recorded before its expand steps run; they have not all run yet. Only the same target may
    /// resume it.
    Expanding,
    /// The expand steps ran; the contract steps wait until the previous release has stopped.
    Expanded,
    /// Every step ran.
    Contracted,
}

impl ReleasePhase {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Expanding => "expanding",
            Self::Expanded => "expanded",
            Self::Contracted => "contracted",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "expanding" => Some(Self::Expanding),
            "expanded" => Some(Self::Expanded),
            "contracted" => Some(Self::Contracted),
            _ => None,
        }
    }
}

/// One row of `zn_schema_release`.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub id: i64,
    pub phase: ReleasePhase,
    pub plan_sha256: String,
    /// The install executor's state, opaque here.
    pub state: serde_json::Value,
    /// Recorded by a framework whose plans build the unique index of every installed numbered
    /// field that lacks it (docs/decisions.md 7.17 part 4, #573): `true` for every release this
    /// crate records, `false` for one an older framework recorded (the column's default, which its
    /// inserts leave). A column, not a key of `state`, so an older framework still reads the state
    /// (`install-0008-numbered`).
    pub numbered_indexes: bool,
    /// Recorded by a framework whose module tables' ids are generated always (docs/decisions.md 5
    /// "Ids generated always", #754): `true` for every release this crate records, `false` for one
    /// an older framework recorded (the column's default). A column, not a key of `state`, so the
    /// release before still reads the state (`install-0010-ids`).
    pub ids_always: bool,
    /// The steps of the release's plan as the install executor stored them, opaque here
    /// (docs/decisions.md 5 "The install executor", #985): what a resumed run and a pending
    /// contract run, whatever a newer planner would plan. `None` for a release an older framework
    /// recorded and for a contracted one. A column, not a key of `state`, so the release before
    /// still reads the state (`install-0013-steps`).
    pub steps: Option<serde_json::Value>,
    /// The bridges that waited when the release was recorded, with what the database keeps of them,
    /// as the install executor stored them, opaque here (docs/decisions.md 5 "The columns of a
    /// release row", #1083). `None` for a release an older framework recorded. A column, not a key
    /// of `state`, so the release before still reads the state (`install-0016-held`).
    pub held: Option<serde_json::Value>,
    /// The required fields whose column holds no `NOT NULL`, as the install executor stored them,
    /// opaque here. For a release an older framework recorded: the list of the newest release
    /// before it that has one, since that framework neither reads nor settles it. `None` when no
    /// release has one (`install-0016-held`).
    pub loose: Option<serde_json::Value>,
}

/// The ops creating `zn_schema_release` and `zn_flag`, owner only. The install executor's framework
/// migration list holds them.
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_tables() -> Result<Vec<DdlOp>, IdentError> {
    let id = Ident::new;
    let column = |name: &str, ty, default| -> Result<TableColumn, IdentError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: id(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    let one_of = |table: &str, col: &str, values: &[&str]| -> Result<NamedCheck, IdentError> {
        Ok(NamedCheck {
            name: id(&format!("{table}__{col}__ck"))?,
            check: Check::OneOf {
                column: id(col)?,
                values: values.iter().filter_map(|v| SqlText::new(v)).collect(),
            },
        })
    };
    let release = CreateControlTable {
        table: id(RELEASE_TABLE)?,
        columns: vec![
            TableColumn::Identity(Identity {
                column: id("id")?,
                sequence: id("zn_schema_release__id__seq")?,
                start: 1,
                generated: Generated::Always,
            }),
            column("phase", ColumnType::Text, None)?,
            column("plan_sha256", ColumnType::Text, None)?,
            column("state", ColumnType::Jsonb, None)?,
            column(
                "created_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_schema_release__id__pk")?,
            columns: vec![id("id")?],
        },
        checks: vec![one_of(
            RELEASE_TABLE,
            "phase",
            &[
                ReleasePhase::Expanding.as_str(),
                ReleasePhase::Expanded.as_str(),
                ReleasePhase::Contracted.as_str(),
            ],
        )?],
        control_role: None,
    };
    let flag = CreateControlTable {
        table: id(FLAG_TABLE)?,
        columns: vec![
            column("name", ColumnType::Text, None)?,
            column("set_at", ColumnType::Timestamptz, Some(DefaultExpr::Now))?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_flag__name__pk")?,
            columns: vec![id("name")?],
        },
        checks: vec![one_of(FLAG_TABLE, "name", &[DEV])?],
        control_role: None,
    };
    Ok(vec![
        DdlOp::CreateControlTable(release),
        DdlOp::CreateControlTable(flag),
    ])
}

impl Migrator {
    /// The newest `n` releases, newest first.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists); `ZN-S322` for a row this code did not write.
    pub async fn latest_releases(&self, n: i64) -> Result<Vec<Release>, DbError> {
        let rows = run(&self.client, &stmt(LATEST, vec![Value::Int(n)])).await?;
        rows.iter().map(|row| release_of(row)).collect()
    }

    /// Appends a release without its steps, as an older framework recorded one (a run records them,
    /// [`Migrator::insert_release_marked`]); returns its id.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no id comes back.
    pub async fn insert_release(
        &self,
        phase: ReleasePhase,
        plan_sha256: &str,
        state: serde_json::Value,
    ) -> Result<i64, DbError> {
        let params = vec![
            Value::Text(phase.as_str().to_owned()),
            Value::Text(plan_sha256.to_owned()),
            Value::Json(state),
        ];
        let rows = run(&self.client, &stmt(INSERT, params)).await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(*id),
            _ => Err(DbError::Decode(
                "recording a release returned no id".to_owned(),
            )),
        }
    }

    /// Moves release `id` to `phase`; a contracted one loses its steps ([`Release::steps`]).
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn set_release_phase(&self, id: i64, phase: ReleasePhase) -> Result<(), DbError> {
        let params = vec![Value::Int(id), Value::Text(phase.as_str().to_owned())];
        execute(&self.client, &stmt(SET_PHASE, params))
            .await
            .map(drop)
    }

    /// Whether flag `name` is set.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists).
    pub async fn has_flag(&self, name: &str) -> Result<bool, DbError> {
        Ok(self
            .flag(HAS_FLAG, vec![Value::Text(name.to_owned())])
            .await?
            == Some(true))
    }

    /// Sets flag `name`; setting it again changes nothing.
    ///
    /// # Errors
    /// `ZN-S321` (`23514` for a name the table does not allow).
    pub async fn set_flag(&self, name: &str) -> Result<(), DbError> {
        execute(
            &self.client,
            &stmt(SET_FLAG, vec![Value::Text(name.to_owned())]),
        )
        .await
        .map(drop)
    }

    /// [`Migrator::latest_releases`] of `n`, and whether the backend that answered holds
    /// [`super::MIGRATION_LOCK`] (`instances.rs` `holds_lock`), in one statement: a run reads it
    /// right after taking the lock, so a statement that lands on another backend is caught before
    /// anything is applied.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists); `ZN-S322` for a row of another shape.
    pub async fn latest_releases_held(&self, n: i64) -> Result<(Vec<Release>, bool), DbError> {
        let start = self
            .latest_releases_held_due(n, &super::Due::none(), None)
            .await?;
        Ok((start.releases, start.held))
    }
}

/// The columns of a release row, as [`release_of`] reads them.
pub(super) const RELEASE_COLUMNS: usize = 9;

/// A release of its row's `id`, `phase`, `plan_sha256`, `state`, `numbered_indexes`, `ids_always`,
/// `steps`, `held` and `loose`, the columns of [`LATEST`] (also read beside the relaxed mark, `relaxed.rs`).
pub(super) fn release_of(row: &[Option<Value>]) -> Result<Release, DbError> {
    match row {
        [
            Some(Value::Int(id)),
            Some(Value::Text(phase)),
            Some(Value::Text(sha)),
            Some(Value::Json(state)),
            Some(Value::Bool(numbered)),
            Some(Value::Bool(ids)),
            steps @ (None | Some(Value::Json(_))),
            held @ (None | Some(Value::Json(_))),
            loose @ (None | Some(Value::Json(_))),
        ] => Ok(Release {
            id: *id,
            phase: ReleasePhase::parse(phase)
                .ok_or_else(|| DbError::Decode(format!("release phase {phase:?}")))?,
            plan_sha256: sha.clone(),
            state: state.clone(),
            numbered_indexes: *numbered,
            ids_always: *ids,
            steps: json_of(steps.as_ref()),
            held: json_of(held.as_ref()),
            loose: json_of(loose.as_ref()),
        }),
        _ => Err(DbError::Decode(
            "a release row has another shape".to_owned(),
        )),
    }
}

/// The document of a nullable `jsonb` cell.
fn json_of(cell: Option<&Value>) -> Option<serde_json::Value> {
    match cell {
        Some(Value::Json(document)) => Some(document.clone()),
        _ => None,
    }
}

// ── the run's first statement, with whether its partition step has work (AUDIT-1, rule 17) ──

/// What a run's first statement answers ([`Migrator::latest_releases_held_due`]).
#[derive(Debug, Clone, PartialEq)]
pub struct RunStart {
    /// The newest releases, newest first; empty when none is recorded.
    pub releases: Vec<Release>,
    /// Whether the backend that answered holds [`super::MIGRATION_LOCK`].
    pub held: bool,
    /// Whether the partition step has anything to do.
    pub due: bool,
    /// The framework migrations the ledger holds and this binary does not know, sorted: a newer
    /// release migrated (docs/decisions.md 5 "An older binary on a newer database"). Empty when the
    /// caller gave no list to compare with.
    pub unknown: Vec<String>,
}

/// The ledger's ids that the JSON array `$n` does not hold, sorted, as one JSON array.
fn unknown_expr(n: usize) -> String {
    format!(
        "(SELECT coalesce(jsonb_agg(l.\"id\" ORDER BY l.\"id\"), '[]'::jsonb) \
         FROM \"zn_migration\" AS l WHERE NOT EXISTS \
         (SELECT 1 FROM jsonb_array_elements_text(${n}::jsonb) AS y(id) WHERE y.id = l.\"id\"))"
    )
}

impl Migrator {
    /// [`Migrator::latest_releases_held`] and, in the same statement, whether the partition step
    /// of the run has anything to do for `due` ([`super::Due`]), so an idle run skips it without a
    /// round trip more, and with `known` (the framework migrations this binary knows) the ids of
    /// the ledger it does not. Under the lock, so no newer release migrates between this answer and
    /// the plan made from it. Without `known` the ledger is not read.
    ///
    /// # Errors
    /// As [`Migrator::latest_releases_held`].
    pub async fn latest_releases_held_due(
        &self,
        n: i64,
        due: &super::Due,
        known: Option<&[String]>,
    ) -> Result<RunStart, DbError> {
        let sql = format!(
            "SELECT \"r\".\"id\", \"r\".\"phase\", \"r\".\"plan_sha256\", \"r\".\"state\", \
             \"r\".\"numbered_indexes\", \"r\".\"ids_always\", \"r\".\"steps\", \"r\".\"held\", \
             \"r\".\"loose\", {}, {}, {} \
             FROM (SELECT 1) AS \"one\" LEFT JOIN LATERAL ({LATEST}) AS \"r\" ON true \
             ORDER BY \"r\".\"id\" DESC",
            super::instances::holds_lock(2),
            super::partitions::due_expr(3),
            known.map_or_else(|| "'[]'::jsonb".to_owned(), |_| unknown_expr(4)),
        );
        let mut params = vec![
            Value::Int(n),
            Value::Int(super::MIGRATION_LOCK),
            due.value(),
        ];
        if let Some(known) = known {
            params.push(Value::Json(known.into()));
        }
        let rows = run(&self.client, &stmt(&sql, params)).await?;
        let mut seen = None;
        let mut releases = Vec::with_capacity(rows.len());
        for row in rows {
            let Some((
                release,
                [
                    Some(Value::Bool(h)),
                    Some(Value::Bool(d)),
                    Some(Value::Json(ids)),
                ],
            )) = row.split_at_checked(RELEASE_COLUMNS)
            else {
                return Err(DbError::Decode(
                    "a release row beside the lock has another shape".to_owned(),
                ));
            };
            if seen.is_none() {
                seen = Some((*h, *d, super::super::schema_version::ids_of(ids)?));
            }
            if release.iter().all(Option::is_none) {
                continue;
            }
            releases.push(release_of(release)?);
        }
        let (held, due, unknown) =
            seen.ok_or_else(|| DbError::Decode("no row came back beside the lock".to_owned()))?;
        Ok(RunStart {
            releases,
            held,
            due,
            unknown,
        })
    }
}

// ── which framework recorded a release | docs/decisions.md 7.17 part 4, #573 ──

/// The column [`Release::numbered_indexes`] reads.
pub const NUMBERED_COLUMN: &str = "numbered_indexes";

/// The op adding [`NUMBERED_COLUMN`] to `zn_schema_release`: `boolean NOT NULL DEFAULT false`, a
/// constant default, so the add is metadata only (no rewrite) and every release recorded before it
/// reads as one an older framework recorded. The install executor's framework migration list holds
/// it (`install-0008-numbered`).
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_numbered_column() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AddColumn {
        table: Ident::new(RELEASE_TABLE)?,
        column: ddl::Column {
            name: Ident::new(NUMBERED_COLUMN)?,
            ty: ColumnType::Boolean,
            not_null: true,
            default: Some(DefaultExpr::Value(ddl::Literal::Bool(false))),
        },
    }])
}

// ── a release whose numbered builds were refused | docs/decisions.md 7.17 part 4 ──

/// Marks an expanding release as an older framework's: its numbered indexes not built, its plan and
/// its steps the ones without those builds. Guarded, so only the expanding release that recorded them changes; a
/// release already marked with the same hash is only read, so the mark taken again (a run that
/// stopped right after it) writes nothing and still answers true. One statement: the update, and
/// the read on the snapshot before it.
const MARK_OLDER: &str = "WITH \"m\" AS (UPDATE \"zn_schema_release\" SET \"numbered_indexes\" = false, \
     \"plan_sha256\" = $2::text, \"steps\" = $3::jsonb WHERE \"id\" = $1::int8 \
     AND \"phase\" = 'expanding' AND \"numbered_indexes\" RETURNING 1) \
     SELECT EXISTS (SELECT 1 FROM \"m\") OR EXISTS (SELECT 1 FROM \"zn_schema_release\" \
     WHERE \"id\" = $1::int8 AND \"phase\" = 'expanding' AND NOT \"numbered_indexes\" \
     AND \"plan_sha256\" = $2::text)";

impl Migrator {
    /// Records the expanding release `id` as one that does not build its installed numbered fields'
    /// indexes, with `plan_sha256`, the hash of its plan without them, and that plan's `steps`
    /// ([`Release::steps`]), so the run finishes it and its contract runs without them (the rows of
    /// one tenant refused a build; docs/decisions.md 7.17 part 4). Returns whether the release is
    /// so marked: true when this call marked it, and also when it already was with this same hash
    /// (nothing is written then, so the mark is idempotent); false, with nothing changed, when `id`
    /// is no expanding release or one already marked with another hash. One statement.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when the answer is not one boolean.
    pub async fn mark_release_older(
        &self,
        id: i64,
        plan_sha256: &str,
        steps: serde_json::Value,
    ) -> Result<bool, DbError> {
        let params = vec![
            Value::Int(id),
            Value::Text(plan_sha256.to_owned()),
            Value::Json(steps),
        ];
        let rows = run(&self.client, &stmt(MARK_OLDER, params)).await?;
        match rows.as_slice() {
            [row] => match row.as_slice() {
                [Some(Value::Bool(marked))] => Ok(*marked),
                _ => Err(DbError::Decode(
                    "the release mark answered another shape".to_owned(),
                )),
            },
            _ => Err(DbError::Decode(
                "the release mark answered another shape".to_owned(),
            )),
        }
    }
}

// ── the key of the target each release was recorded for | #849 ──

/// The column of `zn_schema_release` holding the key of the target its run moved tenants to
/// (`zn_install::sync::key`, the key `zn_tenant_sync` rows hold): a tenant whose row holds it has
/// finished every data step of that release's target, whenever it did (docs/decisions.md 5 "A
/// contract waits for every tenant of its release"). Null for a release recorded before it.
pub const RELEASE_SYNC_COLUMN: &str = "sync_sha256";

/// The op adding [`RELEASE_SYNC_COLUMN`] to `zn_schema_release`: nullable `text` with no default,
/// so the add is metadata only (no rewrite, no backfill) and every release recorded before it reads
/// as one whose key is unknown. The install executor's framework migration list holds it
/// (`install-0009-release-sync`).
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_sync_column() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AddColumn {
        table: Ident::new(RELEASE_TABLE)?,
        column: ddl::Column {
            name: Ident::new(RELEASE_SYNC_COLUMN)?,
            ty: ColumnType::Text,
            not_null: false,
            default: None,
        },
    }])
}

// ── which framework's ids a release made | docs/decisions.md 5 "Ids generated always", #754 ──

/// The column [`Release::ids_always`] reads.
pub const IDS_COLUMN: &str = "ids_always";

/// The op adding [`IDS_COLUMN`] to `zn_schema_release`: `boolean NOT NULL DEFAULT false`, a constant
/// default, so the add is metadata only (no rewrite) and every release recorded before it reads as
/// one whose module ids were made by default. The install executor's framework migration list
/// holds it (`install-0010-ids`).
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_ids_column() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AddColumn {
        table: Ident::new(RELEASE_TABLE)?,
        column: ddl::Column {
            name: Ident::new(IDS_COLUMN)?,
            ty: ColumnType::Boolean,
            not_null: true,
            default: Some(DefaultExpr::Value(ddl::Literal::Bool(false))),
        },
    }])
}

// ── the steps a release recorded | docs/decisions.md 5 "The install executor", #985 ──

/// The column [`Release::steps`] reads.
pub const STEPS_COLUMN: &str = "steps";

/// The op adding [`STEPS_COLUMN`] to `zn_schema_release`: nullable `jsonb` with no default, so the
/// add is metadata only (no rewrite, no backfill) and every release recorded before it reads as one
/// without steps, which is planned again. The install executor's framework migration list holds it
/// (`install-0013-steps`).
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_steps_column() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AddColumn {
        table: Ident::new(RELEASE_TABLE)?,
        column: ddl::Column {
            name: Ident::new(STEPS_COLUMN)?,
            ty: ColumnType::Jsonb,
            not_null: false,
            default: None,
        },
    }])
}

// ── the bridges a release holds and its loose columns | docs/decisions.md 5, #1083 ──

/// The column [`Release::held`] reads.
pub const HELD_COLUMN: &str = "held";
/// The column [`Release::loose`] reads.
pub const LOOSE_COLUMN: &str = "loose";

/// The ops adding [`HELD_COLUMN`] and [`LOOSE_COLUMN`] to `zn_schema_release`: nullable `jsonb` with
/// no default, so each add is metadata only (no rewrite, no backfill) and every release recorded
/// before them reads as one that did not know of held bridges. The install executor's framework
/// migration list holds them (`install-0016-held`).
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn release_held_columns() -> Result<Vec<DdlOp>, IdentError> {
    [HELD_COLUMN, LOOSE_COLUMN]
        .into_iter()
        .map(|name| {
            Ok(DdlOp::AddColumn {
                table: Ident::new(RELEASE_TABLE)?,
                column: ddl::Column {
                    name: Ident::new(name)?,
                    ty: ColumnType::Jsonb,
                    not_null: false,
                    default: None,
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_round_trip() {
        for phase in [
            ReleasePhase::Expanding,
            ReleasePhase::Expanded,
            ReleasePhase::Contracted,
        ] {
            assert_eq!(ReleasePhase::parse(phase.as_str()), Some(phase));
        }
        assert_eq!(ReleasePhase::parse("other"), None);
    }

    #[test]
    fn the_tables_are_owner_only_control_tables() {
        let ops = release_tables().unwrap_or_else(|e| panic!("{e}"));
        let statements: Vec<String> = ops.iter().flat_map(DdlOp::statements).collect();
        assert_eq!(statements.len(), 6, "{statements:#?}");
        assert!(statements[0].contains("CONSTRAINT \"zn_schema_release__phase__ck\""));
        assert!(statements[0].contains("\"state\" jsonb NOT NULL"));
        assert_eq!(
            statements[1],
            "REVOKE ALL ON \"zn_schema_release\" FROM PUBLIC"
        );
        assert_eq!(
            statements[2],
            "COMMENT ON TABLE \"zn_schema_release\" IS 'znova control table'"
        );
        assert!(statements[3].contains("'dev'"), "{}", statements[3]);
        assert_eq!(statements[4], "REVOKE ALL ON \"zn_flag\" FROM PUBLIC");
        assert_eq!(
            statements[5],
            "COMMENT ON TABLE \"zn_flag\" IS 'znova control table'"
        );
        assert!(statements.iter().all(|s| !s.contains("GRANT")));
    }
}
