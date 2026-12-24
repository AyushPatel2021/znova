//! Reports, partials and patches of templates (docs/decisions.md 7.24 part 3): ids, texts, roles and
//! the shapes that need no registry checked here, the model and roles resolved. Paths, layouts, file
//! names and every template file are checked against the registry (`check::templates`); the `data`
//! function against the bundle per manifest (`check::bundle`).

use std::collections::HashSet;

use super::build::{Builder, origin};
use super::mail::MAX_MAIL_NAME;
use super::{Report, TemplateFile};
use crate::check::names::is_snake;
use crate::check::{Finding, code};
use crate::manifest::{Ai, Manifest};
use zn_template::limits::{MAX_REPORT_ASSETS, MAX_TEMPLATE_FILES};

impl Builder<'_> {
    pub(super) fn templates(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        let mut ids = HashSet::new();
        for (i, r) in m.reports.iter().enumerate() {
            let at = format!("/reports/{i}");
            let mut ok = self.template_id(module, "report", &r.id, &at, &mut ids, code::REPORT);
            ok &= !self.mail_texts(module, &r.label, &r.help, &at);
            let model = self.resolve_model(
                module,
                &r.model,
                &format!("{at}/model"),
                code::REPORT,
                code::REPORT,
            );
            if r.roles.is_empty() {
                self.findings.push(
                    Finding::error(
                        code::REPORT,
                        module,
                        format!("{at}/roles"),
                        format!("report {:?} names no role that may print it", r.id),
                    )
                    .fix("list the roles that may print it, e.g. roles: [\"user\"]"),
                );
            }
            let roles = self.report_roles(module, &r.roles, &format!("{at}/roles"));
            let customize = self.report_roles(module, &r.customize, &format!("{at}/customize"));
            if r.ai != Ai::Never {
                self.findings.push(
                    Finding::error(
                        code::REPORT,
                        module,
                        format!("{at}/ai"),
                        format!("report {:?} lets AI print it", r.id),
                    )
                    .fix("set ai: \"never\": no AI tool prints yet (decisions 7.24, rule 10)"),
                );
            }
            self.report_assets(module, &r.assets, &at);
            if let (true, Some(model)) = (ok, model) {
                self.reg
                    .report_index
                    .insert(r.id.clone(), self.reg.reports.len());
                self.reg.reports.push(Report {
                    id: r.id.clone(),
                    label: r.label.clone(),
                    help: r.help.clone(),
                    model,
                    roles,
                    records: r.records,
                    language: r.language.clone(),
                    filename: r.filename.clone(),
                    data: r.data.clone(),
                    reads: r.reads.clone(),
                    customize,
                    ai: r.ai,
                    layout: r.layout.clone(),
                    assets: r.assets.clone(),
                    origin: origin(module, &at),
                });
            }
        }
        let mut ids = HashSet::new();
        self.too_many(module, "partials", m.partials.len(), code::TEMPLATE_LOOP);
        for (i, p) in m.partials.iter().take(MAX_TEMPLATE_FILES).enumerate() {
            let at = format!("/partials/{i}");
            if self.template_id(module, "partial", &p.id, &at, &mut ids, code::TEMPLATE_LOOP) {
                self.reg.partials.push(TemplateFile {
                    id: p.id.clone(),
                    source: p.source.clone(),
                    origin: origin(module, &at),
                });
            }
        }
        let mut ids = HashSet::new();
        self.too_many(module, "patches", m.patches.len(), code::TEMPLATE_BLOCK);
        for (i, p) in m.patches.iter().take(MAX_TEMPLATE_FILES).enumerate() {
            let at = format!("/patches/{i}");
            if self.template_id(module, "patch", &p.id, &at, &mut ids, code::TEMPLATE_BLOCK) {
                self.reg.template_patches.push(TemplateFile {
                    id: p.id.clone(),
                    source: p.source.clone(),
                    origin: origin(module, &at),
                });
            }
        }
    }

    /// `<module>:<name>` of the declaring module, the name `snake_case` and at most
    /// [`MAX_MAIL_NAME`] bytes, unique in the module.
    fn template_id<'m>(
        &mut self,
        module: &str,
        what: &str,
        id: &'m str,
        at: &str,
        ids: &mut HashSet<&'m str>,
        code: &'static str,
    ) -> bool {
        let name = id
            .strip_prefix(module)
            .and_then(|rest| rest.strip_prefix(':'));
        let (why, fix) = match name {
            None => (
                format!("{what} id {id:?} is not {module}:<name>"),
                format!("name it {module}:<name>, after its file"),
            ),
            Some(n) if !is_snake(n) => (
                format!("{what} name {n:?} is not snake_case"),
                "use lowercase words joined by single underscores, e.g. quotation".to_owned(),
            ),
            Some(n) if n.len() > MAX_MAIL_NAME => (
                format!(
                    "{what} name {n:?} is {} bytes long, more than {MAX_MAIL_NAME}",
                    n.len()
                ),
                "choose a name of a few words".to_owned(),
            ),
            Some(_) if !ids.insert(id) => (
                format!("{what} {id:?} is declared twice"),
                format!("give each {what} of the module its own name"),
            ),
            Some(_) => return true,
        };
        self.findings
            .push(Finding::error(code, module, format!("{at}/id"), why).fix(fix));
        false
    }

    fn report_roles(&mut self, module: &str, ids: &[String], at: &str) -> Vec<super::RoleRef> {
        ids.iter()
            .enumerate()
            .filter_map(|(j, id)| self.resolve_role(module, id, &format!("{at}/{j}"), code::REPORT))
            .collect()
    }

    /// The asset names: at most [`MAX_REPORT_ASSETS`] files of `assets/`, sorted, each once, PNG, JPEG
    /// or SVG.
    fn report_assets(&mut self, module: &str, assets: &[String], at: &str) {
        if assets.len() > MAX_REPORT_ASSETS {
            self.findings.push(
                Finding::error(
                    code::REPORT,
                    module,
                    format!("{at}/assets"),
                    format!(
                        "the report lists {} assets, more than {MAX_REPORT_ASSETS}",
                        assets.len()
                    ),
                )
                .fix("keep only the images the layout shows in assets/"),
            );
        }
        for (j, name) in assets.iter().take(MAX_REPORT_ASSETS).enumerate() {
            let why = if !zn_template::tree::is_asset_name(name) {
                format!("asset {name:?} is not a .png, .jpg, .jpeg or .svg file name")
            } else if j > 0 && assets.get(j - 1).is_some_and(|before| before >= name) {
                format!("asset {name:?} is out of order or listed twice")
            } else {
                continue;
            };
            self.findings.push(
                Finding::error(code::REPORT, module, format!("{at}/assets/{j}"), why).fix(
                    "keep only images in assets/, named in lower case; the build lists them sorted",
                ),
            );
        }
    }

    /// A module's `partials/` or `patches/` over [`MAX_TEMPLATE_FILES`]: refused at the list; the first
    /// ones are still read, so the rest of the check stays bounded.
    fn too_many(&mut self, module: &str, what: &str, n: usize, code: &'static str) {
        let max = MAX_TEMPLATE_FILES;
        if n > max {
            self.findings.push(
                Finding::error(code, module, format!("/{what}"), format!("{module} ships {n} {what}, more than {max}"))
                    .fix(format!("keep at most {max} {what} in one module: merge them, or move some to a module of their own")),
            );
        }
    }
}
