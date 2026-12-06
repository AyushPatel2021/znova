//! Sort orders: the caller's terms, else the model's default, always ending in `id` so pages are stable.

use zn_sql::Ident;
use zn_sql::query::{Col, Dir, OrderBy};

use super::filter::hidden;
use super::filter::{Segment, caller_field_names, caller_names, field_names, segment};
use super::{CompileError, Compiler, Reader, Scope};
use crate::check::code;
use crate::manifest::{FieldKind, OrderTerm};
use crate::registry::{Model, ModelRef, Operation};

impl Compiler<'_> {
    /// Sort for a caller: `terms` (or the model's default order when empty) on the scope's model at
    /// [`super::ROOT_ALIAS`], each field readable by the scope's roles. Nulls sort last in both
    /// directions, and the order always ends in `id`. A `ref` term of the default order is left out
    /// for a caller who cannot read every record it points at; asked for explicitly, it is refused.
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
        // The model's default order never fails a caller: a term it may not sort on is left out
        // (`zn check` refuses references there, ZN-E175, so this only guards older manifests).
        let default = terms.is_empty();
        let terms = if default { &m.order } else { terms };
        let mut out = Vec::with_capacity(terms.len() + 1);
        for (k, term) in terms.iter().enumerate() {
            let at = format!("/{k}/field");
            let name = term.field.as_str();
            if name.contains('.') {
                self.error(code::SORT_PATH, at, format!("cannot sort on the related path {name:?}"), Some("sort on a field of this model; store the related value with a compute to sort on it".to_owned()));
                continue;
            }
            let Some(column) = self.sort_column(m, name, &at, reader, default) else {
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

    /// The column to sort on for field `name`, or `None` with an error at `at` (none for a reference
    /// of the `default` order the caller may not sort on: that term is left out).
    fn sort_column(
        &mut self,
        m: &Model,
        name: &str,
        at: &str,
        reader: Reader<'_>,
        default: bool,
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
                self.unknown_sort_field(m, name, at, reader);
                return None;
            }
            Segment::System(column, ..) => return self.ident(column),
            Segment::Field(f) => f,
        };
        // A secret field, or a ref_many/children field into a model the caller cannot read, looks
        // missing, exactly as in a filter (a reference into an unreadable model is refused below).
        if let Reader::Roles(roles) = reader
            && !caller_names(self.reg, f, roles, true)
        {
            self.unknown_sort_field(m, name, at, reader);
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
        if let (Reader::Roles(roles), FieldKind::Ref { .. }, Some(column)) =
            (reader, &f.kind, f.column())
            && !self.sees_every_target(f, column, roles)
        {
            if default {
                return None;
            }
            let message = format!(
                "{name:?} may point at records you cannot read, and sorting on it would reveal their order"
            );
            let fix = "filter on it instead, or sort on another field".to_owned();
            self.error(code::NOT_READABLE, at, message, Some(fix));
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

impl Compiler<'_> {
    /// `ZN-F201` for sorting on `name` of `m`, worded like the filter's, with the reader's list.
    fn unknown_sort_field(&mut self, m: &Model, name: &str, at: &str, reader: Reader<'_>) {
        let valid = match reader {
            Reader::Roles(roles) => caller_field_names(self.reg, m, roles),
            Reader::Declared(_) => field_names(m),
        };
        self.error(
            code::UNKNOWN_FIELD,
            at,
            format!("{:?} has no field {name:?}", m.id),
            Some(format!("use one of: {valid}")),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::{Access, Ctx, Date};
    use crate::manifest::Manifest;
    use crate::physical::Catalog;
    use crate::registry::Registry;

    fn registry() -> Registry {
        let manifests: Vec<Manifest> = [
            include_str!("../../tests/fixtures/contacts.json"),
            include_str!("../../tests/fixtures/sales.json"),
        ]
        .into_iter()
        .filter_map(|src| serde_json::from_str(src).ok())
        .collect();
        Registry::load(&manifests, &Catalog::default()).unwrap_or_default()
    }

    #[test]
    fn a_default_order_term_the_caller_may_not_sort_on_is_left_out() {
        // A state `zn check` refuses (ZN-E175), so only an older manifest could hold it.
        let mut reg = registry();
        let Some(order) = reg.model("sales:order").map(Model::handle) else {
            panic!("fixtures");
        };
        if let Some(m) = reg.model_mut(order) {
            m.order = ["customer", "currency"]
                .into_iter()
                .map(|f| OrderTerm {
                    field: f.to_owned(),
                    desc: true,
                })
                .collect();
        }
        let ctx = Ctx {
            user: Some(7),
            company: 3,
            companies: vec![3, 4],
            tenant: 1,
            today: Date::UNIX_EPOCH,
            utc_offset_minutes: 0,
            inline_companies: crate::compile::INLINE_COMPANIES,
        };
        let roles = reg.role_set(["sales:user"]);
        let mut c = Compiler::new(&reg, &ctx);
        let Ok(Access::Allow(scope)) = c.scope(order, &roles, Operation::Read, None) else {
            panic!("the salesperson reads orders");
        };
        let columns = |o: Vec<OrderBy>| -> Vec<(String, bool)> {
            o.iter()
                .map(|t| (t.col.column.as_str().to_owned(), t.dir == Dir::Desc))
                .collect()
        };
        assert_eq!(
            c.order(&scope, &[]).map(columns).map_err(|e| e.len()),
            Ok(vec![
                ("currency".to_owned(), true),
                ("id".to_owned(), false)
            ])
        );
    }

    #[test]
    fn a_target_rule_that_does_not_compile_fails_closed() {
        // `own_company` broken so that it still reduces to TRUE, but with an error.
        let mut reg = registry();
        let (Some(contact), Some(order)) = (
            reg.model("contacts:contact").map(Model::handle),
            reg.model("sales:order").map(Model::handle),
        ) else {
            panic!("fixtures");
        };
        let broken: crate::filter::Filter =
            serde_json::from_value(serde_json::json!({"or": [["nope", "=", 1], {"and": []}]}))
                .unwrap_or_else(|e| panic!("{e}"));
        if let Some(m) = reg.model_mut(contact) {
            for rule in m.rules_mut().iter_mut().filter(|r| r.name == "own_company") {
                rule.filter = broken.clone();
            }
        }
        let ctx = Ctx {
            user: Some(7),
            company: 3,
            companies: vec![3, 4],
            tenant: 1,
            today: Date::UNIX_EPOCH,
            utc_offset_minutes: 0,
            inline_companies: crate::compile::INLINE_COMPANIES,
        };
        let roles = reg.role_set(["sales:manager"]);
        let mut c = Compiler::new(&reg, &ctx);
        let Ok(Access::Allow(scope)) = c.scope(order, &roles, Operation::Read, None) else {
            panic!("the manager reads orders");
        };
        let Some(customer) = reg.get(order).and_then(|m| m.field("customer")) else {
            panic!("customer");
        };
        assert!(!c.sees_every_target_of(&scope, customer));
        assert!(c.errors.is_empty(), "the probe keeps its errors to itself");
    }
}
