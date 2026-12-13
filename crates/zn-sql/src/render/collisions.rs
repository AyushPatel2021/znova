//! The collision statement of a [`Probe`] ([`crate::collisions`]): per unique rule one branch of a
//! `UNION ALL` over its rows as arrays, scoped to the tenant like every read.

use super::writer::{TENANT, Writer, one_kind};
use super::{close, open_scope};
use crate::collisions::{Probe, RuleRows};
use crate::error::RenderError;
use crate::param::text;
use crate::query::{Statement, Value};

/// `SELECT "zn$q".* FROM (<tenant>) CROSS JOIN LATERAL (SELECT c."rule", c."ord", c."taken",
/// c."first" FROM ((<branch 0>) UNION ALL (<branch 1>) ...) AS c WHERE c."taken" OR c."ord" >
/// c."first" ORDER BY c."rule", c."ord" OFFSET 0)`, a branch being
///
/// ```text
/// SELECT <k> AS "rule", r."ord",
///        EXISTS (SELECT 1 FROM "t" AS u WHERE u."tenant_id" = $1::int8
///                AND u."c0" = r."c0" AND u."c1" = r."c1") AS "taken",
///        min(r."ord") OVER w AS "first"
/// FROM unnest($2::int8[], $3::text[]) WITH ORDINALITY AS r("c0", "c1", "ord")
/// WHERE "zn$t"."t" IS NOT NULL AND r."c0" IS NOT NULL AND r."c1" IS NOT NULL
/// WINDOW w AS (PARTITION BY r."c0", r."c1")
/// ```
///
/// (the aliases carry a `zn$` prefix, which no [`crate::Ident`] holds). One parameter per key
/// column of every rule besides the tenant, none per row.
///
/// # Errors
/// `ZN-S302` no rule, or a rule without columns; `ZN-S303` a row of another width than its rule's
/// columns; `ZN-S308` a column with values of different kinds; `ZN-S306` too many parameters.
pub fn collisions(probe: &Probe) -> Result<Statement, RenderError> {
    if probe.rules.is_empty() {
        return Err(RenderError::Empty("a collision probe's rules"));
    }
    let mut w = Writer::new(probe.tenant.0);
    open_scope(&mut w);
    w.push(
        "SELECT \"zn$c\".\"rule\", \"zn$c\".\"ord\", \"zn$c\".\"taken\", \"zn$c\".\"first\" FROM (",
    );
    for (k, rule) in probe.rules.iter().enumerate() {
        if k > 0 {
            w.push(" UNION ALL ");
        }
        branch(&mut w, k, rule)?;
    }
    w.push(
        ") AS \"zn$c\" WHERE \"zn$c\".\"taken\" OR \"zn$c\".\"ord\" > \"zn$c\".\"first\" \
         ORDER BY \"zn$c\".\"rule\", \"zn$c\".\"ord\" OFFSET 0",
    );
    close(&mut w, true);
    w.finish()
}

fn branch(w: &mut Writer, k: usize, rule: &RuleRows) -> Result<(), RenderError> {
    if rule.columns.is_empty() {
        return Err(RenderError::Empty("a unique rule's columns"));
    }
    let width = rule.columns.len();
    if let Some((row, got)) = rule
        .rows
        .iter()
        .enumerate()
        .find_map(|(i, r)| (r.len() != width).then_some((i, r.len())))
    {
        return Err(RenderError::RowWidth {
            row,
            expected: width,
            got,
        });
    }
    let c = |i: usize| format!("\"zn$r\".\"c{i}\"");
    w.push("(SELECT ");
    w.push(&k.to_string());
    w.push(" AS \"rule\", \"zn$r\".\"ord\", EXISTS (SELECT 1 FROM ");
    w.ident(&rule.table);
    w.push(" AS \"zn$u\" WHERE ");
    w.push("\"zn$u\".\"tenant_id\" = ");
    w.push(TENANT);
    for (i, column) in rule.columns.iter().enumerate() {
        w.push(" AND \"zn$u\".");
        w.ident(column);
        w.push(" = ");
        w.push(&c(i));
    }
    w.push(") AS \"taken\", min(\"zn$r\".\"ord\") OVER \"zn$w\" AS \"first\" FROM unnest(");
    for (i, column) in rule.columns.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        let values = rule.rows.iter().filter_map(|r| r[i].as_ref());
        let at = || format!("the unique rule {k}, column {}", column.as_str());
        let cast = one_kind(values, &at)?.map_or("text", |kind| kind.cast());
        let array = array_text(rule.rows.iter().map(|r| r[i].as_ref()));
        w.bound(Value::Text(array), cast, "[]");
    }
    w.push(") WITH ORDINALITY AS \"zn$r\" (");
    for i in 0..width {
        w.push(&format!("\"c{i}\", "));
    }
    w.push("\"ord\") WHERE \"zn$t\".\"t\" IS NOT NULL");
    for i in 0..width {
        w.push(" AND ");
        w.push(&c(i));
        w.push(" IS NOT NULL");
    }
    w.push(" WINDOW \"zn$w\" AS (PARTITION BY ");
    for i in 0..width {
        if i > 0 {
            w.push(", ");
        }
        w.push(&c(i));
    }
    w.push("))");
    Ok(())
}

/// An array literal of one column's values in row order: `NULL` unquoted, every other element
/// quoted and escaped, so positions survive and no value is read as `NULL`.
pub(crate) fn array_text<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> String {
    let mut out = String::from("{");
    for (i, v) in values.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let Some(v) = v else {
            out.push_str("NULL");
            continue;
        };
        out.push('"');
        for ch in text(v).chars() {
            if ch == '"' || ch == '\\' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
    }
    out.push('}');
    out
}
