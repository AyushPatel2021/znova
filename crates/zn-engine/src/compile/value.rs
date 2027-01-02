//! Type checks per field kind and the conversion of filter values into bound query values.

use zn_sql::Ident;
use zn_sql::query::{CmpOp, Col, Cond, Value};

use super::Compiler;
use super::date::{self, parse_date};
use super::filter::Walk;
use crate::check::code;
use crate::check::names::list;
use crate::filter::{CtxKey, FilterValue, Op};
use crate::manifest::{EnumValue, FieldKind};

/// How a stored value compares.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Class<'k> {
    Text,
    Enum(&'k [EnumValue]),
    Bool,
    Int,
    Decimal,
    Date,
    Datetime,
    /// A record id: `id`, a `ref` column, a link table's `target`.
    Id,
    /// `json` and `file`: only tested for a value.
    Opaque,
}

impl<'k> Class<'k> {
    /// The class of a column-stored kind (`ref_many` and `children` are never columns).
    pub(crate) fn of(kind: &'k FieldKind) -> Class<'k> {
        match kind {
            FieldKind::String { .. }
            | FieldKind::Text
            | FieldKind::RichText
            | FieldKind::Email
            | FieldKind::Phone
            | FieldKind::Url => Class::Text,
            FieldKind::Bool => Class::Bool,
            FieldKind::Int => Class::Int,
            FieldKind::Decimal { .. } | FieldKind::Money { .. } => Class::Decimal,
            FieldKind::Date => Class::Date,
            FieldKind::Datetime => Class::Datetime,
            FieldKind::Enum { values } => Class::Enum(values),
            FieldKind::Ref { .. } | FieldKind::RefMany { .. } | FieldKind::Children { .. } => {
                Class::Id
            }
            FieldKind::Json | FieldKind::File { .. } => Class::Opaque,
        }
    }

    fn ops(self) -> &'static [Op] {
        use Op::{Contains, Eq, Ge, Gt, IContains, In, Le, Lt, Ne, NotIn, StartsWith};
        match self {
            Class::Text => &[
                Eq, Ne, Lt, Le, Gt, Ge, In, NotIn, Contains, IContains, StartsWith,
            ],
            Class::Int | Class::Decimal | Class::Date | Class::Datetime => {
                &[Eq, Ne, Lt, Le, Gt, Ge, In, NotIn]
            }
            Class::Enum(_) | Class::Id => &[Eq, Ne, In, NotIn],
            Class::Bool | Class::Opaque => &[Eq, Ne],
        }
    }

    /// What a value compared with this class looks like, for messages.
    fn expected(self) -> &'static str {
        match self {
            Class::Text | Class::Enum(_) => "a string",
            Class::Bool => "true or false",
            Class::Int | Class::Id => "a whole number, or its decimal text (or $ctx)",
            Class::Decimal => {
                "a decimal such as \"12.50\" (write large or precise values as strings)"
            }
            Class::Date => "a date \"YYYY-MM-DD\" or $date",
            Class::Datetime => "an RFC 3339 instant, a date or $date",
            Class::Opaque => "null only",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Class::Text => "text",
            Class::Enum(_) => "enum",
            Class::Bool => "bool",
            Class::Int => "int",
            Class::Decimal => "decimal",
            Class::Date => "date",
            Class::Datetime => "datetime",
            Class::Id => "reference",
            Class::Opaque => "json or file",
        }
    }
}

/// `%`, `_` and `\` escaped with `\`, the default `LIKE` escape character.
pub(crate) fn like_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `-?digits(.digits)?` within `numeric`'s limits: the canonical decimal form bound as `numeric`,
/// the one bound a filter, a cursor and a write share (`zn_sql::ddl::Decimal`, #844).
pub(crate) fn is_decimal(s: &str) -> bool {
    zn_sql::ddl::Decimal::new(s).is_some()
}

/// RFC 3339 instant: `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH:MM|-HH:MM)`, its offset at most 15:59
/// either way, the most Postgres's `timestamptz` input takes (`+16:00` raises `22008`, #844), and
/// the instant within the UTC years 1 to 9999, the range a stored instant reads back in
/// (`zn_sql`'s decode, `ZN-S322` past it).
pub fn is_timestamp(s: &str) -> bool {
    let (Some(day), Some(rest)) = (s.get(..10), s.get(10..)) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('T') else {
        return false;
    };
    let two = |p: Option<&str>, max: u32| {
        p.is_some_and(|p| {
            p.len() == 2
                && p.bytes().all(|c| c.is_ascii_digit())
                && p.parse::<u32>().is_ok_and(|n| n <= max)
        })
    };
    let hms = rest.get(..8);
    let time_ok = hms.is_some_and(|t| {
        t.as_bytes().get(2) == Some(&b':')
            && t.as_bytes().get(5) == Some(&b':')
            && two(t.get(0..2), 23)
            && two(t.get(3..5), 59)
            && two(t.get(6..8), 59)
    });
    let mut zone = rest.get(8..).unwrap_or("");
    if let Some(frac) = zone.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 9 {
            return false;
        }
        zone = frac.get(n..).unwrap_or("");
    }
    let zone_ok = zone == "Z"
        || (zone.len() == 6
            && matches!(zone.as_bytes().first(), Some(b'+' | b'-'))
            && zone.as_bytes().get(3) == Some(&b':')
            && two(zone.get(1..3), 15)
            && two(zone.get(4..6), 59));
    parse_date(day).is_some() && time_ok && zone_ok && within_utc_years(day, rest, zone)
}

impl Compiler<'_> {
    /// One non-null value of `class`, or `None` with an error at `at` (or, for `$ctx user` with no
    /// user and `$ctx company` with no current company, without one: that condition never binds a
    /// value).
    fn scalar(&mut self, class: Class, v: &FilterValue, at: &str) -> Option<Value> {
        let wrong = |what: &str| format!("a {} field compares with {what}", class.name());
        let value = match (class, v) {
            (Class::Text, FilterValue::String(s)) => Value::Text(s.clone()),
            (Class::Enum(values), FilterValue::String(s)) => {
                if !values.iter().any(|e| &e.key == s) {
                    let keys = list(values.iter().map(|e| e.key.as_str()));
                    self.error(
                        code::ENUM_KEY,
                        at,
                        format!("{s:?} is not a value of this enum"),
                        Some(format!("use one of: {keys}")),
                    );
                    return None;
                }
                Value::Text(s.clone())
            }
            (Class::Bool, FilterValue::Bool(b)) => Value::Bool(*b),
            (Class::Int | Class::Id, FilterValue::Number(n)) if n.is_i64() => {
                Value::Int(n.as_i64()?)
            }
            // What the SDK writes for a bigint past 2^53 and tells authors to write for an id.
            (Class::Int | Class::Id, FilterValue::String(s)) if int_text(s).is_some() => {
                Value::Int(int_text(s)?)
            }
            (Class::Int | Class::Id, FilterValue::Ctx(key)) => match key {
                // No user: nothing to bind. `node` replaces the whole condition by its no-user
                // constant; `None` without an error keeps this leaf `False` should anything else
                // ever reach it.
                CtxKey::User => Value::Int(self.ctx.user?),
                // A run as a role has no current company: the same as no user.
                CtxKey::Company => Value::Int(self.ctx.company?),
                CtxKey::Tenant => Value::Int(self.ctx.tenant),
                CtxKey::Companies => {
                    self.error(
                        code::CTX_KIND,
                        at,
                        "$ctx companies is a list of ids",
                        Some("compare it with in or not_in".to_owned()),
                    );
                    return None;
                }
            },
            (_, FilterValue::Ctx(key)) => {
                let message = format!(
                    "$ctx {} is an id; a {} field cannot compare with it",
                    key.as_str(),
                    class.name()
                );
                self.error(
                    code::CTX_KIND,
                    at,
                    message,
                    Some("use $ctx only with int and reference fields".to_owned()),
                );
                return None;
            }
            (Class::Decimal, FilterValue::Number(n)) if is_decimal(&n.to_string()) => {
                Value::Decimal(n.to_string())
            }
            (Class::Decimal, FilterValue::String(s)) if is_decimal(s) => Value::Decimal(s.clone()),
            (Class::Date, FilterValue::String(s)) if parse_date(s).is_some() => {
                Value::Date(s.clone())
            }
            (Class::Datetime, FilterValue::String(s)) if is_timestamp(s) => {
                Value::Timestamp(s.clone())
            }
            // A day for a datetime is a range in the caller's zone, which `days` builds for every
            // condition whose values are days or instants (#810). One reaches here only beside a
            // value refused here (or a null in its list), which is reported: it adds no finding of
            // its own, and no value, so no instant is ever made from a date in Rust.
            (Class::Datetime, FilterValue::String(s)) if parse_date(s).is_some() => return None,
            (Class::Date | Class::Datetime, FilterValue::Date(expr)) => {
                match date::relative(expr, self.ctx.today) {
                    Ok(day) if matches!(class, Class::Date) => Value::Date(day.to_string()),
                    Ok(_) => return None,
                    Err(message) => {
                        self.error(code::DATE_EXPR, at, message, Some("write today, or today with an offset such as today-30d, today+2w, today+1m, today-1y".to_owned()));
                        return None;
                    }
                }
            }
            (_, FilterValue::Date(_)) => {
                self.error(
                    code::VALUE_TYPE,
                    at,
                    wrong("a value, not $date"),
                    Some("use $date only with date and datetime fields".to_owned()),
                );
                return None;
            }
            _ => {
                let expected = class.expected();
                self.error(
                    code::VALUE_TYPE,
                    at,
                    wrong(expected),
                    Some(format!("use {expected}")),
                );
                return None;
            }
        };
        Some(value)
    }

    /// The values of an `in` / `not_in` list.
    fn values(&mut self, class: Class, v: &FilterValue, at: &str) -> Option<Vec<Value>> {
        match v {
            FilterValue::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut ok = true;
                for (k, item) in items.iter().enumerate() {
                    let at = format!("{at}/{k}");
                    if *item == FilterValue::Null {
                        self.error(
                            code::NULL_IN_LIST,
                            at,
                            "a list cannot hold null",
                            Some(
                                "drop null from the list and add [path, \"=\", null] in an or"
                                    .to_owned(),
                            ),
                        );
                        ok = false;
                    } else if let Some(value) = self.scalar(class, item, &at) {
                        out.push(value);
                    } else {
                        ok = false;
                    }
                }
                ok.then_some(out)
            }
            FilterValue::Ctx(CtxKey::Companies) if matches!(class, Class::Int | Class::Id) => {
                Some(match &self.ctx.companies {
                    super::Companies::Listed(ids) => ids.iter().map(|c| Value::Int(*c)).collect(),
                    // Unreachable: without a company model `node` fails the condition closed, and
                    // `companies_by_link` takes every other case. Empty keeps `in` false.
                    super::Companies::Every => Vec::new(),
                })
            }
            other => {
                // The parser accepts only lists and $ctx companies here; a wrong class lands here.
                self.scalar(class, other, at).map(|v| vec![v])
            }
        }
    }

    /// The condition `col <op> value` for a column of `class`.
    pub(crate) fn leaf(&mut self, class: Class, col: Col, w: Walk<'_>) -> Cond {
        // The operator as written is the one checked and named, before any flip ([`Walk::compiled`]).
        if !self.takes(class, w.c.op, w.at) {
            return Cond::False;
        }
        let compiled = w.compiled();
        let c = &*compiled;
        let vat = format!("{}/2", w.at);
        // Before any arm, the enum's among them, that would echo the value (#844).
        if let Some(pointer) = nul_at(&c.value, &vat) {
            self.error(
                code::VALUE_TYPE,
                pointer,
                "a value cannot hold a NUL character",
                None,
            );
            return Cond::False;
        }
        if matches!(class, Class::Datetime)
            && let Some(cond) = self.days(&col, c, &vat)
        {
            return cond;
        }
        match (c.op, &c.value) {
            (Op::Eq | Op::Ne, FilterValue::Null) => Cond::IsNull {
                col,
                negated: c.op == Op::Ne,
            },
            (Op::In | Op::NotIn, v) => {
                if let Some(linked) =
                    self.companies_by_link(class, &col, v, c.op == Op::In, w.ids_of)
                {
                    return linked;
                }
                let Some(values) = self.values(class, v, &vat) else {
                    return Cond::False;
                };
                match (c.op, values.is_empty()) {
                    (Op::In, true) => Cond::False,
                    (_, true) => Cond::True,
                    (Op::In, false) => Cond::In {
                        col,
                        values,
                        negated: false,
                    },
                    // Two-valued like `!=`: a row without a value is not in the list. Added for
                    // required columns too, which may still hold nulls while a release makes them
                    // required.
                    (_, false) => Cond::Or(vec![
                        Cond::In {
                            col: col.clone(),
                            values,
                            negated: true,
                        },
                        Cond::IsNull {
                            col,
                            negated: false,
                        },
                    ]),
                }
            }
            (Op::Contains | Op::IContains | Op::StartsWith, FilterValue::String(s)) => {
                let text = like_escape(s.as_str());
                let pattern = if c.op == Op::StartsWith {
                    format!("{text}%")
                } else {
                    format!("%{text}%")
                };
                Cond::Like {
                    col,
                    pattern,
                    case_insensitive: c.op == Op::IContains,
                    negated: false,
                }
            }
            (Op::Contains | Op::IContains | Op::StartsWith, _) => {
                self.error(
                    code::VALUE_TYPE,
                    vat,
                    format!("\"{}\" takes a string", c.op.as_str()),
                    Some("use a string value".to_owned()),
                );
                Cond::False
            }
            (op, v) => {
                let Some(value) = self.scalar(class, v, &vat) else {
                    return Cond::False;
                };
                Cond::Cmp {
                    col,
                    op: cmp(op),
                    value,
                }
            }
        }
    }
}

pub(super) fn cmp(op: Op) -> CmpOp {
    match op {
        Op::Ne => CmpOp::Ne,
        Op::Lt => CmpOp::Lt,
        Op::Le => CmpOp::Le,
        Op::Gt => CmpOp::Gt,
        Op::Ge => CmpOp::Ge,
        _ => CmpOp::Eq,
    }
}

// ── `$ctx companies` above the inline bound (no cap on a user's companies) ──

impl Compiler<'_> {
    /// `col in` (`member`) or `not_in` `$ctx companies` read from the caller's company links, when
    /// the caller has more companies than [`super::Ctx::with_inline_companies`] binds as an array,
    /// or from the company table, for a run as a role in every company ([`super::CompanyScope::Every`],
    /// `ids_of` the model whose ids `col` holds); `None` for any other condition (the list form
    /// follows). `not_in` is two-valued like the list form: a row without a value is not a member.
    fn companies_by_link(
        &mut self,
        class: Class,
        col: &Col,
        v: &FilterValue,
        member: bool,
        ids_of: Option<crate::registry::ModelRef>,
    ) -> Option<Cond> {
        let every = self.ctx.companies == super::Companies::Every;
        if !matches!(v, FilterValue::Ctx(CtxKey::Companies))
            || !matches!(class, Class::Int | Class::Id)
            || !(every || self.ctx.companies_linked())
        {
            return None;
        }
        let exists = if every {
            let company = self.company_model()?;
            if ids_of == Some(company) {
                // Company ids by construction: the row's own id, or a reference or link whose
                // composite foreign key keeps every value an existing company of the tenant.
                return Some(Cond::IsNull {
                    col: col.clone(),
                    negated: member,
                });
            }
            self.company_exists(company, col)?
        } else {
            self.company_member(col)?
        };
        Some(if member {
            exists
        } else {
            Cond::Or(vec![
                Cond::Not(Box::new(exists)),
                Cond::IsNull {
                    col: col.clone(),
                    negated: false,
                },
            ])
        })
    }

    /// `EXISTS (SELECT 1 FROM <the principal's company links> m WHERE m.source = $ctx user AND
    /// m.target = col)`: `col` is one of the caller's companies, read from the links themselves
    /// instead of a bound array (one primary-key probe per row). `None` without a user or a
    /// principal declaration with a link table: the caller keeps the array form.
    fn company_member(&mut self, col: &Col) -> Option<Cond> {
        let user = self.ctx.user?;
        let p = self.reg.principal()?;
        let model = self.reg.get(p.model)?;
        let crate::registry::Storage::Link(table) = &model.field(&p.companies)?.storage else {
            return None;
        };
        let table = table.clone();
        let alias = self.next_alias()?;
        let source = self.ident(crate::physical::LINK_SOURCE)?;
        let target = self.ident(crate::physical::LINK_TARGET)?;
        let at = |column: Ident| Col {
            alias: alias.clone(),
            column,
        };
        Some(super::filter::exists(
            &table,
            &alias,
            vec![(at(target), col.clone())],
            Cond::Cmp {
                col: at(source),
                op: CmpOp::Eq,
                value: Value::Int(user),
            },
        ))
    }
}

// ── `$ctx companies` of a run as a role: every company, never listed ──

impl Compiler<'_> {
    /// The company model: the target of the principal's `companies`; `None` without a principal
    /// declaration that resolves (then `node` fails a role run's `$ctx companies` closed).
    pub(super) fn company_model(&self) -> Option<crate::registry::ModelRef> {
        let p = self.reg.principal()?;
        self.reg.get(p.model)?.field(&p.companies)?.target
    }

    /// `EXISTS (SELECT 1 FROM <the company table> c WHERE c.id = col)`: `col`, an int column that
    /// holds no company ids by construction, names a company of the tenant (`Exists` adds the
    /// tenant), tested against the company table itself instead of a bound array of every id (the
    /// same text at any number of companies). No read check: like the array read before it, it sees
    /// every company record, as the framework does.
    fn company_exists(&mut self, company: crate::registry::ModelRef, col: &Col) -> Option<Cond> {
        let table = self.reg.get(company)?.table.clone();
        let alias = self.next_alias()?;
        let id = self.ident("id")?;
        Some(super::filter::exists(
            &table,
            &alias,
            vec![(
                Col {
                    alias: alias.clone(),
                    column: id,
                },
                col.clone(),
            )],
            Cond::True,
        ))
    }

    /// Whether a column of `class` takes the operator `op`, the one written at `at`; reported when not.
    fn takes(&mut self, class: Class, op: Op, at: &str) -> bool {
        if class.ops().contains(&op) {
            return true;
        }
        let valid = list(class.ops().iter().map(|o| o.as_str()));
        let message = format!(
            "\"{}\" does not apply to a {} field",
            op.as_str(),
            class.name()
        );
        self.error(
            code::OPERATOR,
            format!("{at}/1"),
            message,
            Some(format!("use one of: {valid}")),
        );
        false
    }
}

// ── values Postgres would refuse | #844 ──

/// The pointer of the first string of `value` (`at` itself, or `at/k` for item `k` of a list)
/// that holds a NUL character, which no text column takes (`22021`).
fn nul_at(value: &FilterValue, at: &str) -> Option<String> {
    match value {
        FilterValue::String(s) | FilterValue::Date(s) => s.contains('\0').then(|| at.to_owned()),
        FilterValue::List(items) => items
            .iter()
            .enumerate()
            .find_map(|(k, item)| nul_at(item, &format!("{at}/{k}"))),
        FilterValue::Null | FilterValue::Bool(_) | FilterValue::Number(_) | FilterValue::Ctx(_) => {
            None
        }
    }
}

/// Whether an instant valid in form falls within the UTC years 1 to 9999 as Postgres stores it:
/// only the first day, with an offset ahead of UTC, and the last day can leave them. `rest` is the
/// time after the `T` (its fraction too), `zone` the offset (`Z` or `+HH:MM` / `-HH:MM`), both
/// checked already. On the first day the whole seconds decide: a fraction only moves the instant
/// later. On the last day Postgres rounds a fraction of 7 to 9 digits to microseconds, so one at
/// `.999999` and more digits in the day's last UTC second becomes the next year's first instant:
/// it is refused, as is any instant whose UTC time of day passes the day, whatever the offset's
/// sign (`Z` reads as `+00:00`). Refusing every such fraction is the bound, a digit past `.999999`
/// that would round down included.
fn within_utc_years(day: &str, rest: &str, zone: &str) -> bool {
    let part = |s: &str, at: std::ops::Range<usize>| {
        s.get(at).and_then(|p| p.parse::<u32>().ok()).unwrap_or(0)
    };
    let secs = part(rest, 0..2) * 3_600 + part(rest, 3..5) * 60 + part(rest, 6..8);
    let offset = part(zone, 1..3) * 3_600 + part(zone, 4..6) * 60;
    match (day, zone.as_bytes().first()) {
        ("0001-01-01", Some(b'+')) => secs >= offset,
        ("9999-12-31", sign) => {
            let utc = if sign == Some(&b'-') {
                secs + offset
            } else {
                secs.saturating_sub(offset)
            };
            utc < 86_399 || (utc == 86_399 && !rounds_up(rest))
        }
        _ => true,
    }
}

/// Whether the fraction of `rest` (the time after the `T`) has more than six digits and starts
/// with `999999`, so Postgres's rounding to microseconds may carry it into the next second.
fn rounds_up(rest: &str) -> bool {
    let Some(frac) = rest.get(8..).and_then(|f| f.strip_prefix('.')) else {
        return false;
    };
    let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
    digits > 6 && frac.starts_with("999999")
}

/// The whole number `s` is the canonical decimal text of: `0`, or an optional `-` and digits that
/// do not start with a zero, within an int8. Anything else (`+1`, `01`, `-0`, a space, a fraction,
/// an exponent) is `None`, so a number has one text.
pub(crate) fn int_text(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let canonical = s == "0"
        || ((std::env::var("MUTANT").is_ok_and(|v| v == "leading-zero")
            || !digits.starts_with('0'))
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit()));
    if canonical { s.parse().ok() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_canonical_text_of_an_int8_is_a_whole_number() {
        for (text, want) in [
            ("0", 0),
            ("-1", -1),
            ("10", 10),
            ("9007199254740993", 9_007_199_254_740_993),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
        ] {
            assert_eq!(int_text(text), Some(want), "{text}");
        }
        for bad in [
            "9223372036854775808",
            "-9223372036854775809",
            "+1",
            "01",
            "-01",
            "00",
            "-0",
            " 1",
            "1 ",
            "1.0",
            "1e3",
            "-",
            "--1",
            "",
            "\u{661}",
        ] {
            assert_eq!(int_text(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(like_escape(r"50%_off\now"), r"50\%\_off\\now");
        assert_eq!(like_escape("plain"), "plain");
    }

    #[test]
    fn decimals() {
        for ok in [
            "0",
            "-1",
            "12.50",
            "0.001",
            "123456789012345678901234567890",
        ] {
            assert!(is_decimal(ok), "{ok}");
        }
        for bad in ["", "-", "1.", ".5", "1e5", "+1", "1.2.3", "1,5", "NaN"] {
            assert!(!is_decimal(bad), "{bad}");
        }
        // `numeric`'s limits: integer digits without leading zeros, every fraction digit.
        let int = |n: usize| format!("-00{}", "9".repeat(n));
        let frac = |n: usize| format!("0.{}", "0".repeat(n));
        assert!(is_decimal(&int(131_072)) && is_decimal(&frac(16_383)));
        assert!(!is_decimal(&int(131_073)) && !is_decimal(&frac(16_384)));
    }

    #[test]
    fn a_nul_is_found_at_its_value_or_list_item() {
        use crate::filter::FilterValue as V;
        let text = |t: &str| V::String(t.to_owned());
        assert_eq!(nul_at(&text("a\0b"), "/2"), Some("/2".to_owned()));
        assert_eq!(nul_at(&text("ab"), "/2"), None);
        assert_eq!(
            nul_at(&V::List(vec![text("a"), text("b\0")]), "/2"),
            Some("/2/1".to_owned())
        );
        assert_eq!(nul_at(&V::List(vec![text("a")]), "/2"), None);
        assert_eq!(
            nul_at(&V::Date("today\0".to_owned()), "/2"),
            Some("/2".to_owned())
        );
        assert_eq!(nul_at(&V::Null, "/2"), None);
        assert_eq!(nul_at(&V::Bool(true), "/2"), None);
    }

    #[test]
    fn timestamps() {
        for ok in [
            "2026-11-20T09:30:00Z",
            "2026-11-20T23:59:59.123456789+05:30",
            "2026-11-20T00:00:00-08:00",
            "2026-11-20T00:00:00+15:59",
            "2026-11-20T00:00:00-15:59",
            // The UTC years 1 to 9999 at their edges, each offset to the minute (and a fraction).
            "0001-01-01T00:00:00Z",
            "0001-01-01T15:59:00+15:59",
            "0001-01-01T15:59:00.000001+15:59",
            "0001-01-01T00:00:00-15:59",
            "0001-01-01T00:00:00+00:00",
            "9999-12-31T23:59:59.999999Z",
            "9999-12-31T08:00:59-15:59",
            "9999-12-31T08:00:59.999999-15:59",
            "9999-12-31T23:59:59.999999+00:00",
            "9999-12-31T23:59:59.9999989Z",
            "9999-12-31T23:59:58.9999999Z",
            "9999-12-31T07:59:59.999999999+15:59",
            "9999-12-31T23:59:59+15:59",
            "9999-12-31T23:59:59-00:00",
        ] {
            assert!(is_timestamp(ok), "{ok}");
        }
        for bad in [
            "2026-11-20",
            "2026-11-20 09:30:00Z",
            "2026-11-20T24:00:00Z",
            "2026-11-20T09:60:00Z",
            "2026-11-20T09:30:00",
            "2026-11-20T09:30:00.Z",
            "2026-11-20T09:30:00.1234567890Z",
            "2026-11-20T09:30:00+0530",
            "2026-11-20T09:30:00+24:00",
            "2026-11-20T09:30:00+16:00",
            "2026-11-20T09:30:00-16:00",
            "2026-02-30T09:30:00Z",
            "2026-11-20T9:30:00Z",
            // Before UTC year 1 or after UTC year 9999 by a second, or by the whole offset.
            "0001-01-01T00:00:00+15:59",
            "0001-01-01T15:58:59+15:59",
            "0001-01-01T15:58:59.999999+15:59",
            "0001-01-01T00:00:00+00:01",
            "9999-12-31T23:59:59-15:59",
            "9999-12-31T08:01:00-15:59",
            "9999-12-31T23:59:00-00:01",
            "0000-12-31T23:59:59Z",
            // On the last day, a fraction of 7 to 9 digits Postgres rounds into the next year.
            "9999-12-31T08:00:59.999999999-15:59",
            "9999-12-31T23:59:59.9999999Z",
            "9999-12-31T23:59:59.9999999+00:00",
            "9999-12-31T23:59:59.999999999-00:00",
            "9999-12-31T23:59:59.9999990Z",
        ] {
            assert!(!is_timestamp(bad), "{bad}");
        }
    }
}
