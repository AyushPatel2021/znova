//! Compiles filters, access rules and sort orders against the [`Registry`] into the query model of
//! `zn-sql`. One compiler serves every channel (UI, API, MCP, chat, realtime, export, search, jobs), so
//! a caller cannot reach rows or fields another channel would hide.
//!
//! - The root table of a statement is aliased [`ROOT_ALIAS`] (`t0`); every related table a path
//!   reaches gets the next alias (`t1`, `t2`, ...) inside an `Exists`.
//! - Callers have exactly one entry: [`Compiler::scope`] (or [`Compiler::scope_json`]) compiles the
//!   access rules and the caller's own filter together, and [`Compiler::order`] takes the [`Scope`] it
//!   returns. A caller may filter or sort only on fields it can read: every model along a path must be
//!   readable and every field one [`crate::rights`] lets it read; related rows are also cut to those its record rules let it
//!   read, and a `ref` value naming a target it cannot read compares as empty. Sorting on a `ref`
//!   needs every target readable, and a channel grouping on a `ref` must ask
//!   [`Compiler::sees_every_target_of`] first. Caller filters are capped in size by the caller's
//!   [`FilterLimits`] (operator settings, [`MAX_FILTER_NODES`], [`MAX_LIST_VALUES`] and
//!   [`MAX_FILTER_VALUES`] by default).
//! - Declared filters are trusted and compile with the declaring module: no read checks, but they see
//!   only fields declared by that module or the modules it lists in `depends`. A filter whose match
//!   lets rows in (record rules, check constraints) goes through [`Compiler::filter`]; one whose match
//!   refuses (`immutable_when`) through [`Compiler::denying_filter`].
//! - With no user ([`Ctx::user`] `None`, a run as a role, built only by [`Ctx::role_run`]) a condition
//!   comparing with `$ctx user` never binds a value and always fails closed: in an allowing filter it
//!   compiles to `False`, or to `True` under an odd number of `not`s so that the negation is `False`;
//!   a denying filter flips that, so the condition refuses. Every operator alike, so `!=` and
//!   `not_in` cannot widen access. `not` of a constant folds to the other constant. A run as a role
//!   has no current company either ([`Ctx::company`] `None`): `$ctx company` fails closed the same
//!   way.
//! - A run as a role works in every company of its tenant ([`CompanyScope::Every`]) without listing
//!   them: `in $ctx companies` compiles to an `EXISTS` on the company table (the record still exists),
//!   `not_in` to its negation or a null, so no statement reads or binds the companies.
//! - Errors are collected, not stopped at the first, and carry `ZN-F2xx` codes and JSON pointers into
//!   the filter (or the order list).

mod access;
mod date;
mod days;
mod filter;
mod flip;
mod formula;
mod limits;
mod order;
mod refs;
mod value;
// Appended: the group route's groupable rule, shared with zn check (docs/decisions.md 4.2 part 11.5).
pub mod group;

use std::borrow::Cow;
use std::fmt;

use zn_sql::Ident;
use zn_sql::query::Cond;

pub use date::{Date, parse_date};
pub(crate) use filter::field_names;
pub(crate) use filter::window_refused;
pub use filter::{sensitive_refused, sensitive_unusable};
// Which conditions compile as `not` of their positive twin, also for the declared paths' indexes.
pub(crate) use flip::{Step, flips, keeps_empty};
pub(crate) use formula::money_read;
pub(crate) use value::{int_text, is_decimal};
// The RFC 3339 instant check, also for the audit read's time range (docs/decisions.md 7.7).
pub use value::is_timestamp;

use crate::check::code;
use crate::registry::{ModelRef, Registry, RoleSet};

/// Alias of the statement's own table.
pub const ROOT_ALIAS: &str = "t0";

/// Values a filter's placeholders resolve to for one request. Sealed: built only by
/// [`Ctx::for_user`] (a caller with a user) or [`Ctx::role_run`] (a run as a role), read through its
/// accessors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ctx {
    /// `{"$ctx": "user"}`: the calling user's id; `None` for a run as a role ([`Ctx::role_run`]). Then
    /// every condition comparing with `$ctx user` fails closed, whatever its operator and however
    /// many `not`s enclose it (see the module docs).
    pub(crate) user: Option<i64>,
    /// `{"$ctx": "company"}`: the company the user works in now; `None` for a run as a role, which
    /// works in no company of its own (every condition on `$ctx company` fails closed, like `$ctx
    /// user`).
    pub(crate) company: Option<i64>,
    /// `{"$ctx": "companies"}`: every company the user may work in, or every company of the tenant
    /// for a run as a role.
    pub(crate) companies: Companies,
    /// `{"$ctx": "tenant"}`.
    pub(crate) tenant: i64,
    /// What `{"$date": "today"}` means, in the user's time zone.
    pub(crate) today: Date,
    /// The user's IANA time zone ([`UTC`] for a run as a role): a date compared with a datetime
    /// means its local midnight in this zone, each date in the offset it has that day, resolved by
    /// Postgres (`zn_sql::query::Cond::Local`; docs/decisions.md 7.1 "A date's midnight in its own
    /// offset"). zn-server passes only a name its zone table knows, else `UTC`. Borrowed for `UTC`,
    /// so the contexts a registry load builds allocate nothing for it.
    pub(crate) zone: Cow<'static, str>,
    /// Above this many `companies`, a caller with a user compiles `$ctx companies` to a membership
    /// `EXISTS` on the principal's company links instead of one bound array
    /// ([`Ctx::with_inline_companies`], [`INLINE_COMPANIES`] by default).
    pub(crate) inline_companies: usize,
    /// How large a caller filter may be ([`Ctx::with_filter_limits`], [`FilterLimits::default`]).
    pub(crate) filter_limits: FilterLimits,
}

/// [`Ctx::with_inline_companies`] by default: up to this many companies are bound as one array.
pub const INLINE_COMPANIES: usize = 1000;

/// The zone of a run as a role, and of a user whose zone is unknown ([`Ctx::zone`]).
pub const UTC: &str = "UTC";

/// What `{"$ctx": "companies"}` holds (owned, inside [`Ctx`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Companies {
    /// A user's companies, never empty.
    Listed(Vec<i64>),
    /// Every company of the tenant, never listed (a run as a role).
    Every,
}

/// What `{"$ctx": "companies"}` means for a caller ([`Ctx::companies`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanyScope<'a> {
    /// The user's companies, never empty.
    Listed(&'a [i64]),
    /// Every company of the tenant (a run as a role), as many as there are, read by no statement:
    /// the compiler tests each value against the company table itself.
    Every,
}

/// Most groups and conditions one caller filter may hold.
pub const MAX_FILTER_NODES: usize = 200;
/// How many `follow` hops access goes through (a line follows its order, the order its project, ...);
/// `zn check` refuses longer chains (`ZN-E231`), and the compiler denies past it.
pub const MAX_FOLLOW: usize = 4;
/// Most values one `in` / `not_in` list of a caller filter may hold.
pub const MAX_LIST_VALUES: usize = 1000;
/// Most list values one caller filter may hold in total. Each list binds as one array parameter, so
/// values bound the request and the compile work, not the statement's parameters.
pub const MAX_FILTER_VALUES: usize = 5000;
/// The largest `ZN_FILTER_NODES` an operator may set: a comparison binds one parameter and a list
/// one array, so a filter this large stays inside the wire protocol's 65,535 bound parameters on
/// every route that takes one (zn-server's `the_largest_filter_settings_run_on_every_route`).
pub const MAX_FILTER_NODES_SETTING: usize = 10_000;
/// The largest `ZN_FILTER_VALUES` (and so `ZN_FILTER_LIST_VALUES`) an operator may set. Values do not
/// count against the bound parameters (one array per list); the ceiling bounds the compile work and
/// the request (30,000 values are a few hundred KB of JSON).
pub const MAX_FILTER_VALUES_SETTING: usize = 30_000;

/// How large one caller filter may be (CLAUDE.md rule 18: protection limits are operator settings,
/// refused with a code, never cut). Each is at least 1. The server's settings keep `list_values` at
/// most `values`; a value built here with a larger `list_values` is still bounded by `values`, the
/// total check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterLimits {
    /// `ZN_FILTER_NODES`: most groups and conditions (`ZN-F214` above it).
    pub nodes: usize,
    /// `ZN_FILTER_LIST_VALUES`: most values of one `in` / `not_in` list (`ZN-F215` above it).
    pub list_values: usize,
    /// `ZN_FILTER_VALUES`: most list values of the whole filter (`ZN-F215` above it).
    pub values: usize,
}

impl FilterLimits {
    /// [`MAX_FILTER_NODES`], [`MAX_LIST_VALUES`] and [`MAX_FILTER_VALUES`].
    pub const DEFAULT: FilterLimits = FilterLimits {
        nodes: MAX_FILTER_NODES,
        list_values: MAX_LIST_VALUES,
        values: MAX_FILTER_VALUES,
    };
}

impl Default for FilterLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Who a filter or order is compiled for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Reader<'a> {
    /// A filter declared by this module: trusted (no read checks), and it sees only fields declared by
    /// the module itself or the modules it lists in `depends`.
    Declared(&'a str),
    /// A caller holding these roles: paths and sorts need read access.
    Roles(&'a RoleSet),
}

/// One problem in a filter or order, with a JSON pointer into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub code: &'static str,
    /// Into the filter (`/and/1/0`) or the order list (`/0/field`); empty for the whole input.
    pub pointer: String,
    pub message: String,
    pub fix: Option<String>,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.pointer.is_empty() {
            "/"
        } else {
            &self.pointer
        };
        write!(f, "{} at {at}: {}", self.code, self.message)?;
        if let Some(fix) = &self.fix {
            write!(f, " ({fix})")?;
        }
        Ok(())
    }
}

impl std::error::Error for CompileError {}

/// The outcome of an access compile.
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
    /// No role of the caller has the model-level right. Reads treat the model as not found.
    Deny,
    /// The rows the caller may touch.
    Allow(Scope),
}

/// Rows of one model a caller may touch for one operation, and the roles that earned them. Sorting
/// for a caller needs one, so every caller path goes through [`Compiler::scope`].
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    /// Record rules and the caller's own filter, on [`ROOT_ALIAS`].
    pub rows: Cond,
    model: ModelRef,
    roles: RoleSet,
}

impl Scope {
    #[must_use]
    pub fn model(&self) -> ModelRef {
        self.model
    }
}

/// Compiles for one statement: aliases are unique across everything compiled with the same value.
pub struct Compiler<'a> {
    reg: &'a Registry,
    ctx: &'a Ctx,
    next_alias: usize,
    errors: Vec<CompileError>,
    /// `follow` hops entered while compiling access (bounded by [`MAX_FOLLOW`]).
    follow_depth: usize,
}

impl<'a> Compiler<'a> {
    #[must_use]
    pub fn new(reg: &'a Registry, ctx: &'a Ctx) -> Self {
        Self {
            reg,
            ctx,
            next_alias: 1,
            errors: Vec::new(),
            follow_depth: 0,
        }
    }

    fn error(
        &mut self,
        code: &'static str,
        pointer: impl Into<String>,
        message: impl Into<String>,
        fix: Option<String>,
    ) {
        self.errors.push(CompileError {
            code,
            pointer: pointer.into(),
            message: message.into(),
            fix,
        });
    }

    /// A name the compiler itself makes; `None` (with an internal error) only if that invariant broke.
    fn ident(&mut self, name: &str) -> Option<Ident> {
        match Ident::new(name) {
            Ok(i) => Some(i),
            Err(e) => {
                self.error(
                    code::INTERNAL,
                    "",
                    format!("internal name {name:?}: {e}"),
                    None,
                );
                None
            }
        }
    }

    fn next_alias(&mut self) -> Option<Ident> {
        let n = self.next_alias;
        self.next_alias += 1;
        self.ident(&format!("t{n}"))
    }

    fn model(&mut self, model: ModelRef) -> Option<&'a crate::registry::Model> {
        let found = self.reg.get(model);
        if found.is_none() {
            self.error(
                code::INTERNAL,
                "",
                "model handle from another registry",
                None,
            );
        }
        found
    }

    /// The collected errors, or `ok` when there are none.
    fn finish<T>(&mut self, ok: T) -> Result<T, Vec<CompileError>> {
        if self.errors.is_empty() {
            Ok(ok)
        } else {
            Err(std::mem::take(&mut self.errors))
        }
    }
}

/// `And` of the parts: `False` if any part is, without `True` parts, one part alone, or `True`.
pub(crate) fn and(parts: Vec<Cond>) -> Cond {
    if parts.contains(&Cond::False) {
        return Cond::False;
    }
    let mut parts: Vec<Cond> = parts.into_iter().filter(|c| *c != Cond::True).collect();
    match parts.len() {
        0 => Cond::True,
        1 => parts.pop().unwrap_or(Cond::True),
        _ => Cond::And(parts),
    }
}

/// `Or` of the parts: `True` if any part is, without `False` parts, one part alone, or `False`.
pub(crate) fn or(parts: Vec<Cond>) -> Cond {
    if parts.contains(&Cond::True) {
        return Cond::True;
    }
    let mut parts: Vec<Cond> = parts.into_iter().filter(|c| *c != Cond::False).collect();
    match parts.len() {
        0 => Cond::False,
        1 => parts.pop().unwrap_or(Cond::False),
        _ => Cond::Or(parts),
    }
}

impl Ctx {
    /// The `Ctx` for a run as a role (a schedule; `docs/decisions.md` sections 2.3 and 7.1): no user,
    /// so `$ctx user` matches nothing; no current company, so `$ctx company` matches nothing either
    /// (a stand-in id would let `!=` and `not_in` match rows); every company of the tenant
    /// ([`CompanyScope::Every`]), never read or listed; `today` and the zone in UTC. With
    /// [`Ctx::for_user`] the only constructor. Its filter limits are [`FilterLimits::DEFAULT`]: a role
    /// run compiles filters from module code. A role run that takes a filter a user supplied must
    /// apply the operator's with [`Ctx::with_filter_limits`].
    #[must_use]
    pub fn role_run(tenant: i64, today: Date) -> Ctx {
        Ctx {
            user: None,
            company: None,
            companies: Companies::Every,
            tenant,
            today,
            zone: Cow::Borrowed(UTC),
            inline_companies: INLINE_COMPANIES,
            filter_limits: FilterLimits::DEFAULT,
        }
    }

    /// The `Ctx` for a caller with a user (zn-server builds it from the principal, decisions 7.1):
    /// `today` in the user's time zone `zone`, an IANA name the database knows: take it only from the
    /// database's zone table (zn-server checks the principal's `tz` there, else passes [`UTC`]), since
    /// an unchecked name reaches Postgres in every day filter and fails there as 22023, a 500. `None`
    /// when `companies` is empty or does not hold `company`: a current company the user does not work
    /// in, or a stand-in for none, would let `$ctx company` reach rows of another company (`!=` and
    /// `not_in` most of all), so such a caller fails closed. With [`Ctx::role_run`] the only constructor.
    #[must_use]
    pub fn for_user(
        tenant: i64,
        user: i64,
        company: i64,
        companies: Vec<i64>,
        today: Date,
        zone: String,
    ) -> Option<Ctx> {
        if !companies.contains(&company) {
            return None;
        }
        Some(Ctx {
            user: Some(user),
            company: Some(company),
            companies: Companies::Listed(companies),
            tenant,
            today,
            zone: Cow::Owned(zone),
            inline_companies: INLINE_COMPANIES,
            filter_limits: FilterLimits::DEFAULT,
        })
    }

    /// `{"$ctx": "user"}`; `None` for a run as a role.
    #[must_use]
    pub fn user(&self) -> Option<i64> {
        self.user
    }

    /// `{"$ctx": "company"}`: the company worked in now, always one of [`Ctx::companies`]; `None` for
    /// a run as a role.
    #[must_use]
    pub fn company(&self) -> Option<i64> {
        self.company
    }

    /// `{"$ctx": "companies"}`: the user's companies (never empty), or every company of the tenant
    /// for a run as a role.
    #[must_use]
    pub fn companies(&self) -> CompanyScope<'_> {
        match &self.companies {
            Companies::Listed(ids) => CompanyScope::Listed(ids),
            Companies::Every => CompanyScope::Every,
        }
    }

    /// `{"$ctx": "tenant"}`.
    #[must_use]
    pub fn tenant(&self) -> i64 {
        self.tenant
    }

    /// What `{"$date": "today"}` means.
    #[must_use]
    pub fn today(&self) -> Date {
        self.today
    }

    /// The caller's IANA time zone, [`UTC`] for a run as a role: where a date's midnight is.
    #[must_use]
    pub fn zone(&self) -> &str {
        &self.zone
    }

    /// The same caller with `$ctx companies` bound as one array only up to `max` companies; above it
    /// a caller with a user compiles `in` / `not_in $ctx companies` to a membership `EXISTS` on the
    /// principal's company links (`docs/decisions.md` 7.1, no cap on a user's companies). The rows
    /// are the same: the principal's companies are exactly those links (the array as read up to the
    /// principal cache's bound before, the links as they are now). A run as a role lists no companies
    /// and is never linked: its `$ctx companies` is the company table itself.
    #[must_use]
    pub fn with_inline_companies(mut self, max: usize) -> Ctx {
        self.inline_companies = max;
        self
    }

    /// Whether `$ctx companies` compiles to the membership `EXISTS` for this caller.
    #[must_use]
    pub fn companies_linked(&self) -> bool {
        self.user.is_some()
            && matches!(&self.companies, Companies::Listed(ids) if ids.len() > self.inline_companies)
    }

    /// The same caller with the operator's caller filter limits (`ZN_FILTER_NODES`,
    /// `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`; CLAUDE.md rule 18).
    #[must_use]
    pub fn with_filter_limits(mut self, limits: FilterLimits) -> Ctx {
        self.filter_limits = limits;
        self
    }

    /// The caller filter limits this caller compiles under.
    #[must_use]
    pub fn filter_limits(&self) -> FilterLimits {
        self.filter_limits
    }
}
