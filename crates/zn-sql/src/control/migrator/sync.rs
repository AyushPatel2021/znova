//! Which tenants already have the install target, on the owner connection (`docs/decisions.md`
//! section 5 "Tenants already up to date").
//!
//! `zn_tenant_sync` holds one row per tenant whose data half last finished in full: the key of the
//! target it finished (a SHA-256 the install executor computes and this crate never looks into) and
//! when. The executor finds the tenants whose row holds the current key in one statement for up to
//! [`SYNC_PAGE`] tenants, deletes the others' rows before it touches any of them, and writes a row
//! only after a tenant's data half finished (for all of a run's finished tenants at once), so a
//! tenant a run stopped part way, held or never reached has no row and runs again. Anything else
//! that writes a tenant's install state (a restore or move of the tenant, a repair by hand, the
//! tenant's deletion) deletes its row with [`Migrator::forget_synced`]. A control table like
//! `zn_schema_release`: no row-level security, `REVOKE ALL FROM PUBLIC`, written by the owner only
//! (the control role reads it for a start's schema check), never reached by the application role (the server's start refuses an application role that
//! reaches it, `ZN-H434`); it holds tenant ids and keys, never row data.

use super::{Migrator, stmt};
use crate::db::{execute, run};
use crate::ddl::{
    self, ColumnType, CreateControlTable, DdlOp, DefaultExpr, PrimaryKey, TableColumn,
};
use crate::error::DbError;
use crate::ident::{Ident, IdentError};
use crate::query::{TenantId, Value};

/// `zn_tenant_sync (tenant_id, sync_sha256, synced_at)`: the target each tenant last finished.
pub const SYNC_TABLE: &str = "zn_tenant_sync";
/// The most tenants one statement of [`Migrator::synced_among`], [`Migrator::forget_synced`] or
/// [`Migrator::mark_synced`] names; more are sent a page at a time, never refused.
pub const SYNC_PAGE: usize = 10_000;

/// The tenants among `$2` (a JSON array of ids) whose row holds key `$1`.
const SYNCED_AMONG: &str = "SELECT \"tenant_id\" FROM \"zn_tenant_sync\" \
     WHERE \"sync_sha256\" = $1::text \
     AND \"tenant_id\" IN (SELECT jsonb_array_elements_text($2::jsonb)::int8)";
/// Deletes the rows of the tenants among `$1` (a JSON array of ids).
const FORGET: &str = "DELETE FROM \"zn_tenant_sync\" \
     WHERE \"tenant_id\" IN (SELECT jsonb_array_elements_text($1::jsonb)::int8)";
/// Records that the tenants among `$1` (a JSON array of ids) finished the target of key `$2`.
const MARK: &str = "INSERT INTO \"zn_tenant_sync\" (\"tenant_id\", \"sync_sha256\") \
     SELECT DISTINCT jsonb_array_elements_text($1::jsonb)::int8, $2::text \
     ON CONFLICT (\"tenant_id\") \
     DO UPDATE SET \"sync_sha256\" = EXCLUDED.\"sync_sha256\", \"synced_at\" = now()";
/// The tenants among `$2` (a JSON array of ids) with no row recorded at or after release `$1` was
/// (`zn_schema_release.created_at`): none of their data halves finished since, so they are behind
/// it (docs/decisions.md 5 "A contract waits for every tenant of its release"). A release that is
/// not there leaves every one behind.
const BEHIND_AMONG: &str = "SELECT \"t\".\"id\" FROM \
     (SELECT DISTINCT jsonb_array_elements_text($2::jsonb)::int8 AS \"id\") AS \"t\" \
     WHERE NOT EXISTS (SELECT 1 FROM \"zn_tenant_sync\" AS \"s\" \
     JOIN \"zn_schema_release\" AS \"r\" ON \"r\".\"id\" = $1::int8 \
     WHERE \"s\".\"tenant_id\" = \"t\".\"id\" AND \"s\".\"synced_at\" >= \"r\".\"created_at\")";

/// The op creating `zn_tenant_sync`, owner only. The install executor's framework migration list
/// holds it.
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn sync_table() -> Result<DdlOp, IdentError> {
    let column = |name: &str, ty, default| -> Result<TableColumn, IdentError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: Ident::new(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    Ok(DdlOp::CreateControlTable(CreateControlTable {
        table: Ident::new(SYNC_TABLE)?,
        columns: vec![
            column("tenant_id", ColumnType::Bigint, None)?,
            column("sync_sha256", ColumnType::Text, None)?,
            column("synced_at", ColumnType::Timestamptz, Some(DefaultExpr::Now))?,
        ],
        primary_key: PrimaryKey {
            name: Ident::new("zn_tenant_sync__tenant_id__pk")?,
            columns: vec![Ident::new("tenant_id")?],
        },
        checks: vec![],
        control_role: None,
    }))
}

/// `tenants` as a JSON array of ids.
fn ids(tenants: &[TenantId]) -> Value {
    Value::Json(serde_json::Value::Array(
        tenants.iter().map(|t| t.0.into()).collect(),
    ))
}

impl Migrator {
    /// The tenants of `tenants` whose last finished target has key `key`, in the order of
    /// `tenants`: one statement per [`SYNC_PAGE`] tenants, none for no tenant.
    ///
    /// # Errors
    /// `ZN-S321` (`42P01` before the table exists); `ZN-S322` for a row of another shape.
    pub async fn synced_among(
        &self,
        key: &str,
        tenants: &[TenantId],
    ) -> Result<Vec<TenantId>, DbError> {
        let mut found = std::collections::HashSet::new();
        for page in tenants.chunks(SYNC_PAGE) {
            let params = vec![Value::Text(key.to_owned()), ids(page)];
            for row in run(&self.client, &stmt(SYNCED_AMONG, params)).await? {
                match row.as_slice() {
                    [Some(Value::Int(id))] => found.insert(*id),
                    _ => {
                        return Err(DbError::Decode(
                            "a tenant sync row has another shape".to_owned(),
                        ));
                    }
                };
            }
        }
        Ok(tenants
            .iter()
            .copied()
            .filter(|t| found.contains(&t.0))
            .collect())
    }

    /// Deletes the rows of `tenants`: one statement per [`SYNC_PAGE`] tenants, none for no tenant.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn forget_synced(&self, tenants: &[TenantId]) -> Result<(), DbError> {
        for page in tenants.chunks(SYNC_PAGE) {
            execute(&self.client, &stmt(FORGET, vec![ids(page)])).await?;
        }
        Ok(())
    }

    /// Records that `tenants` finished the target of key `key`, replacing their earlier rows: one
    /// statement per [`SYNC_PAGE`] tenants, none for no tenant.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn mark_synced(&self, tenants: &[TenantId], key: &str) -> Result<(), DbError> {
        for page in tenants.chunks(SYNC_PAGE) {
            let params = vec![ids(page), Value::Text(key.to_owned())];
            execute(&self.client, &stmt(MARK, params)).await?;
        }
        Ok(())
    }

    // ── a contract waits for every tenant of its release | #849 ──

    /// The tenants of `tenants` whose data half last finished before release `release` was recorded,
    /// or never (no row), in the order of `tenants`: they have not run that release's data steps,
    /// since a run records each tenant it moved in full only after its data half, under the
    /// release it serves. One statement per [`SYNC_PAGE`] tenants, none for no tenant.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for a row of another shape.
    pub async fn behind_among(
        &self,
        release: i64,
        tenants: &[TenantId],
    ) -> Result<Vec<TenantId>, DbError> {
        let mut found = std::collections::HashSet::new();
        for page in tenants.chunks(SYNC_PAGE) {
            let params = vec![Value::Int(release), ids(page)];
            for row in run(&self.client, &stmt(BEHIND_AMONG, params)).await? {
                match row.as_slice() {
                    [Some(Value::Int(id))] => found.insert(*id),
                    _ => {
                        return Err(DbError::Decode(
                            "a tenant behind a release has another shape".to_owned(),
                        ));
                    }
                };
            }
        }
        Ok(tenants
            .iter()
            .copied()
            .filter(|t| found.contains(&t.0))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_an_owner_only_control_table_led_by_the_tenant() {
        let op = sync_table().unwrap_or_else(|e| panic!("{e}"));
        let statements = op.statements();
        assert_eq!(statements.len(), 3, "{statements:#?}");
        assert!(
            statements[0].contains("\"tenant_id\" bigint NOT NULL"),
            "{}",
            statements[0]
        );
        assert!(
            statements[0].contains("PRIMARY KEY (\"tenant_id\")"),
            "{}",
            statements[0]
        );
        assert_eq!(
            statements[1],
            "REVOKE ALL ON \"zn_tenant_sync\" FROM PUBLIC"
        );
        assert_eq!(
            statements[2],
            "COMMENT ON TABLE \"zn_tenant_sync\" IS 'znova control table'"
        );
        assert!(statements.iter().all(|s| !s.contains("GRANT")));
    }

    #[test]
    fn tenants_go_as_one_json_array() {
        assert_eq!(
            ids(&[TenantId(3), TenantId(1)]),
            Value::Json(serde_json::json!([3, 1]))
        );
        assert_eq!(ids(&[]), Value::Json(serde_json::json!([])));
    }
}
