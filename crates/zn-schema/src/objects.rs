//! The database objects one column brings: its check, its foreign key and its index, each named by
//! `physical::object_name` and added in its lock-safe form.

use zn_engine::manifest::{FieldKind, OnDelete};
use zn_engine::physical::{ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{self, Check, DdlOp, ForeignKey, Index, NamedCheck, TENANT_COLUMN};

use crate::code;
use crate::field::Site;
use crate::plan::Stage;
use crate::planner::Planner;

impl Planner<'_> {
    /// The column check a kind needs (string max, enum keys), named by `physical::object_name`.
    pub(crate) fn check_for(
        &mut self,
        site: &Site<'_>,
        kind: &FieldKind,
        col: &Ident,
    ) -> Option<NamedCheck> {
        let check = match kind {
            FieldKind::String { max: Some(max) } => Check::MaxChars {
                column: col.clone(),
                max: *max,
            },
            FieldKind::Enum { values } => {
                let mut keys = Vec::with_capacity(values.len());
                for value in values {
                    keys.push(self.text(&value.key, site.module(), site.pointer)?);
                }
                Check::OneOf {
                    column: col.clone(),
                    values: keys,
                }
            }
            _ => return None,
        };
        let name = self.ident(
            object_name(site.table, col.as_str(), ObjectKind::Check),
            site.module(),
            site.pointer,
            "check",
        )?;
        Some(NamedCheck { name, check })
    }

    /// `ADD CONSTRAINT ... NOT VALID`, then `VALIDATE` in its own step.
    pub(crate) fn add_check(
        &mut self,
        site: &Site<'_>,
        check: NamedCheck,
        replace: bool,
        reason: &str,
    ) {
        let validate = DdlOp::ValidateConstraint {
            table: site.table.clone(),
            name: check.name.clone(),
        };
        let op = DdlOp::AddCheck {
            table: site.table.clone(),
            check,
            replace,
        };
        self.step(Stage::Check, site.table, op, &site.subject, reason);
        self.step(Stage::Validate, site.table, validate, &site.subject, reason);
    }

    pub(crate) fn add_foreign_key(
        &mut self,
        site: &Site<'_>,
        col: &Ident,
        target: &str,
        on_delete: OnDelete,
        replace: bool,
        reason: &str,
    ) {
        let Some(refs) = self.target_table(site, target) else {
            return;
        };
        let on_delete = match on_delete {
            OnDelete::Restrict => ddl::OnDelete::Restrict,
            OnDelete::Cascade => ddl::OnDelete::Cascade,
            OnDelete::SetNull => ddl::OnDelete::SetNull(vec![col.clone()]),
        };
        if let Some(fk) = self.foreign_key(site, col, refs, on_delete, replace) {
            self.push_foreign_key(site, fk, reason);
        }
    }

    /// `(tenant_id, col)` referencing `(tenant_id, id)` of `refs`.
    pub(crate) fn foreign_key(
        &mut self,
        site: &Site<'_>,
        col: &Ident,
        refs: Ident,
        on_delete: ddl::OnDelete,
        replace: bool,
    ) -> Option<ForeignKey> {
        let name = self.ident(
            object_name(site.table, col.as_str(), ObjectKind::ForeignKey),
            site.module(),
            site.pointer,
            "foreign key",
        )?;
        let tenant = self.ident(
            Ident::new(TENANT_COLUMN),
            site.module(),
            site.pointer,
            "tenant column",
        )?;
        let id = self.ident(Ident::new("id"), site.module(), site.pointer, "id column")?;
        Some(ForeignKey {
            table: site.table.clone(),
            name,
            columns: vec![tenant.clone(), col.clone()],
            ref_table: refs,
            ref_columns: vec![tenant, id],
            on_delete,
            replace,
        })
    }

    pub(crate) fn push_foreign_key(&mut self, site: &Site<'_>, fk: ForeignKey, reason: &str) {
        let validate = DdlOp::ValidateConstraint {
            table: fk.table.clone(),
            name: fk.name.clone(),
        };
        self.step(
            Stage::ForeignKey,
            site.table,
            DdlOp::AddForeignKey(fk),
            &site.subject,
            reason,
        );
        self.step(Stage::Validate, site.table, validate, &site.subject, reason);
    }

    /// `(tenant_id, col)`, named by `physical::object_name`.
    pub(crate) fn add_index(&mut self, site: &Site<'_>, col: &Ident, reason: &str) {
        let Some(name) = self.ident(
            object_name(site.table, col.as_str(), ObjectKind::Index),
            site.module(),
            site.pointer,
            "index",
        ) else {
            return;
        };
        let Some(tenant) = self.ident(
            Ident::new(TENANT_COLUMN),
            site.module(),
            site.pointer,
            "tenant column",
        ) else {
            return;
        };
        let what = format!("the index of {}", site.subject);
        if !self.take_relation(&name, what, site.module(), site.pointer) {
            return;
        }
        let op = DdlOp::CreateIndex(Index {
            name,
            table: site.table.clone(),
            columns: vec![tenant, col.clone()],
            unique: false,
            desc_nulls_last: Vec::new(),
        });
        self.step(Stage::Index, site.table, op, &site.subject, reason);
    }

    /// The table of the model `target` names, or `None` after an `M003` finding.
    pub(crate) fn target_table(&mut self, site: &Site<'_>, target: &str) -> Option<Ident> {
        let table = self
            .new
            .model_key(target)
            .and_then(|key| self.tables.get(key))
            .cloned();
        if table.is_none() {
            self.findings.push(code::error(
                code::UNKNOWN_TARGET,
                site.module(),
                &format!("{}/type/target", site.pointer),
                format!(
                    "{} refers to {target}, which is not installed",
                    site.subject
                ),
                Some("refer to a model of this module or of a module listed in depends".into()),
            ));
        }
        table
    }

    // ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

    /// `(tenant_id, col)` referencing `zn_file (tenant_id, id)` `ON DELETE RESTRICT`: a record never
    /// names a missing file, and the collector can never delete a file a record holds.
    pub(crate) fn add_file_reference(&mut self, site: &Site<'_>, col: &Ident, reason: &str) {
        let Some(files) = self.ident(
            Ident::new(zn_sql::files::FILE_TABLE),
            site.module(),
            site.pointer,
            "file table",
        ) else {
            return;
        };
        if let Some(fk) = self.foreign_key(site, col, files, ddl::OnDelete::Restrict, false) {
            self.push_foreign_key(site, fk, reason);
        }
    }
}
