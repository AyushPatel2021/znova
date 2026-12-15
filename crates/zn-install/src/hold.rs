//! Tenants held after their data could not be moved (`docs/decisions.md` 5 "Shipped data" and
//! "Recompute pages"): a run records a tenant whose shipped records break a logic constraint
//! (`ZN-M089`) or that the database refuses (`ZN-M090`), or whose recompute page of one row still
//! runs past the logic deadline (`ZN-M130`), in `zn_tenant_hold` (see [`crate::schema`]) and carries
//! on with the other tenants; the server refuses the held tenant's requests until a later run moves
//! it to the target, which deletes the row. Every statement comes from the `zn-sql` query model, in a transaction for
//! the one tenant (row-level security scopes it).

use zn_sql::query::{CmpOp, Col, Cond, Delete, Insert, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Tx};

use crate::error::InstallError;
use crate::schema::HoldNames;

/// A held tenant: the code and text of the install error that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub tenant: TenantId,
    pub code: String,
    pub message: String,
}

/// Whether `e`, failing one tenant's data steps, holds only that tenant: its shipped data meets the
/// tenant's own records, or one of its rows alone takes a compute past the logic deadline (a page of
/// more rows is halved first, never held). Every other error stops the run.
#[must_use]
pub fn holds(e: &InstallError) -> bool {
    matches!(
        e,
        InstallError::DataBroken { .. } | InstallError::DataRefused { .. }
    ) || matches!(e, InstallError::PageDeadline(page) if page.rows <= 1)
}

fn names() -> Result<HoldNames, InstallError> {
    HoldNames::new().map_err(|e| InstallError::Record(e.to_string()))
}

fn from(n: &HoldNames) -> TableRef {
    TableRef {
        table: n.table.clone(),
        alias: n.h.clone(),
    }
}

fn col(n: &HoldNames, column: &zn_sql::Ident) -> Col {
    Col {
        alias: n.h.clone(),
        column: column.clone(),
    }
}

/// The transaction's tenant's hold row: its id, code and message.
async fn read(tx: &Tx, n: &HoldNames) -> Result<Option<(i64, String, String)>, InstallError> {
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: from(n),
            columns: vec![col(n, &n.id), col(n, &n.code), col(n, &n.message)],
            filter: Cond::Cmp {
                col: col(n, &n.tenant),
                op: CmpOp::Eq,
                value: Value::Int(tx.tenant().0),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await
        .map_err(InstallError::db("reading the tenant's hold"))?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    match row.as_slice() {
        [
            Some(Value::Int(id)),
            Some(Value::Text(code)),
            Some(Value::Text(message)),
        ] => Ok(Some((*id, code.clone(), message.clone()))),
        _ => Err(InstallError::Record(
            "a zn_tenant_hold row this crate did not write".into(),
        )),
    }
}

/// Holds `tenant` for `error`, replacing an earlier hold.
///
/// # Errors
/// `ZN-M080` for a database error.
pub(crate) async fn hold(
    db: &Db,
    tenant: TenantId,
    error: &InstallError,
) -> Result<Hold, InstallError> {
    let n = names()?;
    let step = format!("holding tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let (code, message) = (error.code().to_owned(), error.to_string());
    let values = vec![
        Some(Value::Text(code.clone())),
        Some(Value::Text(message.clone())),
    ];
    if let Some((id, _, _)) = read(&tx, &n).await? {
        let mut values = values;
        values.push(Some(Value::Timestamp(crate::record::now()?)));
        tx.update(&Update {
            tenant,
            from: from(&n),
            columns: vec![n.code.clone(), n.message.clone(), n.held_at.clone()],
            computed: Vec::new(),
            rows: vec![(id, values)],
            filter: Cond::True,
        })
        .await
        .map_err(InstallError::db(&step))?;
    } else {
        tx.insert(&Insert {
            tenant,
            table: n.table.clone(),
            alias: n.table.clone(),
            columns: vec![n.code.clone(), n.message.clone()],
            computed: Vec::new(),
            rows: vec![values],
            returning: vec![],
        })
        .await
        .map_err(InstallError::db(&step))?;
    }
    tx.commit().await.map_err(InstallError::db(&step))?;
    Ok(Hold {
        tenant,
        code,
        message,
    })
}

/// Releases `tenant`'s hold, if it has one; returns whether it had. In the same transaction its job
/// schedules that missed a firing while it was held become due now, so the worker runs each once
/// (docs/decisions.md 2.3).
///
/// # Errors
/// `ZN-M080` for a database error.
pub(crate) async fn release(db: &Db, tenant: TenantId) -> Result<bool, InstallError> {
    let n = names()?;
    let step = format!("releasing the hold of tenant {}", tenant.0);
    let tx = db.begin(tenant).await.map_err(InstallError::db(&step))?;
    let Some((id, _, _)) = read(&tx, &n).await? else {
        tx.rollback().await.map_err(InstallError::db(&step))?;
        return Ok(false);
    };
    tx.delete(&Delete {
        tenant,
        from: from(&n),
        ids: vec![id],
        filter: Cond::True,
    })
    .await
    .map_err(InstallError::db(&step))?;
    zn_sql::queue::wake_missed(&tx)
        .await
        .map_err(InstallError::db(&step))?;
    tx.commit().await.map_err(InstallError::db(&step))?;
    Ok(true)
}

/// The holds among `tenants`, in their order.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
pub async fn held(db: &Db, tenants: &[TenantId]) -> Result<Vec<Hold>, InstallError> {
    let n = names()?;
    let mut found = Vec::new();
    for &tenant in tenants {
        let step = "reading the tenant's hold";
        let tx = db.begin(tenant).await.map_err(InstallError::db(step))?;
        let row = read(&tx, &n).await?;
        tx.rollback().await.map_err(InstallError::db(step))?;
        if let Some((_, code, message)) = row {
            found.push(Hold {
                tenant,
                code,
                message,
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shipped_data_that_meets_the_tenants_records_or_one_row_past_the_deadline_holds() {
        let broken = InstallError::DataBroken {
            module: "atlas".into(),
            broken: vec![],
        };
        let refused = InstallError::DataRefused {
            model: "atlas:currency".into(),
            keys: vec![],
            error: zn_sql::DbError::Connect("x".into()),
        };
        let deadline = |rows| {
            InstallError::PageDeadline(Box::new(crate::error::PastDeadline {
                model: "atlas:currency".into(),
                module: "atlas".into(),
                function: "rate".into(),
                rows,
                first: 1,
                last: i64::from(rows),
                error: zn_runtime::LogicError::new(zn_runtime::LogicCode::Timeout, "x"),
            }))
        };
        assert!(holds(&broken));
        assert!(holds(&refused));
        assert!(holds(&deadline(1)), "one row past the deadline holds");
        assert!(
            !holds(&deadline(2)),
            "a page of more rows is halved, never held"
        );
        assert!(
            !holds(&InstallError::Data(vec![])),
            "checked before any tenant"
        );
        assert!(!holds(&InstallError::Record("x".into())));
        assert!(!holds(&InstallError::Db {
            step: "s".into(),
            error: zn_sql::DbError::Connect("x".into()),
        }));
    }
}
