//! The sequence declarations (docs/decisions.md 7.17 part 2), `ZN-E430`-`ZN-E439`: each numbered field
//! on its own per manifest ([`Local::sequence`], [`Local::sequence_unique`]), and against the registry
//! its scope, date and assignment fields and every stored compute that would read a number
//! ([`check`]). `ZN-E438` stays reserved: an extension adds fields only, so no patch can change a series.

use std::collections::HashSet;

use super::local::Local;
use super::names::list;
use super::{Finding, code};
use crate::manifest::{
    Assign, COUNTER_MAX, Constraint, Field as ManifestField, FieldKind, Format, OnDelete,
    SCOPE_MAX, Sequence, SequenceKind, WHEN_MAX,
};
use crate::registry::{Field, Model, Registry, Storage};

// ── Per field, per manifest ──

impl Local<'_> {
    /// One numbered field on its own: a stored string (`ZN-E430`), the format (`ZN-E431`), the period
    /// it shows (`ZN-E432`), the number of scope fields (`ZN-E433`), the shape of `when` (`ZN-E435`),
    /// the length (`ZN-E436`) and what the field may not also declare (`ZN-E437`).
    pub(super) fn sequence(&mut self, f: &ManifestField, at: &str) {
        let Some(seq) = &f.sequence else {
            return;
        };
        let at = format!("{at}/sequence");
        let FieldKind::String { max } = f.kind else {
            self.error(
                code::SEQUENCE,
                at,
                format!(
                    "{:?} is not a string field, so it cannot be numbered",
                    f.name
                ),
                "number a stored string field: f.string(...).sequence({...})",
            );
            return;
        };
        if seq.start == 0 || seq.start > COUNTER_MAX {
            self.error(
                code::SEQUENCE,
                format!("{at}/start"),
                format!("start {} is out of range", seq.start),
                format!("start at a number from 1 to {COUNTER_MAX}"),
            );
        }
        self.sequence_format(seq, max, &at);
        self.sequence_shape(seq, &at);
        self.sequence_also(f, &at);
    }

    /// The format, the period it shows and the length it needs.
    fn sequence_format(&mut self, seq: &Sequence, max: Option<u32>, at: &str) {
        let format = match Format::parse(&seq.format) {
            Ok(format) => format,
            Err(why) => {
                self.error(
                    code::SEQUENCE_FORMAT,
                    format!("{at}/format"),
                    format!("format {:?}: {why}", seq.format),
                    "write literal text with {n} or {n:W} once, and {year}, {yy}, {month} or {day}; \
                     {{ and }} write a brace",
                );
                return;
            }
        };
        if !format.shows(seq.reset) {
            self.error(
                code::SEQUENCE_RESET,
                format!("{at}/reset"),
                format!(
                    "the format {:?} does not show the period a {} reset starts again in, so two \
                     periods would issue the same text",
                    seq.format,
                    reset_name(seq),
                ),
                "add the period's parts to the format (year: {year} or {yy}; month: also {month}; \
                 day: also {day}), or reset never",
            );
        }
        let widest = format.widest();
        if let Some(max) = max
            && usize::try_from(max).is_ok_and(|max| max < widest)
        {
            self.error(
                code::SEQUENCE_LENGTH,
                at,
                format!(
                    "the field holds at most {max} characters and the widest number of {:?} has \
                     {widest}",
                    seq.format
                ),
                format!("raise max to at least {widest}, or remove it"),
            );
        }
    }

    /// The count of scope fields and the shape of `assign: { when }`.
    fn sequence_shape(&mut self, seq: &Sequence, at: &str) {
        let mut seen = HashSet::new();
        if seq.scope.len() > SCOPE_MAX {
            self.error(
                code::SEQUENCE_SCOPE,
                format!("{at}/scope"),
                format!("{} scope fields, more than {SCOPE_MAX}", seq.scope.len()),
                format!("pick a series by at most {SCOPE_MAX} fields"),
            );
        }
        for (k, name) in seq.scope.iter().enumerate() {
            if !seen.insert(name.as_str()) {
                self.error(
                    code::SEQUENCE_SCOPE,
                    format!("{at}/scope/{k}"),
                    format!("{name:?} is named twice in the scope"),
                    "name each scope field once",
                );
            }
        }
        let Assign::When(when) = &seq.assign else {
            return;
        };
        for (k, name) in seq.scope.iter().enumerate() {
            if when.contains_key(name) {
                self.error(
                    code::SEQUENCE_SCOPE,
                    format!("{at}/scope/{k}"),
                    format!(
                        "{name:?} picks the series and also numbers the record (assign when), so a \
                         numbered record could never change it again"
                    ),
                    "pick the series by another field than the one assign: { when } names",
                );
            }
        }
        if seq.kind == SequenceKind::Fast {
            self.error(
                code::SEQUENCE_ASSIGN,
                format!("{at}/assign"),
                "a fast sequence draws while the write is rendered, so it can only number at create",
                "use assign: \"create\", or kind: \"gapless\" to number when a value is reached",
            );
        }
        if when.len() != 1 {
            self.error(
                code::SEQUENCE_ASSIGN,
                format!("{at}/assign/when"),
                format!("when names {} fields; it names exactly one", when.len()),
                "name one enum field and the values that number the record",
            );
        }
        for (name, values) in when {
            let vat = format!("{at}/assign/when/{name}");
            let distinct: HashSet<&String> = values.iter().collect();
            if values.is_empty() || values.len() > WHEN_MAX || distinct.len() != values.len() {
                self.error(
                    code::SEQUENCE_ASSIGN,
                    vat,
                    format!(
                        "when {name:?} lists {} values; it lists 1 to {WHEN_MAX}, each once",
                        values.len()
                    ),
                    format!("list from 1 to {WHEN_MAX} distinct values of {name:?}"),
                );
            }
        }
    }

    /// What a numbered field may not also be (`ZN-E437`): the framework fills it.
    fn sequence_also(&mut self, f: &ManifestField, at: &str) {
        let also = [
            (f.default.is_some(), "a default"),
            (f.default_function.is_some(), "a default function"),
            (f.compute.is_some(), "a compute"),
            (f.required, "required"),
            (f.pii == Some(true), "personal (pii: true)"),
            (f.sensitive, "sensitive"),
            (f.lookup, "lookup"),
        ];
        let named: Vec<&str> = also
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, what)| *what)
            .collect();
        if !named.is_empty() {
            self.error(
                code::SEQUENCE_ALSO,
                at,
                format!(
                    "{:?} is numbered by the framework and also declares {}",
                    f.name,
                    named.join(", ")
                ),
                "remove them: the framework fills the number, and a number identifies a document, \
                 not a person",
            );
        }
    }

    /// A unique rule of the model's own manifest naming a numbered field (`ZN-E437`): the planner makes
    /// the number's unique index from its scope.
    pub(super) fn sequence_unique(&mut self, model: &crate::manifest::Model, at: &str) {
        let numbered: HashSet<&str> = model
            .fields
            .iter()
            .filter(|f| f.sequence.is_some())
            .map(|f| f.name.as_str())
            .collect();
        if numbered.is_empty() {
            return;
        }
        for (k, constraint) in model.constraints.iter().enumerate() {
            let Constraint::Unique { name, fields, .. } = constraint else {
                continue;
            };
            for field in fields.iter().filter(|f| numbered.contains(f.as_str())) {
                self.error(
                    code::SEQUENCE_ALSO,
                    format!("{at}/constraints/{k}"),
                    format!("the unique rule {name:?} names the numbered field {field:?}"),
                    "remove the rule: the sequence's own index keeps each number unique in its scope",
                );
            }
        }
    }
}

fn reset_name(seq: &Sequence) -> &'static str {
    match seq.reset {
        crate::manifest::Reset::Never => "never",
        crate::manifest::Reset::Year => "year",
        crate::manifest::Reset::Month => "month",
        crate::manifest::Reset::Day => "day",
    }
}

// ── Against the registry ──

/// The scope (`ZN-E433`: among others, stored without a compute and never set to null by a delete, so
/// only the guarded update moves a series), date (`ZN-E434`) and `when` (`ZN-E435`) fields of every
/// numbered field, and every stored compute whose dependency closure reaches a numbered field
/// (`ZN-E439`).
pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        for f in model.fields() {
            if let Some(seq) = &f.sequence {
                let mut c = Series {
                    reg,
                    model,
                    field: f,
                    at: format!("{}/sequence", f.origin.pointer),
                    findings,
                };
                c.scope(seq);
                c.date(seq);
                c.when(seq);
            }
        }
    }
    computed(reg, findings);
}

/// One numbered field against the fields of its model.
struct Series<'a, 'f> {
    reg: &'a Registry,
    model: &'a Model,
    field: &'a Field,
    at: String,
    findings: &'f mut Vec<Finding>,
}

impl<'a> Series<'a, '_> {
    fn push(&mut self, code: &'static str, at: String, message: String, fix: String) {
        self.findings
            .push(Finding::error(code, &self.field.origin.module, at, message).fix(fix));
    }

    /// The field `name` of the model as the numbered field's module sees it, or why not.
    fn own(&self, name: &str) -> Result<&'a Field, String> {
        let model: &'a Model = self.model;
        match model.field(name) {
            Some(f) if self.reg.sees(&self.field.origin.module, &f.origin.module) => Ok(f),
            Some(f) => Err(format!(
                "{name:?} is declared by {:?}, which {:?} does not list in depends",
                f.origin.module, self.field.origin.module
            )),
            None => Err(format!("{:?} has no field {name:?}", self.model.id)),
        }
    }

    fn names(&self, keep: impl Fn(&Field) -> bool) -> String {
        list(
            self.model
                .fields()
                .iter()
                .filter(|f| keep(f) && self.reg.sees(&self.field.origin.module, &f.origin.module))
                .map(|f| f.name.as_str()),
        )
    }

    fn scope(&mut self, seq: &Sequence) {
        for (k, name) in seq.scope.iter().enumerate() {
            let why = match self.own(name) {
                Err(why) => Some(why),
                Ok(f) if f.name == self.field.name => {
                    Some(format!("{name:?} is the numbered field itself"))
                }
                Ok(f) if !scope_kind(f) => Some(format!(
                    "{name:?} is not a stored ref, enum, string or int field"
                )),
                Ok(f) if f.sequence.is_some() => Some(format!(
                    "{name:?} is numbered too, drawn in the same write, so it has no value when \
                     this number is drawn"
                )),
                Ok(f) if f.pii || f.sensitive => Some(format!(
                    "{name:?} is personal, and a series key is kept outside the record"
                )),
                // #558: a recompute or a deleted reference would move a numbered record into another
                // series without the update guard (ZN-H812) seeing it.
                Ok(f) if f.compute.is_some() => Some(format!(
                    "{name:?} is computed, so a recompute could move a numbered record into another \
                     series; give it a default function instead"
                )),
                Ok(f) if sets_null(f) => Some(format!(
                    "{name:?} is set to null when the record it points at is deleted, which would \
                     move a numbered record into another series; use restrict or cascade"
                )),
                Ok(_) => None,
            };
            if let Some(why) = why {
                let fix = format!(
                    "pick the series by stored ref, enum, string or int fields, one of: {}",
                    self.names(|f| scope_kind(f)
                        && !f.pii
                        && !f.sensitive
                        && f.sequence.is_none()
                        && f.compute.is_none()
                        && !sets_null(f))
                );
                self.push(
                    code::SEQUENCE_SCOPE,
                    format!("{}/scope/{k}", self.at),
                    why,
                    fix,
                );
            }
        }
    }

    fn date(&mut self, seq: &Sequence) {
        let Some(name) = &seq.date else {
            return;
        };
        let why = match self.own(name) {
            Err(why) => Some(why),
            Ok(f) if !matches!(f.kind, FieldKind::Date) => Some(format!(
                "{name:?} is not a date field (a datetime's date depends on a time zone)"
            )),
            Ok(f) if !stored_plain(f) => Some(format!(
                "{name:?} is computed or not stored, so the assigning write cannot fill it"
            )),
            Ok(f) if f.pii || f.sensitive => Some(format!(
                "{name:?} is personal or sensitive, and the draw reads its value in the database"
            )),
            Ok(_) => None,
        };
        if let Some(why) = why {
            let fix = format!(
                "name a stored date field without a compute that is not personal or sensitive, one \
                 of: {}; or none for the tenant's today",
                self.names(|f| matches!(f.kind, FieldKind::Date) && readable(f))
            );
            self.push(code::SEQUENCE_DATE, format!("{}/date", self.at), why, fix);
        }
    }

    fn when(&mut self, seq: &Sequence) {
        let Assign::When(when) = &seq.assign else {
            return;
        };
        for (name, values) in when {
            let at = format!("{}/assign/when/{name}", self.at);
            let keys = match self.own(name) {
                Err(why) => Err(why),
                Ok(f) => match &f.kind {
                    FieldKind::Enum { .. } if f.pii || f.sensitive => Err(format!(
                        "{name:?} is personal or sensitive, and the draw reads its value in the \
                         database"
                    )),
                    FieldKind::Enum { values } if stored_plain(f) => {
                        Ok(values.iter().map(|v| v.key.as_str()).collect::<Vec<_>>())
                    }
                    _ => Err(format!(
                        "{name:?} is not a stored enum field without a compute"
                    )),
                },
            };
            match keys {
                Err(why) => {
                    let fix = format!(
                        "name a stored enum field without a compute that is not personal or \
                         sensitive, one of: {}",
                        self.names(|f| matches!(f.kind, FieldKind::Enum { .. }) && readable(f))
                    );
                    self.push(code::SEQUENCE_ASSIGN, at, why, fix);
                }
                Ok(keys) => {
                    for (k, value) in values.iter().enumerate() {
                        if !keys.contains(&value.as_str()) {
                            self.push(
                                code::SEQUENCE_ASSIGN,
                                format!("{at}/{k}"),
                                format!("{value:?} is not a value of {name:?}"),
                                format!("use one of: {}", list(keys.iter().copied())),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A field a series can be picked by: a stored `ref`, `enum`, `string` or `int` column.
fn scope_kind(f: &Field) -> bool {
    matches!(f.storage, Storage::Column(_))
        && matches!(
            f.kind,
            FieldKind::Ref { .. }
                | FieldKind::Enum { .. }
                | FieldKind::String { .. }
                | FieldKind::Int
        )
}

/// A column the module's own writes set: stored and not computed.
fn stored_plain(f: &Field) -> bool {
    matches!(f.storage, Storage::Column(_)) && f.compute.is_none()
}

/// A plain column the draw may read in SQL: [`stored_plain`], neither personal nor sensitive (a
/// sealed value is not readable there, and a default written in its place would be plain text).
fn readable(f: &Field) -> bool {
    stored_plain(f) && !f.pii && !f.sensitive
}

// ── Stored computes (ZN-E439) ──

/// Every stored compute of every model whose `depends` reach a numbered field directly, through a
/// reference path, or through a non-stored compute or formula that reads one.
fn computed(reg: &Registry, findings: &mut Vec<Finding>) {
    if !reg
        .models()
        .iter()
        .any(|m| m.fields().iter().any(|f| f.sequence.is_some()))
    {
        return;
    }
    for model in reg.models() {
        for f in model.fields() {
            let Some(compute) = f.compute.as_ref().filter(|c| c.store) else {
                continue;
            };
            for (k, path) in compute.depends.iter().enumerate() {
                let mut seen = HashSet::new();
                if let Some(number) = reaches(reg, model, path, &mut seen) {
                    findings.push(
                        Finding::error(
                            code::SEQUENCE_COMPUTED,
                            &f.origin.module,
                            format!("{}/compute/depends/{k}", f.origin.pointer),
                            format!(
                                "the stored compute {:?} reads the numbered field {number} through \
                                 {path:?}, and a number is drawn after every recompute",
                                f.name
                            ),
                        )
                        .fix(
                            "do not store the compute (a computed-on-read value may show the number), \
                             or read another field",
                        ),
                    );
                }
            }
        }
    }
}

/// The numbered field (`"model.field"`) `path` from `model` reaches, if any. A path that does not resolve
/// is `ZN-E137`'s, never this check's; `seen` stops a cycle of non-stored computes.
fn reaches(
    reg: &Registry,
    model: &Model,
    path: &str,
    seen: &mut HashSet<(String, String)>,
) -> Option<String> {
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let f = at.field(name)?;
        if let Some(number) = number_of(reg, at, f, seen) {
            return Some(number);
        }
        if segments.peek().is_some() {
            at = f.target.and_then(|t| reg.get(t))?;
        }
    }
    None
}

/// `f` itself numbered, or a non-stored compute whose own `depends` reach a numbered field.
fn number_of(
    reg: &Registry,
    model: &Model,
    f: &Field,
    seen: &mut HashSet<(String, String)>,
) -> Option<String> {
    if f.sequence.is_some() {
        return Some(format!("{}.{}", model.id, f.name));
    }
    let compute = f.compute.as_ref().filter(|c| !c.store)?;
    if !seen.insert((model.id.clone(), f.name.clone())) {
        return None;
    }
    compute
        .depends
        .iter()
        .find_map(|path| reaches(reg, model, path, seen))
}

// ── Scope fields no write moves | #558 ──

/// A reference the database sets to null when the record it points at is deleted.
fn sets_null(f: &Field) -> bool {
    matches!(
        f.kind,
        FieldKind::Ref {
            on_delete: OnDelete::SetNull,
            ..
        }
    )
}
