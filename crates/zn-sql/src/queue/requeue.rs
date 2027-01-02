//! The requeue of dead jobs (docs/decisions.md 2.3 "Requeue of a dead job", #660): one page is one
//! transaction of two waves. The opening wave picks the page and locks its rows ([`pick_item`]); the
//! closing one, sent with the `COMMIT`, makes exactly the ids the caller took `ready` again in place
//! ([`requeue_item`], guarded) beside the page's audit record.

use super::{bound, cell_int, cell_text, decode, int, statement};
use crate::db::{Answer, Fixed};
use crate::error::DbError;
use crate::param::id_array_text;
use crate::query::{TenantId, Value};

/// The page after `$3` of the tenant's dead jobs of kind `$2` buried at most `$4` seconds ago, in id
/// order, at most `$5`, locked: its id, kind and principal. Reads `zn_job__dead_kind__ix`
/// ([`super::dead_kind_index`]) from the cursor; the keep period is a filter after it. The rows are
/// waited for, never skipped: a skipped row would fall behind the cursor and be lost when its holder
/// rolled back. A row another requeue made `ready` meanwhile fails the recheck and the next row takes
/// its place (`Limit` over `LockRows`), so a page is short only at the end of the set. Public so the
/// plan gate (`tests/queue_plans.rs`) explains exactly this text.
pub const PICK_BY_KIND: &str = "SELECT \"id\", \"kind\", \"run_as_user\", \"run_as_role\" \
     FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND \"state\" = 'dead' AND \"kind\" = $2::text \
     AND \"id\" > $3::int8 AND \"finished_at\" >= now() - make_interval(secs => $4::float8) \
     ORDER BY \"id\" LIMIT $5::int8 FOR UPDATE";

/// The tenant's dead job `$2` buried at most `$3` seconds ago, locked, as [`PICK_BY_KIND`] answers:
/// a primary key probe. Another tenant's job, a missing id, a job that is not dead and one past the
/// keep period all answer no row.
pub const PICK_BY_ID: &str = "SELECT \"id\", \"kind\", \"run_as_user\", \"run_as_role\" \
     FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND \"state\" = 'dead' AND \"id\" = $2::int8 \
     AND \"finished_at\" >= now() - make_interval(secs => $3::float8) FOR UPDATE";

/// Makes every job of `$2` (an array of ids) `ready` again in place: attempts restart, it runs
/// now and is no longer finished; its id, payload, principal and idempotency key stay, and so does
/// `last_error` until its next end. Raises `ZNV01` through `zn_guard` unless it changed exactly `$3`
/// rows, so the `COMMIT` behind it answers `ROLLBACK` and no record outlives its action. Its rows are
/// the ones its pick locked in the same transaction, so it waits for nothing. Public so the plan gate
/// (`tests/queue_plans.rs`) explains exactly this text.
///
/// The ids are an array parameter, and a writer's statement is planned per call (#1028), so Postgres
/// sees a constant list and tests it by hash whichever index it picks. An array built by a sub-select
/// is never hashed: with statistics that do not know the tenant, it was compared with every dead job.
pub const REQUEUE: &str = "WITH u AS (UPDATE \"zn_job\" SET \"state\" = 'ready', \"attempts\" = 0, \
     \"run_at\" = now(), \"finished_at\" = NULL WHERE \"tenant_id\" = $1::int8 \
     AND \"id\" = ANY ($2::int8[]) \
     AND \"state\" = 'dead' RETURNING 1) \
     SELECT zn_guard(CASE WHEN count(*) = $3::int8 THEN '{}'::int8[] ELSE ARRAY[count(*)] END, \
     'ZNV01', 0, 0) FROM u";

/// Which dead jobs a requeue takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequeueScope {
    /// The one job with this id.
    Id(i64),
    /// The jobs of this kind, page by page in id order.
    Kind(String),
}

/// A dead job a pick locked: what the caller checks before it takes it. Never its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub id: i64,
    pub kind: String,
    pub run_as_user: Option<i64>,
    pub run_as_role: Option<String>,
}

/// The pick of one page of `scope` (by kind: after the id `after`, at most `page`) among the dead
/// jobs of `tenant` buried at most `keep_secs` seconds ago, as an opening wave item ([`picked_of`]).
#[must_use]
pub fn pick_item(
    tenant: TenantId,
    scope: &RequeueScope,
    after: i64,
    keep_secs: u32,
    page: u32,
) -> Fixed {
    let keep = int(i64::from(keep_secs));
    let (sql, params) = match scope {
        RequeueScope::Id(id) => (PICK_BY_ID, bound(vec![int(tenant.0), int(*id), keep])),
        RequeueScope::Kind(kind) => (
            PICK_BY_KIND,
            bound(vec![
                int(tenant.0),
                Value::Text(kind.clone()),
                int(after),
                keep,
                int(i64::from(page)),
            ]),
        ),
    };
    Fixed {
        tenant,
        statement: statement(sql.to_owned(), params),
        rows: true,
        what: "dead job pick",
        audit: None,
    }
}

/// The rows a [`pick_item`] answered, in id order.
///
/// # Errors
/// `ZN-S322` when the answer is not rows of an id, a kind and a principal.
pub fn picked_of(answer: Option<&Answer>) -> Result<Vec<Picked>, DbError> {
    let Some(Answer::Rows(rows)) = answer else {
        return Err(DbError::Decode(
            "the dead job pick answered no rows".to_owned(),
        ));
    };
    rows.iter()
        .map(|row| {
            let optional_int = |i: usize| match row.get(i) {
                Some(None) => Some(None),
                Some(Some(Value::Int(v))) => Some(Some(*v)),
                _ => None,
            };
            let optional_text = |i: usize| match row.get(i) {
                Some(None) => Some(None),
                Some(Some(Value::Text(v))) => Some(Some(v.clone())),
                _ => None,
            };
            Ok(Picked {
                id: decode("dead job id", cell_int(row, 0))?,
                kind: decode("dead job kind", cell_text(row, 1))?,
                run_as_user: decode("dead job user", optional_int(2))?,
                run_as_role: decode("dead job role", optional_text(3))?,
            })
        })
        .collect()
}

/// The guarded requeue of exactly `ids` of `tenant`, as a closing wave item: another count of rows
/// changed than `ids` raises `ZNV01` (`ZN-S330`) and rolls the transaction back. `None` for no ids,
/// so a page with nothing to take sends no update.
#[must_use]
pub fn requeue_item(tenant: TenantId, ids: &[i64]) -> Option<Fixed> {
    if ids.is_empty() {
        return None;
    }
    let count = i64::try_from(ids.len()).unwrap_or(i64::MAX);
    Some(Fixed {
        tenant,
        statement: statement(
            REQUEUE.to_owned(),
            bound(vec![
                int(tenant.0),
                Value::Text(id_array_text(ids)),
                int(count),
            ]),
        ),
        rows: true,
        what: "dead job requeue",
        audit: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: TenantId = TenantId(7);

    fn row(cells: Vec<Option<Value>>) -> Vec<Option<Value>> {
        cells
    }

    #[test]
    fn a_pick_by_kind_reads_a_keyset_page_and_by_id_one_row() {
        let kind = pick_item(T, &RequeueScope::Kind("sales:sync".into()), 41, 3600, 500);
        assert_eq!(kind.statement.sql, PICK_BY_KIND);
        assert_eq!(
            kind.statement.params,
            bound(vec![
                int(7),
                Value::Text("sales:sync".into()),
                int(41),
                int(3600),
                int(500)
            ])
        );
        assert!(kind.rows && kind.audit.is_none());
        let one = pick_item(T, &RequeueScope::Id(9), 41, 3600, 500);
        assert_eq!(one.statement.sql, PICK_BY_ID);
        assert_eq!(one.statement.params, bound(vec![int(7), int(9), int(3600)]));
        for sql in [PICK_BY_KIND, PICK_BY_ID] {
            for part in [
                "\"tenant_id\" = $1::int8",
                "\"state\" = 'dead'",
                "FOR UPDATE",
                "\"finished_at\" >= now()",
            ] {
                assert!(sql.contains(part), "{part}");
            }
            assert!(!sql.contains("SKIP LOCKED"), "a pick waits, never skips");
            assert!(!sql.contains("payload"), "a pick never reads the payload");
        }
        assert!(PICK_BY_KIND.contains("ORDER BY \"id\" LIMIT $5::int8"));
    }

    #[test]
    fn picked_rows_decode_with_their_principal() {
        let rows = vec![
            row(vec![
                Some(int(3)),
                Some(Value::Text("a".into())),
                None,
                Some(Value::Text("r".into())),
            ]),
            row(vec![
                Some(int(4)),
                Some(Value::Text("zn.x".into())),
                Some(int(12)),
                None,
            ]),
        ];
        let picked = picked_of(Some(&Answer::Rows(rows)));
        assert_eq!(
            picked.ok(),
            Some(vec![
                Picked {
                    id: 3,
                    kind: "a".into(),
                    run_as_user: None,
                    run_as_role: Some("r".into()),
                },
                Picked {
                    id: 4,
                    kind: "zn.x".into(),
                    run_as_user: Some(12),
                    run_as_role: None,
                },
            ])
        );
        assert_eq!(
            picked_of(Some(&Answer::Rows(Vec::new()))).ok(),
            Some(vec![])
        );
        for bad in [
            vec![row(vec![Some(Value::Text("x".into()))])],
            vec![row(vec![Some(int(1)), None, None, None])],
            vec![row(vec![
                Some(int(1)),
                Some(Value::Text("a".into())),
                Some(Value::Text("u".into())),
                None,
            ])],
            vec![row(vec![
                Some(int(1)),
                Some(Value::Text("a".into())),
                None,
                Some(int(2)),
            ])],
        ] {
            assert!(picked_of(Some(&Answer::Rows(bad))).is_err());
        }
        assert!(picked_of(Some(&Answer::Count(1))).is_err());
        assert!(picked_of(None).is_err());
    }

    #[test]
    fn the_requeue_is_guarded_by_the_count_it_was_given() {
        assert!(requeue_item(T, &[]).is_none());
        let Some(item) = requeue_item(T, &[5, 6, 9]) else {
            panic!("ids give an item");
        };
        assert_eq!(
            item.statement.params,
            bound(vec![int(7), Value::Text("{5,6,9}".into()), int(3)])
        );
        assert!(item.rows && item.audit.is_none());
        for part in [
            "\"state\" = 'ready', \"attempts\" = 0, \"run_at\" = now(), \"finished_at\" = NULL",
            "\"tenant_id\" = $1::int8",
            "AND \"state\" = 'dead' RETURNING 1",
            "count(*) = $3::int8",
            "zn_guard(",
            "'ZNV01'",
            "\"id\" = ANY ($2::int8[])",
        ] {
            assert!(item.statement.sql.contains(part), "{part}");
        }
        for kept in ["payload", "idempotency_key", "last_error", "run_as_user"] {
            assert!(!item.statement.sql.contains(kept), "{kept} stays as it is");
        }
    }
}
