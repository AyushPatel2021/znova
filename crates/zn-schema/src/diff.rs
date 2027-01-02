//! Changes to a field that is installed and still declared: only lock-safe expand steps, or a finding
//! that says which migration the change needs instead.

use std::collections::BTreeSet;
use std::mem::discriminant;

use zn_engine::manifest::{Assign, Field, FieldKind, Sequence};
use zn_engine::physical::{
    FieldKey, ModelKey, ObjectKind, file_column, is_file_reference, object_name,
};
use zn_sql::Ident;
use zn_sql::ddl::{Column, ColumnType, CommentOn, DdlOp, DefaultExpr};

use crate::code;
use crate::column::{Storage, default_literal, storage};
use crate::field::{Site, column_type};
use crate::inventory::Inventory;
use crate::plan::{CatalogChange, Stage};
use crate::planner::Planner;

impl Planner<'_> {
    pub(crate) fn diff(&mut self, site: &Site<'_>, old: &Field, new: &Field) {
        if old.name != new.name {
            self.changes.push(CatalogChange::RenameField {
                field: site.key.clone(),
                from: old.name.clone(),
                to: new.name.clone(),
            });
        }
        self.sequence_changed(site, old, new);
        let (was, now) = (storage(old), storage(new));
        let same_target = match (&was, &now) {
            (Storage::Link { target: a }, Storage::Link { target: b }) => self.same_model(a, b),
            _ => true,
        };
        let same_ref = match (&old.kind, &new.kind) {
            (FieldKind::Ref { target: a, .. }, FieldKind::Ref { target: b, .. }) => {
                self.same_model(a, b)
            }
            _ => true,
        };
        if discriminant(&old.kind) != discriminant(&new.kind)
            || discriminant(&was) != discriminant(&now)
            || column_type(old) != column_type(new)
            || !same_target
            || !same_ref
        {
            self.findings.push(code::error(
                code::KIND_CHANGED,
                site.module(),
                &format!("{}/type", site.pointer),
                format!(
                    "{} changes its kind or storage; columns never change type in place",
                    site.subject
                ),
                Some(
                    "add a new field, copy the values in a migration, then retire this one".into(),
                ),
            ));
            return;
        }
        match now {
            Storage::None => {}
            Storage::Link { .. } => {
                if old.help != new.help
                    && let Some(link) = self.columns.get(site.key).cloned()
                {
                    self.comment(
                        CommentOn::Table(link.clone()),
                        &link,
                        &new.help,
                        site.module(),
                        site.pointer,
                        &site.subject,
                    );
                }
            }
            Storage::Column(_) => match self.columns.get(site.key).cloned() {
                Some(handle)
                    if matches!(new.kind, FieldKind::File { .. })
                        && !is_file_reference(&handle)
                        && !self.older_files =>
                {
                    self.move_file_handle(site, old, new, &handle);
                }
                Some(col) => self.diff_column(site, old, new, &col),
                None => {}
            },
        }
    }

    fn diff_column(&mut self, site: &Site<'_>, old: &Field, new: &Field, col: &Ident) {
        self.kind_options(site, old, new, col);
        self.required_and_default(site, old, new, col);
        match (self.indexed(old), self.indexed(new)) {
            (false, true) => self.add_index(site, col, "index turned on"),
            (true, false) => {
                let resolved = object_name(site.table, col.as_str(), ObjectKind::Index);
                if let Some(name) = self.ident(resolved, site.module(), site.pointer, "index") {
                    let op = DdlOp::DropIndex { name };
                    self.step(
                        Stage::DropIndex,
                        site.table,
                        op,
                        &site.subject,
                        "index turned off",
                    );
                }
            }
            _ => {}
        }
        if old.help != new.help {
            let on = CommentOn::Column {
                table: site.table.clone(),
                column: col.clone(),
            };
            self.comment(
                on,
                site.table,
                &new.help,
                site.module(),
                site.pointer,
                &site.subject,
            );
        }
    }

    /// String max, enum keys and `on_delete`: the options of a kind that live in a constraint.
    fn kind_options(&mut self, site: &Site<'_>, old: &Field, new: &Field, col: &Ident) {
        match (&old.kind, &new.kind) {
            (FieldKind::String { max: was }, FieldKind::String { max: now }) => {
                self.string_max(site, col, *was, *now);
            }
            (FieldKind::Enum { values: was }, FieldKind::Enum { values: now }) => {
                let was: BTreeSet<&str> = was.iter().map(|v| v.key.as_str()).collect();
                let now_keys: BTreeSet<&str> = now.iter().map(|v| v.key.as_str()).collect();
                let removed: Vec<&str> = was.difference(&now_keys).copied().collect();
                if !removed.is_empty() {
                    self.findings.push(code::error(
                        code::ENUM_KEYS_REMOVED,
                        site.module(),
                        &format!("{}/type/values", site.pointer),
                        format!(
                            "{} removes enum keys {} that rows may hold",
                            site.subject,
                            removed.join(", ")
                        ),
                        Some("keep the keys, or move rows off them in a migration first".into()),
                    ));
                } else if was != now_keys
                    && let Some(check) = self.check_for(site, &new.kind, col)
                {
                    self.add_check(site, check, true, "enum keys added");
                }
            }
            // The target from the new manifest: the installed id is stale after a model rename.
            (
                FieldKind::Ref { on_delete: was, .. },
                FieldKind::Ref {
                    on_delete: now,
                    target,
                },
            ) if was != now => {
                self.add_foreign_key(site, col, target, *now, true, "on_delete changed");
            }
            _ => {}
        }
    }

    fn required_and_default(&mut self, site: &Site<'_>, old: &Field, new: &Field, col: &Ident) {
        if !old.required && new.required {
            self.findings.push(code::error(
                code::REQUIRED_NEEDS_DEFAULT,
                site.module(),
                &format!("{}/required", site.pointer),
                format!(
                    "{}{} becomes required while rows may hold no value",
                    self.on_return(site.module()),
                    site.subject
                ),
                Some(
                    "backfill it in a migration, then make it required in the next release".into(),
                ),
            ));
        } else if self.is_loose(site.key) {
            if new.required {
                self.still_loose(site.module(), site.pointer, &site.subject);
            }
        } else if old.required && !new.required {
            let op = DdlOp::DropNotNull {
                table: site.table.clone(),
                column: col.clone(),
            };
            self.step(
                Stage::AlterColumn,
                site.table,
                op,
                &site.subject,
                "no longer required",
            );
        }
        let Ok(now) = self.default(site, new) else {
            return;
        };
        let was = default_literal(old).ok().flatten();
        if was != now {
            // Removing a default waits for the contract phase: the old release still inserts without
            // a value and relies on it. Setting or changing one is safe for both releases.
            let (stage, reason) = if now.is_none() {
                (Stage::DropDefault, "default removed")
            } else {
                (Stage::AlterColumn, "default changed")
            };
            let op = DdlOp::SetDefault {
                table: site.table.clone(),
                column: col.clone(),
                default: now.map(DefaultExpr::Value),
            };
            self.step(stage, site.table, op, &site.subject, reason);
        }
    }

    fn string_max(&mut self, site: &Site<'_>, col: &Ident, was: Option<u32>, now: Option<u32>) {
        match (was, now) {
            (Some(a), Some(b)) if b > a => {
                let kind = FieldKind::String { max: now };
                if let Some(check) = self.check_for(site, &kind, col) {
                    self.add_check(site, check, true, "string max raised");
                }
            }
            (Some(_), None) => {
                if let Some(name) = self.ident(
                    object_name(site.table, col.as_str(), ObjectKind::Check),
                    site.module(),
                    site.pointer,
                    "check",
                ) {
                    let op = DdlOp::DropConstraint {
                        table: site.table.clone(),
                        name,
                    };
                    self.step(
                        Stage::Check,
                        site.table,
                        op,
                        &site.subject,
                        "string max removed",
                    );
                }
            }
            (None | Some(_), Some(_)) if was != now => {
                self.findings.push(code::error(
                    code::STRING_MAX_TIGHTENED,
                    site.module(),
                    &format!("{}/type/max", site.pointer),
                    format!("{} adds or lowers its max while rows may be longer", site.subject),
                    Some("shorten the values in a migration first, then tighten max in the next release".into()),
                ));
            }
            _ => {}
        }
    }

    /// Whether two model ids name the same model, across a rename.
    fn same_model(&self, installed: &str, target: &str) -> bool {
        match (self.old.model_key(installed), self.new.model_key(target)) {
            (Some(a), Some(b)) => a == b,
            _ => installed == target,
        }
    }
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

impl Planner<'_> {
    /// An installed `file` field still stored in its `jsonb` handle (named after the field, from
    /// before file fields were references) moves to a reference: the handle is retired in place
    /// (soft drop: it stays, never read again; `NOT NULL` dropped when the field is required, so
    /// new rows need no value in it) and the reference is added under [`file_column`], recorded
    /// for the field's key, with its foreign key, index and comment. The only storage change the
    /// planner makes (`ZN-M021` compares declared kinds, and the field is a `file` field before
    /// and after). Nothing is rewritten: the handle has never held a value (every write to a file
    /// field was refused), so it has nothing to copy or archive. A required reference is added
    /// `NOT NULL` without a default: a table with a required file field holds no row, since no
    /// write could ever set the handle; unless its module waited meanwhile, then the reference is
    /// added loose ([`crate::Loose`]). An optional field made required in the same release is
    /// refused with `ZN-M020`, as for any column: its rows may hold no file.
    pub(crate) fn move_file_handle(
        &mut self,
        site: &Site<'_>,
        old: &Field,
        new: &Field,
        handle: &Ident,
    ) {
        let (module, pointer) = (site.module(), site.pointer);
        if !old.required && new.required {
            self.findings.push(code::error(
                code::REQUIRED_NEEDS_DEFAULT,
                module,
                &format!("{pointer}/required"),
                format!(
                    "{}{} becomes required while rows may hold no file",
                    self.on_return(module),
                    site.subject
                ),
                Some("set a file on every row in a migration, then make it required in the next release".into()),
            ));
            return;
        }
        let Some(col) = self.ident(file_column(&new.name), module, pointer, "column") else {
            return;
        };
        let what = format!("field {}", site.subject);
        if !self.take_column(site.table, &col, what, module, pointer) {
            return;
        }
        // The handle of a bridge that waited is loose, and records made meanwhile hold no file.
        let loose = self.is_loose(site.key);
        if loose && new.required {
            self.loosen(site.key, site.table, &col);
            self.still_loose(module, pointer, &site.subject);
        }
        if old.required && !loose {
            let op = DdlOp::DropNotNull {
                table: site.table.clone(),
                column: handle.clone(),
            };
            let reason = "file handle retired: new code never writes it";
            self.step(Stage::AlterColumn, site.table, op, &site.subject, reason);
        }
        let column = Column {
            name: col.clone(),
            ty: ColumnType::Bigint,
            not_null: new.required && !loose,
            default: None,
        };
        let op = DdlOp::AddColumn {
            table: site.table.clone(),
            column,
        };
        let reason = "file field becomes a reference";
        self.step(Stage::AddColumn, site.table, op, &site.subject, reason);
        self.columns.insert(site.key.clone(), col.clone());
        self.changes.push(CatalogChange::AddColumn {
            field: site.key.clone(),
            column: col.clone(),
        });
        self.add_file_reference(site, &col, reason);
        self.add_index(site, &col, reason);
        let retired = format!(
            "retired: the empty handle of {}, now {}",
            site.subject,
            col.as_str()
        );
        for (column, help) in [(handle.clone(), retired.as_str()), (col, new.help.as_str())] {
            let on = CommentOn::Column {
                table: site.table.clone(),
                column,
            };
            self.comment(on, site.table, help, module, pointer, &site.subject);
        }
    }
}

// ── gapless numbering | docs/decisions.md 7.17 ──
impl Planner<'_> {
    /// `ZN-H818` when an installed field gains or loses its sequence, or its sequence changes the
    /// series its records draw from: `kind`, `scope`, `reset`, `date` or `assign`, its fields
    /// compared by their stable keys (its format and `start` may change; a module that needs another
    /// series retires the field for a new one).
    fn sequence_changed(&mut self, site: &Site<'_>, old: &Field, new: &Field) {
        let why = match (&old.sequence, &new.sequence) {
            (None, None) => return,
            (Some(_), None) => "removes its sequence",
            (None, Some(_)) => "adds a sequence",
            (Some(a), Some(b)) => {
                // The scope, date and `when` fields by their stable keys: a rename keeps the
                // series, another field under the old name does not.
                let model = &site.key.model;
                if a.kind == b.kind
                    && a.reset == b.reset
                    && series_fields(&self.old, model, a) == series_fields(&self.new, model, b)
                {
                    return;
                }
                "changes the kind, scope, reset, date or assignment of its sequence"
            }
        };
        self.findings.push(code::error(
            code::SEQUENCE_CHANGED,
            site.module(),
            &format!("{}/sequence", site.pointer),
            format!("installed field {} {why}", site.subject),
            Some("retire the field and number a new one; its records keep their numbers".into()),
        ));
    }
}

// ── A series' fields by their stable keys | docs/decisions.md 7.17 part 4 ──

/// A field a sequence names, by its key on the model; a name no field of the model has stays its
/// name (the check's finding), so it equals only the same missing name.
type Named = Result<FieldKey, String>;

/// The fields a series is made of, each by its key: the scope fields in order, the date field and
/// the `when` fields (in key order) with their values.
#[derive(Debug, PartialEq, Eq)]
struct SeriesFields {
    scope: Vec<Named>,
    date: Option<Named>,
    when: Option<Vec<(Named, Vec<String>)>>,
}

/// The [`SeriesFields`] of `seq` on `model` in `inventory`.
fn series_fields(inventory: &Inventory<'_>, model: &ModelKey, seq: &Sequence) -> SeriesFields {
    let key = |name: &str| -> Named {
        inventory
            .fields_of(model)
            .find(|(_, e)| e.field.name == name)
            .map_or_else(|| Err(name.to_owned()), |(k, _)| Ok(k.clone()))
    };
    let when = match &seq.assign {
        Assign::Create => None,
        Assign::When(map) => {
            let mut fields: Vec<(Named, Vec<String>)> = map
                .iter()
                .map(|(name, values)| {
                    let mut values = values.clone();
                    values.sort_unstable();
                    (key(name), values)
                })
                .collect();
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            Some(fields)
        }
    };
    SeriesFields {
        scope: seq.scope.iter().map(|n| key(n)).collect(),
        date: seq.date.as_deref().map(key),
        when,
    }
}
