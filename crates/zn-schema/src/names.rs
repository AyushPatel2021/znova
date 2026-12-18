//! Physical names: validity (`M001`), and who holds each one (`M006`, `M007`; `M161` for the reserved
//! `zn_` and `pg_` spaces). Tables, link tables, indexes, primary keys and sequences share one Postgres
//! namespace, so every planned name of those kinds is claimed here; columns are claimed per table.

use zn_engine::physical::{ObjectKind, SYSTEM_COLUMNS, object_name, reserved_relation};
use zn_sql::ddl::SqlText;
use zn_sql::{Ident, IdentError};

use crate::code;
use crate::planner::Planner;

/// Subject of a link table's primary key name (`physical::ObjectKind::PrimaryKey`).
pub(crate) const LINK_KEY: &str = "link";
/// Subject of a model table's primary key and identity sequence names.
const ID: &str = "id";

impl Planner<'_> {
    pub fn text(&mut self, text: &str, module: &str, pointer: &str) -> Option<SqlText> {
        let checked = SqlText::new(text);
        if checked.is_none() {
            self.findings.push(code::error(
                code::BAD_VALUE,
                module,
                pointer,
                "text contains the NUL character, which Postgres cannot store".into(),
                Some("remove the NUL character".into()),
            ));
        }
        checked
    }

    /// The identifier, or `None` after an `M001` finding naming `what`.
    pub fn ident(
        &mut self,
        name: Result<Ident, IdentError>,
        module: &str,
        pointer: &str,
        what: &str,
    ) -> Option<Ident> {
        match name {
            Ok(ident) => Some(ident),
            Err(e) => {
                self.invalid_name(format!("{what}: {e}"), module, pointer);
                None
            }
        }
    }

    pub fn invalid_name(&mut self, message: String, module: &str, pointer: &str) {
        self.findings.push(code::error(
            code::INVALID_NAME,
            module,
            pointer,
            message,
            Some("use snake_case of a-z, 0-9 and single _".into()),
        ));
    }

    /// `false` after an `M001` finding when `name` contains `__`, the separator of physical names.
    pub fn no_separator(&mut self, name: &str, module: &str, pointer: &str) -> bool {
        if name.contains("__") {
            let message = format!("{name} contains __, which only physical names may use");
            self.invalid_name(message, module, pointer);
            return false;
        }
        true
    }

    /// The primary key and identity sequence names of a model table.
    pub fn table_objects(
        &mut self,
        table: &Ident,
        module: &str,
        pointer: &str,
    ) -> Option<(Ident, Ident)> {
        let pk = self.ident(
            object_name(table, ID, ObjectKind::PrimaryKey),
            module,
            pointer,
            "primary key",
        )?;
        let seq = self.ident(
            object_name(table, ID, ObjectKind::Sequence),
            module,
            pointer,
            "sequence",
        )?;
        Some((pk, seq))
    }

    pub fn link_key(&mut self, link: &Ident, module: &str, pointer: &str) -> Option<Ident> {
        self.ident(
            object_name(link, LINK_KEY, ObjectKind::PrimaryKey),
            module,
            pointer,
            "primary key",
        )
    }

    /// Records a name the installed state already uses, without checking it.
    pub fn reserve_relation(&mut self, name: Ident, what: String) {
        self.relations.insert(name, what);
    }

    /// Claims a table, index, primary key or sequence name; `false` after an `M007` finding when
    /// another object holds it, or an `M161` finding when it starts with a reserved prefix (`zn_`, `pg_`).
    pub fn take_relation(
        &mut self,
        name: &Ident,
        what: String,
        module: &str,
        pointer: &str,
    ) -> bool {
        // Defence in depth behind `zn check` (`ZN-E340`): every new module relation is claimed here.
        if let Some(prefix) = reserved_relation(name.as_str()) {
            self.findings.push(code::error(
                code::RESERVED_RELATION,
                module,
                pointer,
                format!(
                    "{what} would be named {name}, in the reserved relation space {prefix}* (zn_: \
                     the framework's own tables; pg_: Postgres' catalog, found first by an \
                     unqualified name)"
                ),
                Some(
                    "rename the module; zn, pg and names starting with zn_ or pg_ are reserved"
                        .into(),
                ),
            ));
            return false;
        }
        if let Some(holder) = self.relations.get(name) {
            self.findings.push(code::error(
                code::NAME_TAKEN,
                module,
                pointer,
                format!("{what} would be named {name}, already used by {holder}"),
                Some("choose another name".into()),
            ));
            return false;
        }
        self.relations.insert(name.clone(), what);
        true
    }

    /// Claims a model table with its primary key and sequence, and reserves its system columns.
    /// Returns the primary key and sequence names.
    pub fn take_model_table(
        &mut self,
        table: &Ident,
        what: &str,
        module: &str,
        pointer: &str,
    ) -> Option<(Ident, Ident)> {
        let (pk, seq) = self.table_objects(table, module, pointer)?;
        let all = self.take_relation(table, what.to_owned(), module, pointer)
            && self.take_relation(&pk, format!("the primary key of {what}"), module, pointer)
            && self.take_relation(&seq, format!("the id sequence of {what}"), module, pointer);
        self.reserve_system_columns(table);
        all.then_some((pk, seq))
    }

    pub fn reserve_system_columns(&mut self, table: &Ident) {
        let columns = self.taken_columns.entry(table.clone()).or_default();
        for name in SYSTEM_COLUMNS {
            if let Ok(col) = Ident::new(name) {
                columns.insert(col, "a system column".into());
            }
        }
    }

    /// Claims a column of `table`; `false` after an `M006` or `M007` finding when it is held.
    pub fn take_column(
        &mut self,
        table: &Ident,
        column: &Ident,
        what: String,
        module: &str,
        pointer: &str,
    ) -> bool {
        let held = self.taken_columns.entry(table.clone()).or_default();
        if let Some(holder) = held.get(column) {
            let (code, fix) = if SYSTEM_COLUMNS.contains(&column.as_str()) {
                let reserved = SYSTEM_COLUMNS.join(", ");
                (
                    code::SYSTEM_COLUMN,
                    format!("rename the field; {reserved} are reserved"),
                )
            } else {
                (code::NAME_TAKEN, "choose another name".to_owned())
            };
            let message =
                format!("{what} would use column {column} of {table}, already used by {holder}");
            self.findings
                .push(code::error(code, module, pointer, message, Some(fix)));
            return false;
        }
        held.insert(column.clone(), what);
        true
    }

    /// Records an installed column of `table`.
    pub fn reserve_column(&mut self, table: &Ident, column: Ident, what: String) {
        self.taken_columns
            .entry(table.clone())
            .or_default()
            .insert(column, what);
    }
}
