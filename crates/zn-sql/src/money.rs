//! Money in SQL (docs/decisions.md 7.20 parts 4, 5 and 15): the framework functions that check a
//! money value against its currency's decimals and cut a formula to them, the migration that
//! creates them (`sql-0018-money`), and the one expression that reads a currency's decimals.
//!
//! - `zn_raise_numeric(state text, d int8) RETURNS numeric`, `plpgsql`: raises `state` (one of
//!   ours, `ZNM01`-`ZNM04`). `d` is a real argument on purpose: Postgres evaluates an `IMMUTABLE`
//!   call whose arguments are all constants when it plans the statement, inside a `CASE` branch
//!   that never runs too (the manual's "Expression Evaluation Rules"), so a raise with constant
//!   arguments would fire on every row. An argument that varies keeps it in its branch.
//! - `zn_money_d(d int8) RETURNS int4`: the decimals of a currency cut, `d` itself from 0 to
//!   [`MAX_DECIMALS`], else `ZNM04` for a null one (no currency) and `ZNM03` for any other. One
//!   check for all six rounding modes, so a cut raises whatever its operands hold (decisions 7.20
//!   "As built", the vectors).
//! - `zn_pow10(d int4)`, `zn_unit10(d int4) RETURNS numeric`: `10^d` and `10^-d` from constant
//!   tables, `ZNM03` outside 0 to [`MAX_DECIMALS`]. Each element of a table keeps its own scale,
//!   so a cut gives the text the fixed-digits form gives.
//! - `zn_money_fit(v numeric, d int8, at int4) RETURNS numeric`, `plpgsql`: a written money value
//!   with exactly `d` decimals (`1.5` at 2 is `1.50`), refused, never rounded, when a digit past
//!   `d` is not zero (`ZNM01`); null for null; `ZNM04` for a null `d`; `ZNM03` for a `d` outside the
//!   range; `ZNM01` for `NaN` and the infinities, whose `scale` is null. `at` goes into the
//!   `DETAIL` (`{"at": n}`), so the error names the field.
//! - `zn_money_mixed(mixed bool, owner int8, at int4) RETURNS int4`, `plpgsql`: `ZNM02` (`DETAIL`
//!   `{"at": n, "owner": id}`) when `mixed` is true, else 0.
//!
//! The three without a state of their own to keep (`zn_money_d`, `zn_pow10`, `zn_unit10`) are
//! [`Language::SqlInline`], so the planner inlines them into the cut and a cut costs no call per
//! row; the other three are `plpgsql` (the fit reads its `d`, a subquery, several times, which
//! would stop inlining, and a non-inlined `sql` function is slower than `plpgsql`). All six are
//! `IMMUTABLE PARALLEL SAFE` invokers, executable by the application role only (an inlined body's
//! calls are checked as the caller, so it needs `zn_raise_numeric` too).

use crate::ddl::{
    AppRole, DdlOp, FrameworkMigration, Function, FunctionBody, FunctionError, FunctionSpec,
    Language, Returns, Security, SqlType, Volatility,
};
use crate::error::RenderError;
use crate::ident::Ident;
use crate::query::CurrencyTable;
use crate::render::writer::{TENANT, Writer};

/// The migration that creates the six functions (decisions 5, "Reserved zn-sql migration ids").
pub const MONEY_MIGRATION: &str = "sql-0018-money";

/// The most decimals a currency may keep (decisions 7.20 part 2, `MAX_CURRENCY_DECIMALS`): the
/// value's domain, fixed by the shared vectors, never a setting.
pub const MAX_DECIMALS: u8 = 18;

/// `zn_raise_numeric`.
pub const RAISE_FUNCTION: &str = "zn_raise_numeric";
/// `zn_money_d`.
pub const DECIMALS_FUNCTION: &str = "zn_money_d";
/// `zn_pow10`.
pub const POW10_FUNCTION: &str = "zn_pow10";
/// `zn_unit10`.
pub const UNIT10_FUNCTION: &str = "zn_unit10";
/// `zn_money_fit`.
pub const FIT_FUNCTION: &str = "zn_money_fit";
/// `zn_money_mixed`.
pub const MIXED_FUNCTION: &str = "zn_money_mixed";

/// SQLSTATE of a value that does not fit its currency (`ZN-S361`).
pub const FIT_STATE: &str = "ZNM01";
/// SQLSTATE of a sum over another currency (`ZN-S362`).
pub const MIXED_STATE: &str = "ZNM02";
/// SQLSTATE of decimals outside 0 to [`MAX_DECIMALS`] (`ZN-S363`).
pub const DECIMALS_STATE: &str = "ZNM03";
/// SQLSTATE of no decimals: no currency row behind the reference (`ZN-S365`).
pub const NO_CURRENCY_STATE: &str = "ZNM04";

/// The body of `zn_pow10`: `10^0` to `10^18` (a test proves it is `table_body` of the powers
/// [`MAX_DECIMALS`] gives).
const POW10_BODY: &str = "CASE WHEN d BETWEEN 0 AND 18 THEN ('{1,10,100,1000,10000,100000,1000000,\
     10000000,100000000,1000000000,10000000000,100000000000,1000000000000,10000000000000,\
     100000000000000,1000000000000000,10000000000000000,100000000000000000,1000000000000000000}'\
     ::numeric[])[d + 1] \
     ELSE zn_raise_numeric('ZNM03', d) END";

/// The body of `zn_unit10`: `10^-0` to `10^-18`, likewise.
const UNIT10_BODY: &str = "CASE WHEN d BETWEEN 0 AND 18 THEN ('{1,0.1,0.01,0.001,0.0001,0.00001,\
     0.000001,0.0000001,0.00000001,0.000000001,0.0000000001,0.00000000001,0.000000000001,\
     0.0000000000001,0.00000000000001,0.000000000000001,0.0000000000000001,0.00000000000000001,\
     0.000000000000000001}'::numeric[])[d + 1] \
     ELSE zn_raise_numeric('ZNM03', d) END";

const RAISE_BODY: &str = "BEGIN
  IF state IS NULL OR state !~ '^ZNM0[1-4]$' THEN
    RAISE EXCEPTION 'zn_raise_numeric: % is not a state of ours', state;
  END IF;
  RAISE EXCEPTION USING ERRCODE = state, MESSAGE = 'zn money';
END;";

const DECIMALS_BODY: &str = "CASE WHEN d BETWEEN 0 AND 18 THEN d::int4 \
     ELSE zn_raise_numeric(CASE WHEN d IS NULL THEN 'ZNM04' ELSE 'ZNM03' END, d)::int4 END";

const FIT_BODY: &str = "DECLARE
  r numeric;
BEGIN
  IF v IS NULL THEN
    RETURN NULL;
  END IF;
  IF d IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = 'ZNM04', MESSAGE = 'zn money: no currency',
      DETAIL = json_build_object('at', at)::text;
  END IF;
  IF d < 0 OR d > 18 THEN
    RAISE EXCEPTION USING ERRCODE = 'ZNM03', MESSAGE = 'zn money: decimals out of range',
      DETAIL = json_build_object('at', at)::text;
  END IF;
  IF scale(v) IS NOT NULL THEN
    r := round(v, d::int4);
    IF r = v THEN
      RETURN r;
    END IF;
  END IF;
  RAISE EXCEPTION USING ERRCODE = 'ZNM01', MESSAGE = 'zn money: does not fit its currency',
    DETAIL = json_build_object('at', at)::text;
END;";

const MIXED_BODY: &str = "BEGIN
  IF mixed IS TRUE THEN
    RAISE EXCEPTION USING ERRCODE = 'ZNM02', MESSAGE = 'zn money: mixed currencies',
      DETAIL = json_build_object('at', at, 'owner', owner)::text;
  END IF;
  RETURN 0;
END;";

/// `CASE WHEN d BETWEEN 0 AND 18 THEN ('{<values>}'::numeric[])[d + 1] ELSE
/// zn_raise_numeric('ZNM03', d) END`, what the bodies of `zn_pow10` and `zn_unit10` must be, for
/// the tests.
#[cfg(test)]
fn table_body(values: &[String]) -> String {
    format!(
        "CASE WHEN d BETWEEN 0 AND {MAX_DECIMALS} THEN ('{{{}}}'::numeric[])[d + 1] ELSE \
         zn_raise_numeric('ZNM03', d) END",
        values.join(",")
    )
}

/// The six functions' arguments, in order: the one list their ops and the application role's
/// function set ([`crate::control::functions`]) are both built from.
pub const FUNCTIONS: [(&str, &[(&str, SqlType)]); 6] = [
    (
        RAISE_FUNCTION,
        &[("state", SqlType::Text), ("d", SqlType::Int8)],
    ),
    (DECIMALS_FUNCTION, &[("d", SqlType::Int8)]),
    (POW10_FUNCTION, &[("d", SqlType::Int4)]),
    (UNIT10_FUNCTION, &[("d", SqlType::Int4)]),
    (
        FIT_FUNCTION,
        &[
            ("v", SqlType::Numeric),
            ("d", SqlType::Int8),
            ("at", SqlType::Int4),
        ],
    ),
    (
        MIXED_FUNCTION,
        &[
            ("mixed", SqlType::Bool),
            ("owner", SqlType::Int8),
            ("at", SqlType::Int4),
        ],
    ),
];

/// `name(type, ...)` of each of the six, as [`crate::control::functions`] names them.
pub fn signatures() -> impl Iterator<Item = String> {
    FUNCTIONS.iter().map(|(name, args)| {
        let types: Vec<&str> = args.iter().map(|(_, ty)| ty.as_sql()).collect();
        format!("{name}({})", types.join(", "))
    })
}

fn id(name: &str) -> Result<Ident, FunctionError> {
    Ident::new(name).map_err(|e| FunctionError::name(MONEY_MIGRATION, &e))
}

/// One of the six as an op, executable by `app_role` only.
fn function(
    app_role: &AppRole,
    i: usize,
    returns: SqlType,
    body: &'static str,
    language: Language,
) -> Result<DdlOp, FunctionError> {
    let (name, args) = FUNCTIONS[i];
    Function::new(FunctionSpec {
        name: id(name)?,
        args: args
            .iter()
            .map(|(name, ty)| Ok((id(name)?, *ty)))
            .collect::<Result<_, FunctionError>>()?,
        returns: Returns::Scalar(returns),
        body: FunctionBody::Fixed(body),
        language,
        volatility: Volatility::Immutable,
        security: Security::Invoker,
        execute: vec![app_role.clone()],
        public: false,
        parallel_safe: true,
        strict: false,
    })
    .map(DdlOp::Function)
}

/// zn-sql's money migration: `sql-0018-money`, the six functions, the raise helper first (the
/// inline bodies bind to it when they are created). Expand only, functions only, every op `CREATE
/// OR REPLACE`, so a run stopped between two ops resumes.
///
/// # Errors
/// Never in practice: the names and the bodies are constants the tests prove valid.
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, FunctionError> {
    Ok(vec![FrameworkMigration {
        id: MONEY_MIGRATION,
        ops: vec![
            function(app_role, 0, SqlType::Numeric, RAISE_BODY, Language::Plpgsql)?,
            function(
                app_role,
                1,
                SqlType::Int4,
                DECIMALS_BODY,
                Language::SqlInline,
            )?,
            function(
                app_role,
                2,
                SqlType::Numeric,
                POW10_BODY,
                Language::SqlInline,
            )?,
            function(
                app_role,
                3,
                SqlType::Numeric,
                UNIT10_BODY,
                Language::SqlInline,
            )?,
            function(app_role, 4, SqlType::Numeric, FIT_BODY, Language::Plpgsql)?,
            function(app_role, 5, SqlType::Int4, MIXED_BODY, Language::Plpgsql)?,
        ],
    }])
}

/// Writes the effective decimals of a currency as one `int8` expression: `(SELECT
/// "zn$c<k>"."<decimals>"::int8 FROM "<table>" AS "zn$c<k>" WHERE "zn$c<k>"."tenant_id" = $1::int8
/// [AND "zn$c<k>"."tenant_id" = "<outer>"."tenant_id"] AND "zn$c<k>"."id" = <currency>)`, null when
/// no currency row stands behind the reference. The one place the fit, the cut and every later
/// reader take them from (decisions 7.20 part 4), so the decimals change (MO4) adds its running
/// change here and nowhere else. `outer` is the row the currency reference is on, when it is a
/// stored row (its tenant is required too, like every hop); `currency` writes the reference.
pub(crate) fn decimals(
    w: &mut Writer,
    table: &CurrencyTable,
    outer: Option<&str>,
    currency: impl FnOnce(&mut Writer) -> Result<(), RenderError>,
) -> Result<(), RenderError> {
    let alias = format!("\"zn$c{}\"", w.fence());
    w.push("(SELECT ");
    w.push(&alias);
    w.push(".");
    w.ident(&table.decimals);
    w.push("::int8 FROM ");
    w.ident(&table.table);
    w.push(" AS ");
    w.push(&alias);
    w.push(" WHERE ");
    w.push(&alias);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    if let Some(outer) = outer {
        w.push(" AND ");
        w.push(&alias);
        w.push(".\"tenant_id\" = ");
        w.push(outer);
        w.push(".\"tenant_id\"");
    }
    w.push(" AND ");
    w.push(&alias);
    w.push(".\"id\" = ");
    currency(w)?;
    w.push(")");
    Ok(())
}

/// Which money function refused, by its SQLSTATE ([`crate::DbError::Money`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneyState {
    /// `ZNM01`, `ZN-S361`: a value with a non-zero digit past its currency's decimals, `NaN` or an
    /// infinity (answered as `ZN-H870`).
    Fit,
    /// `ZNM02`, `ZN-S362`: a sum over rows in another currency (answered as `ZN-H871`).
    Mixed,
    /// `ZNM03`, `ZN-S363`: decimals outside 0 to [`MAX_DECIMALS`].
    Decimals,
    /// `ZNM04`, `ZN-S365`: no decimals, no currency row behind the reference (answered as
    /// `ZN-H411`, the missing reference's code).
    NoCurrency,
}

impl MoneyState {
    /// The state of a SQLSTATE the money functions raise; `None` for any other.
    #[must_use]
    pub fn from_sqlstate(sqlstate: &str) -> Option<Self> {
        match sqlstate {
            FIT_STATE => Some(Self::Fit),
            MIXED_STATE => Some(Self::Mixed),
            DECIMALS_STATE => Some(Self::Decimals),
            NO_CURRENCY_STATE => Some(Self::NoCurrency),
            _ => None,
        }
    }

    #[must_use]
    pub fn sqlstate(self) -> &'static str {
        match self {
            Self::Fit => FIT_STATE,
            Self::Mixed => MIXED_STATE,
            Self::Decimals => DECIMALS_STATE,
            Self::NoCurrency => NO_CURRENCY_STATE,
        }
    }

    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Fit => "ZN-S361",
            Self::Mixed => "ZN-S362",
            Self::Decimals => "ZN-S363",
            Self::NoCurrency => "ZN-S365",
        }
    }

    /// The error's text after its code: what was refused, never the value.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Fit => "a money value has more decimals than its currency keeps",
            Self::Mixed => "a sum adds amounts of another currency",
            Self::Decimals => "a currency's decimals are not a whole number from 0 to 18",
            Self::NoCurrency => "a money value names no currency with decimals",
        }
    }
}

#[cfg(test)]
mod tests;
