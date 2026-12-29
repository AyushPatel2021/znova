//! The privacy declarations (docs/decisions.md 7.11 part 1), `ZN-E260`-`ZN-E269`: each field's own
//! flags per manifest ([`Local::privacy`]), and against the registry the places a sealed value cannot
//! go, the person graph's answers, the values an anonymisation writes, retention policies and the AI and
//! projection capabilities. Cycles of delete edges (`ZN-E265`) are found while the person graph is built
//! (`registry::privacy`).

mod erased;

use super::fields::{default_problem, needs_pii};
use super::local::Local;
use super::models::{Walk, walk};
use super::names::{is_blank, list};
use super::{Finding, code};
use crate::filter::{Condition, Filter, FilterValue, Op};
use crate::manifest::{
    Constraint, Field as ManifestField, FieldKind, MAX_RETENTION_DAYS, OnDelete, Subject,
};
use crate::registry::{Edge, Field, Model, Registry, Storage};

// ── Per field, per manifest ──

impl Local<'_> {
    /// The privacy flags of one field on their own: `sensitive` (`ZN-E260`), `lookup` (`ZN-E261`),
    /// an index on a sealed value (`ZN-E262`), `subject` (`ZN-E264`), `erase` (`ZN-E266`) and `ai`
    /// (`ZN-E268`), and the AI contract's `untrusted` (`ZN-E251`, `ZN-E450`).
    pub(super) fn privacy(&mut self, f: &ManifestField, at: &str) {
        // A field that must answer `pii` and does not is `ZN-E125` already: it counts as personal here,
        // so the missing answer gives one finding, not one per flag.
        let personal = f.pii == Some(true) || (f.pii.is_none() && needs_pii(&f.kind));
        self.sealed_flags(f, personal, at);
        if let Some(subject) = &f.subject {
            self.subject(f, subject, at);
        }
        if let Some(value) = &f.erase {
            self.erase_value(f, value, personal, &format!("{at}/erase"));
        }
        if f.ai {
            self.ai_flag(f, personal, at);
        }
        if f.untrusted {
            self.untrusted_flag(f, at);
        }
    }

    /// `sensitive`, an index on it, and `lookup`.
    fn sealed_flags(&mut self, f: &ManifestField, personal: bool, at: &str) {
        if f.sensitive {
            let why = if !f.kind.can_be_sensitive() {
                Some((
                    "a file, a reference, a link or children cannot be sealed",
                    "remove sensitive; a file's bytes get the filestore's own encryption",
                ))
            } else if f.secret {
                Some((
                    "a secret field cannot also be sensitive",
                    "keep one: secret for a value nobody reads back, sensitive for personal data people read",
                ))
            } else if f.compute.as_ref().is_some_and(|c| !c.store) {
                Some((
                    "a computed field that is not stored has no value to seal",
                    "store the compute, or remove sensitive",
                ))
            } else if !personal {
                Some((
                    "a sensitive field holds personal data, so it says pii: true",
                    "set pii: true on the field",
                ))
            } else {
                None
            };
            if let Some((message, fix)) = why {
                self.error(
                    code::SENSITIVE_FIELD,
                    format!("{at}/sensitive"),
                    format!("{:?}: {message}", f.name),
                    fix,
                );
            }
            if f.index {
                self.error(
                    code::SEALED_PLACE,
                    format!("{at}/index"),
                    format!(
                        "{:?} is sensitive, so an index on it would order sealed bytes",
                        f.name
                    ),
                    "remove index; with lookup the field gets an equality index on its hash",
                );
            }
        }
        if f.lookup {
            if !f.sensitive {
                self.error(
                    code::LOOKUP_FIELD,
                    format!("{at}/lookup"),
                    format!("{:?} has lookup but is not sensitive", f.name),
                    "set sensitive: true, or remove lookup: a plain field is filtered as it is",
                );
            } else if !f.kind.can_lookup() {
                self.error(
                    code::LOOKUP_FIELD,
                    format!("{at}/lookup"),
                    format!(
                        "{:?}: a hash would not hide values of this kind, which has few likely values",
                        f.name
                    ),
                    "remove lookup; only string, email, phone and url fields can have it",
                );
            }
        }
    }

    fn subject(&mut self, f: &ManifestField, subject: &Subject, at: &str) {
        let cascade = matches!(
            f.kind,
            FieldKind::Ref {
                on_delete: OnDelete::Cascade,
                ..
            }
        );
        if !matches!(f.kind, FieldKind::Ref { .. }) {
            self.error(
                code::SUBJECT,
                format!("{at}/subject"),
                format!("{:?} is not a ref, so an erasure never walks it", f.name),
                "remove subject; it answers on a ref to a person model or to a model reached from one",
            );
        } else if let Subject::Retain(reason) = subject
            && is_blank(reason)
        {
            self.error(
                code::SUBJECT,
                format!("{at}/subject/retain"),
                format!("{:?} retains records without a reason", f.name),
                "say why the records are kept, e.g. \"Invoices are kept for the bookkeeping period\"",
            );
        } else if cascade && *subject != Subject::Delete {
            // The database deletes a cascade reference's records with the record they point at, so
            // an erasure that deletes that record cannot keep or anonymise them (decisions 7.11, As
            // built PV0).
            self.error(
                code::SUBJECT,
                format!("{at}/subject"),
                format!(
                    "{:?} is a cascade reference: its records are deleted with the record it points at, so an erasure cannot anonymise or retain them",
                    f.name
                ),
                "answer \"delete\" or leave subject out (the record follows the record it points at), or make the reference restrict or set_null",
            );
        }
    }

    fn ai_flag(&mut self, f: &ManifestField, personal: bool, at: &str) {
        let why = if !personal {
            Some(("is not personal, so AI paths see it already", "remove ai"))
        } else if f.sensitive {
            Some((
                "is sensitive, which never reaches an AI path",
                "remove ai, or make the field plain personal data",
            ))
        } else if f.secret {
            Some(("is secret, which never reaches an AI path", "remove ai"))
        } else {
            None
        };
        if let Some((message, fix)) = why {
            self.error(
                code::AI_FIELD,
                format!("{at}/ai"),
                format!("{:?} {message}", f.name),
                fix,
            );
        }
    }

    fn erase_value(
        &mut self,
        f: &ManifestField,
        value: &serde_json::Value,
        personal: bool,
        at: &str,
    ) {
        let why = if !personal {
            Some((
                "is not personal, so an anonymisation never writes it".to_owned(),
                "remove erase, or set pii: true".to_owned(),
            ))
        } else if !f.kind.takes_erase_value() {
            Some((
                "is a file or a link, which an anonymisation sets to null".to_owned(),
                "remove erase".to_owned(),
            ))
        } else if f.compute.is_some() {
            Some((
                "is computed, so an anonymisation recomputes it".to_owned(),
                "remove erase".to_owned(),
            ))
        } else {
            default_problem(&f.kind, value).map(|fix| {
                (
                    format!("erase value {value} does not match the field type"),
                    fix,
                )
            })
        };
        if let Some((message, fix)) = why {
            let message = if message.starts_with("erase value") {
                format!("{:?}: {message}", f.name)
            } else {
                format!("{:?} {message}", f.name)
            };
            self.error(code::ERASE_VALUE, at, message, fix);
        }
    }

    /// `untrusted` (decisions 7.19 part 6): only on a kind that holds text (`ZN-E251`), and never on a
    /// field whose value module code or the framework gives (`ZN-E450`); one finding per field, the
    /// kind first.
    fn untrusted_flag(&mut self, f: &ManifestField, at: &str) {
        if !f.kind.holds_text() {
            self.error(
                code::UNTRUSTED_KIND,
                format!("{at}/untrusted"),
                format!("{:?} holds no text, so it cannot carry instructions", f.name),
                "remove untrusted; only a field that holds text from outside the tenant's people can carry instructions",
            );
            return;
        }
        let source = if f.secret {
            Some("is secret, so no AI path ever reads it")
        } else if f.compute.is_some() {
            Some("is computed: its value comes from module code, not from outside")
        } else if f.default_function.is_some() {
            Some("has a function default: its value comes from module code, not from outside")
        } else if f.sequence.is_some() {
            Some("is numbered by the framework: its value never comes from outside")
        } else {
            None
        };
        if let Some(why) = source {
            self.error(
                code::UNTRUSTED_SOURCE,
                format!("{at}/untrusted"),
                format!("{:?} {why}", f.name),
                "remove untrusted; flag the field that holds the text as it arrived from outside",
            );
        }
    }
}

// ── Against the registry ──

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        let mut c = Checks {
            reg,
            model,
            findings: &mut *findings,
        };
        c.subjects();
        c.erase();
        c.places();
        c.computes();
        c.projections();
        c.retention();
    }
    for schedule in reg.schedules() {
        let (Some(filter), Some(model)) =
            (&schedule.filter, schedule.model.and_then(|m| reg.get(m)))
        else {
            continue;
        };
        let mut c = Checks {
            reg,
            model,
            findings: &mut *findings,
        };
        let at = format!("{}/filter", schedule.origin.pointer);
        c.filter(filter, &at, &schedule.origin.module, Rule::Lookup);
    }
}

struct Checks<'a, 'f> {
    reg: &'a Registry,
    model: &'a Model,
    findings: &'f mut Vec<Finding>,
}

/// What a declared filter may do with a sensitive field.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Equality, `in` and null tests on a lookup field, null tests on any other (record rules,
    /// `immutable_when`, schedule filters, caller checks: the compiler hashes the operand).
    Lookup,
    /// Null tests only: a database check cannot hash its operand.
    NullOnly,
    /// Nothing: an action's `when` (decisions 7.11 part 1).
    Never,
}

fn is_null_test(c: &Condition) -> bool {
    matches!(c.op, Op::Eq | Op::Ne) && c.value == FilterValue::Null
}

impl Checks<'_, '_> {
    fn base(&self) -> &str {
        &self.model.origin.pointer
    }

    fn push(
        &mut self,
        code: &'static str,
        module: &str,
        at: String,
        message: String,
        fix: impl Into<String>,
    ) {
        self.findings
            .push(Finding::error(code, module, at, message).fix(fix));
    }

    /// The field a path of this model names, as `viewer` sees it; `None` when it does not resolve
    /// (reported elsewhere) or names a system column.
    fn field(&self, path: &str, viewer: &str) -> Option<&Field> {
        match walk(self.reg, self.model, path, viewer) {
            Walk::Field(f) => Some(f),
            Walk::System | Walk::Broken | Walk::Bad(_) => None,
        }
    }

    /// `ZN-E264`: a `ref` from a model holding personal fields to a model an erasure reaches (a person
    /// model, or a model reached from one) says what an erasure does to the record, unless it follows
    /// its target: the inverse of a `children` field of the target, or a `cascade` reference.
    fn subjects(&mut self) {
        if !self.model.fields().iter().any(|f| f.pii) {
            return;
        }
        let me = self.model.handle();
        for f in self.model.fields() {
            let FieldKind::Ref { on_delete, .. } = &f.kind else {
                continue;
            };
            let Some(target) = f.target.and_then(|t| self.reg.get(t)) else {
                continue;
            };
            if f.subject.is_some() || *on_delete == OnDelete::Cascade {
                continue;
            }
            let Some((erasure, through)) = self.reg.reached_by(target.handle()) else {
                continue;
            };
            let inverse = target.fields().iter().any(|c| {
                matches!(&c.kind, FieldKind::Children { inverse, .. } if *inverse == f.name)
                    && c.target == Some(me)
            });
            if inverse {
                continue;
            }
            let personal = list(
                self.model
                    .fields()
                    .iter()
                    .filter(|p| p.pii)
                    .map(|p| p.name.as_str()),
            );
            let what = match through {
                None => format!("the person model {:?}", target.id),
                Some(edge) => format!(
                    "{:?}, which an erasure of {:?} reaches through {}",
                    target.id,
                    self.name(erasure.person),
                    self.edge(edge)
                ),
            };
            self.push(
                code::SUBJECT,
                &f.origin.module.clone(),
                format!("{}/subject", f.origin.pointer),
                format!(
                    "{:?} points at {what} from a model with personal fields ({personal}) and does not say what an erasure does to the record",
                    f.name
                ),
                "set subject to \"anonymise\", \"delete\" or {\"retain\": \"<reason>\"}",
            );
        }
    }

    /// `ZN-E266`: what an anonymisation writes must fit the field: a required personal field of a
    /// model it can reach needs a placeholder or an `erase` value, and an `erase` literal on a unique
    /// field would break the rule on the second erased record.
    fn erase(&mut self) {
        if self.reg.anonymisable(self.model.handle()) {
            let why = self.anonymised_because();
            for f in self.model.fields() {
                if !f.pii
                    || !f.required
                    || f.erase.is_some()
                    || f.compute.is_some()
                    || f.kind.has_placeholder()
                {
                    continue;
                }
                let fix = if f.kind.takes_erase_value() {
                    "set erase to the value an anonymised record keeps, or make the field optional"
                } else {
                    "make the field optional: an anonymisation sets a personal file or link to null"
                };
                self.push(
                    code::ERASE_VALUE,
                    &f.origin.module.clone(),
                    format!("{}/erase", f.origin.pointer),
                    format!(
                        "{:?} is required and personal on {:?}, which an anonymisation reaches ({why}), and its kind has no placeholder",
                        f.name, self.model.id
                    ),
                    fix,
                );
            }
            self.erased_checks(&why);
        }
        for constraint in &self.model.constraints {
            let Constraint::Unique { fields, name, .. } = constraint else {
                continue;
            };
            for f in fields
                .iter()
                .filter_map(|n| self.model.field(n))
                .filter(|f| f.erase.is_some())
            {
                self.push(
                    code::ERASE_VALUE,
                    &f.origin.module.clone(),
                    format!("{}/erase", f.origin.pointer),
                    format!(
                        "{:?} is in the unique rule {name:?}, so one erase value would collide on the second anonymised record",
                        f.name
                    ),
                    "remove erase: the placeholder carries the record's id, or an optional field becomes null",
                );
            }
        }
    }

    /// `ZN-E262`: a sealed value is never ordered, displayed, put in a non-lookup unique rule, read by
    /// a formula, or compared in a declared filter beyond what the rule allows.
    fn places(&mut self) {
        let module = self.model.origin.module.clone();
        let base = self.base().to_owned();
        for (k, term) in self.model.order.iter().enumerate() {
            if self.model.field(&term.field).is_some_and(|f| f.sensitive) {
                self.push(
                    code::SEALED_PLACE,
                    &module,
                    format!("{base}/order/{k}/field"),
                    format!(
                        "the default order sorts on the sensitive field {:?}",
                        term.field
                    ),
                    "sort on a field that is not sensitive",
                );
            }
        }
        if let Some(name) = &self.model.display
            && self.model.field(name).is_some_and(|f| f.sensitive)
        {
            self.push(
                code::SEALED_PLACE,
                &module,
                format!("{base}/display"),
                format!(
                    "the display field {name:?} is sensitive, and display names are read in SQL"
                ),
                "display a field that is not sensitive",
            );
        }
        for (k, constraint) in self.model.constraints.iter().enumerate() {
            match constraint {
                Constraint::Unique { fields, .. } => {
                    for (j, name) in fields.iter().enumerate() {
                        if self
                            .model
                            .field(name)
                            .is_some_and(|f| f.sensitive && !f.lookup)
                        {
                            self.push(
                                code::SEALED_PLACE,
                                &module,
                                format!("{base}/constraints/{k}/fields/{j}"),
                                format!("the unique rule names {name:?}, which is sensitive without lookup"),
                                "add lookup to the field (its hash carries the rule), or drop it from the rule",
                            );
                        }
                    }
                }
                Constraint::Check { filter, .. } => {
                    let at = format!("{base}/constraints/{k}/filter");
                    self.filter(filter, &at, &module, Rule::NullOnly);
                }
                // Compiled like a record rule, under the caller's context (decisions 2.2).
                Constraint::Caller { filter, .. } => {
                    let at = format!("{base}/constraints/{k}/filter");
                    self.filter(filter, &at, &module, Rule::Lookup);
                }
                Constraint::Logic { .. } => {}
            }
        }
        for rule in self.model.rules() {
            let at = format!("{}/filter", rule.origin.pointer);
            self.filter(&rule.filter, &at, &rule.origin.module, Rule::Lookup);
        }
        if let Some(filter) = &self.model.capabilities.immutable_when {
            let at = format!("{base}/capabilities/immutable_when");
            self.filter(filter, &at, &module, Rule::Lookup);
        }
        for action in &self.model.actions {
            if let Some(when) = &action.when {
                let at = format!("{}/when", action.origin.pointer);
                self.filter(when, &at, &action.origin.module, Rule::Never);
            }
        }
        for f in self.model.fields() {
            let Some(formula) = f.compute.as_ref().and_then(|c| c.formula.as_ref()) else {
                continue;
            };
            let viewer = f.origin.module.clone();
            if let Some(path) = formula
                .paths()
                .into_iter()
                .find(|p| self.field(p, &viewer).is_some_and(|d| d.sensitive))
            {
                self.push(
                    code::SEALED_PLACE,
                    &viewer,
                    format!("{}/compute/formula", f.origin.pointer),
                    format!("the formula of {:?} reads the sensitive field {path:?}, and formulas run in SQL", f.name),
                    "compute it with a get compute, which receives the opened value in the sandbox",
                );
            }
        }
    }

    /// Every condition of `filter` on a sensitive field, refused unless `rule` allows it.
    fn filter(&mut self, filter: &Filter, at: &str, viewer: &str, rule: Rule) {
        match filter {
            Filter::And(items) | Filter::Or(items) => {
                let key = if matches!(filter, Filter::And(_)) {
                    "and"
                } else {
                    "or"
                };
                for (i, item) in items.iter().enumerate() {
                    self.filter(item, &format!("{at}/{key}/{i}"), viewer, rule);
                }
            }
            Filter::Not(inner) => self.filter(inner, &format!("{at}/not"), viewer, rule),
            Filter::Cond(c) => {
                let Some(f) = self.field(&c.path, viewer).filter(|f| f.sensitive) else {
                    return;
                };
                let allowed = match rule {
                    Rule::Never => false,
                    Rule::NullOnly => is_null_test(c),
                    Rule::Lookup => {
                        is_null_test(c) || (f.lookup && matches!(c.op, Op::Eq | Op::In))
                    }
                };
                if allowed {
                    return;
                }
                let fix = match rule {
                    Rule::Never => {
                        "an action's when cannot read a sensitive field; check it in the action's logic"
                    }
                    Rule::NullOnly => "a database check can only test a sensitive field for null",
                    Rule::Lookup if f.lookup => "compare it with =, in or a null test",
                    Rule::Lookup => {
                        "test it for null only, or add lookup to compare it with = and in"
                    }
                };
                self.push(
                    code::SEALED_PLACE,
                    viewer,
                    format!("{at}/1"),
                    format!(
                        "{:?} is sensitive, so {:?} {} cannot be compared in SQL",
                        c.path,
                        c.path,
                        c.op.as_str()
                    ),
                    fix,
                );
            }
            // A window compares its start and end with ranges: never on a sensitive field (#603).
            Filter::Window(w) => {
                let ends = [("start", Some(&w.start)), ("end", w.end.as_ref())];
                for (key, path) in ends {
                    let Some(path) = path else { continue };
                    if self.field(path, viewer).is_some_and(|f| f.sensitive) {
                        self.push(
                            code::SEALED_PLACE,
                            viewer,
                            format!("{at}/window/{key}"),
                            format!(
                                "{path:?} is sensitive, so a window on it cannot be compared in SQL"
                            ),
                            "give the window a start and end that are not sensitive",
                        );
                    }
                }
            }
        }
    }

    /// `ZN-E263`: a stored compute that reads a sensitive field is sensitive itself, so it cannot copy
    /// the value out in plain.
    fn computes(&mut self) {
        for f in self.model.fields() {
            let Some(compute) = f.compute.as_ref().filter(|c| c.store) else {
                continue;
            };
            if f.sensitive {
                continue;
            }
            let viewer = f.origin.module.clone();
            for (k, path) in compute.depends.iter().enumerate() {
                if self.field(path, &viewer).is_some_and(|d| d.sensitive) {
                    self.push(
                        code::SEALED_COMPUTE,
                        &viewer,
                        format!("{}/compute/depends/{k}", f.origin.pointer),
                        format!("the stored compute {:?} depends on the sensitive field {path:?}", f.name),
                        "make the computed field sensitive too (pii and sensitive), or do not store it",
                    );
                }
            }
        }
    }

    /// `ZN-E269`: search and embed never name a sensitive field; `ZN-E268`: embed names a personal
    /// field only when it allows AI.
    fn projections(&mut self) {
        let module = self.model.origin.module.clone();
        let base = format!("{}/capabilities", self.base());
        for (k, name) in self.model.capabilities.search.iter().enumerate() {
            if self.model.field(name).is_some_and(|f| f.sensitive) {
                self.push(
                    code::SEALED_PROJECTION,
                    &module,
                    format!("{base}/search/{k}"),
                    format!("search would hold the sensitive field {name:?} in plain"),
                    "remove it from search",
                );
            }
        }
        for (k, path) in self.model.capabilities.embed.iter().enumerate() {
            let Some(f) = self.field(path, &module) else {
                continue;
            };
            if f.sensitive {
                self.push(
                    code::SEALED_PROJECTION,
                    &module,
                    format!("{base}/embed/{k}"),
                    format!("the embedding would hold the sensitive field {path:?} in plain"),
                    "remove it from embed",
                );
            } else if f.pii && !f.ai {
                self.push(
                    code::AI_FIELD,
                    &module,
                    format!("{base}/embed/{k}"),
                    format!("embed names {path:?}, which is personal and does not allow AI"),
                    "set ai: true on the field if a model provider may see it, or remove it from embed",
                );
            }
        }
    }

    /// `ZN-E267`: a retention policy counts from a stored, non-sensitive date or datetime of the model,
    /// with a period of at least a day and a minimum no longer than it.
    fn retention(&mut self) {
        let Some(r) = &self.model.retention else {
            return;
        };
        let module = self.model.origin.module.clone();
        let at = format!("{}/retention", self.base());
        let dates = list(
            self.model
                .fields()
                .iter()
                .filter(|f| {
                    matches!(f.kind, FieldKind::Date | FieldKind::Datetime)
                        && f.column().is_some()
                        && !f.sensitive
                })
                .map(|f| f.name.as_str()),
        );
        let why = match self.model.field(&r.field) {
            None => Some(format!("{:?} has no field {:?}", self.model.id, r.field)),
            Some(f) if !matches!(f.kind, FieldKind::Date | FieldKind::Datetime) => {
                Some(format!("{:?} is not a date or datetime field", r.field))
            }
            Some(f) if !matches!(f.storage, Storage::Column(_)) => {
                Some(format!("{:?} is not stored", r.field))
            }
            Some(f) if f.sensitive => Some(format!(
                "{:?} is sensitive, so retention could not compare it",
                r.field
            )),
            Some(_) => None,
        };
        if let Some(message) = why {
            self.push(
                code::RETENTION,
                &module,
                format!("{at}/field"),
                message,
                format!("count from one of: {dates}"),
            );
        }
        if r.after == 0 {
            self.push(
                code::RETENTION,
                &module,
                format!("{at}/after"),
                "a retention period of 0 days would remove records as soon as they end".to_owned(),
                "set after to the days a record is kept, at least 1",
            );
        } else if r.after > MAX_RETENTION_DAYS {
            self.push(
                code::RETENTION,
                &module,
                format!("{at}/after"),
                format!(
                    "a retention period of {} days is past the longest one, {MAX_RETENTION_DAYS} days, which the database can count back from today",
                    r.after
                ),
                format!("set after to at most {MAX_RETENTION_DAYS} days"),
            );
        }
        match r.min {
            Some(0) => self.push(
                code::RETENTION,
                &module,
                format!("{at}/min"),
                "a minimum of 0 days lets a tenant remove records as soon as they end".to_owned(),
                "set min to at least 1 day, or leave it out to use after",
            ),
            Some(min) if min > MAX_RETENTION_DAYS => self.push(
                code::RETENTION,
                &module,
                format!("{at}/min"),
                format!(
                    "a minimum of {min} days is past the longest period, {MAX_RETENTION_DAYS} days"
                ),
                format!("set min to at most {MAX_RETENTION_DAYS} days"),
            ),
            Some(min) if min > r.after => self.push(
                code::RETENTION,
                &module,
                format!("{at}/min"),
                format!(
                    "the minimum of {min} days is longer than the period of {} days",
                    r.after
                ),
                "set min to at most after, or lengthen after",
            ),
            _ => {}
        }
    }
}

// ── Naming the person graph's edges in findings | decisions 7.11 ──

impl Checks<'_, '_> {
    fn name(&self, model: crate::registry::ModelRef) -> &str {
        self.reg.get(model).map_or("?", |m| m.id.as_str())
    }

    /// An edge as `<model>.<field> (<module> <pointer>)`: the field that made the walk reach a model,
    /// often declared by another module.
    fn edge(&self, edge: &Edge) -> String {
        let at = self
            .reg
            .get(edge.from)
            .and_then(|m| m.field(&edge.field))
            .map_or_else(String::new, |f| {
                format!(" ({} {})", f.origin.module, f.origin.pointer)
            });
        format!("{}.{}{at}", self.name(edge.from), edge.field)
    }

    /// Why an anonymisation reaches this model: the erasure and the edge that reach it, or its
    /// retention policy.
    fn anonymised_because(&self) -> String {
        match self.reg.reached_by(self.model.handle()) {
            Some((_, None)) => "an erasure starts at it".to_owned(),
            Some((erasure, Some(edge))) => format!(
                "an erasure of {:?} reaches it through {}",
                self.name(erasure.person),
                self.edge(edge)
            ),
            None => "its retention anonymises".to_owned(),
        }
    }
}
