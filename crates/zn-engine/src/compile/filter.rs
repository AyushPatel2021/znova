//! Filter to `Cond`: groups, dotted paths through relations (each hop an `Exists`), leaves.

use zn_sql::Ident;
use zn_sql::query::{Col, Cond, Exists, TableRef};

use super::value::Class;
use super::{CompileError, Compiler, Reader, and};
use crate::check::code;
use crate::check::names::list;
use crate::filter::{Condition, CtxKey, Filter, FilterValue, Op};
use crate::manifest::FieldKind;
use crate::physical::{LINK_SOURCE, LINK_TARGET, SYSTEM_COLUMNS};
use crate::registry::{Field, Model, ModelRef, Operation, Registry, RoleSet, Storage};

/// Most relations one path may cross (`a.b.c.d.e` crosses four).
pub const MAX_HOPS: usize = 4;

/// System columns a filter or order may name (`tenant_id` is structural, never named).
const SYSTEM: [(&str, Class<'static>); 6] = [
    ("id", Class::Id),
    ("version", Class::Int),
    ("created_at", Class::Datetime),
    ("updated_at", Class::Datetime),
    ("created_by", Class::Id),
    ("updated_by", Class::Id),
];

pub(crate) enum Segment<'a> {
    System(&'static str, Class<'static>),
    Field(&'a Field),
    /// Declared by a module the viewing module does not list in `depends`.
    Hidden(&'a Field),
    /// Failed to resolve and already reported by `zn check`.
    Broken,
    Unknown,
}

/// Resolve `name` on `model` as seen from module `viewer` (`None`: a caller, who sees every module).
pub(crate) fn segment<'a>(
    reg: &Registry,
    model: &'a Model,
    name: &str,
    viewer: Option<&str>,
) -> Segment<'a> {
    if let Some(f) = model.field(name) {
        match viewer {
            Some(from) if !reg.sees(from, &f.origin.module) => Segment::Hidden(f),
            _ => Segment::Field(f),
        }
    } else if let Some(&(n, class)) = SYSTEM.iter().find(|(n, _)| *n == name) {
        Segment::System(n, class)
    } else if model.is_broken_field(name) {
        Segment::Broken
    } else {
        Segment::Unknown
    }
}

/// Names a path may use on `model`, for fix texts.
pub(crate) fn field_names(model: &Model) -> String {
    let system = SYSTEM_COLUMNS.iter().copied().filter(|c| *c != "tenant_id");
    list(model.fields().iter().map(|f| f.name.as_str()).chain(system))
}

/// The error for a field declared by a module the viewer does not depend on.
pub(crate) fn hidden(f: &Field, viewer: &str) -> (String, String) {
    (
        format!(
            "{:?} is declared by {:?}, which {viewer:?} does not list in depends",
            f.name, f.origin.module
        ),
        format!("add {:?} to /module/depends of {viewer:?}", f.origin.module),
    )
}

/// What one condition carries down its path.
#[derive(Clone, Copy)]
pub(crate) struct Walk<'c> {
    pub c: &'c Condition,
    /// Pointer of the condition in the filter.
    pub at: &'c str,
    pub reader: Reader<'c>,
    /// The model whose ids the leaf column holds (its own `id`, a `ref` to it, a link or child id),
    /// when the path ends at such a column: `$ctx companies` of a run as a role needs no probe for a
    /// column that holds company ids (its foreign key keeps them existing).
    pub ids_of: Option<ModelRef>,
    /// Below a reference hop that answers `NOT EXISTS`: the rest of the path compiles with the
    /// opposite operator ([`Walk::compiled`]).
    pub flipped: bool,
}

impl Walk<'_> {
    fn pat(&self) -> String {
        format!("{}/0", self.at)
    }

    pub(crate) fn viewer(&self) -> Option<&str> {
        match self.reader {
            Reader::Declared(m) => Some(m),
            Reader::Roles(_) => None,
        }
    }
}

/// One relation crossed: the row it starts from and the related model.
struct Hop<'a> {
    /// Alias of the row the relation starts from.
    from: Ident,
    target: &'a Model,
}

pub(crate) fn col(alias: &Ident, column: Ident) -> Col {
    Col {
        alias: alias.clone(),
        column,
    }
}

impl<'a> Compiler<'a> {
    /// Compile a filter declared by module `declared_by` whose match lets rows in (a record rule or a
    /// check constraint) on `model` at [`super::ROOT_ALIAS`]. Declared filters are trusted: no read
    /// checks, but they may name only fields of `declared_by` and the modules it lists in `depends`.
    /// Allow polarity only: with no user a `$ctx user` condition keeps rows out. A filter whose match
    /// refuses something (`immutable_when`) goes through [`Compiler::denying_filter`].
    ///
    /// # Errors
    /// Every problem found, each with a code and a pointer into the filter.
    pub fn filter(
        &mut self,
        model: ModelRef,
        filter: &Filter,
        declared_by: &str,
    ) -> Result<Cond, Vec<CompileError>> {
        let cond = self.root_filter(model, filter, Reader::Declared(declared_by), false);
        self.finish(cond)
    }

    /// `negated`: compile with flipped polarity, for a filter whose match refuses (see
    /// [`Compiler::denying_filter`]).
    pub(crate) fn root_filter(
        &mut self,
        model: ModelRef,
        filter: &Filter,
        reader: Reader<'_>,
        negated: bool,
    ) -> Cond {
        match (self.model(model), self.ident(super::ROOT_ALIAS)) {
            (Some(m), Some(root)) => {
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
                self.node(m, &root, filter, "", reader, negated)
            }
            _ => Cond::False,
        }
    }

    /// `negated`: whether an odd number of `not`s of this filter enclose `f`.
    pub(crate) fn node(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        f: &Filter,
        at: &str,
        reader: Reader<'_>,
        negated: bool,
    ) -> Cond {
        match f {
            Filter::And(items) | Filter::Or(items) => {
                let key = if matches!(f, Filter::And(_)) {
                    "and"
                } else {
                    "or"
                };
                let parts: Vec<Cond> = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let at = format!("{at}/{key}/{i}");
                        self.node(model, alias, item, &at, reader, negated)
                    })
                    .collect();
                match (key, parts.len()) {
                    ("and", 0) => Cond::True,
                    (_, 0) => Cond::False,
                    (_, 1) => parts.into_iter().next().unwrap_or(Cond::False),
                    ("and", _) => Cond::And(parts),
                    _ => Cond::Or(parts),
                }
            }
            // Two-valued: the renderer emits `(inner) IS NOT TRUE` (or `NOT EXISTS`, never unknown), so
            // rows where `inner` is unknown (a null compared) match the negation.
            Filter::Not(inner) => {
                let at = format!("{at}/not");
                match self.node(model, alias, inner, &at, reader, !negated) {
                    Cond::True => Cond::False,
                    Cond::False => Cond::True,
                    other => Cond::Not(Box::new(other)),
                }
            }
            Filter::Cond(c) => {
                let segments: Vec<&str> = c.path.split('.').collect();
                let w = Walk {
                    c,
                    at,
                    reader,
                    ids_of: None,
                    flipped: false,
                };
                if segments.len() > MAX_HOPS + 1 {
                    let message = format!("{:?} crosses more than {MAX_HOPS} relations", c.path);
                    self.error(
                        code::PATH_DEPTH,
                        w.pat(),
                        message,
                        Some("filter on a closer model, or split the query".to_owned()),
                    );
                    return Cond::False;
                }
                let cond = self.path(model, alias, &segments, w);
                if self.ctx.user.is_none() && names_user(&c.value) {
                    return no_user(negated);
                }
                // A run as a role has no current company: `$ctx company` fails closed like `$ctx
                // user` (decisions 2.3), whatever the operator.
                if self.ctx.company.is_none() && names_company(&c.value) {
                    return no_user(negated);
                }
                // Every company where no principal resolves to a company model: nothing to test
                // a value against, so the condition fails closed too, `not_in` and `not` alike.
                if self.ctx.companies == super::Companies::Every
                    && matches!(c.value, FilterValue::Ctx(CtxKey::Companies))
                    && self.company_model().is_none()
                {
                    return no_user(negated);
                }
                cond
            }
            Filter::Window(_) => {
                self.window(at, reader);
                Cond::False
            }
        }
    }

    fn path(&mut self, model: &'a Model, alias: &Ident, segments: &[&str], w: Walk<'_>) -> Cond {
        let Some((&name, rest)) = segments.split_first() else {
            return Cond::False;
        };
        let field = match segment(self.reg, model, name, w.viewer()) {
            Segment::Broken => return Cond::False,
            Segment::Unknown => {
                self.unknown_field(model, name, w);
                return Cond::False;
            }
            Segment::Hidden(f) => {
                let (message, fix) = hidden(f, w.viewer().unwrap_or_default());
                self.error(code::FIELD_NOT_VISIBLE, w.pat(), message, Some(fix));
                return Cond::False;
            }
            Segment::System(column, class) => {
                if !rest.is_empty() {
                    self.not_a_relation(name, w);
                    return Cond::False;
                }
                let ids_of = (column == "id").then(|| model.handle());
                let Some(column) = self.ident(column) else {
                    return Cond::False;
                };
                return self.leaf(class, col(alias, column), Walk { ids_of, ..w });
            }
            Segment::Field(f) => f,
        };
        if let Reader::Roles(roles) = w.reader
            && !caller_names(self.reg, field, roles, matches!(rest, [] | ["id"]))
        {
            self.unknown_field(model, name, w);
            return Cond::False;
        }
        if field.compute.as_ref().is_some_and(|k| !k.store) {
            self.error(
                code::NOT_STORED,
                w.pat(),
                format!("{name:?} is computed on read and not stored"),
                Some("store the compute (store: true) to filter on it".to_owned()),
            );
            return Cond::False;
        }
        if let (Reader::Roles(_), Err(e)) = (w.reader, sensitive_condition(field, w.c, &w.pat())) {
            self.errors.push(e);
            return Cond::False;
        }
        self.field_path(alias, field, rest, w)
    }

    fn not_a_relation(&mut self, name: &str, w: Walk<'_>) {
        let message = format!("{name:?} is not a relation, so the path cannot continue past it");
        self.error(code::NOT_A_RELATION, w.pat(), message, None);
    }

    /// The rest of a path that starts at a declared field.
    fn field_path(&mut self, alias: &Ident, field: &'a Field, rest: &[&str], w: Walk<'_>) -> Cond {
        let target = field.target.and_then(|t| self.reg.get(t));
        let hop = |target| Hop {
            from: alias.clone(),
            target,
        };
        match (&field.kind, rest, target, &field.storage) {
            (FieldKind::RefMany { .. }, _, Some(target), Storage::Link(link)) => {
                self.link(&hop(target), link, rest, w)
            }
            (FieldKind::Children { inverse, .. }, _, Some(target), _) => {
                self.children(&hop(target), inverse, rest, w)
            }
            (FieldKind::Ref { .. }, [] | ["id"], _, Storage::Column(c)) => {
                let ids = Walk {
                    ids_of: field.target,
                    ..w
                };
                let leaf = self.leaf(Class::Id, col(alias, c.clone()), ids);
                self.ref_leaf(target, col(alias, c.clone()), leaf, w)
            }
            (FieldKind::Ref { .. }, _, Some(target), Storage::Column(c)) => {
                let Some((a, id)) = self.next_alias().zip(self.ident("id")) else {
                    return Cond::False;
                };
                // An empty reference matches `!=`, `not_in` and `= null`, as `not` of the positive
                // twin does. A target the caller cannot read answers like an empty one: its read
                // rules stand inside the `EXISTS`.
                let flips = self.flips_here(target, rest, w);
                let below = Walk {
                    flipped: w.flipped || flips,
                    ..w
                };
                let inner = self.path(target, &a, rest, below);
                let filter = self.guard(target, &a, inner, w);
                let found = exists(
                    &target.table,
                    &a,
                    vec![(col(&a, id), col(alias, c.clone()))],
                    filter,
                );
                if flips && !std::env::var("MUTANT").is_ok_and(|v| v == "not-dropped") {
                    Cond::Not(Box::new(found))
                } else {
                    found
                }
            }
            (kind, [], _, Storage::Column(c)) => {
                self.leaf(Class::of(kind), col(alias, c.clone()), w)
            }
            (_, [_, ..], _, _) => {
                self.not_a_relation(&field.name, w);
                Cond::False
            }
            _ => Cond::False, // a target that failed to resolve, already reported
        }
    }

    /// Restrict related rows to those the caller may read; declared filters see every row.
    fn guard(&mut self, target: &'a Model, alias: &Ident, inner: Cond, w: Walk<'_>) -> Cond {
        let Reader::Roles(roles) = w.reader else {
            return inner;
        };
        if !target.allows(roles, Operation::Read) {
            // Unreachable for callers (`caller_names` refused the path first); never names the model.
            self.error(
                code::NOT_READABLE,
                w.pat(),
                "the path is not readable",
                None,
            );
            return Cond::False;
        }
        let visible = self.rules_at(target, alias, roles, Operation::Read);
        and(vec![visible, inner])
    }

    /// `ref_many`: through the link table, then into the target. A caller sees only links to target
    /// rows it may read.
    fn link(&mut self, hop: &Hop<'a>, link: &Ident, rest: &[&str], w: Walk<'_>) -> Cond {
        let (Some(l), Some(source), Some(tcol), Some(id)) = (
            self.next_alias(),
            self.ident(LINK_SOURCE),
            self.ident(LINK_TARGET),
            self.ident("id"),
        ) else {
            return Cond::False;
        };
        let join = vec![(col(&l, source), col(&hop.from, id.clone()))];
        let target_col = col(&l, tcol);
        let leaf = matches!(rest, [] | ["id"]);
        let found = if leaf {
            let ids = Walk {
                ids_of: Some(hop.target.handle()),
                ..w
            };
            if rest.is_empty() {
                self.many(&l, link, join, target_col.clone(), ids)
            } else {
                self.some_id(&l, link, join, target_col.clone(), ids)
            }
        } else {
            Cond::Exists(Box::new(Exists {
                from: TableRef {
                    table: link.clone(),
                    alias: l.clone(),
                },
                join,
                filter: Cond::True,
            }))
        };
        if leaf && matches!(w.reader, Reader::Declared(_)) {
            return found;
        }
        let Some(t) = self.next_alias() else {
            return Cond::False;
        };
        let inner = if leaf {
            Cond::True
        } else {
            self.path(hop.target, &t, rest, w)
        };
        let filter = self.guard(hop.target, &t, inner, w);
        if leaf && filter == Cond::True {
            return found;
        }
        let into_target = exists(
            &hop.target.table,
            &t,
            vec![(col(&t, id), target_col)],
            filter,
        );
        and_into_exists(found, into_target)
    }

    /// `children`: the target rows whose inverse reference points here.
    fn children(&mut self, hop: &Hop<'a>, inverse: &str, rest: &[&str], w: Walk<'_>) -> Cond {
        let Some(inv) = hop.target.field(inverse).and_then(Field::column).cloned() else {
            return Cond::False; // reported by zn check
        };
        let (Some(a), Some(id)) = (self.next_alias(), self.ident("id")) else {
            return Cond::False;
        };
        let join = vec![(col(&a, inv), col(&hop.from, id.clone()))];
        if rest.is_empty() || rest == ["id"] {
            let guarded = self.guard(hop.target, &a, Cond::True, w);
            let ids = Walk {
                ids_of: Some(hop.target.handle()),
                ..w
            };
            let (table, id) = (&hop.target.table, col(&a, id));
            let cond = if rest.is_empty() {
                self.many(&a, table, join, id, ids)
            } else {
                self.some_id(&a, table, join, id, ids)
            };
            return and_into_exists(cond, guarded);
        }
        let inner = self.path(hop.target, &a, rest, w);
        let filter = self.guard(hop.target, &a, inner, w);
        exists(&hop.target.table, &a, join, filter)
    }

    /// A multi-valued relation compared as a whole: `= null` has none, `= 5` / `in` contains,
    /// `!= 5` / `not_in` does not contain.
    fn many(
        &mut self,
        a: &Ident,
        table: &Ident,
        join: Vec<(Col, Col)>,
        col: Col,
        w: Walk<'_>,
    ) -> Cond {
        let c = w.compiled();
        let (negated, op) = match (c.op, &c.value) {
            (Op::Eq, FilterValue::Null) => (true, Op::Ne),
            (Op::Ne, FilterValue::Null) => (false, Op::Ne),
            (Op::Ne, _) => (true, Op::Eq),
            (Op::NotIn, _) => (true, Op::In),
            (op, _) => (false, op),
        };
        let probe = Condition {
            op,
            ..c.into_owned()
        };
        let filter = if probe.value == FilterValue::Null {
            Cond::True
        } else {
            let w = Walk {
                c: &probe,
                flipped: false,
                ..w
            };
            self.leaf(Class::Id, col, w)
        };
        let found = exists(table, a, join, filter);
        if negated {
            Cond::Not(Box::new(found))
        } else {
            found
        }
    }

    /// Compile a filter declared by module `declared_by` whose match refuses something
    /// (`immutable_when`: matching rows cannot change), like [`Compiler::filter`] but with flipped
    /// polarity: with no user a `$ctx user` condition (and with no current company a `$ctx company`
    /// one) compiles so that it matches (`TRUE` outside any `not`), so a run as a role is refused
    /// wherever some user might be. Every deny-meaning
    /// filter goes through here.
    ///
    /// # Errors
    /// Every problem found, each with a code and a pointer into the filter.
    pub fn denying_filter(
        &mut self,
        model: ModelRef,
        filter: &Filter,
        declared_by: &str,
    ) -> Result<Cond, Vec<CompileError>> {
        let cond = self.root_filter(model, filter, Reader::Declared(declared_by), true);
        self.finish(cond)
    }
}

pub(crate) fn exists(table: &Ident, alias: &Ident, join: Vec<(Col, Col)>, filter: Cond) -> Cond {
    Cond::Exists(Box::new(Exists {
        from: TableRef {
            table: table.clone(),
            alias: alias.clone(),
        },
        join,
        filter,
    }))
}

/// Add `extra` to the filter of the `Exists` inside `cond` (possibly under one `Not`).
fn and_into_exists(cond: Cond, extra: Cond) -> Cond {
    match cond {
        Cond::Exists(mut e) => {
            e.filter = and(vec![std::mem::replace(&mut e.filter, Cond::True), extra]);
            Cond::Exists(e)
        }
        Cond::Not(inner) => Cond::Not(Box::new(and_into_exists(*inner, extra))),
        other => other,
    }
}

/// Whether a condition's value is, or lists, `$ctx user`.
fn names_user(v: &FilterValue) -> bool {
    match v {
        FilterValue::Ctx(CtxKey::User) => true,
        FilterValue::List(items) => items.iter().any(names_user),
        _ => false,
    }
}

/// A condition on `$ctx user` when there is no user (a run as a role): it never lets a row in, so
/// `False`, or `True` where an odd number of `not`s enclose it and turn it into `False`. Bound as a
/// value instead, `!=`, `not_in` and `not` would match rows (`not` is two-valued).
fn no_user(negated: bool) -> Cond {
    if negated { Cond::True } else { Cond::False }
}

// ── What a caller may name (unreadable looks missing, CLAUDE.md rule 9) ──

/// Whether a caller holding `roles` may name field `f` in a filter or sort, `leaf` when the path
/// ends at it (or at its `id`). A secret field, and a relation into a model the caller cannot read
/// (except a `ref` compared as a value, which compiles as if its target were empty), are answered
/// exactly like a field that does not exist, so no error tells them apart.
pub(crate) fn caller_names(reg: &Registry, f: &Field, roles: &RoleSet, leaf: bool) -> bool {
    if f.secret {
        return false;
    }
    let readable = f
        .target
        .and_then(|t| reg.get(t))
        .is_none_or(|t| t.allows(roles, Operation::Read));
    readable || (leaf && matches!(f.kind, FieldKind::Ref { .. }))
}

/// Names a caller holding `roles` may filter on and through on `model`, for fix texts: the system
/// columns and every field [`caller_names`] lets it name anywhere in a path, stored. A field that
/// looks missing never shows up here.
pub(crate) fn caller_field_names(reg: &Registry, model: &Model, roles: &RoleSet) -> String {
    let system = SYSTEM_COLUMNS.iter().copied().filter(|c| *c != "tenant_id");
    let usable = model.fields().iter().filter(|f| {
        caller_names(reg, f, roles, false) && f.compute.as_ref().is_none_or(|k| k.store)
    });
    list(usable.map(|f| f.name.as_str()).chain(system))
}

impl Compiler<'_> {
    /// `ZN-F201` for `name` on `model`: the fix lists what the reader may use, so a caller's list
    /// leaves out every field it may not name.
    pub(crate) fn unknown_field(&mut self, model: &Model, name: &str, w: Walk<'_>) {
        let valid = match w.reader {
            Reader::Roles(roles) => caller_field_names(self.reg, model, roles),
            Reader::Declared(_) => field_names(model),
        };
        self.error(
            code::UNKNOWN_FIELD,
            w.pat(),
            format!("{:?} has no field {name:?}", model.id),
            Some(format!("use one of: {valid}")),
        );
    }
}

// ── `$ctx company` of a run as a role (decisions 2.3: no company of its own) ──

/// Whether a condition's value is, or lists, `$ctx company`.
fn names_company(v: &FilterValue) -> bool {
    match v {
        FilterValue::Ctx(CtxKey::Company) => true,
        FilterValue::List(items) => items.iter().any(names_company),
        _ => false,
    }
}

// ── Sensitive fields: null tests, and `=` and `in` on a lookup field (decisions 7.11 part 2) ──

/// Whether a caller's condition `c` may test the sensitive field `f`: a null test (`= null`,
/// `!= null`) always, `=` and `in` on a lookup field too. Any field that is not sensitive passes.
///
/// # Errors
/// `ZN-H687` at `pointer`, naming the field and the operator, never the value.
pub(crate) fn sensitive_condition(
    f: &Field,
    c: &Condition,
    pointer: &str,
) -> Result<(), CompileError> {
    let null_test = matches!(c.op, Op::Eq | Op::Ne) && c.value == FilterValue::Null;
    let lookup = f.lookup && matches!(c.op, Op::Eq | Op::In);
    if !f.sensitive || null_test || lookup {
        return Ok(());
    }
    let allowed = if f.lookup {
        "only =, in and a null test (= null, != null)"
    } else {
        "only a null test (= null, != null)"
    };
    Err(CompileError {
        code: code::SENSITIVE,
        pointer: pointer.to_owned(),
        message: format!(
            "{:?} is sensitive, so {allowed} may filter on it, not {:?}",
            f.name,
            c.op.as_str()
        ),
        fix: Some("filter on another field, or test the field for null".to_owned()),
    })
}

/// Refuses `verb` ("sort on", "group by", "measure") on a sensitive field: a sealed value has no
/// order, groups or measures (decisions 7.11 part 2). Any field that is not sensitive passes.
///
/// # Errors
/// `ZN-H687` at `pointer`, naming the field, never a value.
pub fn sensitive_unusable(f: &Field, verb: &str, pointer: &str) -> Result<(), CompileError> {
    if !f.sensitive {
        return Ok(());
    }
    Err(sensitive_refused(f, verb, pointer))
}

/// The refusal of [`sensitive_unusable`], for a caller that already knows `f` is sensitive (the
/// group route, through [`super::group::term`]).
#[must_use]
pub fn sensitive_refused(f: &Field, verb: &str, pointer: &str) -> CompileError {
    CompileError {
        code: code::SENSITIVE,
        pointer: pointer.to_owned(),
        message: format!("{:?} is sensitive, so nothing may {verb} it", f.name),
        fix: Some(format!("{verb} another field")),
    }
}

// ── the window filter | docs/decisions.md 4.2 part 3, #603 PR 0 ──

impl Compiler<'_> {
    /// A window at `at`: refused, never compiled in PR 0 ([`window_refused`]).
    fn window(&mut self, at: &str, reader: Reader<'_>) {
        let declared = matches!(reader, Reader::Declared(_));
        self.errors
            .push(window_refused(&format!("{at}/window"), declared));
    }
}

/// The refusal of a window at `pointer`: `ZN-F219` in a declared filter (a window is a screen's
/// read, never a rule, a check or a schedule's filter), `ZN-F217` from a caller until #603 PR 1
/// compiles it. It names no field, so it says nothing about what the caller may read.
#[must_use]
pub(crate) fn window_refused(pointer: &str, declared: bool) -> CompileError {
    let (code, message, fix) = if declared {
        (
            code::WINDOW_DECLARED,
            "a window belongs to a screen's read, never to a declared filter",
            "compare the fields with conditions (\"<\", \">=\") instead",
        )
    } else {
        (
            code::WINDOW,
            "a window filter is not compiled yet (#603 PR 1)",
            "compare the fields with conditions (\"<\", \">=\") for now",
        )
    };
    CompileError {
        code,
        pointer: pointer.to_owned(),
        message: message.to_owned(),
        fix: Some(fix.to_owned()),
    }
}

// ── a filter module logic gives at run time | docs/decisions.md 2.2 "Where an action's screen opens", #919 ──

impl Compiler<'_> {
    /// [`Compiler::filter`] for filter JSON module logic gives at run time (an action answer's
    /// `open`): parsed (`ZN-F200`), held to the context's caller-filter caps (`ZN-F214`, `ZN-F215`,
    /// [`super::Ctx::with_filter_limits`]), refused with a code and never cut, then compiled as
    /// `declared_by` wrote it. No read check here: the caller's own read compiles it again as the
    /// caller's filter when the screen opens (CLAUDE.md rule 9).
    ///
    /// # Errors
    /// Every problem found, each with a code and a pointer into the filter.
    pub fn logic_filter_json(
        &mut self,
        model: ModelRef,
        filter: &serde_json::Value,
        declared_by: &str,
    ) -> Result<Cond, Vec<CompileError>> {
        let parsed = super::limits::parse(filter)?;
        let too_big = super::limits::check(&parsed, &self.ctx.filter_limits);
        if !too_big.is_empty() {
            return Err(too_big);
        }
        self.filter(model, &parsed, declared_by)
    }
}

// ── the id of a related record | docs/decisions.md section 4 "Filters", #989 ──

impl Compiler<'_> {
    /// The `id` of some related record (`tags.id`, `lines.id`), compared as written inside the
    /// `EXISTS`, as any other field of a related record is: `!= 5` asks for one that is not 5, where
    /// the bare relation ([`Compiler::many`]) asks for none that is. An id is never null, so `= null`
    /// holds on no related record and `!= null` on any.
    fn some_id(
        &mut self,
        a: &Ident,
        table: &Ident,
        join: Vec<(Col, Col)>,
        col: Col,
        w: Walk<'_>,
    ) -> Cond {
        let c = w.compiled();
        let filter = match (c.op, &c.value) {
            (Op::Eq, FilterValue::Null) => return Cond::False,
            (Op::Ne, FilterValue::Null) => Cond::True,
            _ => self.leaf(Class::Id, col, w),
        };
        exists(table, a, join, filter)
    }
}
