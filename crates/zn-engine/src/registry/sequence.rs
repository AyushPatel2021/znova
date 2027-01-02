//! A model's numbered fields as the draw reads them (docs/decisions.md 7.17): the registry's
//! declaration turned into `zn_sql::sequence::Numbered`, with the physical columns of its scope,
//! date and `when` fields and the series key's stable model and field ids.

use std::collections::BTreeMap;

use zn_sql::Ident;
use zn_sql::sequence::{Assign, Kind, Numbered, Part, Reset};

use super::{Field, Model};
use crate::manifest::{self, Format};

impl Model {
    /// The numbered fields of the model with the draw's view of each, in field order.
    ///
    /// # Errors
    /// A declaration the registry should have refused (a format outside the grammar, a scope, date
    /// or `when` field without a column, a `start` past `i64`): the message names the field.
    pub fn numbered(&self) -> Result<Vec<(&Field, Numbered)>, String> {
        let mut out = Vec::new();
        for field in self.fields() {
            let Some(seq) = &field.sequence else {
                continue;
            };
            let broken = |what: &str| format!("the sequence of {}.{}: {what}", self.id, field.name);
            let column = field.column().ok_or_else(|| broken("no column"))?.clone();
            let format = Format::parse(&seq.format).map_err(|e| broken(&format!("{e:?}")))?;
            let column_of = |name: &str| -> Result<Ident, String> {
                self.field(name)
                    .and_then(Field::column)
                    .cloned()
                    .ok_or_else(|| broken(&format!("{name} has no column")))
            };
            let scope = seq
                .scope
                .iter()
                .map(|name| column_of(name))
                .collect::<Result<Vec<_>, _>>()?;
            let date = seq.date.as_deref().map(column_of).transpose()?;
            let assign = match &seq.assign {
                manifest::Assign::Create => Assign::Create,
                manifest::Assign::When(when) => {
                    let Some((name, values)) = when.iter().next() else {
                        return Err(broken("a when without a field"));
                    };
                    Assign::When {
                        column: column_of(name)?,
                        values: values.clone(),
                    }
                }
            };
            // SQ1 draws every kind inside the write: a `fast` field is numbered without gaps until
            // SQ2 brings its reserved blocks, which continue the same counter row.
            let start = i64::try_from(seq.start).map_err(|_| broken("start out of range"))?;
            out.push((
                field,
                Numbered {
                    model: format!("{}:{}", self.key.module, self.key.stable_id),
                    field: format!("{}:{}", field.key.declared_by, field.key.stable_id),
                    column,
                    parts: format.parts().iter().map(part).collect(),
                    reset: reset(seq.reset),
                    scope,
                    date,
                    assign,
                    start,
                    kind: match seq.kind {
                        manifest::SequenceKind::Gapless => Kind::Gapless,
                        manifest::SequenceKind::Fast => Kind::Fast,
                    },
                },
            ));
        }
        Ok(out)
    }
}

impl Field {
    /// The name of the `when` field of a field numbered on a state.
    #[must_use]
    pub fn sequence_when(&self) -> Option<&str> {
        match &self.sequence.as_ref()?.assign {
            manifest::Assign::When(when) => when.keys().next().map(String::as_str),
            manifest::Assign::Create => None,
        }
    }

    /// The name of the date field of a numbered field's series, when it declares one.
    #[must_use]
    pub fn sequence_date(&self) -> Option<&str> {
        self.sequence.as_ref()?.date.as_deref()
    }

    /// Whether a create draws a number for this field on a row that gives none: always for a field
    /// numbered on create, else when `written`, the enum key the row holds in a field, gives one of
    /// the `when` values.
    #[must_use]
    pub fn sequence_draws<'v>(&self, written: impl Fn(&str) -> Option<&'v str>) -> bool {
        match self.sequence.as_ref().map(|s| &s.assign) {
            Some(manifest::Assign::Create) => true,
            Some(manifest::Assign::When(when)) => reaches(when, written),
            None => false,
        }
    }
}

/// A series date an update may fill with the tenant's today, and the numbered field it fills it for
/// (docs/decisions.md 7.17 part 2).
#[derive(Debug, Clone, Copy)]
pub struct DateFill<'m> {
    /// The field numbered on a `when`.
    pub number: &'m Field,
    /// The date of its series.
    pub date: &'m Field,
}

impl<'m> DateFill<'m> {
    /// Whether the update fills the date on a record, `unset` saying which of its fields were null
    /// before: only on one with neither a date nor a number, since a record that has its number is
    /// not numbered again. The same test as the statement's own fill (`zn_sql::sequence::FillWhen`).
    #[must_use]
    pub fn fills(&self, unset: impl Fn(&Field) -> bool) -> bool {
        unset(self.date) && unset(self.number)
    }

    /// The fields a writer reads of a record to tell which of `fills` it makes
    /// ([`DateFill::fills`]), each once.
    #[must_use]
    pub fn reads(fills: &[Self]) -> Vec<&'m Field> {
        let mut reads: Vec<&Field> = Vec::with_capacity(2 * fills.len());
        for field in fills.iter().flat_map(|f| [f.date, f.number]) {
            if !reads.iter().any(|r| r.name == field.name) {
                reads.push(field);
            }
        }
        reads
    }
}

impl Model {
    /// The series dates an update may fill: that of every field numbered on a `when` whose enum the
    /// update writes at one of its values, by `written`, the enum key it writes to a field. On which
    /// records it does, [`DateFill::fills`] says. A date two fields share comes once for each.
    pub fn date_fills<'v>(
        &self,
        written: impl Fn(&str) -> Option<&'v str>,
    ) -> impl Iterator<Item = DateFill<'_>> {
        self.when_dates().filter(move |fill| {
            let assign = fill.number.sequence.as_ref().map(|s| &s.assign);
            matches!(assign, Some(manifest::Assign::When(when)) if reaches(when, &written))
        })
    }

    /// The series dates an update writing the fields `writes` answers for can fill at one value or
    /// another: those of the fields numbered on a `when` it writes, in field order.
    pub fn date_fills_of(
        &self,
        writes: impl Fn(&str) -> bool,
    ) -> impl Iterator<Item = DateFill<'_>> {
        self.when_dates()
            .filter(move |fill| fill.number.sequence_when().is_some_and(&writes))
    }

    /// The dates of the series numbered on a `when`, each with its numbered field.
    fn when_dates(&self) -> impl Iterator<Item = DateFill<'_>> {
        self.fields().iter().filter_map(move |number| {
            number.sequence_when()?;
            let date = self.field(number.sequence_date()?)?;
            Some(DateFill { number, date })
        })
    }
}

/// Whether `written` gives the enum of `when` one of its values.
fn reaches<'v>(
    when: &BTreeMap<String, Vec<String>>,
    written: impl Fn(&str) -> Option<&'v str>,
) -> bool {
    when.iter()
        .any(|(name, values)| written(name).is_some_and(|key| values.iter().any(|v| v == key)))
}

fn part(p: &manifest::Part) -> Part {
    match p {
        manifest::Part::Text(t) => Part::Text(t.clone()),
        manifest::Part::Counter { width } => Part::Counter { width: *width },
        manifest::Part::Year => Part::Year,
        manifest::Part::Yy => Part::Yy,
        manifest::Part::Month => Part::Month,
        manifest::Part::Day => Part::Day,
    }
}

fn reset(r: manifest::Reset) -> Reset {
    match r {
        manifest::Reset::Never => Reset::Never,
        manifest::Reset::Year => Reset::Year,
        manifest::Reset::Month => Reset::Month,
        manifest::Reset::Day => Reset::Day,
    }
}
