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
            Class::Int | Class::Id => "a whole number (or $ctx)",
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

/// `-?digits(.digits)?`: the canonical decimal form bound as `numeric`.
pub(crate) fn is_decimal(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = body.split_once('.').unwrap_or((body, "0"));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit());
    digits(int) && digits(frac)
}

/// RFC 3339 instant: `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH:MM|-HH:MM)`.
pub(crate) fn is_timestamp(s: &str) -> bool {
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
            && two(zone.get(1..3), 23)
            && two(zone.get(4..6), 59));
    parse_date(day).is_some() && time_ok && zone_ok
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
            (Class::Datetime, FilterValue::String(s)) if parse_date(s).is_some() => {
                Value::Timestamp(self.midnight(s))
            }
            (Class::Date | Class::Datetime, FilterValue::Date(expr)) => {
                match date::relative(expr, self.ctx.today) {
                    Ok(day) if matches!(class, Class::Date) => Value::Date(day.to_string()),
                    Ok(day) => Value::Timestamp(self.midnight(&day.to_string())),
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

    /// `YYYY-MM-DD` at the user's local midnight, as an RFC 3339 instant.
    pub(crate) fn midnight(&self, day: &str) -> String {
        let off = self.ctx.utc_offset_minutes;
        if off == 0 {
            return format!("{day}T00:00:00Z");
        }
        let sign = if off < 0 { '-' } else { '+' };
        let abs = off.unsigned_abs();
        format!("{day}T00:00:00{sign}{:02}:{:02}", abs / 60, abs % 60)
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
                    // Every company of a tenant whose registry declares no principal: there is no
                    // company table, so the set is empty (`in` matches nothing). The server runs no
                    // role run there; `companies_by_link` takes every other case.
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
        let (c, at) = (w.c, w.at);
        if !class.ops().contains(&c.op) {
            let valid = list(class.ops().iter().map(|o| o.as_str()));
            let message = format!(
                "\"{}\" does not apply to a {} field",
                c.op.as_str(),
                class.name()
            );
            self.error(
                code::OPERATOR,
                format!("{at}/1"),
                message,
                Some(format!("use one of: {valid}")),
            );
            return Cond::False;
        }
        let vat = format!("{at}/2");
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

fn cmp(op: Op) -> CmpOp {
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
    /// or from the company table, for a run as a role in every company ([`Self::every_company`],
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
    /// declaration that resolves.
    fn company_model(&self) -> Option<crate::registry::ModelRef> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn timestamps() {
        for ok in [
            "2026-11-20T09:30:00Z",
            "2026-11-20T23:59:59.123456789+05:30",
            "2026-11-20T00:00:00-08:00",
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
            "2026-02-30T09:30:00Z",
            "2026-11-20T9:30:00Z",
        ] {
            assert!(!is_timestamp(bad), "{bad}");
        }
    }
}
