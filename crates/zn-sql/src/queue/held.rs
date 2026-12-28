//! The guards of a job that commits page by page inside one lease (docs/decisions.md 2.3 "Bulk
//! jobs", #833 step 5a): each page's `COMMIT` rides behind a statement that fails the transaction
//! unless the lease is still the worker's, so no page commits once another worker may hold the job.
//! Both raise `ZNV01` through `zn_guard` (`ZN-S330`, the job's id as the offending id) on any other
//! count than one row. Need `zn_guard` (`zn_sql::wave::framework_migrations`).

use super::{HELD, Release, bound, int, release_statement, text};
use crate::db::Fixed;
use crate::query::TenantId;

/// The columns every insert into `zn_job` writes, in order, as [`super::enqueue`] writes them: a
/// delete job's start inserts its queue row with the same list (`zn_sql::cascade::Start`).
pub const ENQUEUE_COLUMNS: &str = "\"tenant_id\", \"kind\", \"payload\", \"run_as_user\", \
     \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\"";

/// `rows` (a query of the job's row under [`HELD`]) wrapped so its transaction fails unless it
/// answered exactly one row.
fn guarded(rows: &str) -> String {
    format!(
        "WITH u AS ({rows}) SELECT zn_guard(CASE WHEN count(*) = 1 THEN '{{}}'::int8[] \
         ELSE ARRAY[$2::int8] END, 'ZNV01', 0, 0) FROM u"
    )
}

/// [`super::release_item`] as a wave item that fails its transaction unless the lease is still
/// `token`'s ([`super::complete_held`] for any [`Release`]): a page that ends its job (`Done`) or
/// waits (`Later`) commits its work only while the lease is the worker's.
#[must_use]
pub fn release_held(tenant: TenantId, id: i64, token: &str, how: &Release<'_>) -> Fixed {
    let mut statement = release_statement(tenant, id, token, how);
    statement.sql = guarded(&format!("{} RETURNING 1", statement.sql));
    Fixed {
        tenant,
        statement,
        rows: true,
        what: if matches!(how, Release::Complete) {
            "job completion"
        } else {
            "job release"
        },
        audit: None,
    }
}

/// A wave item that changes nothing and fails its transaction unless job `id` is still `running`
/// under `token`, locking its row (`FOR NO KEY UPDATE`) until the transaction ends, so no other
/// worker's lease of it can commit before this page does: a page of a job that goes on commits its
/// work only while the lease is the worker's.
#[must_use]
pub fn lease_held(tenant: TenantId, id: i64, token: &str) -> Fixed {
    Fixed {
        tenant,
        statement: crate::query::Statement {
            sql: guarded(&format!(
                "SELECT 1 FROM \"zn_job\" {HELD} FOR NO KEY UPDATE"
            )),
            params: bound(vec![int(tenant.0), int(id), text(token)]),
        },
        rows: true,
        what: "job lease check",
        audit: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_insert_into_the_queue_names_the_same_columns() {
        for sql in [super::super::ENQUEUE, super::super::ENQUEUE_ALL] {
            assert!(
                sql.starts_with(&format!("INSERT INTO \"zn_job\" ({ENQUEUE_COLUMNS})")),
                "{sql}"
            );
        }
    }

    #[test]
    fn held_releases_and_the_lease_check_fail_their_transaction_on_a_lost_lease() {
        let tenant = TenantId(7);
        let guard = "zn_guard(CASE WHEN count(*) = 1 THEN '{}'::int8[] ELSE ARRAY[$2::int8] END, \
                     'ZNV01', 0, 0)";
        let later = Release::Later {
            delay: std::time::Duration::from_secs(3),
        };
        for (item, what) in [
            (
                release_held(tenant, 9, "t", &Release::Complete),
                "job completion",
            ),
            (release_held(tenant, 9, "t", &later), "job release"),
            (lease_held(tenant, 9, "t"), "job lease check"),
        ] {
            assert!(item.statement.sql.contains(guard), "{}", item.statement.sql);
            assert!(item.statement.sql.contains("\"lease_token\" = $3::text"));
            assert!(item.rows);
            assert_eq!(item.what, what);
        }
        let check = lease_held(tenant, 9, "t").statement.sql;
        assert!(check.contains("FOR NO KEY UPDATE") && !check.contains("UPDATE \"zn_job\""));
        assert_eq!(
            release_held(tenant, 9, "t", &Release::Complete).statement,
            super::super::complete_held(tenant, 9, "t").statement
        );
    }
}
