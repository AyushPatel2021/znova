//! Leased jobs given back by their lease tokens, their attempt not counted (docs/decisions.md 2.3
//! "Leases", #663): the jobs a worker cut at shutdown, and the jobs a lease took whose `COMMIT`
//! answer was lost. One statement for any number of a tenant's jobs.

use serde_json::Value as Json;

use super::{bound, int, statement};
use crate::db::{Answer, Fixed};
use crate::error::DbError;
use crate::query::{TenantId, Value};

/// Every job of `$2` (`[{id, token}]`) whose lease is still that token's, `ready` again now with the
/// attempt its lease counted given back, and `last_error` set to `$3` when it is not NULL. A job whose
/// lease ran out and was taken again, or whose lease never committed, matches nothing. One primary key
/// probe per listed job; the caller bounds the list (a tenant's slots).
pub const GIVE_BACK: &str = "UPDATE \"zn_job\" AS j SET \"state\" = 'ready', \"run_at\" = now(), \
     \"attempts\" = greatest(j.\"attempts\" - 1, 0), \"lease_until\" = NULL, \"lease_token\" = NULL, \
     \"last_error\" = coalesce($3::text, j.\"last_error\") \
     FROM jsonb_to_recordset($2::jsonb) AS x(\"id\" int8, \"token\" text) \
     WHERE j.\"tenant_id\" = $1::int8 AND j.\"id\" = x.\"id\" AND j.\"state\" = 'running' \
     AND j.\"lease_token\" = x.\"token\"";

/// [`GIVE_BACK`] for `jobs` (each its id and lease token) of `tenant`, as a wave item answering how
/// many it gave back ([`given_back`]); `error` the `last_error` to record, `None` to keep it.
#[must_use]
pub fn give_back_item(tenant: TenantId, jobs: &[(i64, &str)], error: Option<&str>) -> Fixed {
    let list: Vec<Json> = jobs
        .iter()
        .map(|(id, token)| serde_json::json!({ "id": id, "token": token }))
        .collect();
    let mut params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    params.push(error.map(|e| Value::Text(e.to_owned())));
    Fixed {
        tenant,
        statement: statement(GIVE_BACK.to_owned(), params),
        rows: false,
        what: "job give-back",
        audit: None,
    }
}

/// How many jobs a [`give_back_item`] gave back.
///
/// # Errors
/// `ZN-S322` when the answer is not a row count.
pub fn given_back(answer: Option<&Answer>) -> Result<u64, DbError> {
    match answer {
        Some(Answer::Count(n)) => Ok(*n),
        _ => Err(DbError::Decode(
            "the job give-back answered no count".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_give_back_lists_its_jobs_and_keeps_the_error_unless_given_one() {
        let item = give_back_item(TenantId(4), &[(7, "a"), (9, "b")], None);
        assert_eq!(item.statement.sql, GIVE_BACK);
        assert!(!item.rows, "it answers a count");
        assert_eq!(
            item.statement.params,
            vec![
                Some(Value::Int(4)),
                Some(Value::Json(serde_json::json!([
                    { "id": 7, "token": "a" },
                    { "id": 9, "token": "b" },
                ]))),
                None,
            ]
        );
        let cut = give_back_item(TenantId(4), &[(7, "a")], Some("ZN-J705: cut"));
        assert_eq!(
            cut.statement.params.get(2),
            Some(&Some(Value::Text("ZN-J705: cut".into())))
        );
    }

    #[test]
    fn a_give_back_answers_its_count_and_nothing_else() {
        assert_eq!(given_back(Some(&Answer::Count(3))).ok(), Some(3));
        assert!(given_back(Some(&Answer::Done)).is_err());
        assert!(given_back(None).is_err());
    }

    #[test]
    fn the_give_back_matches_only_a_held_lease_and_returns_the_attempt() {
        for part in [
            "j.\"lease_token\" = x.\"token\"",
            "j.\"state\" = 'running'",
            "j.\"tenant_id\" = $1::int8",
            "greatest(j.\"attempts\" - 1, 0)",
            "coalesce($3::text, j.\"last_error\")",
        ] {
            assert!(GIVE_BACK.contains(part), "{part}");
        }
    }
}
