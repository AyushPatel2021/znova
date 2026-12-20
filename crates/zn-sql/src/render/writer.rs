//! SQL text plus parameters under construction, and the alias scope that columns resolve against.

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
    /// While set, [`Writer::value`] binds each distinct value once and writes its placeholder again
    /// for an equal one: the cursor values of a keyset read as branches (`render::read`).
    reuse: bool,
    /// The values bound while `reuse` was set, with their parameter numbers.
    reused: Vec<(Value, usize)>,
}

impl Writer {
    pub(crate) fn new(tenant: i64) -> Self {
        Self {
            sql: String::with_capacity(256),
            params: vec![Some(Value::Int(tenant))],
            scope: Vec::new(),
            fences: 0,
            reuse: false,
            reused: Vec::new(),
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
        let cast = Kind::of(v).cast();
        if !self.reuse {
            self.bound(v.clone(), cast, "");
            return;
        }
        if let Some(&(_, n)) = self.reused.iter().find(|(seen, _)| seen == v) {
            self.sql.push('$');
            self.sql.push_str(&n.to_string());
            self.sql.push_str("::");
            self.sql.push_str(cast);
            return;
        }
        self.bound(v.clone(), cast, "");
        self.reused.push((v.clone(), self.params.len()));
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
