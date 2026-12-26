//! [`Bump`] to SQL: a counter raised in SQL, never from a value read first (docs/decisions.md 7.7
//! "Ending sessions"):
//!
//! ```text
//! UPDATE "t" AS "a" SET "c" = GREATEST("a"."c" + 1, $2::int8), "s" = $3::timestamptz
//! WHERE "a"."tenant_id" = $1 AND "a"."k" = ANY($4::int8[])
//! ```
//!
//! The keys are one array parameter whatever their number, so the text is the same for every call.

use super::writer::Writer;
use crate::error::RenderError;
use crate::param::id_array_text;
use crate::query::{Bump, Statement, Value};

/// The statement of a [`Bump`].
///
/// # Errors
/// `ZN-S302` no keys, `ZN-S304` a column set twice (the counter among `set`, or one of `set` twice).
pub fn bump(q: &Bump) -> Result<Statement, RenderError> {
    if q.keys.is_empty() {
        return Err(RenderError::Empty("bump keys"));
    }
    let mut columns = vec![q.column.clone()];
    columns.extend(q.set.iter().map(|(c, _)| c.clone()));
    super::check_columns(&columns)?;
    let mut keys = q.keys.clone();
    keys.sort_unstable();
    keys.dedup();
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    w.push("UPDATE ");
    w.ident(&q.from.table);
    w.push(" AS ");
    w.ident(&q.from.alias);
    w.push(" SET ");
    w.ident(&q.column);
    w.push(" = GREATEST(");
    w.ident(&q.from.alias);
    w.push(".");
    w.ident(&q.column);
    w.push(" + 1, ");
    w.value(&Value::Int(q.floor));
    w.push(")");
    for (c, v) in &q.set {
        w.push(", ");
        w.ident(c);
        w.push(" = ");
        w.value(v);
    }
    w.push(" WHERE ");
    w.tenant_filter(&q.from.alias);
    w.push(" AND ");
    w.ident(&q.from.alias);
    w.push(".");
    w.ident(&q.key);
    w.push(" = ANY(");
    w.bound(Value::Text(id_array_text(&keys)), "int8", "[])");
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;
    use crate::query::{TableRef, TenantId};

    fn id(s: &str) -> Ident {
        Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn epochs(keys: Vec<i64>, set: Vec<(Ident, Value)>) -> Bump {
        Bump {
            tenant: TenantId(7),
            from: TableRef {
                table: id("zn_credential"),
                alias: id("c"),
            },
            column: id("auth_epoch"),
            floor: 1_700_000_000_000_000,
            set,
            key: id("user_id"),
            keys,
        }
    }

    #[test]
    fn a_bump_raises_the_counter_in_sql_for_every_key_in_one_array() {
        let at = Value::Timestamp("2026-12-25T00:00:00Z".to_owned());
        let s = bump(&epochs(vec![9, 3, 9], vec![(id("updated_at"), at.clone())]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            s.sql.starts_with(
                "UPDATE \"zn_credential\" AS \"c\" SET \"auth_epoch\" = GREATEST(\"c\".\"auth_epoch\" + 1, $2::int8), \"updated_at\" = $3"
            ),
            "{}",
            s.sql
        );
        assert!(
            s.sql
                .contains("\"c\".\"tenant_id\" = $1::int8 AND \"c\".\"user_id\" = ANY($4::int8[])"),
            "{}",
            s.sql
        );
        assert_eq!(
            s.params,
            [
                Some(Value::Int(7)),
                Some(Value::Int(1_700_000_000_000_000)),
                Some(at),
                Some(Value::Text("{3,9}".to_owned())),
            ]
        );
    }

    #[test]
    fn a_bump_without_keys_or_with_a_column_twice_is_refused() {
        assert_eq!(
            bump(&epochs(vec![], vec![])).map_err(|e| e.code()),
            Err("ZN-S302")
        );
        let twice = epochs(vec![1], vec![(id("auth_epoch"), Value::Int(1))]);
        assert_eq!(bump(&twice).map_err(|e| e.code()), Err("ZN-S304"));
    }
}
