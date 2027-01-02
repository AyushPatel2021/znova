//! A negative condition on a path through references (docs/decisions.md section 4 "Filters",
//! "Compiled semantics"): `!=`, `not_in` and `= null` hold on a row whose reference is empty, so a
//! path of references compiles as `not` of its positive twin. The first hop answers `NOT EXISTS` of
//! the whole rest of the path with the opposite operator. The index a declared path needs follows the
//! same rule ([`crate::paths`]), so the two never disagree.

use std::borrow::Cow;

use super::Compiler;
use super::filter::{Segment, Walk, segment};
use crate::filter::{Condition, FilterValue, Op};
use crate::manifest::FieldKind;
use crate::registry::{Field, Model, Storage};

/// What one name of a path stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Ref,
    /// A `ref_many` or `children` relation.
    Many,
    /// The system column `id`.
    Id,
    /// Any other column.
    Column,
}

impl Step {
    pub(crate) fn of(kind: &FieldKind) -> Step {
        match kind {
            FieldKind::Ref { .. } => Step::Ref,
            FieldKind::RefMany { .. } | FieldKind::Children { .. } => Step::Many,
            _ => Step::Column,
        }
    }
}

/// Whether a row without a value matches the operator (`null`: the value compared with is null):
/// `= null`, and the two-valued `!=` and `not_in`.
pub(crate) fn keeps_empty(op: Op, null: bool) -> bool {
    match op {
        Op::Eq => null,
        Op::Ne => !null && !std::env::var("MUTANT").is_ok_and(|v| v == "ne-never-flips"),
        Op::NotIn => true,
        _ => false,
    }
}

/// Whether the reference `steps` starts with is a hop where an operator that keeps empty values
/// flips: what follows it is references to the end, or references and then one column or one bare
/// relation. A `ref_many` or `children` with more of the path after it asks for some related row, so
/// nothing flips before it. `customer` and `customer.id` are the reference's own column, no hop.
fn flips_at(steps: &[Step]) -> bool {
    match steps {
        [Step::Ref, between @ .., last] => {
            let own_column = between.is_empty() && *last == Step::Id;
            !own_column && between.iter().all(|s| *s == Step::Ref)
        }
        _ => false,
    }
}

/// Whether an operator that keeps empty values flips at some reference of the path `steps`.
pub(crate) fn flips(steps: &[Step]) -> bool {
    (0..steps.len()).any(|i| steps.get(i..).is_some_and(flips_at))
}

impl<'c> Walk<'c> {
    /// The condition to compile: as it was written, or its opposite below a reference hop that
    /// flipped it. Checks and messages read [`Walk::c`], the operator its author wrote.
    pub(crate) fn compiled(&self) -> Cow<'c, Condition> {
        if !self.flipped {
            return Cow::Borrowed(self.c);
        }
        let op = match self.c.op {
            Op::Ne => Op::Eq,
            Op::NotIn => Op::In,
            Op::Eq => Op::Ne,
            op => op,
        };
        Cow::Owned(Condition {
            op,
            ..self.c.clone()
        })
    }
}

impl Compiler<'_> {
    /// Whether the condition of `w` flips at the reference into `target`, `rest` the path after it.
    /// Only a path whose every name resolves flips: one already reported as broken compiles to
    /// `FALSE` with no error of its own, which a `NOT` around it would turn into every row.
    pub(crate) fn flips_here(&self, target: &Model, rest: &[&str], w: Walk<'_>) -> bool {
        if w.flipped || !keeps_empty(w.c.op, w.c.value == FilterValue::Null) {
            return false;
        }
        let mut steps = vec![Step::Ref];
        let mut model = Some(target);
        for name in rest {
            let Some(at) = model else {
                return false; // past a field that is no relation
            };
            let (step, next) = match segment(self.reg, at, name, w.viewer()) {
                Segment::System("id", _) => (Step::Id, None),
                Segment::System(..) => (Step::Column, None),
                Segment::Field(f) => match self.resolved(f) {
                    Some(found) => found,
                    None => return false,
                },
                Segment::Hidden(_) | Segment::Broken | Segment::Unknown => return false,
            };
            steps.push(step);
            model = next;
        }
        flips_at(&steps)
    }

    /// What `f` is on a path and the model it leads to, or `None` when its column, its link table,
    /// its target or its inverse did not resolve.
    fn resolved(&self, f: &Field) -> Option<(Step, Option<&Model>)> {
        let step = Step::of(&f.kind);
        if step == Step::Column {
            return f.column().map(|_| (step, None));
        }
        let target = self.reg.get(f.target?)?;
        let stored = match &f.kind {
            FieldKind::Children { inverse, .. } => {
                target.field(inverse).and_then(Field::column).is_some()
            }
            FieldKind::RefMany { .. } => matches!(f.storage, Storage::Link(_)),
            _ => f.column().is_some(),
        };
        (stored || std::env::var("MUTANT").is_ok_and(|v| v == "broken-name"))
            .then_some((step, Some(target)))
    }
}

#[cfg(test)]
mod tests {
    use zn_sql::query::Cond;

    use super::Step::{Column, Id, Many, Ref};
    use super::*;

    #[test]
    fn only_operators_that_keep_empty_values() {
        for (op, null, want) in [
            (Op::Eq, true, true),
            (Op::Eq, false, false),
            (Op::Ne, true, false),
            (Op::Ne, false, true),
            (Op::NotIn, false, true),
            (Op::In, false, false),
            (Op::Lt, false, false),
            (Op::Contains, false, false),
        ] {
            assert_eq!(keeps_empty(op, null), want, "{op:?} {null}");
        }
    }

    #[test]
    fn a_path_flips_at_its_first_reference_only_when_references_lead_to_its_end() {
        let cases: &[(&[Step], bool, bool)] = &[
            (&[Ref, Column], true, true),
            (&[Ref, Ref], true, true),
            (&[Ref, Ref, Ref, Column], true, true),
            (&[Ref, Ref, Id], true, true),
            (&[Ref, Many], true, true),
            (&[Ref, Ref, Many], true, true),
            // The reference's own column.
            (&[Ref], false, false),
            (&[Ref, Id], false, false),
            // Some related row.
            (&[Ref, Many, Column], false, false),
            (&[Ref, Many, Id], false, false),
            (&[Many, Column], false, false),
            (&[Many, Ref], false, false),
            (&[Column], false, false),
            (&[], false, false),
            // Inside the related row.
            (&[Many, Ref, Column], false, true),
            (&[Ref, Many, Ref, Column], false, true),
        ];
        for &(steps, here, anywhere) in cases {
            assert_eq!(flips_at(steps), here, "{steps:?}");
            assert_eq!(flips(steps), anywhere, "{steps:?}");
        }
    }

    /// A name on the path that did not resolve is reported by `zn check` and compiles to `FALSE`
    /// with no error of its own: a `NOT` around it would match every row.
    #[test]
    fn a_path_with_a_broken_name_never_flips() {
        let fixture = |text: &str| {
            serde_json::from_str::<serde_json::Value>(text).unwrap_or_else(|e| panic!("{e}"))
        };
        let mut contacts = fixture(include_str!("../../tests/fixtures/contacts.json"));
        // `employer` points at no model, and `employees` is the relation back through it.
        contacts["models"][1]["fields"][4]["type"]["target"] = "contacts:gone".into();
        let sales = fixture(include_str!("../../tests/fixtures/sales.json"));
        let manifests: Vec<crate::manifest::Manifest> = [contacts, sales]
            .into_iter()
            .map(|m| serde_json::from_value(m).unwrap_or_else(|e| panic!("{e}")))
            .collect();
        let (reg, findings) = crate::check::run(&manifests, &crate::physical::Catalog::default());
        assert!(findings.iter().any(crate::check::Finding::is_error));
        let ctx = crate::compile::Ctx::role_run(1, crate::compile::Date::UNIX_EPOCH);
        let Some(order) = reg.model("sales:order").map(Model::handle) else {
            panic!("no order");
        };
        for path in [
            "customer.employer",
            "customer.employer.name",
            "customer.employees",
        ] {
            for (op, value) in [("!=", serde_json::json!(1)), ("=", serde_json::Value::Null)] {
                let filter =
                    crate::filter::Filter::from_json(&serde_json::json!([path, op, value]))
                        .unwrap_or_else(|e| panic!("{e}"));
                let cond = Compiler::new(&reg, &ctx).filter(order, &filter, "sales");
                assert!(
                    matches!(&cond, Ok(Cond::Exists(e)) if e.filter == Cond::False),
                    "{path} {op}: {cond:?}"
                );
            }
        }
    }
}
