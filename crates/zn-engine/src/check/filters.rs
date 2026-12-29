//! Every filter in the installation, type-checked by the real compiler: record rules, check
//! constraints (same-row fields and literal values only) and `immutable_when`.

use super::{Finding, code};
use crate::compile::{CompileError, Compiler, Ctx, Date};
use crate::filter::{Filter, FilterValue};
use crate::manifest::{Constraint, FieldKind};
use crate::registry::{Model, Registry};

/// Placeholder values for type-checking; checks never depend on them, and nothing compiled with them
/// runs. Keeps the `Ctx` invariants (the company among a non-empty `companies`).
pub(super) fn check_ctx() -> Ctx {
    Ctx {
        user: None,
        company: Some(0),
        companies: crate::compile::Companies::Listed(vec![0]),
        tenant: 0,
        today: Date::UNIX_EPOCH,
        zone: std::borrow::Cow::Borrowed(crate::compile::UTC),
        inline_companies: crate::compile::INLINE_COMPANIES,
        filter_limits: crate::compile::FilterLimits::DEFAULT,
    }
}

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    let ctx = check_ctx();
    for model in reg.models() {
        for rule in model.rules() {
            let at = format!("{}/filter", rule.origin.pointer);
            compile(
                reg,
                &ctx,
                model,
                &rule.filter,
                &rule.origin.module,
                &at,
                findings,
            );
        }
        let base = &model.origin.pointer;
        let module = &model.origin.module;
        for (k, constraint) in model.constraints.iter().enumerate() {
            if let Constraint::Check { filter, .. } = constraint {
                let at = format!("{base}/constraints/{k}/filter");
                same_row(model, filter, module, &at, findings);
                compile(reg, &ctx, model, filter, module, &at, findings);
            }
        }
        for action in &model.actions {
            if let Some(when) = &action.when {
                // Compiled as its declaring module wrote it, as the host compiles it.
                let at = format!("{}/when", action.origin.pointer);
                compile(reg, &ctx, model, when, &action.origin.module, &at, findings);
            }
        }
        if let Some(filter) = &model.capabilities.immutable_when {
            let at = format!("{base}/capabilities/immutable_when");
            let mut compiler = Compiler::new(reg, &ctx);
            if let Err(errors) = compiler.denying_filter(model.handle(), filter, module) {
                findings.extend(errors.into_iter().map(|e| finding(e, module, &at)));
            }
        }
    }
}

pub(super) fn compile(
    reg: &Registry,
    ctx: &Ctx,
    model: &Model,
    filter: &Filter,
    module: &str,
    at: &str,
    findings: &mut Vec<Finding>,
) {
    let mut compiler = Compiler::new(reg, ctx);
    if let Err(errors) = compiler.filter(model.handle(), filter, module) {
        findings.extend(errors.into_iter().map(|e| finding(e, module, at)));
    }
}

pub(super) fn finding(e: CompileError, module: &str, at: &str) -> Finding {
    let f = Finding::error(e.code, module, format!("{at}{}", e.pointer), e.message);
    match e.fix {
        Some(fix) => f.fix(fix),
        None => f,
    }
}

/// A check constraint becomes a database `CHECK`: it sees one row and cannot depend on the request.
fn same_row(model: &Model, filter: &Filter, module: &str, at: &str, findings: &mut Vec<Finding>) {
    match filter {
        Filter::And(items) | Filter::Or(items) => {
            let key = if matches!(filter, Filter::And(_)) {
                "and"
            } else {
                "or"
            };
            for (i, item) in items.iter().enumerate() {
                same_row(model, item, module, &format!("{at}/{key}/{i}"), findings);
            }
        }
        Filter::Not(inner) => same_row(model, inner, module, &format!("{at}/not"), findings),
        Filter::Cond(c) => {
            if c.path.contains('.') {
                findings.push(
                    Finding::error(
                        code::CHECK_SAME_ROW,
                        module,
                        format!("{at}/0"),
                        format!(
                            "{:?} reads another model; a check constraint sees one row",
                            c.path
                        ),
                    )
                    .fix("use fields of this model only, or enforce the rule in an action"),
                );
            } else if model.field(&c.path).is_some_and(|f| {
                matches!(
                    f.kind,
                    FieldKind::RefMany { .. } | FieldKind::Children { .. }
                )
            }) {
                findings.push(
                    Finding::error(
                        code::CHECK_SAME_ROW,
                        module,
                        format!("{at}/0"),
                        format!(
                            "{:?} holds many records stored outside this row; a check constraint \
                             sees one row",
                            c.path
                        ),
                    )
                    .fix(
                        "use single-valued fields of this model, or enforce the rule in an action",
                    ),
                );
            }
            let placeholder = match &c.value {
                FilterValue::Ctx(_) | FilterValue::Date(_) => true,
                FilterValue::List(items) => items
                    .iter()
                    .any(|v| matches!(v, FilterValue::Ctx(_) | FilterValue::Date(_))),
                _ => false,
            };
            if placeholder {
                findings.push(
                    Finding::error(
                        code::CHECK_SAME_ROW,
                        module,
                        format!("{at}/2"),
                        "a check constraint cannot use $ctx or $date",
                    )
                    .fix("compare with a literal value; request-dependent rules belong in record rules"),
                );
            }
        }
        // The check's own compile refuses a window as declared (`ZN-F219`), once.
        Filter::Window(_) => {}
    }
}
