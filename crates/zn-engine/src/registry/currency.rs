//! The currency capability (docs/decisions.md 7.20 part 2): the model that holds currencies tells the
//! framework which of its fields hold the code, the decimals and the symbol, as the principal tells it
//! where users live, so the framework reads a currency's decimals without importing a module (rule 5).
//! [`Registry::currency`] holds it only when exactly one model declares it and every key names the
//! field it must; `zn check` reports the rest (`ZN-E474`, `check/money.rs`).

use super::{Field, Model, ModelRef, Registry};
use crate::manifest::{Constraint, FieldKind};

/// The model that holds currencies, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Currency {
    pub model: ModelRef,
    /// A required `string` field with a unique constraint on it alone: the ISO 4217 code.
    pub code: String,
    /// A required, written `int` field: the decimals the currency's amounts keep.
    pub decimals: String,
    /// An optional `string` field: the symbol.
    pub symbol: Option<String>,
}

/// One problem of a declaration: the key under `capabilities/currency` (empty for the whole
/// declaration), the message and the fix.
pub(crate) type Problem = (&'static str, String, String);

impl Registry {
    /// The resolved currency capability, when exactly one model declares it correctly.
    #[must_use]
    pub fn currency(&self) -> Option<&Currency> {
        self.currency.as_ref()
    }

    /// Every model that declares the capability, in install order (allocates nothing).
    pub(crate) fn currency_models(&self) -> impl Iterator<Item = &Model> {
        self.models
            .iter()
            .filter(|m| m.capabilities.currency.is_some())
    }

    /// Sets [`Registry::currency`] once every model is resolved.
    pub(super) fn resolve_currency(&mut self) {
        let resolved = {
            let mut declaring = self.currency_models();
            let (Some(model), None) = (declaring.next(), declaring.next()) else {
                return;
            };
            let Some(decl) = model.capabilities.currency.as_ref() else {
                return;
            };
            if !problems(model).is_empty() {
                return;
            }
            Currency {
                model: model.handle(),
                code: decl.code.clone(),
                decimals: decl.decimals.clone(),
                symbol: decl.symbol.clone(),
            }
        };
        self.currency = Some(resolved);
    }
}

/// What is wrong with `model`'s declaration; empty when it is right or there is none.
pub(crate) fn problems(model: &Model) -> Vec<Problem> {
    let mut out = Vec::new();
    let Some(decl) = model.capabilities.currency.as_ref() else {
        return out;
    };
    let mut want =
        |key: &'static str, name: &str, what: &str, ok: &dyn Fn(&Field) -> bool| match own_stored(
            model, name,
        ) {
            Some(f) if ok(f) => {}
            found => {
                let message = match found {
                    Some(_) => format!("{name:?} is not {what}"),
                    None => format!(
                        "{:?} has no stored field {name:?} declared by {:?}",
                        model.id, model.origin.module
                    ),
                };
                let fix = format!("name {what} of {:?}: {}", model.id, candidates(model, ok));
                out.push((key, message, fix));
            }
        };
    let code_ok = |f: &Field| {
        matches!(f.kind, FieldKind::String { .. }) && f.required && unique_alone(model, &f.name)
    };
    want(
        "code",
        &decl.code,
        "a required string field with a unique constraint on it alone",
        &code_ok,
    );
    // The decimals change only through the decimals change (7.20 part 7): a compute would change them
    // past it, so the field is written, never computed.
    let decimals_ok =
        |f: &Field| matches!(f.kind, FieldKind::Int) && f.required && f.compute.is_none();
    want(
        "decimals",
        &decl.decimals,
        "a required int field that is not computed",
        &decimals_ok,
    );
    if let Some(symbol) = &decl.symbol {
        want("symbol", symbol, "a string field", &|f| {
            matches!(f.kind, FieldKind::String { .. })
        });
    }
    out
}

/// A stored field of `model` its own module declared (not one an extension added).
fn own_stored<'a>(model: &'a Model, name: &str) -> Option<&'a Field> {
    model.field(name).filter(|f| {
        f.origin.module == model.origin.module && f.compute.as_ref().is_none_or(|c| c.store)
    })
}

/// A unique constraint lists exactly this field.
fn unique_alone(model: &Model, name: &str) -> bool {
    model.constraints.iter().any(|c| {
        matches!(c, Constraint::Unique { fields, .. } if fields.len() == 1 && fields.first().is_some_and(|f| f == name))
    })
}

fn candidates(model: &Model, ok: &dyn Fn(&Field) -> bool) -> String {
    crate::check::names::list(
        model
            .fields()
            .iter()
            .filter(|f| own_stored(model, &f.name).is_some() && ok(f))
            .map(|f| f.name.as_str()),
    )
}

impl Registry {
    /// The table of the model holding currencies and the column of its decimals, as zn-sql names a
    /// currency's decimals read ([`zn_sql::query::CurrencyTable`]); `None` without the capability
    /// (`zn check` refuses money then, `ZN-E473`). The one writer of it for the formula compiler
    /// and the write check.
    #[must_use]
    pub fn currency_table(&self) -> Option<zn_sql::query::CurrencyTable> {
        let currency = self.currency()?;
        let model = self.get(currency.model)?;
        let decimals = model.field(&currency.decimals).and_then(Field::column)?;
        Some(zn_sql::query::CurrencyTable {
            table: model.table.clone(),
            decimals: decimals.clone(),
        })
    }
}
