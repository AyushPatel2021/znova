//! The field pass: every declared field is checked, then added (new column or link table) or
//! compared with its installed form (`diff.rs`). Vanished fields are handled in `retire.rs`.

use zn_engine::manifest::{Field, FieldKind, OnDelete};
use zn_engine::physical::{FieldKey, LINK_SOURCE, LINK_TARGET};
use zn_sql::Ident;
use zn_sql::ddl::{self, Column, ColumnType, CommentOn, DdlOp, DefaultExpr, TableColumn};

use crate::code;
use crate::column::{Storage, decimal_range, default_literal, storage};
use crate::plan::{CatalogChange, Stage};
use crate::planner::Planner;

/// A finding was pushed; the caller stops working on this field.
pub(crate) struct Reported;

/// Where a field's DDL goes and how findings point at it.
pub(crate) struct Site<'s> {
    pub key: &'s FieldKey,
    pub pointer: &'s str,
    pub table: &'s Ident,
    /// `crm:lead.name`.
    pub subject: String,
}

impl Site<'_> {
    pub fn module(&self) -> &str {
        &self.key.declared_by
    }
}

impl Planner<'_> {
    pub(crate) fn fields(&mut self) {
        let fields: Vec<_> = self
            .new
            .fields
            .iter()
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect();
        for (key, entry) in fields {
            let (Some(table), Some(model)) = (
                self.tables.get(&key.model).cloned(),
                self.new.models.get(&key.model),
            ) else {
                continue;
            };
            let site = Site {
                key: &key,
                pointer: &entry.pointer,
                table: &table,
                subject: format!("{}.{}", model.model.id, entry.field.name),
            };
            if self.checked(&site, entry.field) {
                match self.old.fields.get(&key).cloned() {
                    Some(old) => self.diff(&site, old.field, entry.field),
                    None => self.add_field(&site, entry.field),
                }
            }
        }
        self.retire_fields();
    }

    /// Rules every declared field must pass, new or installed; `false` stops work on the field.
    fn checked(&mut self, site: &Site<'_>, field: &Field) -> bool {
        if !self.no_separator(
            &field.name,
            site.module(),
            &format!("{}/name", site.pointer),
        ) {
            return false;
        }
        if self.retired.fields.contains(site.key) {
            self.findings.push(code::error(
                code::RETIRED_REUSED,
                site.module(),
                &format!("{}/stable_id", site.pointer),
                format!(
                    "field {} uses retired stable id {}",
                    field.name, site.key.stable_id
                ),
                Some("take a new id from schema.lock.json; retired ids are never reused".into()),
            ));
            return false;
        }
        if let Err(message) = decimal_range(&field.kind) {
            let pointer = format!("{}/type", site.pointer);
            self.findings.push(code::error(
                code::DECIMAL_RANGE,
                site.module(),
                &pointer,
                message,
                None,
            ));
            return false;
        }
        self.set_null_rule(site, field);
        // Every reference must point at a model that is still declared: a retired target or a renamed
        // one the field was not updated for is refused here, also when the field itself is unchanged.
        match &field.kind {
            FieldKind::Ref { target, .. } | FieldKind::RefMany { target } => {
                self.target_table(site, target).is_some()
            }
            _ => true,
        }
    }

    fn add_field(&mut self, site: &Site<'_>, field: &Field) {
        let ty = match storage(field) {
            Storage::None => return,
            Storage::Link { target } => return self.add_link(site, field, target),
            Storage::Column(_) if self.file_handle(field) => ColumnType::Jsonb,
            Storage::Column(ty) => ty,
        };
        let resolved = self.stored_column(site.key, field);
        let Some(col) = self.ident(resolved, site.module(), site.pointer, "column") else {
            return;
        };
        if !self.take_column(
            site.table,
            &col,
            format!("field {}", site.subject),
            site.module(),
            site.pointer,
        ) {
            return;
        }
        let Ok(default) = self.default(site, field) else {
            return;
        };
        if field.required && default.is_none() && !self.new_tables.contains(site.table) {
            self.findings.push(code::error(
                code::REQUIRED_NEEDS_DEFAULT,
                site.module(),
                site.pointer,
                format!(
                    "{}required field {} is added to a table that may hold rows",
                    self.on_return(site.module()),
                    site.subject
                ),
                Some("give it a default, or add it optional and make it required after a backfill migration".into()),
            ));
            return;
        }
        self.columns.insert(site.key.clone(), col.clone());
        self.changes.push(CatalogChange::AddColumn {
            field: site.key.clone(),
            column: col.clone(),
        });
        let column = Column {
            name: col.clone(),
            ty,
            not_null: field.required,
            default: default.map(DefaultExpr::Value),
        };
        let check = self.check_for(site, &field.kind, &col);
        let owner = site.key.declared_by == site.key.model.module;
        if let Some(create) = self.pending.get_mut(&site.key.model).filter(|_| owner) {
            create.columns.push(TableColumn::Plain(column));
            create.checks.extend(check);
        } else {
            let op = DdlOp::AddColumn {
                table: site.table.clone(),
                column,
            };
            self.step(Stage::AddColumn, site.table, op, &site.subject, "new field");
            if let Some(check) = check {
                self.add_check(site, check, false, "new field");
            }
        }
        if let FieldKind::Ref { target, on_delete } = &field.kind {
            self.add_foreign_key(site, &col, target, *on_delete, false, "new reference");
        }
        if matches!(field.kind, FieldKind::File { .. }) && !self.older_files {
            self.add_file_reference(site, &col, "new file field");
        }
        if self.indexed(field) {
            self.add_index(site, &col, "new field");
        }
        let on = CommentOn::Column {
            table: site.table.clone(),
            column: col,
        };
        self.comment(
            on,
            site.table,
            &field.help,
            site.module(),
            site.pointer,
            &site.subject,
        );
    }

    fn add_link(&mut self, site: &Site<'_>, field: &Field, target: &str) {
        let (module, pointer) = (site.module(), site.pointer);
        let resolved = self.catalog.link_table(site.key, site.table, &field.name);
        let Some(link) = self.ident(resolved, module, pointer, "link table") else {
            return;
        };
        let (Some(source), Some(target_col), Some(primary_key), Some(target_table)) = (
            self.ident(Ident::new(LINK_SOURCE), module, pointer, "link column"),
            self.ident(Ident::new(LINK_TARGET), module, pointer, "link column"),
            self.link_key(&link, module, pointer),
            self.target_table(site, target),
        ) else {
            return;
        };
        let what = format!("field {}", site.subject);
        if !self.take_relation(&link, what.clone(), module, pointer)
            || !self.take_relation(
                &primary_key,
                format!("the primary key of {what}"),
                module,
                pointer,
            )
        {
            return;
        }
        self.new_tables.insert(link.clone());
        self.columns.insert(site.key.clone(), link.clone());
        self.changes.push(CatalogChange::AddColumn {
            field: site.key.clone(),
            column: link.clone(),
        });
        let create = DdlOp::CreateLinkTable {
            table: link.clone(),
            source: source.clone(),
            target: target_col.clone(),
            primary_key,
            app_role: self.app_role.clone(),
        };
        self.step(
            Stage::CreateTable,
            &link,
            create,
            &site.subject,
            "new link table",
        );
        let link_site = Site {
            key: site.key,
            pointer,
            table: &link,
            subject: site.subject.clone(),
        };
        for (col, refs) in [(&source, site.table.clone()), (&target_col, target_table)] {
            let Some(fk) = self.foreign_key(&link_site, col, refs, ddl::OnDelete::Cascade, false)
            else {
                return;
            };
            self.push_foreign_key(&link_site, fk, "link table");
        }
        self.add_index(&link_site, &target_col, "lookups by target");
        let on = CommentOn::Table(link.clone());
        self.comment(on, &link, &field.help, module, pointer, &site.subject);
    }

    /// The default as a literal (`Ok(None)` when there is none), or `Err` after an `M005` finding.
    pub(crate) fn default(
        &mut self,
        site: &Site<'_>,
        field: &Field,
    ) -> Result<Option<ddl::Literal>, Reported> {
        default_literal(field).map_err(|message| {
            let pointer = format!("{}/default", site.pointer);
            self.findings.push(code::error(
                code::BAD_VALUE,
                site.module(),
                &pointer,
                message,
                None,
            ));
            Reported
        })
    }

    /// `M024` when a required reference would be cleared on delete.
    fn set_null_rule(&mut self, site: &Site<'_>, field: &Field) {
        if field.required
            && matches!(
                field.kind,
                FieldKind::Ref {
                    on_delete: OnDelete::SetNull,
                    ..
                }
            )
        {
            self.findings.push(code::error(
                code::SET_NULL_REQUIRED,
                site.module(),
                &format!("{}/type/on_delete", site.pointer),
                format!(
                    "required reference {} cannot be set to null when its target is deleted",
                    site.subject
                ),
                Some("use on_delete restrict or cascade, or make the field optional".into()),
            ));
        }
    }
}

/// The physical type a column field would get, for comparing old and new.
pub(crate) fn column_type(field: &Field) -> Option<ColumnType> {
    match storage(field) {
        Storage::Column(ty) => Some(ty),
        Storage::None | Storage::Link { .. } => None,
    }
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

impl Planner<'_> {
    /// Whether the planner keeps an index on the field's column: asked for, or a reference (a
    /// `ref` to its target, a `file` field to its `zn_file` row; the collector finds a file's
    /// holders through it). A handle (`older_files`) had none of its own.
    pub(crate) fn indexed(&self, field: &Field) -> bool {
        field.index
            || matches!(field.kind, FieldKind::Ref { .. })
            || matches!(field.kind, FieldKind::File { .. }) && !self.older_files
    }

    /// Whether `field` is planned as the `jsonb` handle of a framework from before file references.
    pub(crate) fn file_handle(&self, field: &Field) -> bool {
        self.older_files && matches!(field.kind, FieldKind::File { .. })
    }

    /// The column of a stored field: recorded, or derived for a new one (a handle by its name).
    pub(crate) fn stored_column(
        &self,
        key: &FieldKey,
        field: &Field,
    ) -> Result<Ident, zn_sql::IdentError> {
        if self.file_handle(field) {
            self.catalog.column(key, &field.name)
        } else {
            self.catalog.field_column(key, field)
        }
    }
}
