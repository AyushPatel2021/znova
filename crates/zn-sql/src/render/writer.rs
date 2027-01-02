//! SQL text plus parameters under construction, and the alias scope that columns resolve against.

use std::collections::HashMap;

use crate::error::RenderError;
use crate::ident::Ident;
use crate::param::Kind;
use crate::query::{Col, Statement, Value};

/// Most parameters one statement may bind (the Bind message counts them in 16 bits).
pub const MAX_PARAMS: usize = 65_535;

/// The tenant is always the first parameter.
pub(crate) const TENANT: &str = "$1::int8";

pub(crate) struct Writer {
    pub(crate) sql: String,
    params: Vec<Option<Value>>,
    /// Aliases visible to column references, outermost first.
    scope: Vec<Ident>,
    /// Fenced formula subqueries opened so far (`"zn$e<k>"`, `"zn$f<k>"`, from 1).
    fences: usize,
    /// While set, [`Writer::value`] and [`Writer::array`] bind each distinct value once and write
    /// its placeholder again for an equal one: the cursor values of a keyset read as branches and
    /// every value of a filter read as one branch per arm (`render::read`).
    reuse: bool,
    /// The values bound while `reuse` was set, by their cast, whether an array, and the text sent
    /// for them (every parameter goes out as text, cast in the statement), with their parameter
    /// numbers. Equal keys are equal binds; two spellings of one value (`1.0` and `1.00` as
    /// `numeric`) only miss a share. A map, so a lookup stays constant at any filter size (#666:
    /// the linear scan was arms times values squared at the largest `ZN_FILTER_NODES`).
    reused: HashMap<(&'static str, bool, String), usize>,
    /// Whether the statement neither locks nor writes a row ([`Writer::for_read`]).
    read_only: bool,
}

impl Writer {
    pub(crate) fn new(tenant: i64) -> Self {
        Self {
            sql: String::with_capacity(256),
            params: vec![Some(Value::Int(tenant))],
            scope: Vec::new(),
            fences: 0,
            reuse: false,
            reused: HashMap::new(),
            read_only: false,
        }
    }

    pub(crate) fn push(&mut self, s: &str) {
        self.sql.push_str(s);
    }

    pub(crate) fn ident(&mut self, i: &Ident) {
        self.sql.push('"');
        self.sql.push_str(i.as_str());
        self.sql.push('"');
    }

    /// Binds `v` and writes `$n::<its type>`; while [`Writer::reuse_values`] is on, an equal value
    /// bound under it before writes that one's placeholder instead.
    pub(crate) fn value(&mut self, v: &Value) {
        self.shared(v.clone(), Kind::of(v).cast(), false, "");
    }

    /// Binds the array literal `v` and writes `$n::<cast>[]<suffix>`, sharing an equal array's
    /// placeholder like [`Writer::value`] while [`Writer::reuse_values`] is on: an `in` list or a
    /// row membership's column, which each arm of a page read as branches holds again.
    pub(crate) fn array(&mut self, v: Value, cast: &'static str, suffix: &str) {
        self.shared(v, cast, true, suffix);
    }

    /// [`Writer::value`] and [`Writer::array`]: `$n::<cast>[[]]<suffix>`, `n` an earlier
    /// parameter's when reuse is on and one was bound equal under the same cast.
    fn shared(&mut self, v: Value, cast: &'static str, array: bool, suffix: &str) {
        let brackets = if array { "[]" } else { "" };
        let n = if self.reuse {
            let next = self.params.len() + 1;
            let n = *self
                .reused
                .entry((cast, array, crate::param::text(&v)))
                .or_insert(next);
            if n == next {
                self.params.push(Some(v));
            }
            n
        } else {
            self.params.push(Some(v));
            self.params.len()
        };
        self.sql.push('$');
        self.sql.push_str(&n.to_string());
        self.sql.push_str("::");
        self.sql.push_str(cast);
        self.sql.push_str(brackets);
        self.sql.push_str(suffix);
    }

    /// Binds `v` and writes `$n::<cast><suffix>`, e.g. an array literal cast to `int8[]`.
    pub(crate) fn bound(&mut self, v: Value, cast: &str, suffix: &str) {
        self.params.push(Some(v));
        self.sql.push('$');
        self.sql.push_str(&self.params.len().to_string());
        self.sql.push_str("::");
        self.sql.push_str(cast);
        self.sql.push_str(suffix);
    }

    /// Opens a table alias; it must not shadow one already in scope.
    pub(crate) fn enter(&mut self, alias: &Ident) -> Result<(), RenderError> {
        if self.scope.contains(alias) {
            return Err(RenderError::DuplicateName(alias.as_str().to_owned()));
        }
        self.scope.push(alias.clone());
        Ok(())
    }

    pub(crate) fn leave(&mut self) {
        self.scope.pop();
    }

    /// The alias opened last.
    pub(crate) fn current(&self) -> Option<&Ident> {
        self.scope.last()
    }

    /// Writes `"alias"."column"` after checking the alias is in scope.
    pub(crate) fn col(&mut self, c: &Col) -> Result<(), RenderError> {
        if !self.scope.contains(&c.alias) {
            return Err(RenderError::UnknownAlias(c.alias.as_str().to_owned()));
        }
        self.ident(&c.alias);
        self.sql.push('.');
        self.ident(&c.column);
        Ok(())
    }

    /// `"alias"."tenant_id" = $1::int8`.
    pub(crate) fn tenant_filter(&mut self, alias: &Ident) {
        self.ident(alias);
        self.push(".\"tenant_id\" = ");
        self.push(TENANT);
    }

    pub(crate) fn finish(self) -> Result<Statement, RenderError> {
        if self.params.len() > MAX_PARAMS {
            return Err(RenderError::TooManyParams(self.params.len()));
        }
        Ok(Statement {
            sql: self.sql,
            params: self.params,
        })
    }

    /// Whether `alias` is open.
    pub(crate) fn in_scope(&self, alias: &Ident) -> bool {
        self.scope.contains(alias)
    }

    /// The number of the next fenced formula subquery: its aliases are `"zn$e<k>"` and `"zn$f<k>"`.
    /// `$` never occurs in an [`Ident`], so they never collide with a table alias, and each number
    /// is used once per statement.
    pub(crate) fn fence(&mut self) -> usize {
        self.fences += 1;
        self.fences
    }

    /// Turns value reuse on or off ([`Writer::value`]); the values bound under it stay known, so a
    /// later stretch reuses those of an earlier one.
    pub(crate) fn reuse_values(&mut self, on: bool) {
        self.reuse = on;
    }

    /// Binds `v` and writes `$n::<cast>`, for a value whose SQL type is not its own kind's (a local
    /// time sent as text, declared `timestamp`); shared like [`Writer::value`].
    pub(crate) fn typed(&mut self, v: Value, cast: &'static str) {
        self.shared(v, cast, false, "");
    }

    /// Binds `v` without writing it; its parameter number, for [`Writer::placeholder`] to write
    /// once or more (a delete job overlay's key, read twice per column).
    pub(crate) fn param(&mut self, v: Value) -> usize {
        self.params.push(Some(v));
        self.params.len()
    }

    /// Writes `$n::<cast>` for parameter `n` bound before ([`Writer::param`]).
    pub(crate) fn placeholder(&mut self, n: usize, cast: &str) {
        self.sql.push('$');
        self.sql.push_str(&n.to_string());
        self.sql.push_str("::");
        self.sql.push_str(cast);
    }

    /// [`Writer::new`] for a statement that neither locks nor writes a row, whose negated `EXISTS`
    /// may become a join (`render::cond`). Never for an `UPDATE`, a `DELETE` or a `SELECT ... FOR
    /// UPDATE`: [`Writer::new`] is the safe one where in doubt.
    pub(crate) fn for_read(tenant: i64) -> Self {
        Self {
            read_only: true,
            ..Self::new(tenant)
        }
    }

    /// Whether the statement neither locks nor writes a row.
    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }
}

/// Fails when `names` repeats one.
pub(crate) fn unique(names: &[Ident]) -> Result<(), RenderError> {
    for (i, n) in names.iter().enumerate() {
        if names[..i].contains(n) {
            return Err(RenderError::DuplicateName(n.as_str().to_owned()));
        }
    }
    Ok(())
}

/// The one kind shared by the non-NULL values, `None` when all are NULL.
pub(crate) fn one_kind<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    at: &dyn Fn() -> String,
) -> Result<Option<Kind>, RenderError> {
    let mut kind = None;
    for v in values {
        let k = Kind::of(v);
        match kind {
            None => kind = Some(k),
            Some(seen) if seen != k => return Err(RenderError::MixedKinds(at())),
            Some(_) => {}
        }
    }
    Ok(kind)
}
