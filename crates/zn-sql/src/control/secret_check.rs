//! The key check value of stored secrets (docs/decisions.md 7.6 "A wrong or missing key"): one
//! row per master key version in the control table `zn_secret_check`
//! ([`crate::secret::CHECK_TABLE`]). The first start inserts its value if the version has none,
//! then every start re-reads the stored one, so of two instances first starting with different
//! key files only one value is kept and the other finds a check its key cannot open.

use super::{Control, stmt};
use crate::db::execute;
use crate::error::DbError;
use crate::query::Value;
use crate::secret::{bytea, unhex};

const INSERT: &str = "INSERT INTO \"zn_secret_check\" (\"master_version\", \"check_value\") \
     VALUES ($1::int8, $2::bytea) ON CONFLICT (\"master_version\") DO NOTHING";
const READ: &str = "SELECT encode(c.\"check_value\", 'hex') FROM \"zn_secret_check\" AS c \
     WHERE c.\"master_version\" = $1::int8";

impl Control {
    /// Stores `value` as the check value of master key `version` unless one is stored, then
    /// returns the stored one (ours, or the one another start stored first): two statements, at
    /// start only.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (`42P01` before `zn migrate`); `ZN-S322` when no value is stored after
    /// the insert.
    pub async fn secret_check(&self, version: i64, value: &[u8]) -> Result<Vec<u8>, DbError> {
        let client = self.client().await?;
        execute(
            &client,
            &stmt(INSERT, vec![Value::Int(version), bytea(value)]),
        )
        .await?;
        let rows = self.read(&stmt(READ, vec![Value::Int(version)])).await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Text(hex))]) => unhex(hex, "key check value"),
            _ => Err(DbError::Decode(format!(
                "no key check value is stored for master key version {version}"
            ))),
        }
    }
}
