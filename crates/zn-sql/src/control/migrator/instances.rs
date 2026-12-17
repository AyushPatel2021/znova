//! Whether another server instance is connected, for a start that migrates (`ZN_MIGRATE_ON_START=on`,
//! docs/decisions.md section 5 "Migrations run outside server startup"): such a start is for a single
//! machine and refuses to run DDL beside another serving instance.

use super::{Migrator, stmt};
use crate::db::run;
use crate::error::DbError;
use crate::query::Value;

/// The `application_name` every connection of a server's pools and control connection carries,
/// whatever its URL says, so an instance is seen whatever its role or mode.
pub const SERVER_APPLICATION: &str = "znova-server";

/// The backends of this database named `$1`, this one excluded.
const NAMED_BACKENDS: &str = "SELECT count(*) FROM pg_stat_activity \
     WHERE datname = current_database() AND application_name = $1::text \
     AND pid <> pg_backend_pid()";

impl Migrator {
    /// How many other connections to this database carry [`SERVER_APPLICATION`]: the connections of
    /// other server instances. Call under [`Migrator::lock`], so two instances starting together
    /// cannot both see none.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no count comes back.
    pub async fn servers_connected(&self) -> Result<i64, DbError> {
        let rows = run(
            &self.client,
            &stmt(
                NAMED_BACKENDS,
                vec![Value::Text(SERVER_APPLICATION.to_owned())],
            ),
        )
        .await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Int(n))]) => Ok(*n),
            _ => Err(DbError::Decode(
                "the count of server connections has another shape".to_owned(),
            )),
        }
    }
}
