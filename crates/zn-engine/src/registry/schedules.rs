//! Module schedules (docs/decisions.md "Jobs and schedules"): names, texts and cron expressions checked,
//! the run-as role and the model resolved. The function is checked against the bundle per manifest
//! (`check::bundle`); what the role may read, the filter and the read paths against the registry
//! (`check::schedules`).

use std::collections::HashSet;

use super::build::{Builder, origin};
use super::{RoleRef, Schedule};
use crate::check::names::{is_blank, is_snake};
use crate::check::{Finding, code};
use crate::cron::Cron;
use crate::manifest::{self, Manifest};

/// Longest schedule name, in bytes. With a module name at its own limit (63), the schedule id
/// `<module>:<name>` still fits the job kind (`zn_job.kind`, 128) and the schedule state's name
/// (`zn_job_schedule.name`, 160), and the idempotency keys built from it fit theirs (256).
pub const MAX_SCHEDULE_NAME: usize = 64;

impl Builder<'_> {
    pub(super) fn schedules(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        let mut names = HashSet::new();
        for (i, s) in m.schedules.iter().enumerate() {
            let at = format!("/schedules/{i}");
            let mut ok = self.schedule_texts(module, s, &at, &mut names);
            let cron = match Cron::parse(&s.cron) {
                Ok(c) => Some(c),
                Err(e) => {
                    self.findings.push(
                        Finding::error(code::SCHEDULE_CRON, module, format!("{at}/cron"), e.0).fix(
                            "write five fields in UTC, e.g. \"0 2 * * *\" for 02:00 every day",
                        ),
                    );
                    None
                }
            };
            let role = self
                .resolve_role(
                    module,
                    &s.run_as,
                    &format!("{at}/run_as"),
                    code::SCHEDULE_ROLE,
                )
                .and_then(|r| self.own_run_role(module, r, &s.run_as, &format!("{at}/run_as")));
            let model = if let Some(id) = &s.model {
                let found = self.resolve_model(
                    module,
                    id,
                    &format!("{at}/model"),
                    code::SCHEDULE_MODEL,
                    code::SCHEDULE_MODEL,
                );
                ok &= found.is_some();
                found
            } else {
                for (key, given) in [
                    ("filter", s.filter.is_some()),
                    ("reads", !s.reads.is_empty()),
                ] {
                    if given {
                        ok = false;
                        self.findings.push(
                            Finding::error(
                                code::SCHEDULE_MODEL,
                                module,
                                format!("{at}/{key}"),
                                format!("schedule {:?} has {key} but no model", s.name),
                            )
                            .fix("name the model whose records it reads, or remove the key"),
                        );
                    }
                }
                None
            };
            if let (true, Some(cron), Some(run_as)) = (ok, cron, role) {
                self.reg.schedules.push(Schedule {
                    id: format!("{module}:{}", s.name),
                    name: s.name.clone(),
                    label: s.label.clone(),
                    help: s.help.clone(),
                    cron,
                    cron_text: s.cron.clone(),
                    function: s.function.clone(),
                    run_as,
                    model,
                    filter: s.filter.clone(),
                    reads: s.reads.clone(),
                    origin: origin(module, &at),
                });
            }
        }
    }

    /// Name and texts; `false` when the name is unusable.
    fn schedule_texts<'m>(
        &mut self,
        module: &str,
        s: &'m manifest::Schedule,
        at: &str,
        names: &mut HashSet<&'m str>,
    ) -> bool {
        let mut ok = true;
        if !is_snake(&s.name) {
            ok = false;
            self.findings.push(
                Finding::error(
                    code::SCHEDULE_NAME,
                    module,
                    format!("{at}/name"),
                    format!("schedule name {:?} is not snake_case", s.name),
                )
                .fix("use lowercase words joined by single underscores, e.g. expire_quotations"),
            );
        } else if s.name.len() > MAX_SCHEDULE_NAME {
            ok = false;
            self.findings.push(
                Finding::error(
                    code::SCHEDULE_NAME,
                    module,
                    format!("{at}/name"),
                    format!(
                        "schedule name {:?} is {} bytes long, more than {MAX_SCHEDULE_NAME}",
                        s.name,
                        s.name.len()
                    ),
                )
                .fix("choose a schedule name of a few words"),
            );
        } else if !names.insert(s.name.as_str()) {
            ok = false;
            self.findings.push(
                Finding::error(
                    code::SCHEDULE_NAME,
                    module,
                    format!("{at}/name"),
                    format!("schedule {:?} is declared twice", s.name),
                )
                .fix("give each schedule of the module its own name"),
            );
        }
        for (key, text) in [("label", &s.label), ("help", &s.help)] {
            if is_blank(text) {
                self.findings.push(
                    Finding::error(
                        code::BLANK_TEXT,
                        module,
                        format!("{at}/{key}"),
                        "text is blank",
                    )
                    .fix("write a short sentence for people and agents reading it"),
                );
            }
        }
        ok
    }
}

// ── A run role is the module's own (decisions 2.3, 7.14) ──

impl Builder<'_> {
    /// `Some(role)` when `role` belongs to `module`; otherwise a `ZN-E190` finding: a role run is unattended,
    /// so it never borrows the rights of a role another module defines.
    fn own_run_role(&mut self, module: &str, role: RoleRef, id: &str, at: &str) -> Option<RoleRef> {
        let owner = self.reg.role_at(role).map(|r| r.origin.module.clone())?;
        if owner == module {
            return Some(role);
        }
        self.findings.push(
            Finding::error(
                code::SCHEDULE_ROLE,
                module,
                at,
                format!("role {id:?} belongs to module {owner:?}; a schedule runs as a role of its own module"),
            )
            .fix(format!(
                "declare a role in {module}'s roles.ts (it may imply {id}) and run the schedule as that role"
            )),
        );
        None
    }
}
