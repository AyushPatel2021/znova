//! Which of a page of tenants are suspended, for the job worker: it lists tenants with due work
//! through the cross-tenant listing (`Db::due_tenants`) and runs framework work only for suspended
//! ones (docs/decisions.md 2.3). One statement per page, never a read of every tenant.

use super::{Control, stmt};
use crate::error::DbError;
use crate::query::{TenantId, Value};

/// The tenants among `$1` (a JSON array of ids) whose status is not `active`.
const SUSPENDED_AMONG: &str = "SELECT \"id\" FROM \"zn_tenant\" WHERE \"id\" IN \
     (SELECT jsonb_array_elements_text($1::jsonb)::int8) AND \"status\" <> 'active'";

impl Control {
    /// The tenants of `tenants` that are not active (suspended), in id order; no statement for none.
    ///
    /// # Errors
    /// As [`Control::tenant_ids`].
    pub async fn suspended_among(&self, tenants: &[TenantId]) -> Result<Vec<TenantId>, DbError> {
        if tenants.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<serde_json::Value> = tenants.iter().map(|t| t.0.into()).collect();
        let rows = self
            .read(&stmt(
                SUSPENDED_AMONG,
                vec![Value::Json(serde_json::Value::Array(ids))],
            ))
            .await?;
        let mut suspended: Vec<TenantId> = rows
            .into_iter()
            .filter_map(|r| match r.as_slice() {
                [Some(Value::Int(id))] => Some(TenantId(*id)),
                _ => None,
            })
            .collect();
        suspended.sort_by_key(|t| t.0);
        Ok(suspended)
    }
}
