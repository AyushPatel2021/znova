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
//! tenant's deletion) deletes its row with [`Migrator::forget_synced`]. A tenant held for repeated
//! numbers is the one row whose key is no target's ([`HELD_NUMBERS_KEY`]): written over its key when
//! its numbers are found repeating, and with a fresh time once a walk moved its data, so every run
//! visits it and a contract knows whether it moved since the release. A control table like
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
/// The most tenants one statement of [`Migrator::synced_among`], [`Migrator::forget_synced`],
/// [`Migrator::mark_synced`] or [`Migrator::hold_synced`] names; more are sent a page at a time, never
/// refused.
pub const SYNC_PAGE: usize = 10_000;
/// The key of a tenant held for repeated numbers (`ZN-H819`, docs/decisions.md 7.17 part 4 (2) and
/// section 5 "A contract waits for every tenant of its release"): never a SHA-256 hex digest (not 64
/// hexadecimal characters), so it matches no run's key and no release's. A run that finds a tenant's
/// numbers repeating writes it over the tenant's key ([`Migrator::hold_synced`]), and the walk that moves such a tenant while the numbered indexes are
/// unbuilt records it with this key ([`Migrator::mark_synced`]): every later run visits the tenant,
/// and a contract still knows whether its data moved since the release.
pub const HELD_NUMBERS_KEY: &str = "held:numbers";

/// The tenants among `$2` (a JSON array of ids) whose row holds key `$1`.
const SYNCED_AMONG: &str = "SELECT \"tenant_id\" FROM \"zn_tenant_sync\" \
     WHERE \"sync_sha256\" = $1::text \
     AND \"tenant_id\" IN (SELECT jsonb_array_elements_text($2::jsonb)::int8)";
/// Deletes the rows of the tenants among `$1` (a JSON array of ids).
const FORGET: &str = "DELETE FROM \"zn_tenant_sync\" \
     WHERE \"tenant_id\" IN (SELECT jsonb_array_elements_text($1::jsonb)::int8)";
/// Writes key `$2` over the rows of the tenants among `$1` (a JSON array of ids): the time kept, but
/// for a row that held key `$3` (the run's), stamped now.
const HOLD: &str = "UPDATE \"zn_tenant_sync\" SET \"sync_sha256\" = $2::text, \
     \"synced_at\" = CASE WHEN \"sync_sha256\" = $3::text THEN now() ELSE \"synced_at\" END \
     WHERE \"tenant_id\" IN (SELECT jsonb_array_elements_text($1::jsonb)::int8)";
/// Records that the tenants among `$1` (a JSON array of ids) finished the target of key `$2`.
const MARK: &str = "INSERT INTO \"zn_tenant_sync\" (\"tenant_id\", \"sync_sha256\") \
     SELECT DISTINCT jsonb_array_elements_text($1::jsonb)::int8, $2::text \
     ON CONFLICT (\"tenant_id\") \
     DO UPDATE SET \"sync_sha256\" = EXCLUDED.\"sync_sha256\", \"synced_at\" = now()";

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

    /// Writes [`HELD_NUMBERS_KEY`] over the rows of `tenants` (a tenant with no row keeps none):
    /// one statement per [`SYNC_PAGE`] tenants, none for no tenant. So no later run skips them. Each
    /// keeps when its data last finished, so a contract still reads it as behind a release it has
    /// not moved under until a walk moves it, but for a row that held `current`, the key of the
    /// calling run: that tenant finished the run's very target, so it is stamped now, as up to date
    /// as the release the run records with that key (docs/decisions.md 7.17 part 4 (2)).
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn hold_synced(&self, tenants: &[TenantId], current: &str) -> Result<(), DbError> {
        for page in tenants.chunks(SYNC_PAGE) {
            let params = vec![
                ids(page),
                Value::Text(HELD_NUMBERS_KEY.to_owned()),
                Value::Text(current.to_owned()),
            ];
            execute(&self.client, &stmt(HOLD, params)).await?;
        }
        Ok(())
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
    fn the_held_key_can_never_be_a_sha256_hex_digest() {
        let digest = |k: &str| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit());
        assert!(!digest(HELD_NUMBERS_KEY), "{HELD_NUMBERS_KEY}");
        assert!(digest(&"ab".repeat(32)), "the predicate itself");
        assert!(HOLD.starts_with("UPDATE \"zn_tenant_sync\" SET \"sync_sha256\""));
        assert!(
            HOLD.contains("CASE WHEN \"sync_sha256\" = $3::text THEN now() ELSE \"synced_at\" END"),
            "the time is kept but for the run's own key: {HOLD}"
        );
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
