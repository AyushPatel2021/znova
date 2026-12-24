//! The suspended tenants, for the server's admission check (docs/decisions.md 7.1 "Suspended tenants
//! listed while serving"): every channel refuses a suspended tenant through one in-memory view the
//! server refreshes with [`Control::suspended_tenants`], one keyset page of the suspended tenant ids
//! through the partial index [`suspended_index`], so a refresh reads the suspended tenants only,
//! never every tenant.

use super::{Control, TENANT_TABLE};
use crate::ddl::{self, DdlOp, Index, IndexFilter, PartialIndex};
use crate::error::DbError;
use crate::ident::{Ident, IdentError};
use crate::query::{TenantId, Value};

/// The status of a suspended tenant: its hosts read as unknown and every channel refuses it.
pub const SUSPENDED: &str = "suspended";
/// The most suspended tenants one [`Control::suspended_tenants`] call returns.
pub const MAX_SUSPENDED_LIMIT: u32 = 10_000;
/// The control migration that creates [`suspended_index`].
pub const SUSPENDED_MIGRATION: &str = "server-0004-suspended-index";
/// The partial index over the suspended tenants' ids.
pub const SUSPENDED_INDEX: &str = "zn_tenant__suspended__ix";

/// One keyset page of the suspended tenants after `$1` (from the first when null), by id, at most
/// `$2`. The condition is the partial index's own filter, so the page is one range of
/// [`SUSPENDED_INDEX`], whatever the number of active tenants. A null `$1` starts at `i64::MIN`, never
/// a tenant id (ids are positive), as the cross-tenant listings do: `$1 IS NULL OR id > $1` would cost
/// the index range in a generic plan.
const SUSPENDED_PAGE: &str = "SELECT \"id\" FROM \"zn_tenant\" WHERE \"status\" = 'suspended' \
     AND \"id\" > coalesce($1::int8, (-9223372036854775807 - 1)) ORDER BY \"id\" LIMIT $2::int8";

impl Control {
    /// One page of the suspended tenants after `after` (`None`: from the first), in id order, at
    /// most `limit` (1 to [`MAX_SUSPENDED_LIMIT`]). One statement; a full page means another may
    /// follow.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_SUSPENDED_LIMIT`]; otherwise as
    /// [`Control::tenant_ids`], and `ZN-S322` for a row of another shape.
    pub async fn suspended_tenants(
        &self,
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<Vec<TenantId>, DbError> {
        if !(1..=MAX_SUSPENDED_LIMIT).contains(&limit) {
            return Err(DbError::Listing {
                what: "suspended tenants limit",
                asked: limit,
                min: 1,
                max: MAX_SUSPENDED_LIMIT,
            });
        }
        let st = crate::query::Statement {
            sql: SUSPENDED_PAGE.to_owned(),
            params: vec![
                after.map(|t| Value::Int(t.0)),
                Some(Value::Int(i64::from(limit))),
            ],
        };
        ids(self.read(&st).await?)
    }
}

fn ids(rows: Vec<Vec<Option<Value>>>) -> Result<Vec<TenantId>, DbError> {
    rows.into_iter()
        .map(|r| match r.as_slice() {
            [Some(Value::Int(id))] => Ok(TenantId(*id)),
            _ => Err(DbError::Decode(
                "a suspended tenant row has another shape".to_owned(),
            )),
        })
        .collect()
}

/// `CREATE INDEX CONCURRENTLY IF NOT EXISTS zn_tenant__suspended__ix ON zn_tenant (id) WHERE status =
/// 'suspended'`: what [`Control::suspended_tenants`] reads, built without blocking tenant writes.
///
/// # Errors
/// Never in practice: the names are fixed.
pub fn suspended_index() -> Result<DdlOp, IdentError> {
    let suspended = ddl::SqlText::new(SUSPENDED)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: Ident::new(SUSPENDED_INDEX)?,
            table: Ident::new(TENANT_TABLE)?,
            columns: vec![Ident::new("id")?],
            unique: false,
            desc_nulls_last: vec![],
        },
        filter: IndexFilter::Equals {
            column: Ident::new("status")?,
            value: ddl::Literal::Text(suspended),
        },
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_page_reads_ids_and_refuses_another_shape() {
        let rows = vec![vec![Some(Value::Int(3))], vec![Some(Value::Int(7))]];
        assert_eq!(ids(rows).unwrap(), [TenantId(3), TenantId(7)]);
        assert_eq!(ids(vec![]).unwrap(), Vec::<TenantId>::new());
        for bad in [
            vec![vec![None]],
            vec![vec![Some(Value::Text("3".into()))]],
            vec![vec![Some(Value::Int(1)), Some(Value::Int(2))]],
        ] {
            assert_eq!(ids(bad).unwrap_err().code(), "ZN-S322");
        }
    }

    #[test]
    fn the_index_keeps_the_suspended_tenants_only() {
        let DdlOp::CreatePartialIndex(p) = suspended_index().unwrap() else {
            panic!("a partial index");
        };
        assert_eq!(p.index.name.as_str(), SUSPENDED_INDEX);
        assert_eq!(p.index.table.as_str(), TENANT_TABLE);
        let IndexFilter::Equals { column, value } = p.filter else {
            panic!("an equality filter");
        };
        assert_eq!(column.as_str(), "status");
        assert_eq!(
            value,
            ddl::Literal::Text(ddl::SqlText::new(SUSPENDED).unwrap())
        );
        // The page's condition is the index's filter, so the planner uses the index.
        assert!(SUSPENDED_PAGE.contains(&format!("\"status\" = '{SUSPENDED}'")));
    }
}
