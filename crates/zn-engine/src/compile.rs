//! Compiles filters, access rules and sort orders against the [`Registry`] into the query model of
//! `zn-sql`. One compiler serves every channel (UI, API, MCP, chat, realtime, export, search, jobs), so
//! a caller cannot reach rows or fields another channel would hide.
//!
//! - The root table of a statement is aliased [`ROOT_ALIAS`] (`t0`); every related table a path
//!   reaches gets the next alias (`t1`, `t2`, ...) inside an `Exists`.
//! - Callers have exactly one entry: [`Compiler::scope`] (or [`Compiler::scope_json`]) compiles the
//!   access rules and the caller's own filter together, and [`Compiler::order`] takes the [`Scope`] it
//!   returns. A caller may filter or sort only on fields it can read: every model along a path must be
//!   readable and no field may be secret; related rows are also cut to those its record rules let it
//!   read, and a `ref` value naming a target it cannot read compares as empty. Sorting on a `ref`
//!   needs every target readable, and a channel grouping on a `ref` must ask
//!   [`Compiler::sees_every_target_of`] first. Caller filters are capped in size
//!   ([`MAX_FILTER_NODES`], [`MAX_LIST_VALUES`]).
//! - Declared filters (record rules, constraints, `immutable_when`) are trusted and compile through
//!   [`Compiler::filter`] with the declaring module: no read checks, but they see only fields declared
//!   by that module or the modules it lists in `depends`.
//! - Errors are collected, not stopped at the first, and carry `ZN-F2xx` codes and JSON pointers into
//!   the filter (or the order list).

mod access;
mod date;
mod days;
mod filter;
mod limits;
mod order;
mod refs;
mod value;

use std::fmt;

use zn_sql::Ident;
use zn_sql::query::Cond;

pub use date::{Date, parse_date};
pub(crate) use filter::field_names;
pub(crate) use value::{is_decimal, is_timestamp};

use crate::check::code;
use crate::registry::{ModelRef, Registry, RoleSet};

/// Alias of the statement's own table.
pub const ROOT_ALIAS: &str = "t0";

/// Values a filter's placeholders resolve to for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ctx {
    /// `{"$ctx": "user"}`: the calling user's id.
    pub user: i64,
    /// `{"$ctx": "company"}`: the company the user works in now.
    pub company: i64,
    /// `{"$ctx": "companies"}`: every company the user may work in.
    pub companies: Vec<i64>,
    /// `{"$ctx": "tenant"}`.
    pub tenant: i64,
    /// What `{"$date": "today"}` means, in the user's time zone.
    pub today: Date,
    /// The user's offset from UTC on `today`, for `$date` compared with a datetime (local midnight).
    pub utc_offset_minutes: i16,
}

/// Most groups and conditions one caller filter may hold.
pub const MAX_FILTER_NODES: usize = 200;
/// Most values one `in` / `not_in` list of a caller filter may hold.
pub const MAX_LIST_VALUES: usize = 1000;
/// Most list values one caller filter may hold in total, so a statement stays far below Postgres'
/// 65535 bound parameters.
pub const MAX_FILTER_VALUES: usize = 5000;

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
}

impl<'a> Compiler<'a> {
    #[must_use]
    pub fn new(reg: &'a Registry, ctx: &'a Ctx) -> Self {
        Self {
            reg,
            ctx,
            next_alias: 1,
            errors: Vec::new(),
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
