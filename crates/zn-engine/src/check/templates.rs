//! Templates against the registry (docs/decisions.md 7.24): every mail body, stylesheet, text part
//! and subject, every report layout and file name, every partial and patch goes through
//! `zn-template`'s one parser and checks, with the manifest as each module sees it ([`View`]). Here
//! too: a report's `language` and `reads` paths, a partial's model, and the brand capability
//! (`ZN-E495`-`ZN-E499`).

use std::collections::BTreeSet;

use zn_template::set::{self, Part, Source};
use zn_template::tree::{self, Kind};
use zn_template::types::{FieldKind as Shape, FieldType, Lookup, Schema};

use super::logic::{MAX_LOGIC_PATHS, MAX_PATH_STEPS};
use super::models::{Walk, walk};
use super::{Finding, code};
use crate::manifest::FieldKind;
use crate::registry::{Model, Registry, Report};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for report in reg.reports() {
        if let Some(model) = reg.get(report.model) {
            definition(reg, model, report, findings);
        }
    }
    brand(reg, findings);
    partial_models(reg, findings);
    files(reg, findings);
}

/// A report's `language` ends in a language tag (a `string` or `enum` field), and its `reads` resolve
/// as its module sees them, never reaching a secret, at most [`MAX_LOGIC_PATHS`] of them.
fn definition(reg: &Registry, model: &Model, report: &Report, findings: &mut Vec<Finding>) {
    let module = report.origin.module.as_str();
    let at = &report.origin.pointer;
    let mut refuse = |key: String, why: String, fix: &str| {
        findings.push(Finding::error(code::REPORT, module, format!("{at}/{key}"), why).fix(fix));
    };
    if let Some(path) = &report.language {
        match walk(reg, model, path, module) {
            Walk::Field(f) if f.secret => refuse(
                "language".to_owned(),
                format!("{path:?} is secret"),
                "name a field that is not secret",
            ),
            Walk::Field(f)
                if matches!(f.kind, FieldKind::String { .. } | FieldKind::Enum { .. }) => {}
            Walk::Field(_) | Walk::System => refuse(
                "language".to_owned(),
                format!("{path:?} is no language tag field"),
                "name a string or enum field holding the language, e.g. customer.language",
            ),
            Walk::Broken => {}
            Walk::Bad(why) => refuse(
                "language".to_owned(),
                format!("{path:?}: {why}"),
                "name a string or enum field holding the language",
            ),
        }
    }
    if report.reads.len() > MAX_LOGIC_PATHS {
        refuse(
            "reads".to_owned(),
            format!(
                "report {:?} reads {} field paths, over the {MAX_LOGIC_PATHS} one read may load",
                report.id,
                report.reads.len()
            ),
            "read fewer fields in the data function",
        );
    }
    if !report.reads.is_empty() && report.data.is_none() {
        refuse(
            "reads".to_owned(),
            format!("report {:?} lists reads without a data function", report.id),
            "reads names what data needs; the layout's own paths need no listing: remove reads, or add data",
        );
    }
    for (j, path) in report.reads.iter().enumerate() {
        let steps = path.split('.').count();
        let why = if steps > MAX_PATH_STEPS {
            format!("{path:?} chains {steps} fields, over the {MAX_PATH_STEPS} a path may")
        } else {
            match walk(reg, model, path, module) {
                Walk::Field(f) if f.secret => {
                    format!("{path:?} is secret, and a report never carries secrets")
                }
                Walk::Field(_) | Walk::System | Walk::Broken => continue,
                Walk::Bad(why) => format!("{path:?}: {why}"),
            }
        };
        refuse(
            format!("reads/{j}"),
            why,
            "name a field path from the report's model",
        );
    }
}

/// `capabilities.brand` names a `file` logo and two `string` colours of its model, and sits on the
/// company model (the one the principal's `company` points to), like the mail's `company` (ZN-E309).
fn brand(reg: &Registry, findings: &mut Vec<Finding>) {
    let company = super::mail::company_model(reg);
    for model in reg.models() {
        let Some(brand) = &model.capabilities.brand else {
            continue;
        };
        let module = model.origin.module.as_str();
        let at = format!("{}/capabilities/brand", model.origin.pointer);
        for (key, name, file) in [
            ("logo", &brand.logo, true),
            ("color", &brand.color, false),
            ("accent", &brand.accent, false),
        ] {
            let fits = model.field(name).is_some_and(|f| {
                if file {
                    matches!(f.kind, FieldKind::File { .. })
                } else {
                    matches!(f.kind, FieldKind::String { .. })
                }
            });
            if !fits {
                let want = if file {
                    "a file field"
                } else {
                    "a string field"
                };
                findings.push(
                    Finding::error(
                        code::REPORT,
                        module,
                        format!("{at}/{key}"),
                        format!("brand {key} {name:?} is not {want} of {}", model.id),
                    )
                    .fix(format!(
                        "name {want} of {}: {}",
                        model.id,
                        crate::compile::field_names(model)
                    )),
                );
            }
        }
        if let Some(c) = company
            && c != model.handle()
        {
            let name = reg.get(c).map_or("?", |m| m.id.as_str());
            findings.push(
                Finding::error(code::REPORT, module, at, format!("{} declares the brand, and the company model is {name}", model.id))
                    .fix(format!("declare capabilities.brand on {name}, the model the sign-in user's company points to")),
            );
        }
    }
}

/// A partial's `of` names a model its module sees.
fn partial_models(reg: &Registry, findings: &mut Vec<Finding>) {
    for p in reg.partials() {
        let Ok(tree::Template {
            partial: Some(head),
            ..
        }) = tree::parse(&p.source, Kind::Shared)
        else {
            continue;
        };
        let module = p.origin.module.as_str();
        let why = match reg.model(&head.model) {
            None if reg.is_broken_model(&head.model) => continue,
            None => format!(
                "partial {:?} is rooted at {:?}, which is no model",
                p.id, head.model
            ),
            Some(m) if !reg.sees(module, &m.origin.module) => format!(
                "partial {:?} is rooted at {:?}, of a module {module} does not list in depends",
                p.id, head.model
            ),
            Some(_) => continue,
        };
        findings.push(
            Finding::error(
                code::TEMPLATE_LOOP,
                module,
                format!("{}/source", p.origin.pointer),
                why,
            )
            .fix("root the partial at a model of this module or of one in depends"),
        );
    }
}

/// Every template file of the installation through `zn_template::set::check`.
fn files(reg: &Registry, findings: &mut Vec<Finding>) {
    let mut sources: Vec<Source<'_>> = Vec::new();
    let mut places: Vec<(&str, &str)> = Vec::new();
    // A blank subject is the mail check's finding (ZN-E301), reported once.
    let mut blank_subjects = BTreeSet::new();
    let model_id = |r| reg.get(r).map_or("", |m: &Model| m.id.as_str());
    for m in reg.mails() {
        sources.push(Source::Mail {
            module: &m.origin.module,
            id: &m.id,
            model: model_id(m.model),
            html: &m.html,
            css: &m.css,
            text: m.text.as_deref(),
            subject: &m.subject,
            data: m.data.is_some(),
        });
        if m.subject.trim().is_empty() {
            blank_subjects.insert(places.len());
        }
        places.push((&m.origin.module, &m.origin.pointer));
    }
    for r in reg.reports() {
        sources.push(Source::Report {
            module: &r.origin.module,
            id: &r.id,
            model: model_id(r.model),
            layout: &r.layout,
            filename: r.filename.as_deref(),
            data: r.data.is_some(),
            assets: &r.assets,
        });
        places.push((&r.origin.module, &r.origin.pointer));
    }
    for p in reg.partials() {
        sources.push(Source::Partial {
            module: &p.origin.module,
            id: &p.id,
            source: &p.source,
        });
        places.push((&p.origin.module, &p.origin.pointer));
    }
    for p in reg.template_patches() {
        sources.push(Source::Patch {
            module: &p.origin.module,
            id: &p.id,
            source: &p.source,
        });
        places.push((&p.origin.module, &p.origin.pointer));
    }
    for f in set::check(&sources, &View { reg }) {
        let Some((module, pointer)) = places.get(f.source) else {
            continue;
        };
        if f.part == Part::Subject && blank_subjects.contains(&f.source) {
            continue;
        }
        let key = match f.part {
            Part::Html => "html",
            Part::Css => "css",
            Part::Text => "text",
            Part::Subject => "subject",
            Part::Layout => "layout",
            Part::Filename => "filename",
            Part::Source => "source",
        };
        let mut finding = Finding::error(
            f.problem.code.as_str(),
            module,
            format!("{pointer}/{key}"),
            f.problem.located(),
        );
        finding.fix = f.problem.fix;
        findings.push(finding);
    }
}

/// The registry as `zn-template`'s typed checks see it.
struct View<'a> {
    reg: &'a Registry,
}

impl Schema for View<'_> {
    fn field(&self, viewer: &str, model: &str, name: &str) -> Lookup {
        let Some(m) = self.reg.model(model) else {
            return if self.reg.is_broken_model(model) {
                Lookup::Broken
            } else {
                Lookup::Missing {
                    fields: String::new(),
                }
            };
        };
        match m.field(name) {
            Some(f) if self.reg.sees(viewer, &f.origin.module) => {
                let target = || f.target.and_then(|t| self.reg.get(t)).map(|t| t.id.clone());
                let kind = match &f.kind {
                    FieldKind::String { .. }
                    | FieldKind::Text
                    | FieldKind::Email
                    | FieldKind::Phone
                    | FieldKind::Url => Shape::Text,
                    FieldKind::RichText => Shape::Rich,
                    FieldKind::Bool => Shape::Bool,
                    FieldKind::Int => Shape::Int,
                    FieldKind::Decimal { .. } => Shape::Decimal,
                    FieldKind::Money { .. } => Shape::Money,
                    FieldKind::Date => Shape::Date,
                    FieldKind::Datetime => Shape::Datetime,
                    FieldKind::Enum { values, .. } => {
                        Shape::Enum(values.iter().map(|v| v.key.clone()).collect())
                    }
                    FieldKind::Ref { .. } => match target() {
                        Some(t) => Shape::Ref(t),
                        None => return Lookup::Broken,
                    },
                    FieldKind::RefMany { .. } | FieldKind::Children { .. } => match target() {
                        Some(t) => Shape::Many(t),
                        None => return Lookup::Broken,
                    },
                    FieldKind::Json => Shape::Json,
                    FieldKind::File { .. } => Shape::File,
                };
                Lookup::Found(FieldType {
                    kind,
                    secret: f.secret,
                })
            }
            Some(f) => Lookup::Hidden {
                owner: f.origin.module.clone(),
            },
            None if m.is_broken_field(name) => Lookup::Broken,
            None => match name {
                "id" | "version" => Lookup::Found(FieldType {
                    kind: Shape::Int,
                    secret: false,
                }),
                "created_at" | "updated_at" => Lookup::Found(FieldType {
                    kind: Shape::Datetime,
                    secret: false,
                }),
                _ => Lookup::Missing {
                    fields: crate::compile::field_names(m),
                },
            },
        }
    }

    fn sees(&self, viewer: &str, owner: &str) -> bool {
        self.reg.sees(viewer, owner)
    }
}
