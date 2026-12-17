//! Checks against the resolved registry: display, default order, search and embed capabilities, unique
//! constraints, money currencies, children inverses, compute dependencies and models nobody can use.
//!
//! Every field name is resolved as seen from the module that wrote it: a module sees fields declared
//! by itself and by the modules it lists in `depends`, never fields a dependent module added.

use std::collections::HashSet;

use super::filters::{check_ctx, finding};
use super::names::list;
use super::{Finding, code};
use crate::compile::{Compiler, Reader};
use crate::manifest::{Constraint, FieldKind};
use crate::registry::{Field, Model, Registry, Storage};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        let mut c = Models {
            reg,
            model,
            findings: &mut *findings,
        };
        c.display();
        c.order();
        c.capabilities();
        c.uniques();
        for field in model.fields() {
            c.field(field);
        }
        if model.grants().is_empty() {
            findings.push(
                Finding::warning(
                    code::NO_ACCESS,
                    &model.origin.module,
                    &model.origin.pointer,
                    format!("no role has access to {:?}, so nobody can use it", model.id),
                )
                .fix("add an access entry granting a role read (and more) on this model"),
            );
        }
    }
}

struct Models<'a, 'f> {
    reg: &'a Registry,
    model: &'a Model,
    findings: &'f mut Vec<Finding>,
}

/// A field name resolved for one module.
enum Look<'a> {
    Found(&'a Field),
    /// Declared by a module the viewer does not depend on.
    Hidden(&'a Field),
    /// Failed to resolve and already reported.
    Broken,
    Missing,
}

fn look<'a>(reg: &Registry, model: &'a Model, name: &str, viewer: &str) -> Look<'a> {
    match model.field(name) {
        Some(f) if reg.sees(viewer, &f.origin.module) => Look::Found(f),
        Some(f) => Look::Hidden(f),
        None if model.is_broken_field(name) => Look::Broken,
        None => Look::Missing,
    }
}

fn hidden_text(f: &Field, viewer: &str) -> (String, String) {
    (
        format!(
            "{:?} is declared by {:?}, which {viewer:?} does not list in depends",
            f.name, f.origin.module
        ),
        format!("add {:?} to /module/depends of {viewer:?}", f.origin.module),
    )
}

fn is_text(kind: &FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::String { .. }
            | FieldKind::Text
            | FieldKind::RichText
            | FieldKind::Email
            | FieldKind::Phone
            | FieldKind::Url
    )
}

impl Models<'_, '_> {
    fn error(&mut self, code: &'static str, at: String, message: String, fix: String) {
        let module = &self.model.origin.module;
        self.findings
            .push(Finding::error(code, module, at, message).fix(fix));
    }

    fn base(&self) -> &str {
        &self.model.origin.pointer
    }

    /// The model's own fields as its owner sees them, filtered, for fix texts.
    fn names(&self, keep: impl Fn(&Field) -> bool) -> String {
        let owner = &self.model.origin.module;
        list(
            self.model
                .fields()
                .iter()
                .filter(|f| self.reg.sees(owner, &f.origin.module) && keep(f))
                .map(|f| f.name.as_str()),
        )
    }

    fn display(&mut self) {
        let Some(name) = &self.model.display else {
            return;
        };
        let at = format!("{}/display", self.base());
        let ok = |f: &Field| {
            !f.secret
                && matches!(f.storage, Storage::Column(_))
                && !matches!(f.kind, FieldKind::Json | FieldKind::File { .. })
        };
        let valid = self.names(ok);
        match look(self.reg, self.model, name, &self.model.origin.module) {
            Look::Found(f) if f.secret => self.error(
                code::SECRET_MISUSE,
                at,
                format!("display field {name:?} is secret"),
                format!("display a field that is not secret: {valid}"),
            ),
            Look::Found(f) if ok(f) => {}
            Look::Broken => {}
            Look::Found(_) => self.error(
                code::DISPLAY,
                at,
                format!("{name:?} cannot display a record"),
                format!("use a stored, readable field: {valid}"),
            ),
            Look::Hidden(f) => {
                let (message, fix) = hidden_text(f, &self.model.origin.module);
                self.error(code::DISPLAY, at, message, fix);
            }
            Look::Missing => self.error(
                code::DISPLAY,
                at,
                format!("{:?} has no field {name:?}", self.model.id),
                format!("use one of: {valid}"),
            ),
        }
    }

    fn order(&mut self) {
        let base = format!("{}/order", self.base());
        for (k, term) in self.model.order.iter().enumerate() {
            let field = self.model.field(&term.field);
            if field.is_some_and(|f| f.secret) {
                self.error(
                    code::SECRET_MISUSE,
                    format!("{base}/{k}/field"),
                    format!("default order uses the secret field {:?}", term.field),
                    "sort on a field that is not secret".to_owned(),
                );
            }
            if field.is_some_and(|f| matches!(f.kind, FieldKind::Ref { .. })) {
                self.error(
                    code::REF_ORDER,
                    format!("{base}/{k}/field"),
                    format!("default order uses the reference {:?}: callers who cannot read every record it points at may not sort on it", term.field),
                    "sort on a text, number, date, enum or bool field of this model".to_owned(),
                );
            }
        }
        let ctx = check_ctx();
        let module = self.model.origin.module.clone();
        let mut compiler = Compiler::new(self.reg, &ctx);
        if let Err(errors) =
            compiler.order_with(self.model.handle(), &[], Reader::Declared(&module))
        {
            for e in errors {
                let mut f = finding(e, &module, &base);
                f.code = code::ORDER;
                self.findings.push(f);
            }
        }
    }

    fn capabilities(&mut self) {
        let base = format!("{}/capabilities", self.base());
        let owner = self.model.origin.module.clone();
        let texts = self.names(|f| is_text(&f.kind) && !f.secret && f.column().is_some());
        for (k, name) in self.model.capabilities.search.iter().enumerate() {
            let at = format!("{base}/search/{k}");
            match look(self.reg, self.model, name, &owner) {
                Look::Found(f) if f.secret => self.error(
                    code::SECRET_MISUSE,
                    at,
                    format!("search would index the secret field {name:?}"),
                    "remove it from search".to_owned(),
                ),
                Look::Found(f) if is_text(&f.kind) && f.column().is_some() => {}
                Look::Broken => {}
                Look::Hidden(f) => {
                    let (message, fix) = hidden_text(f, &owner);
                    self.error(code::SEARCH_FIELD, at, message, fix);
                }
                Look::Found(_) | Look::Missing => self.error(
                    code::SEARCH_FIELD,
                    at,
                    format!("{name:?} is not a stored text field of {:?}", self.model.id),
                    format!("use one of: {texts}"),
                ),
            }
        }
        for (k, path) in self.model.capabilities.embed.iter().enumerate() {
            let at = format!("{base}/embed/{k}");
            match walk(self.reg, self.model, path, &owner) {
                Walk::Field(f) if f.secret => self.error(
                    code::SECRET_MISUSE,
                    at,
                    format!("embedding would send the secret field {path:?} to a model provider"),
                    "remove it from embed".to_owned(),
                ),
                Walk::Field(f) if is_text(&f.kind) => {}
                Walk::Broken => {}
                Walk::Bad(why) => self.error(
                    code::EMBED_PATH,
                    at,
                    format!("{path:?}: {why}"),
                    format!("use a text field, or a path to one through references; text fields here: {texts}"),
                ),
                Walk::Field(_) | Walk::System => self.error(
                    code::EMBED_PATH,
                    at,
                    format!("{path:?} is not a text field path"),
                    format!("use a text field, or a path to one through references; text fields here: {texts}"),
                ),
            }
        }
    }

    fn uniques(&mut self) {
        let base = format!("{}/constraints", self.base());
        let owner = self.model.origin.module.clone();
        let stored = self.names(|f| f.column().is_some());
        for (k, constraint) in self.model.constraints.iter().enumerate() {
            let Constraint::Unique { fields, .. } = constraint else {
                continue;
            };
            let at = format!("{base}/{k}/fields");
            if fields.is_empty() {
                self.error(
                    code::UNIQUE_FIELDS,
                    at.clone(),
                    "a unique constraint needs at least one field".to_owned(),
                    "list the fields whose combination must be unique".to_owned(),
                );
            }
            let mut seen = HashSet::new();
            for (j, name) in fields.iter().enumerate() {
                let at = format!("{at}/{j}");
                if !seen.insert(name.as_str()) {
                    self.error(
                        code::UNIQUE_FIELDS,
                        at,
                        format!("{name:?} is listed twice"),
                        "list each field once".to_owned(),
                    );
                    continue;
                }
                match look(self.reg, self.model, name, &owner) {
                    Look::Found(f) if f.column().is_some() => {}
                    Look::Broken => {}
                    Look::Hidden(f) => {
                        let (message, fix) = hidden_text(f, &owner);
                        self.error(code::UNIQUE_FIELDS, at, message, fix);
                    }
                    Look::Found(_) | Look::Missing => self.error(
                        code::UNIQUE_FIELDS,
                        at,
                        format!("{name:?} is not a stored column of {:?}", self.model.id),
                        format!("use one of: {stored}"),
                    ),
                }
            }
        }
    }

    fn push(&mut self, code: &'static str, module: &str, at: String, message: String, fix: String) {
        self.findings
            .push(Finding::error(code, module, at, message).fix(fix));
    }

    fn field(&mut self, f: &Field) {
        let module = f.origin.module.clone();
        let at = &f.origin.pointer;
        match &f.kind {
            FieldKind::Money { currency } => {
                let at = format!("{at}/type/currency");
                match look(self.reg, self.model, currency, &module) {
                    Look::Found(c) if matches!(c.kind, FieldKind::Ref { .. }) => {}
                    Look::Broken => {}
                    Look::Hidden(c) => {
                        let (message, fix) = hidden_text(c, &module);
                        self.push(code::MONEY_CURRENCY, &module, at, message, fix);
                    }
                    Look::Found(_) | Look::Missing => {
                        let refs = self.names(|r| matches!(r.kind, FieldKind::Ref { .. }));
                        let message = format!(
                            "{currency:?} is not a reference field of {:?}",
                            self.model.id
                        );
                        let fix =
                            format!("name a reference to the currency model on this model: {refs}");
                        self.push(code::MONEY_CURRENCY, &module, at, message, fix);
                    }
                }
            }
            FieldKind::Children { inverse, .. } => {
                let Some(target) = f.target.and_then(|t| self.reg.get(t)) else {
                    return;
                };
                let me = self.model.handle();
                let back =
                    |r: &Field| matches!(r.kind, FieldKind::Ref { .. }) && r.target == Some(me);
                let at = format!("{at}/type/inverse");
                match look(self.reg, target, inverse, &module) {
                    Look::Found(r) if back(r) => {}
                    Look::Broken => {}
                    Look::Hidden(r) => {
                        let (message, fix) = hidden_text(r, &module);
                        self.push(code::CHILDREN_INVERSE, &module, at, message, fix);
                    }
                    Look::Found(_) | Look::Missing => {
                        let valid = list(
                            target
                                .fields()
                                .iter()
                                .filter(|r| back(r))
                                .map(|r| r.name.as_str()),
                        );
                        let message = format!(
                            "{inverse:?} is not a reference on {:?} back to {:?}",
                            target.id, self.model.id
                        );
                        self.push(
                            code::CHILDREN_INVERSE,
                            &module,
                            at,
                            message,
                            format!("use one of: {valid}"),
                        );
                    }
                }
            }
            _ => {}
        }
        let Some(compute) = &f.compute else {
            return;
        };
        for (k, path) in compute.depends.iter().enumerate() {
            if let Walk::Bad(why) = walk(self.reg, self.model, path, &module) {
                let fix = format!(
                    "use a field path of {:?}, e.g. one of: {}",
                    self.model.id,
                    crate::compile::field_names(self.model)
                );
                self.push(
                    code::COMPUTE_DEPENDS,
                    &module,
                    format!("{at}/compute/depends/{k}"),
                    format!("{path:?}: {why}"),
                    fix,
                );
            }
        }
    }
}

pub(super) enum Walk<'a> {
    Field(&'a Field),
    System,
    Broken,
    Bad(String),
}

/// Follow a dotted path through `ref`, `ref_many` and `children` fields, as module `viewer` sees it.
pub(super) fn walk<'a>(reg: &'a Registry, model: &'a Model, path: &str, viewer: &str) -> Walk<'a> {
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let last = segments.peek().is_none();
        let f = match look(reg, at, name, viewer) {
            Look::Found(f) => f,
            Look::Hidden(f) => return Walk::Bad(hidden_text(f, viewer).0),
            Look::Broken => return Walk::Broken,
            Look::Missing => {
                if last && crate::physical::SYSTEM_COLUMNS.contains(&name) && name != "tenant_id" {
                    return Walk::System;
                }
                return Walk::Bad(format!("{:?} has no field {name:?}", at.id));
            }
        };
        if last {
            return Walk::Field(f);
        }
        match f.target.and_then(|t| reg.get(t)) {
            Some(next) => at = next,
            None => {
                return Walk::Bad(format!(
                    "{name:?} is not a relation, so the path cannot continue past it"
                ));
            }
        }
    }
    Walk::Bad("empty path".to_owned())
}

/// A constraint the schema planner would refuse at install (`ZN-M060`) is refused by `zn check` too, so an
/// author learns it at check time; one predicate, `Constraint::planner_renders`, serves both. Run by
/// [`super::check`] only, never by the registry load every runtime path shares: a loaded module is
/// refused by the planner with its own code, and the spec examples keep their `where` checks.
pub(super) fn unplanned(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        for (k, constraint) in model.constraints.iter().enumerate() {
            let Constraint::Check { name, .. } = constraint else {
                continue;
            };
            if !constraint.planner_renders() {
                findings.push(
                    Finding::error(
                        code::CHECK_NOT_PLANNED,
                        &model.origin.module,
                        format!("{}/constraints/{k}", model.origin.pointer),
                        format!(
                            "check constraint {name:?} on {:?} cannot be planned yet (ZN-M060 at install)",
                            model.id
                        ),
                    )
                    .fix(crate::manifest::CHECK_UNPLANNED_FIX),
                );
            }
        }
    }
}
