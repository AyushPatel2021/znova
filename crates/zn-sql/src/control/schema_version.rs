//! The installed schema version as the control role reads it, for a server start that does not
//! migrate (docs/decisions.md section 5 "Migrations run outside server startup"): one statement,
//! never the migration lock, never DDL. It also says whether a migration run holds the lock right
//! now: `pg_locks` is readable by every role, so the start sees a run in progress without waiting on
//! it.

use super::migrator::{DEV, MIGRATION_LOCK, Release, ReleasePhase};
use super::{Control, stmt};
use crate::db::Counted;
use crate::error::DbError;
use crate::query::Value;

/// How many of the newest schema releases a start reads: one in progress, the settled one and the
/// one before, as the install executor reads them.
pub const RELEASES_READ: i64 = 3;

/// The most tenants without a finished install run a schema check counts (review 2026-12-19: every
/// unsynced id in one array was 81 ms and 689 KB at 100,000 tenants, on every check, while the start
/// only counts them). Past it the count says `capped`.
pub const UNSYNCED_CAP: i64 = 10_000;

/// The framework migration ids of `$1` (a JSON array, in its order) missing from the ledger, whether
/// the flag `$2` is set, whether a session holds the advisory lock `$4` (high 32 bits) `$5` (low 32
/// bits) in this database (a bigint key shows in `pg_locks` as `classid`, `objid`, `objsubid` 1),
/// how many tenants have no finished install run (no `zn_tenant_sync` row: the only ones that can
/// be held), counted up to `$6` rows, the ids the ledger holds and `$1` does not (a newer release
/// migrated), sorted, and the newest `$3`
/// schema releases, newest first; at least one row (the release columns null when none is recorded).
const SCHEMA_VERSION: &str = "SELECT m.missing, f.dev, k.running, u.unsynced, w.newer, \
     r.\"id\", r.\"phase\", r.\"plan_sha256\", r.\"state\", r.\"held\" \
     FROM (SELECT coalesce(jsonb_agg(x.id ORDER BY x.n), '[]'::jsonb) AS missing \
     FROM jsonb_array_elements_text($1::jsonb) WITH ORDINALITY AS x(id, n) \
     WHERE NOT EXISTS (SELECT 1 FROM \"zn_migration\" AS l WHERE l.\"id\" = x.id)) AS m \
     CROSS JOIN (SELECT EXISTS (SELECT 1 FROM \"zn_flag\" WHERE \"name\" = $2::text) AS dev) AS f \
     CROSS JOIN (SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_locks AS l \
     WHERE l.locktype = 'advisory' AND l.granted \
     AND l.database = (SELECT d.oid FROM pg_catalog.pg_database AS d \
     WHERE d.datname = current_database()) \
     AND l.classid = $4::int8::oid AND l.objid = $5::int8::oid AND l.objsubid = 1) AS running) AS k \
     CROSS JOIN (SELECT count(*) AS unsynced FROM (SELECT 1 FROM \"zn_tenant\" AS t WHERE NOT EXISTS \
     (SELECT 1 FROM \"zn_tenant_sync\" AS s WHERE s.\"tenant_id\" = t.\"id\") LIMIT $6::int8) AS c) AS u \
     CROSS JOIN (SELECT coalesce(jsonb_agg(l.\"id\" ORDER BY l.\"id\"), '[]'::jsonb) AS newer \
     FROM \"zn_migration\" AS l WHERE NOT EXISTS \
     (SELECT 1 FROM jsonb_array_elements_text($1::jsonb) AS y(id) WHERE y.id = l.\"id\")) AS w \
     LEFT JOIN LATERAL (SELECT \"id\", \"phase\", \"plan_sha256\", \"state\", \"held\" \
     FROM \"zn_schema_release\" ORDER BY \"id\" DESC LIMIT $3::int8) AS r ON true \
     ORDER BY r.\"id\" DESC";

/// What [`Control::schema_version`] read.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaVersion {
    /// The ids asked about that the ledger does not hold, in the order asked.
    pub missing: Vec<String>,
    /// Whether the database is flagged `dev`.
    pub dev: bool,
    /// Whether a migration run (`zn migrate`, a start that migrates, a tenant bootstrap) holds the
    /// migration lock right now: its release may be recorded while its data half still runs.
    pub running: bool,
    /// How many tenants have no finished install run, up to [`UNSYNCED_CAP`]: a held tenant is
    /// always among them (the executor records a tenant only once its data steps finished).
    pub unsynced: Counted,
    /// The framework migrations the ledger holds and this binary does not know, sorted: a newer
    /// release migrated (a rolling deploy or a rollback), so its additions, such as a reviewed
    /// cross-tenant function, are expected (docs/decisions.md 5 "Release N works against schema N-1
    /// and N").
    pub newer: Vec<String>,
    /// The newest releases (at most [`RELEASES_READ`]), newest first; empty when none is recorded.
    pub releases: Vec<Release>,
}

impl Control {
    /// The installed schema version in one statement: which of `ids` (the framework migrations a
    /// binary knows) are not applied, the `dev` flag, whether a run holds the migration lock, the
    /// tenants without a finished install run and the newest schema releases. Needs `SELECT` on `zn_migration`, `zn_flag`,
    /// `zn_schema_release` and `zn_tenant_sync`, which the framework migration
    /// `server-0002-control-reads` grants the control role.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (`42P01` on a database never migrated, `42703` while the migration
    /// that adds a column it reads is pending, `42501` before the grant); `ZN-S322` for a row of
    /// another shape.
    pub async fn schema_version(&self, ids: &[&str]) -> Result<SchemaVersion, DbError> {
        let asked: Vec<serde_json::Value> = ids.iter().map(|&id| id.into()).collect();
        let rows = self
            .read(&stmt(
                SCHEMA_VERSION,
                vec![
                    Value::Json(serde_json::Value::Array(asked)),
                    Value::Text(DEV.to_owned()),
                    Value::Int(RELEASES_READ),
                    Value::Int(lock_half(MIGRATION_LOCK >> 32)),
                    Value::Int(lock_half(MIGRATION_LOCK)),
                    Value::Int(UNSYNCED_CAP + 1),
                ],
            ))
            .await?;
        decode(rows)
    }
}

/// The low 32 bits of `key`, as `pg_locks` shows each half of a bigint advisory lock key (an `oid`,
/// so never negative).
fn lock_half(key: i64) -> i64 {
    key & 0xffff_ffff
}

fn shape() -> DbError {
    DbError::Decode("the schema version has another shape".to_owned())
}

/// The rows of [`SCHEMA_VERSION`] as a [`SchemaVersion`]: the first row's head, every row's release.
fn decode(rows: Vec<Vec<Option<Value>>>) -> Result<SchemaVersion, DbError> {
    let mut rows = rows.into_iter();
    let [
        missing,
        dev,
        running,
        unsynced,
        newer,
        id,
        phase,
        sha,
        state,
        held,
    ] = ten(rows.next().ok_or_else(shape)?)?;
    let mut version = head(missing, dev, running, unsynced)?;
    version.newer = match newer {
        Some(Value::Json(ids)) => ids_of(&ids)?,
        _ => return Err(shape()),
    };
    push(&mut version, [id, phase, sha, state, held])?;
    for row in rows {
        let [_, _, _, _, _, id, phase, sha, state, held] = ten(row)?;
        push(&mut version, [id, phase, sha, state, held])?;
    }
    Ok(version)
}

fn ten(row: Vec<Option<Value>>) -> Result<[Option<Value>; 10], DbError> {
    <[Option<Value>; 10]>::try_from(row).map_err(|_| shape())
}

/// The ledger, flag, lock and tenant columns.
fn head(
    missing: Option<Value>,
    dev: Option<Value>,
    running: Option<Value>,
    unsynced: Option<Value>,
) -> Result<SchemaVersion, DbError> {
    let (
        Some(Value::Json(missing)),
        Some(Value::Bool(dev)),
        Some(Value::Bool(running)),
        Some(Value::Int(unsynced)),
    ) = (missing, dev, running, unsynced)
    else {
        return Err(shape());
    };
    let missing = ids_of(&missing)?;
    let unsynced = Counted {
        n: unsynced.min(UNSYNCED_CAP),
        capped: unsynced > UNSYNCED_CAP,
    };
    Ok(SchemaVersion {
        missing,
        dev,
        running,
        unsynced,
        newer: Vec::new(),
        releases: Vec::new(),
    })
}

/// The ids of a JSON array of strings.
pub(super) fn ids_of(ids: &serde_json::Value) -> Result<Vec<String>, DbError> {
    ids.as_array()
        .ok_or_else(shape)?
        .iter()
        .map(|id| id.as_str().map(str::to_owned).ok_or_else(shape))
        .collect()
}

/// One release's columns (all null on the one row of a database with none).
fn push(version: &mut SchemaVersion, release: [Option<Value>; 5]) -> Result<(), DbError> {
    match release {
        [None, None, None, None, None] => Ok(()),
        [
            Some(Value::Int(id)),
            Some(Value::Text(phase)),
            Some(Value::Text(plan_sha256)),
            Some(Value::Json(state)),
            held @ (None | Some(Value::Json(_))),
        ] => {
            version.releases.push(Release {
                id,
                phase: ReleasePhase::parse(&phase)
                    .ok_or_else(|| DbError::Decode(format!("release phase {phase:?}")))?,
                plan_sha256,
                state,
                // Not read on the control role: a start that does not migrate plans nothing, and the
                // column may not exist yet while `install-0008-numbered` is pending.
                numbered_indexes: false,
                // The same: `install-0010-ids` may be pending (decisions 5 "Ids generated always").
                ids_always: false,
                // The same: `install-0013-steps` may be pending, and a start runs no step.
                steps: None,
                held: match held {
                    Some(Value::Json(held)) => Some(held),
                    _ => None,
                },
                // Not read: what a start needs of it is in the relaxed columns.
                loose: None,
            });
            Ok(())
        }
        _ => Err(shape()),
    }
}

// ── Whether a newer release migrated, for the own set checks | R-rights3 ──

/// SQLSTATE `undefined_table`: the ledger does not exist yet.
const UNDEFINED_TABLE: &str = "42P01";
/// SQLSTATE `insufficient_privilege`: the control role was not granted its reads yet.
const INSUFFICIENT_PRIVILEGE: &str = "42501";

impl Control {
    /// Whether a newer release migrated: the ledger holds a framework migration that `ids` (the
    /// migrations a binary knows) do not, as [`SchemaVersion::newer`] lists it, but on its own and
    /// before the control connection's role is checked, since the own set checks honour the
    /// catalog's marks only then (docs/decisions.md 7.1 "Own sets read from the catalog"). A
    /// database never migrated (`42P01`) or a control role not yet granted its reads (`42501`)
    /// answers `false`: no newer release can have migrated there, and the checks then judge by this
    /// binary's names alone, the strict reading. One statement, [`Control::ledger`]'s with no
    /// writer asked about, so a start that needs both sends it once.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` for any other failure; `ZN-S322` for a row of another shape.
    pub async fn newer_release(&self, ids: &[&str]) -> Result<bool, DbError> {
        Ok(self.ledger(ids, &[]).await?.newer)
    }
}

// ── The ledger's view for the start's role checks (docs/decisions.md 7.7 "Writer definers") ──

/// Whether the ledger holds a framework migration id the JSON array `$1` does not (any `newer`
/// id of [`SCHEMA_VERSION`]), and the ids among the JSON array `$2` (the writers' migrations)
/// it holds, sorted.
const LEDGER: &str = "SELECT EXISTS (SELECT 1 FROM \"zn_migration\" AS l WHERE NOT EXISTS \
     (SELECT 1 FROM jsonb_array_elements_text($1::jsonb) AS y(id) WHERE y.id = l.\"id\")), \
     (SELECT coalesce(jsonb_agg(l.\"id\" ORDER BY l.\"id\"), '[]'::jsonb) FROM \"zn_migration\" AS l \
     WHERE l.\"id\" IN (SELECT jsonb_array_elements_text($2::jsonb)))";

/// What the start's role checks read in the ledger ([`Control::ledger`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    /// A newer release migrated ([`Control::newer_release`]).
    pub newer: bool,
    /// The writers' migrations the ledger holds, sorted: the writers that must exist.
    pub writers: Vec<String>,
}

impl Control {
    /// [`Control::newer_release`] and, in the same statement, which of `writers` (the migrations
    /// that create the writer definers, `zn_sql::audit_role::writer_migrations`) the ledger holds,
    /// for the audit role's check (`ZN-H666`). A database never migrated (`42P01`) or a control role
    /// not yet granted its reads (`42501`) answers neither: no migration ran there. One statement.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` for any other failure; `ZN-S322` for a row of another shape.
    pub async fn ledger(&self, ids: &[&str], writers: &[&str]) -> Result<Ledger, DbError> {
        let json =
            |list: &[&str]| serde_json::Value::Array(list.iter().map(|&id| id.into()).collect());
        let rows = match self
            .read(&stmt(
                LEDGER,
                vec![Value::Json(json(ids)), Value::Json(json(writers))],
            ))
            .await
        {
            Ok(rows) => rows,
            Err(e) if matches!(e.sqlstate(), Some(UNDEFINED_TABLE | INSUFFICIENT_PRIVILEGE)) => {
                return Ok(Ledger::default());
            }
            Err(e) => return Err(e),
        };
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Bool(newer)), Some(Value::Json(held))]) => Ok(Ledger {
                newer: *newer,
                writers: ids_of(held)?,
            }),
            _ => Err(shape()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(missing: &[&str], dev: bool) -> [Option<Value>; 5] {
        [
            Some(Value::Json(serde_json::json!(missing))),
            Some(Value::Bool(dev)),
            Some(Value::Bool(!dev)),
            Some(Value::Int(2)),
            Some(Value::Json(if dev {
                serde_json::json!(["later-0001-x"])
            } else {
                serde_json::json!([])
            })),
        ]
    }

    #[test]
    fn rows_decode_into_the_version() {
        let none = [
            head(&["a"], true).to_vec(),
            vec![None, None, None, None, None],
        ]
        .concat();
        assert_eq!(
            decode(vec![none]),
            Ok(SchemaVersion {
                missing: vec!["a".to_owned()],
                dev: true,
                running: false,
                unsynced: Counted {
                    n: 2,
                    capped: false
                },
                newer: vec!["later-0001-x".to_owned()],
                releases: vec![],
            })
        );
        let two = decode(vec![release(2, "expanding"), release(1, "expanded")]);
        assert_eq!(
            two.map(|v| v
                .releases
                .iter()
                .map(|r| (r.id, r.phase))
                .collect::<Vec<_>>()),
            Ok(vec![
                (2, ReleasePhase::Expanding),
                (1, ReleasePhase::Expanded)
            ])
        );
    }

    #[test]
    fn the_lock_key_splits_as_pg_locks_shows_it() {
        let (high, low) = (lock_half(MIGRATION_LOCK >> 32), lock_half(MIGRATION_LOCK));
        assert_eq!((high << 32) | low, MIGRATION_LOCK);
        assert!((0..=0xffff_ffff).contains(&high) && (0..=0xffff_ffff).contains(&low));
        assert_eq!(lock_half(-1), 0xffff_ffff, "an oid is never negative");
    }

    /// A release row after the head columns.
    fn release(id: i64, phase: &str) -> Vec<Option<Value>> {
        [
            head(&[], false).to_vec(),
            vec![
                Some(Value::Int(id)),
                Some(Value::Text(phase.to_owned())),
                Some(Value::Text("s".to_owned())),
                Some(Value::Json(serde_json::json!({}))),
                None,
            ],
        ]
        .concat()
    }

    #[test]
    fn rows_out_of_shape_are_refused() {
        for bad in [
            vec![],
            vec![vec![None]],
            vec![
                [
                    vec![None, None, None, None, None],
                    vec![None, None, None, None, None],
                ]
                .concat(),
            ],
            vec![
                [
                    head(&[], false)[..4].to_vec(),
                    vec![None, None, None, None, None],
                ]
                .concat(),
            ],
            vec![release(1, "gone")],
            vec![
                [
                    head(&[], false).to_vec(),
                    vec![Some(Value::Int(1)), None, None, None],
                ]
                .concat(),
            ],
            vec![
                [
                    vec![
                        Some(Value::Json(serde_json::json!([1]))),
                        Some(Value::Bool(false)),
                        Some(Value::Bool(false)),
                        Some(Value::Int(0)),
                        Some(Value::Json(serde_json::json!([]))),
                    ],
                    vec![None, None, None, None, None],
                ]
                .concat(),
            ],
            vec![
                [
                    vec![
                        Some(Value::Json(serde_json::json!([]))),
                        Some(Value::Bool(false)),
                        Some(Value::Bool(false)),
                        Some(Value::Int(0)),
                        Some(Value::Json(serde_json::json!([2]))),
                    ],
                    vec![None, None, None, None, None],
                ]
                .concat(),
            ],
        ] {
            assert!(decode(bad.clone()).is_err(), "{bad:?}");
        }
        let no_lock = [
            vec![
                Some(Value::Json(serde_json::json!([]))),
                Some(Value::Bool(false)),
                None,
                Some(Value::Int(0)),
                Some(Value::Json(serde_json::json!([]))),
            ],
            vec![None, None, None, None, None],
        ]
        .concat();
        assert!(
            decode(vec![no_lock]).is_err(),
            "the lock column is required"
        );
    }

    #[test]
    fn the_unsynced_count_stops_at_its_cap() {
        let at = |n: i64| {
            let mut row = head(&[], false).to_vec();
            row[3] = Some(Value::Int(n));
            row.extend([None, None, None, None, None]);
            decode(vec![row]).map(|v| v.unsynced)
        };
        assert_eq!(
            at(UNSYNCED_CAP),
            Ok(Counted {
                n: UNSYNCED_CAP,
                capped: false
            })
        );
        assert_eq!(
            at(UNSYNCED_CAP + 1),
            Ok(Counted {
                n: UNSYNCED_CAP,
                capped: true
            })
        );
    }
}
