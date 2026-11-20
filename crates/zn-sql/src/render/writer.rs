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
}

impl Writer {
    pub(crate) fn new(tenant: i64) -> Self {
        Self {
            sql: String::with_capacity(256),
            params: vec![Some(Value::Int(tenant))],
            scope: Vec::new(),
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

    /// Binds `v` and writes `$n::<its type>`.
    pub(crate) fn value(&mut self, v: &Value) {
        let cast = Kind::of(v).cast();
        self.bound(v.clone(), cast, "");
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
