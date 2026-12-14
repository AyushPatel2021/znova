//! Mail against the registry (docs/decisions.md section 4 "Mail definitions"): every path a mail
//! definition names resolves as its module sees it and ends in the right kind, every subject slot is
//! read, the actions that send name mails they see with an AI mode at least as strict, a mailbox
//! writes only plain fields of its model and acknowledges with a transactional mail on that model, and
//! the timeline roles exist. Ids, texts, combinations and the expiry are checked while the registry is
//! built (`registry::mail`).

use super::logic::{MAX_LOGIC_PATHS, MAX_PATH_STEPS};
use super::models::{Walk, walk};
use super::{Finding, code};
use crate::manifest::{Ai, FieldKind, MailFrom, MailRecords, Stream};
use crate::registry::{Action, Mail, Mailbox, Model, ModelRef, Operation, Registry};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for mail in reg.mails() {
        if let Some(model) = reg.get(mail.model) {
            definition(reg, model, mail, findings);
        }
    }
    for model in reg.models() {
        for action in &model.actions {
            if let Some(sends) = &action.sends {
                sent_by(reg, action, sends, findings);
            }
        }
        if let Some(timeline) = &model.capabilities.timeline {
            for (key, role) in [("post", &timeline.post), ("internal", &timeline.internal)] {
                if let Some(role) = role {
                    let at = format!("{}/capabilities/timeline/{key}", model.origin.pointer);
                    role_seen(reg, &model.origin.module, role, &at, findings);
                }
            }
        }
    }
    for mailbox in reg.mailboxes() {
        if let Some(model) = reg.get(mailbox.model) {
            inbound(reg, model, mailbox, findings);
        }
    }
}

/// Which kinds a path of a mail may end in, for the message and the fix.
#[derive(Clone, Copy)]
enum End {
    Email,
    Language,
    Company,
    Readable,
}

impl End {
    fn fits(self, kind: &FieldKind) -> bool {
        match self {
            Self::Email => matches!(kind, FieldKind::Email),
            Self::Language => matches!(kind, FieldKind::String { .. } | FieldKind::Enum { .. }),
            Self::Company => matches!(kind, FieldKind::Ref { .. }),
            Self::Readable => !matches!(kind, FieldKind::File { .. }),
        }
    }

    fn wanted(self) -> &'static str {
        match self {
            Self::Email => "an email field",
            Self::Language => "a string or enum field holding a language code",
            Self::Company => "a ref field (the company)",
            Self::Readable => "a field that is not a file",
        }
    }
}

/// The company model: what the sign-in user's `company` field points to, when the installation
/// declares a principal.
fn company_model(reg: &Registry) -> Option<ModelRef> {
    let p = reg.principal()?;
    reg.get(p.model)?.field(&p.company)?.target
}

fn definition(reg: &Registry, model: &Model, mail: &Mail, findings: &mut Vec<Finding>) {
    let module = mail.origin.module.as_str();
    let at = &mail.origin.pointer;
    if mail.reads.len() > MAX_LOGIC_PATHS {
        findings.push(
            Finding::error(
                code::MAIL_PATH,
                module,
                format!("{at}/reads"),
                format!(
                    "mail {:?} reads {} field paths, over the {MAX_LOGIC_PATHS} one read may load",
                    mail.id,
                    mail.reads.len()
                ),
            )
            .fix("read fewer fields; give the template computed values through data"),
        );
    }
    for (j, path) in mail.reads.iter().enumerate() {
        end(
            reg,
            model,
            module,
            path,
            End::Readable,
            &format!("{at}/reads/{j}"),
            findings,
        );
    }
    for (j, path) in mail.to.iter().enumerate() {
        end(
            reg,
            model,
            module,
            path,
            End::Email,
            &format!("{at}/to/{j}"),
            findings,
        );
    }
    if let Some(path) = &mail.language {
        end(
            reg,
            model,
            module,
            path,
            End::Language,
            &format!("{at}/language"),
            findings,
        );
    }
    if let Some(path) = &mail.company {
        end(
            reg,
            model,
            module,
            path,
            End::Company,
            &format!("{at}/company"),
            findings,
        );
    }
    if let MailFrom::Path(path) = &mail.from {
        end(
            reg,
            model,
            module,
            path,
            End::Email,
            &format!("{at}/from/path"),
            findings,
        );
    }
    match slots(&mail.subject) {
        Ok(slots) => {
            for slot in slots {
                if !mail.reads.iter().any(|r| r == slot) {
                    findings.push(
                        Finding::error(
                            code::MAIL_PATH,
                            module,
                            format!("{at}/subject"),
                            format!("the subject reads {{{slot}}}, which reads does not list"),
                        )
                        .fix(format!("add {slot:?} to reads")),
                    );
                }
            }
        }
        Err(why) => findings.push(
            Finding::error(code::MAIL_PATH, module, format!("{at}/subject"), why)
                .fix("write record values as {path} slots, e.g. \"Quote {name}\"; no other braces"),
        ),
    }
}

/// The `{path}` slots of a subject; an unpaired brace or a slot that is not a dotted `snake_case` path
/// is an error.
fn slots(subject: &str) -> Result<Vec<&str>, String> {
    let mut out = Vec::new();
    let mut rest = subject;
    while let Some(open) = rest.find(['{', '}']) {
        if rest[open..].starts_with('}') {
            return Err(format!(
                "the subject {subject:?} has a '}}' that closes no slot"
            ));
        }
        let after = &rest[open + 1..];
        let Some(close) = after
            .find(['{', '}'])
            .filter(|&c| after[c..].starts_with('}'))
        else {
            return Err(format!(
                "the subject {subject:?} has a '{{' that starts no slot"
            ));
        };
        let slot = &after[..close];
        if slot.is_empty() || !slot.split('.').all(super::names::is_snake) {
            return Err(format!("{{{slot}}} in the subject is not a field path"));
        }
        out.push(slot);
        rest = &after[close + 1..];
    }
    Ok(out)
}

/// `path` resolves from `model` as `module` sees it, within the path bound, and ends in `want`.
fn end(
    reg: &Registry,
    model: &Model,
    module: &str,
    path: &str,
    want: End,
    at: &str,
    findings: &mut Vec<Finding>,
) {
    let steps = path.split('.').count();
    let why = if steps > MAX_PATH_STEPS {
        format!("{path:?} chains {steps} fields, over the {MAX_PATH_STEPS} a path may")
    } else {
        match walk(reg, model, path, module) {
            Walk::Field(f) if f.secret => {
                format!("{path:?} is secret, and mail never carries secrets")
            }
            Walk::Field(f) if want.fits(&f.kind) => match (want, company_model(reg), f.target) {
                (End::Company, Some(company), target) if target != Some(company) => {
                    let name = |t: Option<ModelRef>| {
                        t.and_then(|t| reg.get(t)).map_or("?", |m| m.id.as_str())
                    };
                    findings.push(
                        Finding::error(
                            code::MAIL_COMPANY,
                            module,
                            at,
                            format!(
                                "{path:?} points to {:?}, not to the company model {:?}",
                                name(target),
                                name(Some(company))
                            ),
                        )
                        .fix("name a ref field to the company model, the one the sign-in user's company points to"),
                    );
                    return;
                }
                _ => return,
            },
            Walk::Field(_) => format!("{path:?} is not {}", want.wanted()),
            Walk::System if matches!(want, End::Readable) => return,
            Walk::System => format!("{path:?} is a system column, not {}", want.wanted()),
            Walk::Broken => return,
            Walk::Bad(why) => format!("{path:?}: {why}"),
        }
    };
    findings.push(
        Finding::error(code::MAIL_PATH, module, at, why).fix(format!(
            "name a path from {:?} ending in {}, e.g. one of its fields: {}",
            model.id,
            want.wanted(),
            crate::compile::field_names(model)
        )),
    );
}

/// An action's `sends`: never empty, each a transactional mail the action's module sees, sent with an
/// AI mode at least as strict as the mail's (ZN-E304, ZN-E305).
fn sent_by(reg: &Registry, action: &Action, sends: &[String], findings: &mut Vec<Finding>) {
    let module = action.origin.module.as_str();
    let ai_at = format!("{}/ai", action.origin.pointer);
    let at = &format!("{}/sends", action.origin.pointer);
    let roles = &action.roles;
    let (ai, action) = (action.ai, action.name.as_str());
    if sends.is_empty() {
        findings.push(
            Finding::error(
                code::ACTION_SENDS,
                module,
                at,
                format!("action {action:?} declares an empty sends"),
            )
            .fix("list the mails the action sends, or remove sends"),
        );
        return;
    }
    if ai == Ai::Auto {
        findings.push(
            Finding::error(
                code::SENDS_AI,
                module,
                ai_at,
                format!("action {action:?} sends mail, and AI could run it without asking"),
            )
            .fix("an action that sends mail reaches people outside the tenant: use ai \"confirm\" or \"never\""),
        );
    }
    let visible: Vec<&str> = reg
        .mails()
        .iter()
        .filter(|m| reg.sees(module, &m.origin.module))
        .map(|m| m.id.as_str())
        .collect();
    for (j, id) in sends.iter().enumerate() {
        let at = format!("{at}/{j}");
        let found = reg.mail(id).filter(|m| reg.sees(module, &m.origin.module));
        let Some(mail) = found else {
            findings.push(
                Finding::error(
                    code::ACTION_SENDS,
                    module,
                    at,
                    format!("action {action:?} sends {id:?}, which is no mail it sees"),
                )
                .fix(format!(
                    "name a mail of this module or of one in depends: {}",
                    if visible.is_empty() {
                        "(none)".to_owned()
                    } else {
                        visible.join(", ")
                    }
                )),
            );
            continue;
        };
        if mail.stream == Stream::Campaign {
            findings.push(
                Finding::error(code::ACTION_SENDS, module, at, format!("action {action:?} sends campaign mail {id:?}"))
                    .fix("actions send transactional mail on one record; campaigns are started from their own screen"),
            );
        } else if ai == Ai::Confirm && mail.ai == Ai::Never {
            findings.push(
                Finding::error(
                    code::SENDS_AI,
                    module,
                    at,
                    format!("action {action:?} lets AI propose it, but sends {id:?}, which AI may never send"),
                )
                .fix(format!("set the action's ai to \"never\", or the mail's ai of {id} to \"confirm\"")),
            );
        } else if !roles.is_empty()
            && !roles.iter().any(|r| {
                let held = reg.role_set(reg.role_at(*r).map(|r| r.id.as_str()));
                mail.roles.iter().any(|m| held.contains(*m))
            })
        {
            findings.push(
                Finding::warning(
                    code::SENDS_ROLES,
                    module,
                    at.clone(),
                    format!("no role that may run action {action:?} may send {id:?}, so the send is always refused"),
                )
                .fix("let a role of the action hold one of the mail's roles, or change the mail's roles"),
            );
        }
    }
}

fn role_seen(reg: &Registry, module: &str, role: &str, at: &str, findings: &mut Vec<Finding>) {
    let seen = reg
        .role(role)
        .and_then(|r| reg.role_at(r))
        .is_some_and(|r| reg.sees(module, &r.origin.module));
    if !seen {
        let names: Vec<&str> = reg
            .roles()
            .iter()
            .filter(|r| reg.sees(module, &r.origin.module))
            .map(|r| r.id.as_str())
            .collect();
        findings.push(
            Finding::error(
                code::MAIL_REFERENCE,
                module,
                at,
                format!("role {role:?} is unknown or not visible here"),
            )
            .fix(format!("use one of: {}", names.join(", "))),
        );
    }
}

/// A mailbox writes only stored, non-computed, non-file fields of its model, its role may create
/// records of it, and its acknowledgement is a transactional mail on the same model (ZN-E306).
fn inbound(reg: &Registry, model: &Model, b: &Mailbox, findings: &mut Vec<Finding>) {
    let module = b.origin.module.as_str();
    let at = &b.origin.pointer;
    let mut error = |key: String, why: String, fix: String| {
        findings.push(Finding::error(code::MAILBOX, module, format!("{at}/{key}"), why).fix(fix));
    };
    if b.writes.is_empty() {
        error(
            "writes".to_owned(),
            format!("mailbox {:?} writes no field", b.id),
            format!("list the fields of {} its functions set", model.id),
        );
    }
    for (j, name) in b.writes.iter().enumerate() {
        let why = match model.field(name) {
            None => format!("{:?} has no field {name:?}", model.id),
            Some(f) if !reg.sees(module, &f.origin.module) => {
                format!(
                    "{name:?} belongs to {:?}, which is not in depends",
                    f.origin.module
                )
            }
            Some(f) if f.compute.is_some() => format!("{name:?} is computed, so nothing writes it"),
            Some(f) if f.secret => {
                format!("{name:?} is secret, and inbound mail never writes secrets")
            }
            Some(f) if matches!(f.kind, FieldKind::File { .. } | FieldKind::Children { .. }) => {
                format!(
                    "{name:?} is a file or children field; inbound files are attached to the message"
                )
            }
            Some(_) => continue,
        };
        error(
            format!("writes/{j}"),
            why,
            format!(
                "list stored, non-computed fields of {}: {}",
                model.id,
                crate::compile::field_names(model)
            ),
        );
    }
    let roles = reg.role_set(reg.role_at(b.role).map(|r| r.id.as_str()));
    if !model.allows(&roles, Operation::Create) {
        let role = reg.role_at(b.role).map_or("", |r| r.id.as_str());
        error(
            "role".to_owned(),
            format!(
                "role {role:?} cannot create {:?}, so the mailbox would create nothing",
                model.id
            ),
            format!(
                "grant {role} create on {} in its access section, or run the mailbox as a role that has it",
                model.id
            ),
        );
    }
    if b.reply.is_some() && !model.allows(&roles, Operation::Update) {
        let role = reg.role_at(b.role).map_or("", |r| r.id.as_str());
        error(
            "reply".to_owned(),
            format!(
                "role {role:?} cannot update {:?}, so a reply on a thread would change nothing",
                model.id
            ),
            format!(
                "grant {role} update on {} in its access section, or run the mailbox as a role that has it",
                model.id
            ),
        );
    }
    if let Some(id) = &b.acknowledge {
        let why = match reg.mail(id).filter(|m| reg.sees(module, &m.origin.module)) {
            None => format!(
                "mailbox {:?} acknowledges with {id:?}, which is no mail it sees",
                b.id
            ),
            Some(m) if m.stream != Stream::Transactional || m.records != MailRecords::One => {
                format!(
                    "{id:?} is campaign mail; an acknowledgement is transactional mail on one record"
                )
            }
            Some(m) if m.model != b.model => format!(
                "{id:?} is mail on {:?}, not on the mailbox's model {:?}",
                reg.get(m.model).map_or("", |x| x.id.as_str()),
                model.id
            ),
            Some(_) => return,
        };
        error(
            "acknowledge".to_owned(),
            why,
            format!(
                "name a transactional mail on {} with records \"one\"",
                model.id
            ),
        );
    }
}
