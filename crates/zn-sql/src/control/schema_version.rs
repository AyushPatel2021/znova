//! The installed schema version as the control role reads it, for a server start that does not
//! migrate (docs/decisions.md section 5 "Migrations run outside server startup"): one statement,
//! never the migration lock, never DDL.

use super::migrator::{DEV, Release, ReleasePhase};
use super::{Control, stmt};
use crate::error::DbError;
use crate::query::{TenantId, Value};

/// How many of the newest schema releases a start reads: one in progress, the settled one and the
/// one before, as the install executor reads them.
pub const RELEASES_READ: i64 = 3;

/// The framework migration ids of `$1` (a JSON array, in its order) missing from the ledger, whether
/// the flag `$2` is set, the tenants without a finished install run (no `zn_tenant_sync` row: the
/// only ones that can be held), and the newest `$3` schema releases, newest first; at least one row
/// (the release columns null when none is recorded).
const SCHEMA_VERSION: &str = "SELECT m.missing, f.dev, u.unsynced, \
     r.\"id\", r.\"phase\", r.\"plan_sha256\", r.\"state\" \
     FROM (SELECT coalesce(jsonb_agg(x.id ORDER BY x.n), '[]'::jsonb) AS missing \
     FROM jsonb_array_elements_text($1::jsonb) WITH ORDINALITY AS x(id, n) \
     WHERE NOT EXISTS (SELECT 1 FROM \"zn_migration\" AS l WHERE l.\"id\" = x.id)) AS m \
     CROSS JOIN (SELECT EXISTS (SELECT 1 FROM \"zn_flag\" WHERE \"name\" = $2::text) AS dev) AS f \
     CROSS JOIN (SELECT coalesce(jsonb_agg(t.\"id\" ORDER BY t.\"id\"), '[]'::jsonb) AS unsynced \
     FROM \"zn_tenant\" AS t WHERE NOT EXISTS \
     (SELECT 1 FROM \"zn_tenant_sync\" AS s WHERE s.\"tenant_id\" = t.\"id\")) AS u \
     LEFT JOIN LATERAL (SELECT \"id\", \"phase\", \"plan_sha256\", \"state\" \
     FROM \"zn_schema_release\" ORDER BY \"id\" DESC LIMIT $3::int8) AS r ON true \
     ORDER BY r.\"id\" DESC";

/// What [`Control::schema_version`] read.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaVersion {
    /// The ids asked about that the ledger does not hold, in the order asked.
    pub missing: Vec<String>,
    /// Whether the database is flagged `dev`.
    pub dev: bool,
    /// The tenants without a finished install run, by id: a held tenant is always among them (the
    /// executor records a tenant only once its data steps finished).
    pub unsynced: Vec<TenantId>,
    /// The newest releases (at most [`RELEASES_READ`]), newest first; empty when none is recorded.
    pub releases: Vec<Release>,
}

impl Control {
    /// The installed schema version in one statement: which of `ids` (the framework migrations a
    /// binary knows) are not applied, the `dev` flag, the tenants without a finished install run and
    /// the newest schema releases. Needs `SELECT` on `zn_migration`, `zn_flag`,
    /// `zn_schema_release` and `zn_tenant_sync`, which the framework migration
    /// `server-0002-control-reads` grants the control role.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (`42P01` on a database never migrated, `42501` before the grant);
    /// `ZN-S322` for a row of another shape.
    pub async fn schema_version(&self, ids: &[&str]) -> Result<SchemaVersion, DbError> {
        let asked: Vec<serde_json::Value> = ids.iter().map(|&id| id.into()).collect();
        let rows = self
            .read(&stmt(
                SCHEMA_VERSION,
                vec![
                    Value::Json(serde_json::Value::Array(asked)),
                    Value::Text(DEV.to_owned()),
                    Value::Int(RELEASES_READ),
                ],
            ))
            .await?;
        decode(rows)
    }
}

fn shape() -> DbError {
    DbError::Decode("the schema version has another shape".to_owned())
}

/// The rows of [`SCHEMA_VERSION`] as a [`SchemaVersion`]: the first row's head, every row's release.
fn decode(rows: Vec<Vec<Option<Value>>>) -> Result<SchemaVersion, DbError> {
    let mut rows = rows.into_iter();
    let [missing, dev, unsynced, id, phase, sha, state] = seven(rows.next().ok_or_else(shape)?)?;
    let mut version = head(missing, dev, unsynced)?;
    push(&mut version, [id, phase, sha, state])?;
    for row in rows {
        let [_, _, _, id, phase, sha, state] = seven(row)?;
        push(&mut version, [id, phase, sha, state])?;
    }
    Ok(version)
}

fn seven(row: Vec<Option<Value>>) -> Result<[Option<Value>; 7], DbError> {
    <[Option<Value>; 7]>::try_from(row).map_err(|_| shape())
}

/// The ledger, flag and tenant columns.
fn head(
    missing: Option<Value>,
    dev: Option<Value>,
    unsynced: Option<Value>,
) -> Result<SchemaVersion, DbError> {
    let (
        Some(Value::Json(serde_json::Value::Array(missing))),
        Some(Value::Bool(dev)),
        Some(Value::Json(serde_json::Value::Array(unsynced))),
    ) = (missing, dev, unsynced)
    else {
        return Err(shape());
    };
    let missing = missing
        .into_iter()
        .map(|v| match v {
            serde_json::Value::String(s) => Ok(s),
            _ => Err(shape()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let unsynced = unsynced
        .into_iter()
        .map(|v| v.as_i64().map(TenantId).ok_or_else(shape))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SchemaVersion {
        missing,
        dev,
        unsynced,
        releases: Vec::new(),
    })
}

/// One release's columns (all null on the one row of a database with none).
fn push(version: &mut SchemaVersion, release: [Option<Value>; 4]) -> Result<(), DbError> {
    match release {
        [None, None, None, None] => Ok(()),
        [
            Some(Value::Int(id)),
            Some(Value::Text(phase)),
            Some(Value::Text(plan_sha256)),
            Some(Value::Json(state)),
        ] => {
            version.releases.push(Release {
                id,
                phase: ReleasePhase::parse(&phase)
                    .ok_or_else(|| DbError::Decode(format!("release phase {phase:?}")))?,
                plan_sha256,
                state,
            });
            Ok(())
        }
        _ => Err(shape()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(missing: &[&str], dev: bool) -> [Option<Value>; 3] {
        [
            Some(Value::Json(serde_json::json!(missing))),
            Some(Value::Bool(dev)),
            Some(Value::Json(serde_json::json!([4, 9]))),
        ]
    }

    #[test]
    fn rows_decode_into_the_version() {
        let none = [head(&["a"], true).to_vec(), vec![None, None, None, None]].concat();
        assert_eq!(
            decode(vec![none]),
            Ok(SchemaVersion {
                missing: vec!["a".to_owned()],
                dev: true,
                unsynced: vec![TenantId(4), TenantId(9)],
                releases: vec![],
            })
        );
        let release = |id: i64, phase: &str| {
            [
                head(&[], false).to_vec(),
                vec![
                    Some(Value::Int(id)),
                    Some(Value::Text(phase.to_owned())),
                    Some(Value::Text("s".to_owned())),
                    Some(Value::Json(serde_json::json!({}))),
                ],
            ]
            .concat()
        };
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
        for bad in [
            vec![],
            vec![vec![None]],
            vec![[vec![None, None, None], vec![None, None, None, None]].concat()],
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
                        Some(Value::Json(serde_json::json!([]))),
                    ],
                    vec![None, None, None, None],
                ]
                .concat(),
            ],
            vec![
                [
                    vec![
                        Some(Value::Json(serde_json::json!([]))),
                        Some(Value::Bool(false)),
                        Some(Value::Json(serde_json::json!(["x"]))),
                    ],
                    vec![None, None, None, None],
                ]
                .concat(),
            ],
        ] {
            assert!(decode(bad.clone()).is_err(), "{bad:?}");
        }
    }
}
