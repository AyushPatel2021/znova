//! Reads and writes of the tenant tables `zn_module` and `zn_module_step` (see [`crate::schema`]),
//! built only from the `zn-sql` query model, inside a transaction for one tenant (row-level security
//! scopes every statement to it).

use std::collections::BTreeMap;

use zn_engine::manifest::Manifest;
use zn_sql::Tx;
use zn_sql::query::{CmpOp, Col, Cond, Delete, Insert, Select, TableRef, Update, Value};

use crate::error::InstallError;
use crate::schema::Names;

/// One `zn_module` row: what the tenant has installed of a module.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub id: i64,
    pub version: String,
    pub manifest_sha256: String,
    /// The tenant's record of the manifest (`zn_schema::installed_after`).
    pub manifest: Manifest,
    pub logic_sha256: Option<String>,
}

/// What the key of a recompute step starts with ([`crate::recompute`]).
pub(crate) const RECOMPUTE: &str = "recompute:";

fn names() -> Result<Names, InstallError> {
    Names::new().map_err(|e| InstallError::Record(e.to_string()))
}

fn col(n: &Names, column: &zn_sql::Ident) -> Col {
    Col {
        alias: n.m.clone(),
        column: column.clone(),
    }
}

fn eq_text(n: &Names, column: &zn_sql::Ident, value: &str) -> Cond {
    Cond::Cmp {
        col: col(n, column),
        op: CmpOp::Eq,
        value: Value::Text(value.to_owned()),
    }
}

fn table(n: &Names, table: &zn_sql::Ident) -> TableRef {
    TableRef {
        table: table.clone(),
        alias: n.m.clone(),
    }
}

/// Every module the transaction's tenant has installed, by name.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a row this crate did not write.
pub async fn installed(tx: &Tx) -> Result<BTreeMap<String, Installed>, InstallError> {
    let n = names()?;
    let q = Select {
        tenant: tx.tenant(),
        from: table(&n, &n.module_table),
        columns: [
            &n.id,
            &n.module,
            &n.version,
            &n.manifest_sha256,
            &n.installed,
            &n.logic_sha256,
        ]
        .into_iter()
        .map(|c| col(&n, c))
        .collect(),
        filter: Cond::True,
        order: vec![],
        limit: None,
        offset: None,
    };
    let rows = tx
        .select(&q)
        .await
        .map_err(InstallError::db("reading the installed modules"))?;
    let mut out = BTreeMap::new();
    for row in rows {
        match row.as_slice() {
            [
                Some(Value::Int(id)),
                Some(Value::Text(module)),
                Some(Value::Text(version)),
                Some(Value::Text(sha)),
                Some(Value::Json(manifest)),
                logic,
            ] => {
                let manifest: Manifest = serde_json::from_value(manifest.clone())
                    .map_err(|e| InstallError::Record(format!("zn_module {module}: {e}")))?;
                let logic_sha256 = match logic {
                    Some(Value::Text(s)) => Some(s.clone()),
                    _ => None,
                };
                out.insert(
                    module.clone(),
                    Installed {
                        id: *id,
                        version: version.clone(),
                        manifest_sha256: sha.clone(),
                        manifest,
                        logic_sha256,
                    },
                );
            }
            _ => {
                return Err(InstallError::Record(
                    "a zn_module row has another shape".into(),
                ));
            }
        }
    }
    Ok(out)
}

/// Records `manifest` (the tenant's record of it) as installed, replacing `previous`, and drops the
/// module's step progress.
///
/// # Errors
/// `ZN-M080`, `ZN-M079`.
pub async fn record(
    tx: &Tx,
    previous: Option<&Installed>,
    manifest: &Manifest,
    manifest_sha256: &str,
    logic_sha256: Option<&str>,
) -> Result<(), InstallError> {
    let n = names()?;
    let json = serde_json::to_value(manifest).map_err(|e| InstallError::Record(e.to_string()))?;
    let module = &manifest.module.name;
    let values = vec![
        Some(Value::Text(manifest.module.version.clone())),
        Some(Value::Text(manifest_sha256.to_owned())),
        Some(Value::Json(json)),
        logic_sha256.map(|s| Value::Text(s.to_owned())),
    ];
    let columns = vec![
        n.version.clone(),
        n.manifest_sha256.clone(),
        n.installed.clone(),
        n.logic_sha256.clone(),
    ];
    let step = format!("recording {module} as installed");
    if let Some(p) = previous {
        // `installed_at` is the time of the last install or upgrade.
        let mut columns = columns;
        columns.push(n.installed_at.clone());
        let mut values = values;
        values.push(Some(Value::Timestamp(now()?)));
        tx.update(&Update {
            tenant: tx.tenant(),
            from: table(&n, &n.module_table),
            columns,
            computed: Vec::new(),
            rows: vec![(p.id, values)],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await
        .map_err(InstallError::db(step))?;
    } else {
        let mut columns = columns;
        columns.insert(0, n.module.clone());
        let mut values = values;
        values.insert(0, Some(Value::Text(module.clone())));
        tx.insert(&Insert {
            tenant: tx.tenant(),
            table: n.module_table.clone(),
            alias: n.module_table.clone(),
            columns,
            computed: Vec::new(),
            rows: vec![values],
            returning: vec![],
            money: Vec::new(),
        })
        .await
        .map_err(InstallError::db(step))?;
    }
    clear_steps(tx, module).await
}

/// Forgets a module the tenant no longer has (its tables and data stay, retired).
///
/// # Errors
/// `ZN-M080`.
pub async fn forget(tx: &Tx, module: &str, previous: &Installed) -> Result<(), InstallError> {
    let n = names()?;
    tx.delete(&Delete {
        tenant: tx.tenant(),
        from: table(&n, &n.module_table),
        ids: vec![previous.id],
        filter: Cond::True,
    })
    .await
    .map_err(InstallError::db(format!("forgetting {module}")))?;
    clear_steps(tx, module).await
}

/// The step row of (`module`, `step`): its id and cursor.
async fn step_row(
    tx: &Tx,
    n: &Names,
    module: &str,
    step: &str,
) -> Result<Option<(i64, i64)>, InstallError> {
    let q = Select {
        tenant: tx.tenant(),
        from: table(n, &n.step_table),
        columns: vec![col(n, &n.id), col(n, &n.cursor)],
        filter: Cond::And(vec![
            eq_text(n, &n.module, module),
            eq_text(n, &n.step, step),
        ]),
        order: vec![],
        limit: Some(1),
        offset: None,
    };
    let rows = tx
        .select(&q)
        .await
        .map_err(InstallError::db("reading step progress"))?;
    Ok(match rows.first().map(Vec::as_slice) {
        Some([Some(Value::Int(id)), Some(Value::Int(cursor))]) => Some((*id, *cursor)),
        _ => None,
    })
}

/// The last id step `step` of `module` finished, 0 when it has not started.
///
/// # Errors
/// `ZN-M080`.
pub async fn cursor(tx: &Tx, module: &str, step: &str) -> Result<i64, InstallError> {
    let n = names()?;
    Ok(step_row(tx, &n, module, step).await?.map_or(0, |(_, c)| c))
}

/// Records that step `step` of `module` finished every id up to `cursor`, in the batch's transaction.
///
/// # Errors
/// `ZN-M080`.
pub async fn advance(tx: &Tx, module: &str, step: &str, cursor: i64) -> Result<(), InstallError> {
    let n = names()?;
    let what = InstallError::db("recording step progress");
    match step_row(tx, &n, module, step).await? {
        Some((id, _)) => tx
            .update(&Update {
                tenant: tx.tenant(),
                from: table(&n, &n.step_table),
                columns: vec![n.cursor.clone()],
                computed: Vec::new(),
                rows: vec![(id, vec![Some(Value::Int(cursor))])],
                filter: Cond::True,
                old: Vec::new(),
                money: Vec::new(),
            })
            .await
            .map(drop)
            .map_err(what),
        None => tx
            .insert(&Insert {
                tenant: tx.tenant(),
                table: n.step_table.clone(),
                alias: n.step_table.clone(),
                columns: vec![n.module.clone(), n.step.clone(), n.cursor.clone()],
                computed: Vec::new(),
                rows: vec![vec![
                    Some(Value::Text(module.to_owned())),
                    Some(Value::Text(step.to_owned())),
                    Some(Value::Int(cursor)),
                ]],
                returning: vec![],
                money: Vec::new(),
            })
            .await
            .map(drop)
            .map_err(what),
    }
}

/// Drops every step progress row of `module`.
///
/// # Errors
/// `ZN-M080`.
pub async fn clear_steps(tx: &Tx, module: &str) -> Result<(), InstallError> {
    let n = names()?;
    let q = Select {
        tenant: tx.tenant(),
        from: table(&n, &n.step_table),
        columns: vec![col(&n, &n.id)],
        filter: eq_text(&n, &n.module, module),
        order: vec![],
        limit: None,
        offset: None,
    };
    let ids: Vec<i64> = tx
        .select(&q)
        .await
        .map_err(InstallError::db("reading step progress"))?
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    tx.delete(&Delete {
        tenant: tx.tenant(),
        from: table(&n, &n.step_table),
        ids,
        filter: Cond::True,
    })
    .await
    .map(drop)
    .map_err(InstallError::db("clearing step progress"))
}

/// Drops the progress of every recompute step of the transaction's tenant, so the next run reads
/// each record again: a pass that ended may have kept totals whose rows someone has corrected since
/// ([`crate::hold::hold`]). One read, and one delete when there is progress.
///
/// # Errors
/// `ZN-M080`.
pub(crate) async fn clear_recomputes(tx: &Tx) -> Result<(), InstallError> {
    let n = names()?;
    let q = Select {
        tenant: tx.tenant(),
        from: table(&n, &n.step_table),
        columns: vec![col(&n, &n.id), col(&n, &n.step)],
        filter: Cond::True,
        order: vec![],
        limit: None,
        offset: None,
    };
    let ids: Vec<i64> = tx
        .select(&q)
        .await
        .map_err(InstallError::db("reading step progress"))?
        .iter()
        .filter_map(|r| match r.as_slice() {
            [Some(Value::Int(id)), Some(Value::Text(step))] if step.starts_with(RECOMPUTE) => {
                Some(*id)
            }
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    tx.delete(&Delete {
        tenant: tx.tenant(),
        from: table(&n, &n.step_table),
        ids,
        filter: Cond::True,
    })
    .await
    .map(drop)
    .map_err(InstallError::db("clearing step progress"))
}

/// Now as the RFC 3339 instant `zn-sql` binds.
pub(crate) fn now() -> Result<String, InstallError> {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok());
    micros
        .and_then(zn_logic::calendar::format_instant)
        .ok_or_else(|| InstallError::Record("the system clock is outside years 1 to 9999".into()))
}
