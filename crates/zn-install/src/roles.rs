//! Role records (`docs/decisions.md` section 7.1): the module that declares the principal names a role
//! model; the executor keeps one record of it per role an installed module declares, matched on the
//! role key (`sales:manager`). A missing record is created with the display field set to the role's
//! label (unless the display is the key or the model has none; every other required field has a
//! default by contract); a record whose display differs from the declared label gets the label; a record
//! whose key no installed module declares any more is soft-retired: kept as it is, never deleted, and it
//! grants nothing (`Registry::role_set` skips unknown ids). A trusted framework write in the tenant's
//! transaction, which leaves `version` and the `created_*`/`updated_*` columns to their defaults.

use std::collections::BTreeMap;

use zn_engine::registry::Registry;
use zn_sql::query::{Col, Cond, Insert, Select, TableRef, Update, Value};
use zn_sql::{Ident, Tx};

use crate::error::InstallError;

/// What a role sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roles {
    /// Keys of the records created.
    pub created: Vec<String>,
    /// Keys of the records whose display was set to the declared label.
    pub relabelled: Vec<String>,
    /// Keys of records no installed module declares: kept, granting nothing.
    pub retired: Vec<String>,
}

/// Brings the role records of the transaction's tenant in step with `registry`; nothing when no
/// module declares the principal.
///
/// # Errors
/// `ZN-M080` for a database error (for example a required field of the role model without a default),
/// `ZN-M079` when the registry's role model cannot be resolved.
pub async fn sync(tx: &Tx, registry: &Registry) -> Result<Roles, InstallError> {
    let Some(principal) = registry.principal() else {
        return Ok(Roles::default());
    };
    let unresolved = |what: &str| InstallError::Record(format!("the role model's {what}"));
    let model = registry
        .get(principal.role_model)
        .ok_or_else(|| unresolved("model"))?;
    let key = model
        .field(&principal.role_key)
        .and_then(|f| f.column())
        .ok_or_else(|| unresolved("key"))?
        .clone();
    let display = model
        .display
        .as_deref()
        .filter(|d| *d != principal.role_key)
        .and_then(|d| model.field(d))
        .and_then(|f| f.column())
        .cloned();
    let alias = Ident::new("r").map_err(|e| InstallError::Record(e.to_string()))?;
    let mut existing = existing(tx, &model.table, &alias, &key, display.as_ref()).await?;
    let mut out = Roles::default();
    let mut inserts = Vec::new();
    let mut updates = Vec::new();
    for role in registry.roles() {
        let label = Value::Text(role.label.clone());
        match existing.remove(&role.id) {
            None => {
                let mut row = vec![Some(Value::Text(role.id.clone()))];
                if display.is_some() {
                    row.push(Some(label));
                }
                inserts.push(row);
                out.created.push(role.id.clone());
            }
            Some((rid, shown)) if display.is_some() && shown.as_ref() != Some(&label) => {
                updates.push((rid, vec![Some(label)]));
                out.relabelled.push(role.id.clone());
            }
            Some(_) => {}
        }
    }
    out.retired = existing.into_keys().collect();
    if !inserts.is_empty() {
        let mut columns = vec![key.clone()];
        columns.extend(display.iter().cloned());
        tx.insert(&Insert {
            tenant: tx.tenant(),
            table: model.table.clone(),
            alias: model.table.clone(),
            columns,
            computed: Vec::new(),
            rows: inserts,
            returning: vec![],
            money: Vec::new(),
        })
        .await
        .map_err(InstallError::db("creating role records"))?;
    }
    if let (false, Some(d)) = (updates.is_empty(), &display) {
        tx.update(&Update {
            tenant: tx.tenant(),
            from: TableRef {
                table: model.table.clone(),
                alias,
            },
            columns: vec![d.clone()],
            computed: Vec::new(),
            rows: updates,
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await
        .map_err(InstallError::db("relabelling role records"))?;
    }
    Ok(out)
}

/// The role records of the transaction's tenant: key to (record id, display value).
async fn existing(
    tx: &Tx,
    table: &Ident,
    alias: &Ident,
    key: &Ident,
    display: Option<&Ident>,
) -> Result<BTreeMap<String, (i64, Option<Value>)>, InstallError> {
    let id = Ident::new("id").map_err(|e| InstallError::Record(e.to_string()))?;
    let col = |c: &Ident| Col {
        alias: alias.clone(),
        column: c.clone(),
    };
    let mut columns = vec![col(&id), col(key)];
    if let Some(d) = display {
        columns.push(col(d));
    }
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: TableRef {
                table: table.clone(),
                alias: alias.clone(),
            },
            columns,
            filter: Cond::True,
            order: vec![],
            limit: None,
            offset: None,
        })
        .await
        .map_err(InstallError::db("reading the role records"))?;
    let mut existing = BTreeMap::new();
    for row in rows {
        if let (Some(Some(Value::Int(rid))), Some(Some(Value::Text(k)))) = (row.first(), row.get(1))
        {
            existing.insert(k.clone(), (*rid, row.get(2).cloned().flatten()));
        }
    }
    Ok(existing)
}
