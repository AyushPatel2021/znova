//! Formula computes (docs/decisions.md section 4, "Module authoring"): an expression the SDK records at
//! build time, so the engine can check it and render it to SQL, and the browser can evaluate it, with no
//! module code involved. Until the write path renders it, the bundle's generated function (`compute.function`)
//! evaluates the same expression.
//!
//! Exact decimal arithmetic only, a fixed set of operations: a field of the record (a dotted path
//! through `ref` fields), a decimal literal, `add`, `sub`, `mul` (exact, or rounded to `scale`), `div`
//! (rounded to `scale`), `round` (to `scale`), and `sum` of an expression over a `children` or `ref_many`
//! relation. Rounding is half away from zero. An operand without a value makes the result empty, a
//! division by zero too; `sum` skips related records without a value and is 0 over none.

use serde::{Deserialize, Serialize};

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
    pub scale: Option<u16>,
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

/// The largest scale Postgres `numeric` holds.
pub const MAX_SCALE: u16 = 16383;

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
    fn arity_and_scale_per_operation() {
        assert_eq!(Arith::Round.arity(), 1);
        assert_eq!(Arith::Add.arity(), 2);
        assert_eq!(Arith::Div.scale(), Scale::Required);
        assert_eq!(Arith::Mul.scale(), Scale::Optional);
        assert_eq!(Arith::Sub.scale(), Scale::None);
    }
}
