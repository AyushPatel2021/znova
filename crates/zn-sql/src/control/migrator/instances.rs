//! Whether another server instance is connected, for a start that migrates (`ZN_MIGRATE_ON_START=on`,
//! docs/decisions.md section 5 "Migrations run outside server startup"): such a start is for a single
//! machine and refuses to run DDL beside another serving instance.

use super::{Migrator, stmt};
use crate::db::run;
use crate::error::DbError;
use crate::query::Value;

/// The `application_name` every connection of a server's pools and control connection carries,
/// whatever its URL says, so an instance is seen whatever its role or mode. It names a framework
/// that reads the relaxed-column view (docs/decisions.md section 3 "A field made optional during a
/// rolling deploy"), so a run can tell such servers from older ones ([`OLDER_SERVER_APPLICATION`]).
pub const SERVER_APPLICATION: &str = "znova-server:relaxed";

/// The `application_name` of a server of a framework before the relaxed-column view.
pub const OLDER_SERVER_APPLICATION: &str = "znova-server";

/// The backends of this database named `$1` or `$2`, this one excluded.
const NAMED_BACKENDS: &str = "SELECT count(*) FROM pg_stat_activity \
     WHERE datname = current_database() AND application_name IN ($1::text, $2::text) \
     AND pid <> pg_backend_pid()";

impl Migrator {
    /// How many other connections to this database carry [`SERVER_APPLICATION`] or
    /// [`OLDER_SERVER_APPLICATION`]: the connections of other server instances. Call under
    /// [`Migrator::lock`], so two instances starting together cannot both see none.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no count comes back.
    pub async fn servers_connected(&self) -> Result<i64, DbError> {
        self.named_backends(SERVER_APPLICATION, OLDER_SERVER_APPLICATION)
            .await
    }

    /// How many connections to this database carry [`OLDER_SERVER_APPLICATION`]: servers of a
    /// framework without the relaxed-column view, which a run that relaxes a column refuses
    /// (`ZN-M162`).
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` when no count comes back.
    pub async fn older_servers_connected(&self) -> Result<i64, DbError> {
        self.named_backends(OLDER_SERVER_APPLICATION, OLDER_SERVER_APPLICATION)
            .await
    }

    /// The other backends of this database named `a` or `b`.
    async fn named_backends(&self, a: &str, b: &str) -> Result<i64, DbError> {
        let rows = run(
            &self.client,
            &stmt(
                NAMED_BACKENDS,
                vec![Value::Text(a.to_owned()), Value::Text(b.to_owned())],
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
