//! Verdicts in SQL ([`Guard`]) and row locks in id order ([`Lock`]) for a wave
//! (docs/decisions.md 8 "Waves"). Both call `zn_guard(bad int8[], verdict text, op int4, rule
//! int4)` ([`crate::wave`]), which raises `verdict` as the SQLSTATE when `bad` is not empty, with
//! `{"op", "rule", "ids"}` in `DETAIL`: ids and numbers only, never values.

use super::cond::and_filter;
use super::writer::Writer;
use crate::error::{LOCK_CAP_STATE, RenderError};
use crate::param::id_array_text;
use crate::query::{Check, GUARD_IDS, Guard, KeepLinks, Lock, Probe, Statement, TableRef, Value};

/// The alias of the listed ids in an [`Probe::Absent`] check, and of the locked rows in a
/// [`Lock`]; `$` cannot occur in an [`crate::Ident`], so neither collides with a table alias.
const LISTED: &str = "\"zn$x\"";
const LOCKED: &str = "\"zn$l\"";

/// The largest number `zn_guard`'s `int4` arguments take (an op, a check index, a lock's cap).
const INT4: u32 = i32::MAX.unsigned_abs();

/// `SELECT zn_guard(<probe>, '<verdict>', $op::int4, $rule::int4), ...`: one call per check,
/// evaluated left to right, so the first failing check raises.
///
/// A [`Probe::Rows`] check probes `ARRAY(SELECT "a"."id" FROM "t" AS "a" WHERE "a"."tenant_id" =
/// $1::int8 AND "a"."id" = ANY($n::int8[]) AND <fail> ORDER BY "a"."id" LIMIT 10)`; a
/// [`Probe::Absent`] check `ARRAY(SELECT "zn$x"."id" FROM unnest($n::int8[]) AS "zn$x" ("id")
/// WHERE NOT EXISTS (SELECT 1 FROM "t" AS "a" WHERE "a"."tenant_id" = $1::int8 AND "a"."id" =
/// "zn$x"."id" AND <ok>) ORDER BY 1 LIMIT 10)`. Ids are sorted and deduplicated before binding.
///
/// # Errors
/// `ZN-S317` no check or a probe without ids; alias and condition errors (`ZN-S304`, `ZN-S306`,
/// `ZN-S308`, `ZN-S309`).
pub fn guard(q: &Guard) -> Result<Statement, RenderError> {
    if q.checks.is_empty() {
        return Err(RenderError::Guard("a guard holds no check"));
    }
    let mut w = Writer::for_read(q.tenant.0);
    w.push("SELECT ");
    for (i, c) in q.checks.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        check(&mut w, c)?;
    }
    w.finish()
}

fn check(w: &mut Writer, c: &Check) -> Result<(), RenderError> {
    if c.op > INT4 || c.verdict.rule() > INT4 {
        return Err(RenderError::Guard(
            "an op or check number above 2147483647 (it is bound as int4)",
        ));
    }
    w.push("zn_guard(ARRAY(");
    match &c.rows {
        Probe::Rows { from, ids, fail } => {
            let ids = listed(ids)?;
            w.enter(&from.alias)?;
            w.push("SELECT ");
            id_of(w, from);
            from_tenant(w, from);
            w.push(" AND ");
            id_of(w, from);
            w.push(" = ANY(");
            w.bound(Value::Text(id_array_text(&ids)), "int8", "[])");
            and_filter(w, fail)?;
            w.push(" ORDER BY ");
            id_of(w, from);
            w.leave();
        }
        Probe::Absent { from, ids, ok } => {
            let ids = listed(ids)?;
            w.push("SELECT ");
            w.push(LISTED);
            w.push(".\"id\" FROM unnest(");
            w.bound(Value::Text(id_array_text(&ids)), "int8", "[])");
            w.push(" AS ");
            w.push(LISTED);
            w.push(" (\"id\") WHERE NOT EXISTS (SELECT 1");
            w.enter(&from.alias)?;
            from_tenant(w, from);
            w.push(" AND ");
            id_of(w, from);
            w.push(" = ");
            w.push(LISTED);
            w.push(".\"id\"");
            and_filter(w, ok)?;
            w.leave();
            w.push(") ORDER BY 1");
        }
    }
    w.push(" LIMIT ");
    w.push(&GUARD_IDS.to_string());
    w.push("), '");
    w.push(c.verdict.sqlstate());
    w.push("', ");
    w.bound(Value::Int(c.op.into()), "int4", "");
    w.push(", ");
    w.bound(Value::Int(c.verdict.rule().into()), "int4", "");
    w.push(")");
    Ok(())
}

/// `ids` sorted and without repeats; refused when empty (a check of nothing is a caller's bug).
fn listed(ids: &[i64]) -> Result<Vec<i64>, RenderError> {
    if ids.is_empty() {
        return Err(RenderError::Guard("a probe lists no id"));
    }
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// `"a"."id"`.
fn id_of(w: &mut Writer, from: &TableRef) {
    w.ident(&from.alias);
    w.push(".\"id\"");
}

/// ` FROM "t" AS "a" WHERE "a"."tenant_id" = $1::int8`.
fn from_tenant(w: &mut Writer, from: &TableRef) {
    w.push(" FROM ");
    w.ident(&from.table);
    w.push(" AS ");
    w.ident(&from.alias);
    w.push(" WHERE ");
    w.tenant_filter(&from.alias);
}

/// `WITH "zn$l" AS MATERIALIZED (SELECT "a"."id" FROM "t" AS "a" WHERE "a"."tenant_id" = $1::int8
/// AND <rows> ORDER BY "a"."id" LIMIT $2::int8 FOR NO KEY UPDATE OF "a") SELECT "zn$l"."id" FROM
/// "zn$l" WHERE (SELECT zn_guard(ARRAY(SELECT "zn$l"."id" FROM "zn$l" ORDER BY 1 OFFSET $3::int8),
/// 'ZNV06', 0, $4::int4)) = 0 ORDER BY "zn$l"."id"`, with `$2` = `cap + 1` and `$3`, `$4` = `cap`.
///
/// Rows are locked in id order (the sort sits below the lock), so two writers locking overlapping
/// rows take them in one order and never deadlock on them. One row past the cap is locked and
/// makes the guard raise `ZNV06` (`ZN-S334`) in SQL, so a wave whose `COMMIT` is already sent never
/// commits past the cap; exactly `cap` rows pass.
///
/// # Errors
/// `ZN-S317` a cap of 0; alias and condition errors.
pub fn lock(q: &Lock) -> Result<Statement, RenderError> {
    if q.cap == 0 {
        return Err(RenderError::Guard("a lock's cap is 0"));
    }
    if q.cap > INT4 {
        return Err(RenderError::Guard(
            "a lock's cap is above 2147483647 (it is bound as int4)",
        ));
    }
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    w.push("WITH ");
    w.push(LOCKED);
    w.push(" AS MATERIALIZED (SELECT ");
    id_of(&mut w, &q.from);
    from_tenant(&mut w, &q.from);
    and_filter(&mut w, &q.rows)?;
    w.push(" ORDER BY ");
    id_of(&mut w, &q.from);
    w.push(" LIMIT ");
    w.bound(Value::Int(i64::from(q.cap) + 1), "int8", "");
    w.push(" FOR NO KEY UPDATE OF ");
    w.ident(&q.from.alias);
    w.leave();
    w.push(") SELECT ");
    w.push(LOCKED);
    w.push(".\"id\" FROM ");
    w.push(LOCKED);
    w.push(" WHERE (SELECT zn_guard(ARRAY(SELECT ");
    w.push(LOCKED);
    w.push(".\"id\" FROM ");
    w.push(LOCKED);
    w.push(" ORDER BY 1 OFFSET ");
    w.bound(Value::Int(q.cap.into()), "int8", "");
    w.push("), '");
    w.push(LOCK_CAP_STATE);
    w.push("', 0, ");
    w.bound(Value::Int(q.cap.into()), "int4", "");
    w.push(")) = 0 ORDER BY ");
    w.push(LOCKED);
    w.push(".\"id\"");
    w.finish()
}

/// The alias of the link table in [`keep_links`].
const LINK: &str = "\"zn$k\"";

/// `DELETE FROM "link" AS "zn$k" WHERE "zn$k"."tenant_id" = $1::int8 AND "zn$k"."source" =
/// $2::int8 AND NOT ("zn$k"."target" = ANY($3::int8[])) AND EXISTS (SELECT 1 FROM "t" AS "a" WHERE
/// "a"."tenant_id" = $1::int8 AND "a"."id" = "zn$k"."target" AND <readable>)`: one statement over
/// the source's links (the link table's key leads with `(tenant_id, source)`), whatever their
/// number; the kept ids are one array parameter.
///
/// # Errors
/// Alias and condition errors (`ZN-S304`, `ZN-S306`, `ZN-S308`, `ZN-S309`).
pub fn keep_links(q: &KeepLinks) -> Result<Statement, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    w.push("DELETE FROM ");
    w.ident(&q.table);
    w.push(" AS ");
    w.push(LINK);
    w.push(" WHERE ");
    w.push(LINK);
    w.push(".\"tenant_id\" = $1::int8 AND ");
    w.push(LINK);
    w.push(".");
    w.ident(&q.source);
    w.push(" = ");
    w.value(&Value::Int(q.source_id));
    w.push(" AND NOT (");
    w.push(LINK);
    w.push(".");
    w.ident(&q.target);
    w.push(" = ANY(");
    w.bound(Value::Text(id_array_text(&q.keep)), "int8", "[]))");
    w.push(" AND EXISTS (SELECT 1");
    w.enter(&q.of.alias)?;
    from_tenant(&mut w, &q.of);
    w.push(" AND ");
    id_of(&mut w, &q.of);
    w.push(" = ");
    w.push(LINK);
    w.push(".");
    w.ident(&q.target);
    and_filter(&mut w, &q.readable)?;
    w.leave();
    w.push(")");
    w.finish()
}
