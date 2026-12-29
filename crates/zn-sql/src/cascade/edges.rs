//! Whether Postgres holds exactly the foreign keys a release expects into the tables a delete job
//! may delete from (docs/decisions.md 5 "The install waits for delete jobs"): the gate of a job's
//! start and of its adoption by another release's worker. The tables are found in the planner's
//! schema by name (`pg_namespace`, `pg_class`), never through the search path, so a same-named
//! table elsewhere is never read; every foreign key into them, whoever owns its table and in
//! whatever schema, is listed as `"<constraint name>:<confdeltype>"`, sorted by bytes, and
//! compared with the expected list. Every table must be there too, as a table of that schema: a
//! table renamed or dropped outside the planner fails the gate even when no foreign key points into
//! it (a leaf the walk would read by its name), and a table a key points into drops out of the set,
//! so its expected keys are missing and the lists differ as well. It reads `pg_catalog` only: the
//! same answer for every tenant.

use serde_json::Value as Json;

use super::job::{shape, statement};
use crate::db::Tx;
use crate::error::DbError;
use crate::query::Value;

/// The tables a job may delete from and the foreign keys a release expects into them.
#[derive(Debug, Clone, Copy)]
pub struct Reach<'a> {
    /// The schema the planner creates module tables in (`Db::across_check`'s `schema`, read once at
    /// the server's start).
    pub schema: &'a str,
    /// The tables, by name: each must be a table of `schema` for the gate to pass.
    pub tables: &'a [String],
    /// Every foreign key into them as `"<constraint name>:<confdeltype>"`, sorted by bytes.
    pub expected: &'a [String],
}

/// The gate's condition, its three values appended to `params` (their placeholders numbered after
/// those already there).
pub(super) fn gate(reach: &Reach<'_>, params: &mut Vec<Option<Value>>) -> String {
    let at = params.len();
    params.push(Some(Value::Text(reach.schema.to_owned())));
    params.push(Some(Value::Json(Json::from(reach.tables.to_vec()))));
    params.push(Some(Value::Json(Json::from(reach.expected.to_vec()))));
    let (s, t, e) = (at + 1, at + 2, at + 3);
    format!(
        "(SELECT coalesce(array_agg(f.k ORDER BY f.k COLLATE \"C\"), '{{}}'::text[]) \
         FROM (SELECT c.conname::text || ':' || c.confdeltype::text AS k \
         FROM pg_catalog.pg_constraint AS c WHERE c.contype = 'f' AND c.confrelid IN \
         (SELECT cl.oid FROM pg_catalog.pg_class AS cl \
         JOIN pg_catalog.pg_namespace AS ns ON ns.oid = cl.relnamespace \
         WHERE ns.nspname = ${s}::text \
         AND cl.relname::text = ANY (ARRAY(SELECT jsonb_array_elements_text(${t}::jsonb))))) AS f) \
         = ARRAY(SELECT jsonb_array_elements_text(${e}::jsonb))::text[] \
         AND (SELECT count(*) FROM pg_catalog.pg_class AS cl \
         JOIN pg_catalog.pg_namespace AS ns ON ns.oid = cl.relnamespace \
         WHERE ns.nspname = ${s}::text AND cl.relkind IN ('r', 'p') \
         AND cl.relname::text = ANY (ARRAY(SELECT jsonb_array_elements_text(${t}::jsonb)))) \
         = (SELECT count(DISTINCT x.n) FROM jsonb_array_elements_text(${t}::jsonb) AS x(n))"
    )
}

impl Tx {
    /// Whether Postgres holds exactly `reach.expected` into `reach.tables` of `reach.schema` (the
    /// gate the start and the adoption compose): one statement, reading `pg_catalog` only.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for an answer of another shape.
    pub async fn cascade_edges_match(&self, reach: &Reach<'_>) -> Result<bool, DbError> {
        let mut params = Vec::new();
        let cond = gate(reach, &mut params);
        let st = statement(&format!("SELECT {cond}"), params);
        let rows = self.rows(self.tenant(), Ok(st)).await?;
        match rows.first().map(Vec::as_slice) {
            Some([Some(Value::Bool(b))]) => Ok(*b),
            _ => Err(shape("an edges check")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::job::int;
    use super::*;

    #[test]
    fn the_gate_numbers_its_values_after_those_already_bound() {
        let tables = vec!["contacts_contact".to_owned()];
        let expected = vec!["a__b__fk:c".to_owned()];
        let reach = Reach {
            schema: "public",
            tables: &tables,
            expected: &expected,
        };
        let mut params = vec![int(7), int(8)];
        let cond = gate(&reach, &mut params);
        assert_eq!(
            params.len(),
            5,
            "the schema, the tables and the expected keys"
        );
        assert!(
            cond.contains("$3::text") && cond.contains("$4::jsonb") && cond.contains("$5::jsonb")
        );
        assert!(
            cond.contains("COLLATE \"C\""),
            "sorted by bytes, as the release sorts"
        );
        assert!(!cond.contains("$6"));
    }
}
