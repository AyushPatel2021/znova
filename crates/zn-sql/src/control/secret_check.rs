//! The key check value of stored secrets (docs/decisions.md 7.6 "A wrong or missing key"): one row
//! in the control table `zn_secret_check` ([`crate::secret::CHECK_TABLE`]), the check of the one
//! master key version in use until rotation exists. The first start inserts its value if the table
//! has none, then every start re-reads the stored one with its version, so of two instances first
//! starting with different key files (or versions) only one value is kept and the other finds a
//! check its key cannot open (or another version's). The `zn secret` commands only read it
//! ([`Control::stored_secret_check`]): a command run with any other key file never stores the check.

use super::{Control, stmt};
use crate::db::execute;
use crate::error::DbError;
use crate::query::Value;
use crate::secret::{CHECK_SLOT, bytea, unhex};

const INSERT: &str = "INSERT INTO \"zn_secret_check\" (\"slot\", \"master_version\", \"check_value\") \
     VALUES ($1::text, $2::int8, $3::bytea) ON CONFLICT (\"slot\") DO NOTHING";
const READ: &str = "SELECT c.\"master_version\", encode(c.\"check_value\", 'hex') \
     FROM \"zn_secret_check\" AS c WHERE c.\"slot\" = $1::text";

impl Control {
    /// Stores `value` as the check value of master key `version` unless a check is stored, then
    /// returns the stored one with its version (ours, or the one another start stored first): two
    /// statements, at start only.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (`42P01` before `zn migrate`); `ZN-S322` when no value is stored after
    /// the insert.
    pub async fn secret_check(
        &self,
        version: i64,
        value: &[u8],
    ) -> Result<(i64, Vec<u8>), DbError> {
        let client = self.client().await?;
        execute(
            &client,
            &stmt(
                INSERT,
                vec![
                    Value::Text(CHECK_SLOT.to_owned()),
                    Value::Int(version),
                    bytea(value),
                ],
            ),
        )
        .await?;
        self.stored_secret_check().await?.ok_or_else(|| {
            DbError::Decode("no key check value is stored after its insert".to_owned())
        })
    }

    /// The stored check value with its master key version, or `None` when no start has stored one
    /// yet: one statement that writes nothing. The `zn secret` commands use it, so a key file on an
    /// operator's machine is checked against the deployment's but never becomes it; only the server
    /// start stores the check ([`Control::secret_check`]).
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (`42P01` before `zn migrate`); `ZN-S322` for a row of another shape.
    pub async fn stored_secret_check(&self) -> Result<Option<(i64, Vec<u8>)>, DbError> {
        let rows = self
            .read(&stmt(READ, vec![Value::Text(CHECK_SLOT.to_owned())]))
            .await?;
        match rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Some(Value::Int(stored)), Some(Value::Text(hex))]) => {
                Ok(Some((*stored, unhex(hex, "key check value")?)))
            }
            Some(_) => Err(DbError::Decode(
                "the key check value has another shape".to_owned(),
            )),
        }
    }
}
