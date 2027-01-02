//! Checks of what the authoring contract adds to the manifest (docs/decisions.md section 4, "Module
//! authoring"): formula computes (`ZN-E230`), `follow` (`ZN-E231`), action `when` (`ZN-E233`; its
//! filter is type-checked with the other filters) and action `writes` (`ZN-E234`, and the warning
//! `ZN-E235` suggesting it). Switched-off checks are checked where the registry
//! applies them (`registry::disable`, `ZN-E232`).

use crate::manifest::{
    Arith, FieldKind, Formula, FormulaScale, MAX_SCALE, OpNode, Records, Rounding, Scale,
};
use crate::registry::{Field, Model, Registry};

use super::models::{Walk, walk};
use super::{Finding, code};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    let cyclic = super::formula::cycles(reg, findings);
    for model in reg.models() {
        let mut clean = Vec::new();
        for field in model.fields() {
            if let Some(formula) = field.compute.as_ref().and_then(|c| c.formula.as_ref()) {
                let on_cycle = cyclic.contains(&(model.handle(), field.name.clone()));
                if formula_field(reg, model, field, formula, findings) && !on_cycle {
                    clean.push((field, formula));
                }
            }
        }
        super::formula::model_checks(reg, model, &clean, findings);
        follow(reg, model, findings);
        for action in &model.actions {
            if action.when.is_some() && action.records == Records::NoRecords {
                findings.push(
                    Finding::error(
                        code::ACTION_WHEN,
                        &action.origin.module,
                        format!("{}/when", action.origin.pointer),
                        format!(
                            "action {:?} runs on no records but has a when condition",
                            action.name
                        ),
                    )
                    .fix("remove when, or set records to one or many"),
                );
            }
            writes(reg, model, action, findings);
        }
    }
}

/// The form of one formula (`ZN-E230`, `ZN-E272`, `ZN-E273`); whether it is clean, so the scale and
/// size checks (`check/formula.rs`) may run on it.
fn formula_field(
    reg: &Registry,
    model: &Model,
    field: &Field,
    formula: &Formula,
    findings: &mut Vec<Finding>,
) -> bool {
    let module = field.origin.module.as_str();
    let at = format!("{}/compute/formula", field.origin.pointer);
    let mut push = |pointer: String, message: String, fix: &str| {
        findings.push(Finding::error(code::FORMULA, module, pointer, message).fix(fix));
    };
    if !matches!(
        field.kind,
        FieldKind::Decimal { .. } | FieldKind::Money { .. }
    ) {
        push(
            at.clone(),
            format!(
                "{:?} is a formula compute, but formulas give decimals and {:?} is not a decimal or money field",
                field.name, field.name
            ),
            "compute it with get, or make the field decimal or money",
        );
    }
    if let Some(compute) = &field.compute {
        let mut paths = formula.paths();
        // A stored sum of its rows' money reads their currency and the target's, which the run-time
        // mix check compares, so a switch of either recomputes it.
        if compute.store {
            super::money::mix_paths(reg, model, field, formula, &mut paths);
        }
        // A cut to the currency reads the target currency's decimals too, last (docs/decisions.md
        // 7.20 part 5); found only for such a formula, so no other allocates more.
        if formula.has_currency_cut()
            && let (FieldKind::Money { currency }, Some(capability)) = (&field.kind, reg.currency())
        {
            let decimals = format!("{currency}.{}", capability.decimals);
            if !paths.contains(&decimals) {
                paths.push(decimals);
            }
        }
        if compute.depends != paths {
            push(
                format!("{}/compute/depends", field.origin.pointer),
                format!(
                    "depends {:?} is not what the formula reads ({paths:?})",
                    compute.depends
                ),
                "rebuild the module: the build derives depends from the formula",
            );
        }
    }
    let mut nodes = Nodes {
        reg,
        viewer: module,
        errors: Vec::new(),
        modes: Vec::new(),
        scales: Vec::new(),
    };
    nodes.node(model, formula, &at, 0);
    let well_formed = nodes.errors.is_empty() && nodes.scales.is_empty();
    for (pointer, message) in nodes.errors {
        push(
            pointer,
            message,
            "use arithmetic on decimal, money and int fields, and sum over children or ref_many relations",
        );
    }
    for (pointer, message) in nodes.modes {
        findings.push(
            Finding::error(code::FORMULA_MODE, module, pointer, message).fix(
                "remove mode: only mul with a scale, div and round take one, and never half_up",
            ),
        );
    }
    for (pointer, message) in nodes.scales {
        findings.push(
            Finding::error(code::FORMULA_SCALE_MAX, module, pointer, message)
                .fix(format!("cut to a scale of at most {MAX_SCALE}")),
        );
    }
    well_formed
}

/// Formulas nest at most this deep (the SDK records far less; the cap bounds the walk).
const MAX_DEPTH: usize = 64;

/// Walks one formula, collecting `(pointer, message)` for every mistake.
struct Nodes<'a> {
    reg: &'a Registry,
    /// The module whose formula it is: what it may see.
    viewer: &'a str,
    errors: Vec<(String, String)>,
    /// A rounding `mode` on a node that cuts nothing (`ZN-E272`).
    modes: Vec<(String, String)>,
    /// A node scale above [`MAX_SCALE`] (`ZN-E273`).
    scales: Vec<(String, String)>,
}

impl Nodes<'_> {
    fn node(&mut self, model: &Model, f: &Formula, at: &str, depth: usize) {
        if depth > MAX_DEPTH {
            self.errors.push((
                at.to_owned(),
                format!("the formula nests deeper than {MAX_DEPTH}"),
            ));
            return;
        }
        match f {
            Formula::Field(n) => match walk(self.reg, model, &n.field, self.viewer) {
                // A compute logic runs on read has no column and no formula to inline.
                Walk::Field(found)
                    if found
                        .compute
                        .as_ref()
                        .is_some_and(|c| !c.store && c.formula.is_none()) =>
                {
                    self.errors.push((
                        format!("{at}/field"),
                        format!(
                            "{:?} is computed by logic on read: a formula reads stored values and other formulas",
                            n.field
                        ),
                    ));
                }
                Walk::Field(found) if numeric(&found.kind) => {}
                Walk::Field(found) => self.errors.push((
                    format!("{at}/field"),
                    format!(
                        "{:?} is a {} field, not a number",
                        n.field,
                        kind_name(&found.kind)
                    ),
                )),
                Walk::System
                    if matches!(
                        n.field.rsplit('.').next(),
                        Some("created_at" | "updated_at")
                    ) =>
                {
                    self.errors.push((
                        format!("{at}/field"),
                        format!("{:?} is a datetime system column, not a number", n.field),
                    ));
                }
                Walk::System | Walk::Broken => {}
                Walk::Bad(why) => self
                    .errors
                    .push((format!("{at}/field"), format!("{:?}: {why}", n.field))),
            },
            Formula::Value(v) => {
                if !is_decimal(&v.value) {
                    self.errors.push((
                        format!("{at}/value"),
                        format!("{:?} is not a decimal", v.value),
                    ));
                }
            }
            Formula::Sum(s) => match walk(self.reg, model, &s.path, self.viewer) {
                Walk::Field(found)
                    if matches!(
                        found.kind,
                        FieldKind::Children { .. } | FieldKind::RefMany { .. }
                    ) =>
                {
                    if let Some(target) = found.target.and_then(|t| self.reg.get(t)) {
                        self.node(target, &s.of, &format!("{at}/of"), depth + 1);
                    }
                }
                Walk::Field(found) => self.errors.push((
                    format!("{at}/path"),
                    format!(
                        "sum over {:?}, a {} field, not children or ref_many",
                        s.path,
                        kind_name(&found.kind)
                    ),
                )),
                Walk::System | Walk::Broken => {}
                Walk::Bad(why) => self
                    .errors
                    .push((format!("{at}/path"), format!("{:?}: {why}", s.path))),
            },
            Formula::Op(o) => self.op(model, o, at, depth),
        }
    }

    /// Arity, scale and a literal zero divisor of one operation, then its arguments.
    fn op(&mut self, model: &Model, o: &OpNode, at: &str, depth: usize) {
        if o.args.len() != o.op.arity() {
            self.errors.push((
                format!("{at}/args"),
                format!(
                    "{:?} takes {} arguments, not {}",
                    o.op,
                    o.op.arity(),
                    o.args.len()
                ),
            ));
        }
        match (o.op.scale(), o.scale) {
            (Scale::Required, None) => self
                .errors
                .push((at.to_owned(), format!("{:?} needs a scale", o.op))),
            (Scale::None, Some(_)) => self
                .errors
                .push((format!("{at}/scale"), format!("{:?} takes no scale", o.op))),
            (_, Some(FormulaScale::Digits(s))) if s > MAX_SCALE => self.scales.push((
                format!("{at}/scale"),
                format!("scale {s} is above {MAX_SCALE}"),
            )),
            _ => {}
        }
        // A mode only says how a cut to a scale rounds: add, sub and an exact mul cut nothing. The
        // default is never written, so each formula has one form (the SDK leaves it out too).
        if o.mode.is_some() && (o.op.scale() == Scale::None || o.scale.is_none()) {
            self.modes.push((
                format!("{at}/mode"),
                format!("{:?} has a rounding mode but cuts to no scale", o.op),
            ));
        } else if o.mode == Some(Rounding::HalfUp) {
            self.modes.push((
                format!("{at}/mode"),
                "mode half_up is the default and is left out".to_owned(),
            ));
        }
        if o.op == Arith::Div
            && o.args
                .get(1)
                .is_some_and(|d| matches!(d, Formula::Value(v) if is_zero(&v.value)))
        {
            self.errors.push((
                format!("{at}/args/1"),
                "a division by the literal 0".to_owned(),
            ));
        }
        for (i, arg) in o.args.iter().enumerate() {
            self.node(model, arg, &format!("{at}/args/{i}"), depth + 1);
        }
    }
}

fn numeric(kind: &FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Decimal { .. } | FieldKind::Money { .. } | FieldKind::Int
    )
}

fn kind_name(kind: &FieldKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.get("kind").and_then(|k| k.as_str().map(str::to_owned)))
        .unwrap_or_default()
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?`, the decimal grammar of decisions 2.1.
fn is_decimal(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = digits
        .split_once('.')
        .map_or((digits, None), |(w, f)| (w, Some(f)));
    let whole_ok = whole == "0"
        || (!whole.is_empty()
            && !whole.starts_with('0')
            && whole.bytes().all(|b| b.is_ascii_digit()));
    whole_ok && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

fn is_zero(s: &str) -> bool {
    s.trim_start_matches('-')
        .bytes()
        .all(|b| b == b'0' || b == b'.')
}

/// `follow` names a `ref` field the owner declares, and following never comes back to the model.
fn follow(reg: &Registry, model: &Model, findings: &mut Vec<Finding>) {
    let Some(name) = &model.follow else {
        return;
    };
    let module = model.origin.module.as_str();
    let at = format!("{}/follow", model.origin.pointer);
    let field = model.field(name).filter(|f| f.origin.module == module);
    let Some(f) = field.filter(|f| matches!(f.kind, FieldKind::Ref { .. })) else {
        findings.push(
            Finding::error(
                code::FOLLOW,
                module,
                at,
                format!(
                    "follow names {name:?}, which is not a ref field {:?} declares",
                    model.id
                ),
            )
            .fix("name the ref field that points at the parent, e.g. follow: \"order\""),
        );
        return;
    };
    let mut seen = vec![model.id.as_str()];
    let mut next = f.target.and_then(|t| reg.get(t));
    while let Some(parent) = next {
        if seen.contains(&parent.id.as_str()) {
            findings.push(
                Finding::error(
                    code::FOLLOW,
                    module,
                    at,
                    format!(
                        "follow goes round in a cycle: {} -> {}",
                        seen.join(" -> "),
                        parent.id
                    ),
                )
                .fix("give one model of the cycle rules of its own instead of follow"),
            );
            return;
        }
        seen.push(parent.id.as_str());
        next = parent
            .follow
            .as_ref()
            .and_then(|n| parent.field(n))
            .and_then(|pf| pf.target)
            .and_then(|t| reg.get(t));
    }
    if seen.len() > crate::compile::MAX_FOLLOW + 1 {
        findings.push(
            Finding::error(
                code::FOLLOW,
                module,
                at,
                format!(
                    "follow chains {} models ({}), more than {}",
                    seen.len(),
                    seen.join(" -> "),
                    crate::compile::MAX_FOLLOW + 1
                ),
            )
            .fix("let a model nearer the top hold rules of its own"),
        );
    }
}

// ── Action writes (owner, 2026-11-25) ──

/// `writes` lists, sorted and once each, fields of the model the action's module sees, not computed
/// and not a file. (Every field it sees on its own model is its own or a dependency's, and no
/// dependency extends it, so `readonly` never stands in the way.) An action on records without
/// `writes` gets the warning that suggests it.
fn writes(
    reg: &Registry,
    model: &Model,
    action: &crate::registry::Action,
    findings: &mut Vec<Finding>,
) {
    let module = action.origin.module.as_str();
    let at = format!("{}/writes", action.origin.pointer);
    let Some(writes) = action.writes.as_deref() else {
        if action.records != Records::NoRecords {
            findings.push(
                Finding::warning(
                    code::WRITES_SUGGESTED,
                    module,
                    action.origin.pointer.clone(),
                    format!(
                        "action {:?} does not declare the fields it sets, so its writes are found only by running it",
                        action.name
                    ),
                )
                .fix("declare writes: [\"<field>\", ...]: the action is then planned in 2 round trips"),
            );
        }
        return;
    };
    if writes.is_empty() {
        findings.push(
            Finding::error(
                code::ACTION_WRITES,
                module,
                at,
                format!(
                    "writes of action {:?} is empty: a declared list names at least one field, and leaving it out means any field",
                    action.name
                ),
            )
            .fix("list the fields it sets, or leave writes out"),
        );
        return;
    }
    if !writes.windows(2).all(|w| w[0] < w[1]) {
        findings.push(
            Finding::error(
                code::ACTION_WRITES,
                module,
                at.clone(),
                "writes is not sorted or repeats a field",
            )
            .fix("rebuild the module: the build writes the list sorted"),
        );
    }
    for (i, name) in writes.iter().enumerate() {
        let why = match model
            .field(name)
            .filter(|f| reg.sees(module, &f.origin.module))
        {
            None => Some(format!(
                "{:?} has no field {name:?} {module:?} can see",
                model.id
            )),
            Some(f) if f.compute.is_some() => Some(format!("{name:?} is computed")),
            Some(f) if matches!(f.kind, FieldKind::File { .. }) => {
                Some(format!("{name:?} is a file field"))
            }
            Some(_) => None,
        };
        if let Some(why) = why {
            findings.push(
                Finding::error(
                    code::ACTION_WRITES,
                    module,
                    format!("{at}/{i}"),
                    format!("writes of action {:?}: {why}", action.name),
                )
                .fix("list only stored fields the action sets; computed fields follow from them"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_decimal, is_zero};

    #[test]
    fn decimal_grammar() {
        for ok in ["0", "-1", "12.50", "0.001"] {
            assert!(is_decimal(ok), "{ok}");
        }
        for bad in ["", "01", "1.", ".5", "1e3", "--1", "1,5"] {
            assert!(!is_decimal(bad), "{bad}");
        }
        assert!(is_zero("0.00") && is_zero("-0") && !is_zero("0.01"));
    }
}
