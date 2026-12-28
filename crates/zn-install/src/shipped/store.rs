//! Reads and writes of `zn_module_data` ([`crate::schema::DATA_TABLE`]), built only from the `zn-sql`
//! query model, inside a transaction for one tenant (row-level security scopes every statement).

use serde_json::{Map, Value as Json};
use zn_sql::query::{CmpOp, Col, Cond, Insert, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident, Tx};

use crate::error::InstallError;
use crate::record::now;
use crate::schema::DataNames;
use crate::shipped::Kind;

/// One `zn_module_data` row.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: i64,
    pub module: String,
    /// The model's stable id.
    pub model: u32,
    pub key: String,
    pub kind: Kind,
    pub record: i64,
    /// The values last shipped, by field stable id.
    pub shipped: Map<String, Json>,
    pub retired: bool,
}

/// A row to add.
#[derive(Debug, Clone, PartialEq)]
pub struct New {
    pub module: String,
    pub model: u32,
    pub key: String,
    pub kind: Kind,
    pub record: i64,
    pub shipped: Map<String, Json>,
}

fn names() -> Result<DataNames, InstallError> {
    DataNames::new().map_err(|e| InstallError::Record(e.to_string()))
}

fn col(n: &DataNames, column: &Ident) -> Col {
    Col {
        alias: n.d.clone(),
        column: column.clone(),
    }
}

fn from(n: &DataNames) -> TableRef {
    TableRef {
        table: n.table.clone(),
        alias: n.d.clone(),
    }
}

fn row(values: &[Option<Value>]) -> Option<Row> {
    match values {
        [
            Some(Value::Int(id)),
            Some(Value::Text(module)),
            Some(Value::Int(model)),
            Some(Value::Text(key)),
            Some(Value::Text(kind)),
            Some(Value::Int(record)),
            Some(Value::Json(Json::Object(shipped))),
            retired,
        ] => Some(Row {
            id: *id,
            module: module.clone(),
            model: u32::try_from(*model).ok()?,
            key: key.clone(),
            kind: Kind::parse(kind)?,
            record: *record,
            shipped: shipped.clone(),
            retired: retired.is_some(),
        }),
        _ => None,
    }
}

/// Every row of the transaction's tenant.
///
/// # Errors
/// `ZN-M080` database, `ZN-M079` a row this crate did not write.
pub async fn read(tx: &Tx) -> Result<Vec<Row>, InstallError> {
    let n = names()?;
    let q = Select {
        tenant: tx.tenant(),
        from: from(&n),
        columns: [
            &n.id,
            &n.module,
            &n.model,
            &n.key,
            &n.kind,
            &n.record,
            &n.shipped,
            &n.retired_at,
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
        .map_err(InstallError::db("reading the shipped records"))?;
    rows.iter()
        .map(|r| {
            row(r).ok_or_else(|| {
                InstallError::Record("a zn_module_data row has another shape".into())
            })
        })
        .collect()
}

/// The record of key (`module`, `model` stable id, `key`) for `tenant`, retired or not.
///
/// # Errors
/// `ZN-M080`.
pub async fn find(
    db: &Db,
    tenant: TenantId,
    module: &str,
    model: u32,
    key: &str,
) -> Result<Option<i64>, InstallError> {
    let n = names()?;
    let text = |c: &Ident, v: &str| Cond::Cmp {
        col: col(&n, c),
        op: CmpOp::Eq,
        value: Value::Text(v.to_owned()),
    };
    let rows = db
        .select(&Select {
            tenant,
            from: from(&n),
            columns: vec![col(&n, &n.record)],
            filter: Cond::And(vec![
                text(&n.module, module),
                Cond::Cmp {
                    col: col(&n, &n.model),
                    op: CmpOp::Eq,
                    value: Value::Int(i64::from(model)),
                },
                text(&n.key, key),
            ]),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await
        .map_err(InstallError::db("reading a shipped key"))?;
    Ok(match rows.first().map(Vec::as_slice) {
        Some([Some(Value::Int(record))]) => Some(*record),
        _ => None,
    })
}

/// Adds `rows`.
///
/// # Errors
/// `ZN-M080`.
pub async fn insert(tx: &Tx, rows: Vec<New>) -> Result<(), InstallError> {
    if rows.is_empty() {
        return Ok(());
    }
    let n = names()?;
    tx.insert(&Insert {
        tenant: tx.tenant(),
        table: n.table.clone(),
        alias: n.table.clone(),
        columns: vec![
            n.module.clone(),
            n.model.clone(),
            n.key.clone(),
            n.kind.clone(),
            n.record.clone(),
            n.shipped.clone(),
        ],
        computed: Vec::new(),
        rows: rows
            .into_iter()
            .map(|r| {
                vec![
                    Some(Value::Text(r.module)),
                    Some(Value::Int(i64::from(r.model))),
                    Some(Value::Text(r.key)),
                    Some(Value::Text(r.kind.as_str().to_owned())),
                    Some(Value::Int(r.record)),
                    Some(Value::Json(Json::Object(r.shipped))),
                ]
            })
            .collect(),
        returning: vec![],
        money: Vec::new(),
    })
    .await
    .map(drop)
    .map_err(InstallError::db("recording shipped records"))
}

/// Records row `id` as shipped again: its kind and values, no longer retired, loaded now.
///
/// # Errors
/// `ZN-M080`, `ZN-M079` (clock).
pub async fn shipped_again(
    tx: &Tx,
    id: i64,
    kind: Kind,
    shipped: Map<String, Json>,
) -> Result<(), InstallError> {
    let n = names()?;
    tx.update(&Update {
        tenant: tx.tenant(),
        from: from(&n),
        columns: vec![
            n.kind.clone(),
            n.shipped.clone(),
            n.retired_at.clone(),
            n.loaded_at.clone(),
        ],
        computed: Vec::new(),
        rows: vec![(
            id,
            vec![
                Some(Value::Text(kind.as_str().to_owned())),
                Some(Value::Json(Json::Object(shipped))),
                None,
                Some(Value::Timestamp(now()?)),
            ],
        )],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await
    .map(drop)
    .map_err(InstallError::db("recording a shipped record"))
}

/// Marks rows `ids` retired: their keys left the files; the records stay.
///
/// # Errors
/// `ZN-M080`, `ZN-M079` (clock).
pub async fn retire(tx: &Tx, ids: &[i64]) -> Result<(), InstallError> {
    if ids.is_empty() {
        return Ok(());
    }
    let n = names()?;
    let at = Some(Value::Timestamp(now()?));
    tx.update(&Update {
        tenant: tx.tenant(),
        from: from(&n),
        columns: vec![n.retired_at.clone()],
        computed: Vec::new(),
        rows: ids.iter().map(|&id| (id, vec![at.clone()])).collect(),
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await
    .map(drop)
    .map_err(InstallError::db("retiring shipped keys"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_read_back_only_in_their_own_shape() {
        let good = [
            Some(Value::Int(1)),
            Some(Value::Text("base".into())),
            Some(Value::Int(4)),
            Some(Value::Text("eur".into())),
            Some(Value::Text("demo".into())),
            Some(Value::Int(9)),
            Some(Value::Json(serde_json::json!({"1": "EUR"}))),
            Some(Value::Timestamp("2026-01-01T00:00:00Z".into())),
        ];
        let r = row(&good);
        assert_eq!(
            r.as_ref().map(|r| (r.model, r.kind, r.retired)),
            Some((4, Kind::Demo, true))
        );
        let mut live = good.clone();
        live[7] = None;
        assert_eq!(row(&live).map(|r| r.retired), Some(false));
        let mut odd = good.clone();
        odd[4] = Some(Value::Text("other".into()));
        assert_eq!(row(&odd), None, "an unknown kind");
        let mut negative = good.clone();
        negative[2] = Some(Value::Int(-1));
        assert_eq!(row(&negative), None, "a model stable id is never negative");
        let mut array = good;
        array[6] = Some(Value::Json(serde_json::json!([])));
        assert_eq!(row(&array), None, "shipped values are an object");
        assert_eq!(row(&[]), None);
    }
}
