//! Formula computes (docs/decisions.md section 4, "Module authoring"): an expression the SDK records at
//! build time, so the engine can check it and render it to SQL, and the browser can evaluate it, with no
//! module code involved. Until the write path renders it, the bundle's generated function (`compute.function`)
//! evaluates the same expression.
//!
//! Exact decimal arithmetic only, a fixed set of operations: a field of the record (a dotted path
//! through `ref` fields), a decimal literal, `add`, `sub`, `mul` (exact, or rounded to `scale`), `div`
//! (rounded to `scale`), `round` (to `scale`), and `sum` of an expression over a `children` or `ref_many`
//! relation. A `scale` is a number of digits or `"currency"`, the decimals of the target money field's
//! currency (docs/decisions.md 7.20 part 5). A cut to `scale` rounds by `mode` ([`Rounding`], default half away from zero; the SDK writes
//! it only when it is not the default). An operand without a value makes the result empty, a division by
//! zero too; `sum` skips related records without a value and is 0 over none. `spec/vectors/formula.json`
//! is the one exact specification every evaluator is tested against.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One node of a formula.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Formula {
    /// A field of the record the formula is on: `{"field": "quantity"}`.
    Field(FieldNode),
    /// A decimal literal: `{"value": "0.21"}`.
    Value(ValueNode),
    /// `sum` over a relation: `{"op": "sum", "path": "lines", "of": {...}}`.
    Sum(SumNode),
    /// Arithmetic: `{"op": "mul", "args": [a, b], "scale": 2}`.
    Op(OpNode),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldNode {
    pub field: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueNode {
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SumNode {
    pub op: SumOp,
    pub path: String,
    pub of: Box<Formula>,
}

/// The only operation a [`SumNode`] has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SumOp {
    Sum,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpNode {
    pub op: Arith,
    pub args: Vec<Formula>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<FormulaScale>,
    /// How the cut to `scale` rounds; absent is [`Rounding::HalfUp`], which is never written. Only `mul`
    /// with a scale, `div` and `round` take one (the schema and `zn check`, `ZN-E272`, refuse the rest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Rounding>,
}

/// What a cut rounds to: a number of digits, or the decimals of the currency of the money field the
/// formula computes (`"currency"`, docs/decisions.md 7.20 part 5), the only string the manifest takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FormulaScale {
    Digits(u16),
    Currency,
}

impl FormulaScale {
    /// The number of digits; `None` for a cut to the currency.
    #[must_use]
    pub const fn digits(self) -> Option<u16> {
        match self {
            Self::Digits(d) => Some(d),
            Self::Currency => None,
        }
    }
}

impl Serialize for FormulaScale {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Digits(d) => s.serialize_u16(*d),
            Self::Currency => s.serialize_str(CURRENCY_SCALE),
        }
    }
}

impl<'de> Deserialize<'de> for FormulaScale {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl serde::de::Visitor<'_> for Visit {
            type Value = FormulaScale;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "a whole number of digits or \"{CURRENCY_SCALE}\"")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<FormulaScale, E> {
                u16::try_from(v)
                    .map(FormulaScale::Digits)
                    .map_err(|_| E::custom(format!("scale {v} is too large")))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<FormulaScale, E> {
                u64::try_from(v)
                    .map_err(|_| E::custom(format!("scale {v} is below 0")))
                    .and_then(|v| self.visit_u64(v))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<FormulaScale, E> {
                if v == CURRENCY_SCALE {
                    Ok(FormulaScale::Currency)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Str(v), &self))
                }
            }
        }
        d.deserialize_any(Visit)
    }
}

/// The string a cut to the currency's decimals writes as its `scale`.
pub const CURRENCY_SCALE: &str = "currency";

/// How a cut to a scale rounds: the names of `@znova/sdk/decimal` `Rounding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rounding {
    /// Half away from zero.
    #[default]
    HalfUp,
    /// Half to the even neighbour.
    HalfEven,
    /// Toward zero.
    Down,
    /// Away from zero.
    Up,
    /// Toward negative infinity.
    Floor,
    /// Toward positive infinity.
    Ceiling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Round,
}

impl Arith {
    /// How many arguments the operation takes.
    #[must_use]
    pub const fn arity(self) -> usize {
        match self {
            Self::Round => 1,
            Self::Add | Self::Sub | Self::Mul | Self::Div => 2,
        }
    }

    /// Whether `scale` is required (`div`, `round`), optional (`mul`) or refused (`add`, `sub`).
    #[must_use]
    pub const fn scale(self) -> Scale {
        match self {
            Self::Div | Self::Round => Scale::Required,
            Self::Mul => Scale::Optional,
            Self::Add | Self::Sub => Scale::None,
        }
    }
}

/// Whether an operation takes a `scale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Required,
    Optional,
    None,
}

/// The largest formula scale (rule 18): `zn_sql::query::Expr` scales are one byte, and a scale is written
/// into the SQL text as a power of ten.
pub const MAX_SCALE: u16 = 255;

impl Formula {
    /// Every field path the formula reads from the record it is on (`lines.amount` inside a sum over
    /// `lines`), in order, each once: what `compute.depends` must list.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.collect("", &mut out);
        out
    }

    fn collect(&self, prefix: &str, out: &mut Vec<String>) {
        match self {
            Self::Field(f) => {
                let path = format!("{prefix}{}", f.field);
                if !out.contains(&path) {
                    out.push(path);
                }
            }
            Self::Value(_) => {}
            Self::Sum(s) => s.of.collect(&format!("{prefix}{}.", s.path), out),
            Self::Op(o) => {
                for arg in &o.args {
                    arg.collect(prefix, out);
                }
            }
        }
    }
}

/// The scale a formula's result has, worked out without data (contracts-next 1.5): what `zn check`
/// compares with the target field (`ZN-E270`, `ZN-E471`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultScale {
    /// Every value the formula gives has at most this many decimals (a `sum` over no rows has 0).
    Known(u8),
    /// At most the decimals of the target money field's currency (docs/decisions.md 7.20 part 5): a
    /// cut to the currency, or a money input in the target's currency.
    Currency,
    /// A `money` input of another currency (stored at any scale), or an exact `mul` whose scale passes
    /// [`MAX_SCALE`].
    Unknown,
}

impl Formula {
    /// The static result scale: a field gives what `input` says for its path (`lines.amount` inside
    /// a sum over `lines`; a `decimal(p,s)` field `s`, an `int` 0, a `money` field
    /// [`ResultScale::Unknown`]); a literal its decimals; `add` and `sub` the larger; an exact `mul`
    /// the sum; a node with a `scale` that scale (a cut to the currency [`ResultScale::Currency`]);
    /// `sum` its term's. `add` and `sub` of `Currency` with `Currency` or `Known(0)` give `Currency`,
    /// an exact `mul` of `Currency` by `Known(0)` too (docs/decisions.md 7.20 part 5); any other mix
    /// with `Currency`, and any unknown operand, makes `add`, `sub` and an exact `mul` unknown. An exact `mul` anywhere in the formula whose scale passes
    /// [`MAX_SCALE`] makes the whole formula unknown, even under a cut: every intermediate value
    /// then has at most 255 decimals, far inside what Rust, JavaScript and Postgres compute exactly,
    /// so the three evaluators can never differ. A malformed node (wrong arguments, a scale past
    /// [`MAX_SCALE`]) is unknown too: `zn check` reports it on its own.
    ///
    /// This rule has one copy outside Rust: `resultScale` in `packages/sdk/src/arithmetic.ts`, which
    /// keeps the build's ZN-M111 hint to formulas this check accepts. Change both together;
    /// `packages/sdk/test/arithmetic.test.ts` runs the copy over every case of
    /// `spec/vectors/formula.json`.
    #[must_use]
    pub fn scale(&self, input: &mut dyn FnMut(&str) -> ResultScale) -> ResultScale {
        self.scale_at("", input).unwrap_or(ResultScale::Unknown)
    }

    /// The result scale; `None` when an exact `mul` in the formula passes [`MAX_SCALE`].
    fn scale_at(
        &self,
        prefix: &str,
        input: &mut dyn FnMut(&str) -> ResultScale,
    ) -> Option<ResultScale> {
        let known = |s: u16| {
            u8::try_from(s)
                .ok()
                .filter(|s| u16::from(*s) <= MAX_SCALE)
                .map_or(ResultScale::Unknown, ResultScale::Known)
        };
        Some(match self {
            Self::Field(f) => input(&format!("{prefix}{}", f.field)),
            Self::Value(v) => v
                .value
                .split_once('.')
                .map_or(ResultScale::Known(0), |(_, d)| {
                    u16::try_from(d.len()).map_or(ResultScale::Unknown, known)
                }),
            Self::Sum(s) => s.of.scale_at(&format!("{prefix}{}.", s.path), input)?,
            Self::Op(o) => {
                let mut scales = Vec::with_capacity(o.args.len());
                for arg in &o.args {
                    scales.push(arg.scale_at(prefix, input)?);
                }
                if o.args.len() != o.op.arity() {
                    return Some(ResultScale::Unknown);
                }
                match o.scale {
                    Some(FormulaScale::Digits(scale)) => return Some(known(scale)),
                    Some(FormulaScale::Currency) => return Some(ResultScale::Currency),
                    None => {}
                }
                let (Some(first), Some(second)) = (scales.first().copied(), scales.get(1).copied())
                else {
                    return Some(ResultScale::Unknown);
                };
                let (a, b) = match (first, second) {
                    (ResultScale::Known(a), ResultScale::Known(b)) => (a, b),
                    (ResultScale::Currency, ResultScale::Currency) => {
                        return Some(match o.op {
                            Arith::Add | Arith::Sub => ResultScale::Currency,
                            Arith::Mul | Arith::Div | Arith::Round => ResultScale::Unknown,
                        });
                    }
                    (ResultScale::Currency, ResultScale::Known(0))
                    | (ResultScale::Known(0), ResultScale::Currency) => {
                        return Some(match o.op {
                            Arith::Add | Arith::Sub | Arith::Mul => ResultScale::Currency,
                            Arith::Div | Arith::Round => ResultScale::Unknown,
                        });
                    }
                    _ => return Some(ResultScale::Unknown),
                };
                match o.op {
                    Arith::Mul => {
                        let sum = u16::from(a) + u16::from(b);
                        if sum > MAX_SCALE {
                            return None;
                        }
                        known(sum)
                    }
                    Arith::Add | Arith::Sub => ResultScale::Known(a.max(b)),
                    Arith::Div | Arith::Round => ResultScale::Unknown,
                }
            }
        })
    }

    /// Whether a node of the formula cuts to the currency's decimals (`scale: "currency"`), a sum's
    /// term included: such a formula reads the target currency's decimals once per record, before any
    /// operand (docs/decisions.md 7.20 part 5), and its `depends` carry their path.
    #[must_use]
    pub fn has_currency_cut(&self) -> bool {
        match self {
            Self::Field(_) | Self::Value(_) => false,
            Self::Sum(s) => s.of.has_currency_cut(),
            Self::Op(o) => {
                o.scale == Some(FormulaScale::Currency) || o.args.iter().any(Self::has_currency_cut)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: serde_json::Value) -> Result<Formula, serde_json::Error> {
        serde_json::from_value(v)
    }

    #[test]
    fn every_node_round_trips() -> Result<(), serde_json::Error> {
        let json = serde_json::json!({
            "op": "round",
            "args": [{ "op": "sum", "path": "lines", "of": { "op": "mul", "args": [{ "field": "quantity" }, { "value": "0.5" }] } }],
            "scale": 2
        });
        let f = parse(json.clone())?;
        assert_eq!(serde_json::to_value(&f)?, json);
        assert_eq!(f.paths(), vec!["lines.quantity".to_owned()]);
        Ok(())
    }

    #[test]
    fn unknown_keys_and_operations_are_refused() {
        assert!(parse(serde_json::json!({ "field": "a", "extra": 1 })).is_err());
        assert!(parse(serde_json::json!({ "op": "pow", "args": [] })).is_err());
        assert!(parse(serde_json::json!({ "op": "sum", "path": "lines" })).is_err());
        assert!(parse(serde_json::json!({ "value": 1 })).is_err());
    }

    #[test]
    fn paths_are_listed_once_in_order() -> Result<(), serde_json::Error> {
        let f = parse(
            serde_json::json!({ "op": "add", "args": [{ "field": "b" }, { "op": "mul", "args": [{ "field": "a" }, { "field": "b" }] }] }),
        )?;
        assert_eq!(f.paths(), vec!["b".to_owned(), "a".to_owned()]);
        Ok(())
    }

    #[test]
    fn mode_is_read_and_written_back_only_when_present() -> Result<(), serde_json::Error> {
        let json = serde_json::json!({ "op": "div", "args": [{ "field": "a" }, { "field": "b" }], "scale": 2, "mode": "half_even" });
        let f = parse(json.clone())?;
        assert!(matches!(&f, Formula::Op(o) if o.mode == Some(Rounding::HalfEven)));
        assert_eq!(serde_json::to_value(&f)?, json);
        let plain = serde_json::json!({ "op": "round", "args": [{ "field": "a" }], "scale": 2 });
        assert_eq!(serde_json::to_value(parse(plain.clone())?)?, plain);
        for (name, mode) in [
            ("half_up", Rounding::HalfUp),
            ("half_even", Rounding::HalfEven),
            ("down", Rounding::Down),
            ("up", Rounding::Up),
            ("floor", Rounding::Floor),
            ("ceiling", Rounding::Ceiling),
        ] {
            assert_eq!(
                serde_json::from_value::<Rounding>(serde_json::json!(name))?,
                mode
            );
        }
        assert!(parse(serde_json::json!({ "op": "round", "args": [{ "field": "a" }], "scale": 2, "mode": "nearest" })).is_err());
        Ok(())
    }

    #[test]
    fn a_scale_is_digits_or_the_currency_and_nothing_else() -> Result<(), serde_json::Error> {
        let json = serde_json::json!({ "op": "round", "args": [{ "field": "a" }], "scale": "currency", "mode": "down" });
        let f = parse(json.clone())?;
        assert!(matches!(&f, Formula::Op(o) if o.scale == Some(FormulaScale::Currency)));
        assert_eq!(serde_json::to_value(&f)?, json);
        assert_eq!(FormulaScale::Currency.digits(), None);
        assert_eq!(FormulaScale::Digits(3).digits(), Some(3));
        for bad in [
            serde_json::json!("Currency"),
            serde_json::json!("2"),
            serde_json::json!(-1),
            serde_json::json!(70_000),
            serde_json::json!(1.5),
        ] {
            let formula =
                serde_json::json!({ "op": "round", "args": [{ "field": "a" }], "scale": bad });
            assert!(parse(formula.clone()).is_err(), "{formula}");
        }
        Ok(())
    }

    #[test]
    fn arity_and_scale_per_operation() {
        assert_eq!(Arith::Round.arity(), 1);
        assert_eq!(Arith::Add.arity(), 2);
        assert_eq!(Arith::Div.scale(), Scale::Required);
        assert_eq!(Arith::Mul.scale(), Scale::Optional);
        assert_eq!(Arith::Sub.scale(), Scale::None);
    }

    #[test]
    fn result_scale_per_node() -> Result<(), serde_json::Error> {
        use serde_json::json;
        let mut input = |path: &str| match path {
            "a" => ResultScale::Known(2),
            "n" => ResultScale::Known(0),
            "lines.amount" => ResultScale::Known(3),
            "big" => ResultScale::Known(200),
            _ => ResultScale::Unknown,
        };
        let mut scale = |v: serde_json::Value| -> Result<ResultScale, serde_json::Error> {
            Ok(parse(v)?.scale(&mut input))
        };
        let (a, n, fee, big) = (
            || json!({ "field": "a" }),
            || json!({ "field": "n" }),
            || json!({ "field": "fee" }),
            || json!({ "field": "big" }),
        );
        let digits55 = || format!("0.{}", "1".repeat(55));
        let digits56 = || format!("0.{}", "1".repeat(56));
        let cases = [
            (a(), ResultScale::Known(2)),
            (json!({ "value": "0.215" }), ResultScale::Known(3)),
            (json!({ "value": "-7" }), ResultScale::Known(0)),
            (
                json!({ "op": "add", "args": [a(), n()] }),
                ResultScale::Known(2),
            ),
            (
                json!({ "op": "sub", "args": [n(), a()] }),
                ResultScale::Known(2),
            ),
            (
                json!({ "op": "mul", "args": [a(), a()] }),
                ResultScale::Known(4),
            ),
            (
                json!({ "op": "mul", "args": [a(), fee()], "scale": 1 }),
                ResultScale::Known(1),
            ),
            (
                json!({ "op": "div", "args": [fee(), a()], "scale": 5 }),
                ResultScale::Known(5),
            ),
            (
                json!({ "op": "round", "args": [fee()], "scale": 255 }),
                ResultScale::Known(255),
            ),
            (
                json!({ "op": "round", "args": [a()], "scale": 256 }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "add", "args": [a(), fee()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "mul", "args": [fee(), a()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "mul", "args": [big(), { "value": digits55() }] }),
                ResultScale::Known(255),
            ),
            (
                json!({ "op": "mul", "args": [big(), { "value": digits56() }] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "round", "args": [{ "op": "mul", "args": [big(), { "value": digits56() }] }], "scale": 2 }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "round", "args": [{ "op": "mul", "args": [big(), { "value": digits55() }] }], "scale": 2 }),
                ResultScale::Known(2),
            ),
            (json!({ "op": "add", "args": [a()] }), ResultScale::Unknown),
            (
                json!({ "op": "sum", "path": "lines", "of": { "field": "amount" } }),
                ResultScale::Known(3),
            ),
            (
                json!({ "op": "add", "args": [n(), { "op": "sum", "path": "lines", "of": { "field": "nope" } }] }),
                ResultScale::Unknown,
            ),
        ];
        for (formula, want) in cases {
            assert_eq!(scale(formula.clone())?, want, "{formula}");
        }
        Ok(())
    }

    /// The currency's decimals as a result scale (docs/decisions.md 7.20 part 5): `amount` is money in
    /// the target's currency, `fee` money of another.
    #[test]
    fn result_scale_with_the_currency() -> Result<(), serde_json::Error> {
        use serde_json::json;
        let mut input = |path: &str| match path {
            "a" => ResultScale::Known(2),
            "n" => ResultScale::Known(0),
            "amount" | "lines.cut" => ResultScale::Currency,
            _ => ResultScale::Unknown,
        };
        let mut scale = |v: serde_json::Value| -> Result<ResultScale, serde_json::Error> {
            Ok(parse(v)?.scale(&mut input))
        };
        let (a, n, fee, amt) = (
            || json!({ "field": "a" }),
            || json!({ "field": "n" }),
            || json!({ "field": "fee" }),
            || json!({ "field": "amount" }),
        );
        let cases = [
            (json!({ "field": "amount" }), ResultScale::Currency),
            (
                json!({ "op": "round", "args": [fee()], "scale": "currency" }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "div", "args": [a(), fee()], "scale": "currency", "mode": "down" }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "mul", "args": [fee(), a()], "scale": "currency" }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "add", "args": [amt(), amt()] }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "sub", "args": [amt(), n()] }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "add", "args": [{ "value": "3" }, amt()] }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "add", "args": [amt(), a()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "add", "args": [amt(), fee()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "mul", "args": [amt(), n()] }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "mul", "args": [n(), amt()] }),
                ResultScale::Currency,
            ),
            (
                json!({ "op": "mul", "args": [amt(), a()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "mul", "args": [amt(), amt()] }),
                ResultScale::Unknown,
            ),
            (
                json!({ "op": "round", "args": [amt()], "scale": 2 }),
                ResultScale::Known(2),
            ),
            (
                json!({ "op": "sum", "path": "lines", "of": { "field": "cut" } }),
                ResultScale::Currency,
            ),
        ];
        for (formula, want) in cases {
            assert_eq!(scale(formula.clone())?, want, "{formula}");
        }
        Ok(())
    }

    #[test]
    fn a_currency_cut_is_found_at_any_depth() -> Result<(), serde_json::Error> {
        use serde_json::json;
        let f = |name: &str| json!({ "field": name });
        let cut = json!({ "op": "round", "args": [f("a")], "scale": "currency" });
        for (formula, want) in [
            (f("a"), false),
            (json!({ "value": "1.5" }), false),
            (
                json!({ "op": "round", "args": [f("a")], "scale": 2 }),
                false,
            ),
            (cut.clone(), true),
            (json!({ "op": "add", "args": [f("b"), cut.clone()] }), true),
            (json!({ "op": "sum", "path": "lines", "of": cut }), true),
            (
                json!({ "op": "sum", "path": "lines", "of": f("charge") }),
                false,
            ),
        ] {
            assert_eq!(
                parse(formula.clone())?.has_currency_cut(),
                want,
                "{formula}"
            );
        }
        Ok(())
    }
}
