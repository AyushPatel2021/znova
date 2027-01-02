//! Columns shown on some rows only ([`Mask`], docs/decisions.md section 7 "Masked columns"): every
//! place that gives one of its columns away reads it as `CASE WHEN <shown> THEN <column> END`, and a
//! row ends with one `<shown>` per mask.
//!
//! A condition on the row's own columns is written in place, `((<condition>) IS TRUE)`. One that
//! reads other rows (an `EXISTS`, as a rule through a reference has) is worked out once per row, in a
//! lateral beside the table, whatever the number of places that ask:
//!
//! ```text
//! SELECT ..., CASE WHEN "zn$m"."m0" THEN "t0"."cost" END AS "c3", ..., "zn$m"."m0" AS "c7"
//! FROM <root> AS "t0" CROSS JOIN LATERAL (SELECT (<condition>) IS TRUE AS "m0" OFFSET 0) AS "zn$m"
//! LEFT JOIN <target> AS "r1" ON ... AND "r1"."id" = CASE WHEN "zn$m"."m0" THEN "t0"."vendor" END
//! ```
//!
//! So a hidden value never leaves the database, a reference hidden on a row joins nothing (no id, no
//! label), and a masked group key puts the row in the null group. `OFFSET 0` keeps the planner from
//! pulling the lateral up, which would copy the subquery into every place that reads it, and lets it
//! remember the answer per reference (a Memoize node). The condition in place costs a total over
//! every row what the plain one costs, where the lateral would double it. A table without masks
//! writes none of this: its statement is the same text as before.

use super::cond::{cond, fold};
use super::writer::Writer;
use crate::Ident;
use crate::error::RenderError;
use crate::query::{Col, Cond, Mask};

/// The lateral's alias; `$` cannot occur in an [`Ident`], so it never collides with a table's. A
/// nested list's stands inside the list's own subquery, where it covers the root's.
const FLAGS: &str = "\"zn$m\"";

/// The masks of one table of a statement, their conditions written.
pub(super) struct Masked<'m> {
    alias: &'m Ident,
    masks: &'m [Mask],
    /// Per mask, whether the row shows its columns, as a condition that is never null.
    flags: Vec<String>,
    /// ` CROSS JOIN LATERAL (...) AS "zn$m"`, empty when no mask reads other rows.
    lateral: String,
}

impl<'m> Masked<'m> {
    /// Writes the conditions of `masks` on the table `alias`, which must be the innermost alias open
    /// (an `Exists` correlates with it).
    pub(super) fn new(
        w: &mut Writer,
        masks: &'m [Mask],
        alias: &'m Ident,
    ) -> Result<Self, RenderError> {
        let mark = w.sql.len();
        let mut flags = Vec::with_capacity(masks.len());
        let mut lateral = String::new();
        for (i, m) in masks.iter().enumerate() {
            let shown = fold(&m.shown);
            cond(w, &shown)?;
            let text = w.sql.split_off(mark);
            if reads_rows(&shown) {
                lateral.push_str(if lateral.is_empty() {
                    " CROSS JOIN LATERAL (SELECT ("
                } else {
                    ", ("
                });
                lateral.push_str(&text);
                lateral.push_str(") IS TRUE AS \"m");
                lateral.push_str(&i.to_string());
                lateral.push('"');
                flags.push(format!("{FLAGS}.\"m{i}\""));
            } else {
                flags.push(format!("(({text}) IS TRUE)"));
            }
        }
        if !lateral.is_empty() {
            lateral.push_str(" OFFSET 0) AS ");
            lateral.push_str(FLAGS);
        }
        Ok(Self {
            alias,
            masks,
            flags,
            lateral,
        })
    }

    /// The lateral, to stand right after the table.
    pub(super) fn lateral(&self) -> &str {
        &self.lateral
    }

    /// The conditions under which a row shows `c`, none when no mask names it.
    pub(super) fn shows<'s>(&'s self, c: &Col) -> impl Iterator<Item = &'s str> {
        let named: Vec<bool> = self.masks.iter().map(|m| m.names(self.alias, c)).collect();
        self.flags
            .iter()
            .zip(named)
            .filter(|(_, named)| *named)
            .map(|(flag, _)| flag.as_str())
    }

    /// Writes `c` as the row may show it: the column itself, or `CASE WHEN <shown> [AND <shown>] THEN
    /// <column> END` when masks name it (every one of them must show the row).
    pub(super) fn col(&self, w: &mut Writer, c: &Col) -> Result<(), RenderError> {
        let mut hidden = false;
        for flag in self.shows(c) {
            w.push(if hidden { " AND " } else { "CASE WHEN " });
            w.push(flag);
            hidden = true;
        }
        if !hidden {
            return w.col(c);
        }
        w.push(" THEN ");
        w.col(c)?;
        w.push(" END");
        Ok(())
    }

    /// `, <shown> AS "c<n>"` for each mask: whether the row shows its columns, the last values of a
    /// row, so the answer can say what it left out.
    pub(super) fn flags(&self, w: &mut Writer, n: &mut usize) {
        for flag in &self.flags {
            w.push(", ");
            w.push(flag);
            super::read::out(w, n);
        }
    }
}

/// Whether `c` reads rows other than the one it is on.
fn reads_rows(c: &Cond) -> bool {
    match c {
        Cond::Exists(_) | Cond::Cascade(_) | Cond::RowIn { .. } => true,
        Cond::And(cs) | Cond::Or(cs) => cs.iter().any(reads_rows),
        Cond::Not(c) => reads_rows(c),
        Cond::True
        | Cond::False
        | Cond::Cmp { .. }
        | Cond::Local { .. }
        | Cond::In { .. }
        | Cond::IsNull { .. }
        | Cond::Like { .. }
        | Cond::Row { .. } => false,
    }
}
