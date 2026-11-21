//! Sort orders: the caller's terms, else the model's default, always ending in `id` so pages are stable.

use zn_sql::Ident;
use zn_sql::query::{Col, Dir, OrderBy};

use super::filter::hidden;
use super::filter::{Segment, field_names, segment};
use super::{CompileError, Compiler, Reader, Scope};
use crate::check::code;
use crate::manifest::{FieldKind, OrderTerm};
use crate::registry::{Model, ModelRef, Operation};

impl Compiler<'_> {
    /// Sort for a caller: `terms` (or the model's default order when empty) on the scope's model at
    /// [`super::ROOT_ALIAS`], each field readable by the scope's roles. Nulls sort last in both
    /// directions, and the order always ends in `id`.
    ///
    /// # Errors
    /// Unknown, related, unsortable, unstored or unreadable fields, with pointers `/<index>/field`.
    pub fn order(
        &mut self,
        scope: &Scope,
        terms: &[OrderTerm],
    ) -> Result<Vec<OrderBy>, Vec<CompileError>> {
        self.order_with(scope.model, terms, Reader::Roles(&scope.roles))
    }

    /// Sort for a declared order (`Reader::Declared`) or a caller.
    pub(crate) fn order_with(
        &mut self,
        model: ModelRef,
        terms: &[OrderTerm],
        reader: Reader<'_>,
    ) -> Result<Vec<OrderBy>, Vec<CompileError>> {
        let (Some(m), Some(alias), Some(id)) = (
            self.model(model),
            self.ident(super::ROOT_ALIAS),
            self.ident("id"),
        ) else {
            return self.finish(Vec::new());
        };
        if let Reader::Roles(roles) = reader
            && !m.allows(roles, Operation::Read)
        {
            let id = m.id.clone();
            self.error(
                code::NOT_READABLE,
                "",
                format!("model {id:?} is not readable"),
                None,
            );
        }
        let terms = if terms.is_empty() { &m.order } else { terms };
        let mut out = Vec::with_capacity(terms.len() + 1);
        for (k, term) in terms.iter().enumerate() {
            let at = format!("/{k}/field");
            let name = term.field.as_str();
            if name.contains('.') {
                self.error(code::SORT_PATH, at, format!("cannot sort on the related path {name:?}"), Some("sort on a field of this model; store the related value with a compute to sort on it".to_owned()));
                continue;
            }
            let Some(column) = self.sort_column(m, name, &at, reader) else {
                continue;
            };
            out.push(OrderBy {
                col: Col {
                    alias: alias.clone(),
                    column,
                },
                dir: if term.desc { Dir::Desc } else { Dir::Asc },
                nulls_first: false,
            });
        }
        if !out.iter().any(|o| o.col.column == id) {
            out.push(OrderBy {
                col: Col { alias, column: id },
                dir: Dir::Asc,
                nulls_first: false,
            });
        }
        self.finish(out)
    }

    /// The column to sort on for field `name`, or `None` with an error at `at`.
    fn sort_column(
        &mut self,
        m: &Model,
        name: &str,
        at: &str,
        reader: Reader<'_>,
    ) -> Option<Ident> {
        let viewer = match reader {
            Reader::Declared(module) => Some(module),
            Reader::Roles(_) => None,
        };
        let f = match segment(self.reg, m, name, viewer) {
            Segment::Hidden(f) => {
                let (message, fix) = hidden(f, viewer.unwrap_or_default());
                self.error(code::FIELD_NOT_VISIBLE, at, message, Some(fix));
                return None;
            }
            Segment::Broken => return None,
            Segment::Unknown => {
                let valid = field_names(m);
                let message = format!("{:?} has no field {name:?}", m.id);
                self.error(
                    code::UNKNOWN_FIELD,
                    at,
                    message,
                    Some(format!("use one of: {valid}")),
                );
                return None;
            }
            Segment::System(column, ..) => return self.ident(column),
            Segment::Field(f) => f,
        };
        if f.secret && matches!(reader, Reader::Roles(_)) {
            let message = format!("{name:?} is secret and cannot be sorted on");
            self.error(code::NOT_READABLE, at, message, None);
            return None;
        }
        if matches!(
            f.kind,
            FieldKind::RefMany { .. }
                | FieldKind::Children { .. }
                | FieldKind::Json
                | FieldKind::File { .. }
        ) {
            let fix = "sort on a text, number, date, enum, bool or reference field".to_owned();
            self.error(
                code::NOT_SORTABLE,
                at,
                format!("{name:?} has no order"),
                Some(fix),
            );
            return None;
        }
        let column = f.column().cloned();
        if column.is_none() {
            let fix = "store the compute (store: true) to sort on it".to_owned();
            self.error(
                code::NOT_STORED,
                at,
                format!("{name:?} is computed on read and not stored"),
                Some(fix),
            );
        }
        column
    }
}
