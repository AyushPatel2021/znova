//! Mail definitions and mailboxes (docs/decisions.md section 4 "Mail definitions"): ids, texts and the
//! combinations that need no registry checked here, the model and roles resolved. Paths, the actions
//! that send and what a mailbox writes are checked against the registry (`check::mail`); the functions
//! against the bundle per manifest (`check::bundle`).

use std::collections::HashSet;

use super::build::{Builder, origin};
use super::{Mail, Mailbox, ModelRef, RoleRef};
use crate::check::names::{is_blank, is_snake};
use crate::check::{Finding, code};
use crate::manifest::{self, Ai, MAX_MAIL_EXPIRES_S, MAX_MAIL_TO, MailRecords, Manifest, Stream};

/// Longest name part of a mail or mailbox id, in bytes: with a module name at its own limit (63) the
/// id fits the `mail` column of the outgoing message and the job keys built from it.
pub const MAX_MAIL_NAME: usize = 64;

impl Builder<'_> {
    pub(super) fn mails(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        let mut ids = HashSet::new();
        for (i, mail) in m.mails.iter().enumerate() {
            let at = format!("/mails/{i}");
            let mut ok = self.mail_id(module, "mail", &mail.id, &at, &mut ids);
            ok &= !self.mail_texts(module, &mail.label, &mail.help, &at);
            self.mail_shape(module, mail, &at);
            let model = self.resolve_model(
                module,
                &mail.model,
                &format!("{at}/model"),
                code::MAIL_REFERENCE,
                code::MAIL_REFERENCE,
            );
            let roles = self.mail_roles(module, &mail.roles, &format!("{at}/roles"));
            let extra = self.mail_roles(module, &mail.extra, &format!("{at}/extra"));
            let customize = self.mail_roles(module, &mail.customize, &format!("{at}/customize"));
            if let (true, Some(model)) = (ok, model) {
                self.reg
                    .mail_index
                    .insert(mail.id.clone(), self.reg.mails.len());
                self.reg.mails.push(Mail {
                    id: mail.id.clone(),
                    label: mail.label.clone(),
                    help: mail.help.clone(),
                    model,
                    records: mail.records,
                    stream: mail.stream,
                    to: mail.to.clone(),
                    language: mail.language.clone(),
                    company: mail.company.clone(),
                    from: mail.from.clone(),
                    replies: mail.replies,
                    roles,
                    extra,
                    subject: mail.subject.clone(),
                    reads: mail.reads.clone(),
                    data: mail.data.clone(),
                    list: mail.list.clone(),
                    expires_s: mail.expires_s,
                    timeline: mail.timeline,
                    ai: mail.ai,
                    customize,
                    html: mail.html.clone(),
                    css: mail.css.clone(),
                    text: mail.text.clone(),
                    origin: origin(module, &at),
                });
            }
        }
    }

    pub(super) fn mailboxes(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        let mut ids = HashSet::new();
        for (i, b) in m.mailboxes.iter().enumerate() {
            let at = format!("/mailboxes/{i}");
            let mut ok = self.mail_id(module, "mailbox", &b.id, &at, &mut ids);
            ok &= !self.mail_texts(module, &b.label, &b.help, &at);
            let model: Option<ModelRef> = self.resolve_model(
                module,
                &b.model,
                &format!("{at}/model"),
                code::MAIL_REFERENCE,
                code::MAIL_REFERENCE,
            );
            let role =
                self.resolve_role(module, &b.role, &format!("{at}/role"), code::MAIL_REFERENCE);
            if let (true, Some(model), Some(role)) = (ok, model, role) {
                self.reg.mailboxes.push(Mailbox {
                    id: b.id.clone(),
                    label: b.label.clone(),
                    help: b.help.clone(),
                    model,
                    role,
                    accept: b.accept,
                    create: b.create.clone(),
                    reply: b.reply.clone(),
                    acknowledge: b.acknowledge.clone(),
                    writes: b.writes.clone(),
                    origin: origin(module, &at),
                });
            }
        }
    }

    /// `<module>:<name>` of the declaring module, the name `snake_case`, unique in the module.
    fn mail_id<'m>(
        &mut self,
        module: &str,
        what: &str,
        id: &'m str,
        at: &str,
        ids: &mut HashSet<&'m str>,
    ) -> bool {
        let name = id
            .strip_prefix(module)
            .and_then(|rest| rest.strip_prefix(':'));
        let (why, fix) = match name {
            None => (
                format!("{what} id {id:?} is not {module}:<name>"),
                format!("name it {module}:<name>, e.g. {module}:order_confirmed"),
            ),
            Some(n) if !is_snake(n) => (
                format!("{what} name {n:?} is not snake_case"),
                "use lowercase words joined by single underscores, e.g. quote_sent".to_owned(),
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
            .push(Finding::error(code::MAIL_SHAPE, module, format!("{at}/id"), why).fix(fix));
        false
    }

    /// Label and help; `true` when one is blank.
    pub(super) fn mail_texts(&mut self, module: &str, label: &str, help: &str, at: &str) -> bool {
        let mut blank = false;
        for (key, text) in [("label", label), ("help", help)] {
            if is_blank(text) {
                blank = true;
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
        blank
    }

    pub(super) fn mail_roles(&mut self, module: &str, ids: &[String], at: &str) -> Vec<RoleRef> {
        ids.iter()
            .enumerate()
            .filter_map(|(j, id)| {
                self.resolve_role(module, id, &format!("{at}/{j}"), code::MAIL_REFERENCE)
            })
            .collect()
    }

    /// The combinations of stream, records, extra addresses, list and AI mode, the recipients' count
    /// and the expiry (ZN-E301, ZN-E302).
    fn mail_shape(&mut self, module: &str, mail: &manifest::Mail, at: &str) {
        let campaign = mail.stream == Stream::Campaign;
        let mut shape = |key: &str, why: String, fix: &str| {
            self.findings.push(
                Finding::error(code::MAIL_SHAPE, module, format!("{at}/{key}"), why).fix(fix),
            );
        };
        if campaign != (mail.records == MailRecords::Many) {
            shape(
                "records",
                format!(
                    "mail {:?} is {} mail on {} records",
                    mail.id,
                    if campaign {
                        "campaign"
                    } else {
                        "transactional"
                    },
                    if mail.records == MailRecords::Many {
                        "many"
                    } else {
                        "one"
                    },
                ),
                "transactional mail is about one record, campaign mail about many: set records \"one\" with stream \"transactional\", or \"many\" with \"campaign\"",
            );
        }
        if campaign && !mail.extra.is_empty() {
            shape(
                "extra",
                format!("campaign mail {:?} lets roles add addresses", mail.id),
                "remove extra: campaign recipients come from the records only",
            );
        }
        if !campaign && mail.list.is_some() {
            shape(
                "list",
                format!("transactional mail {:?} names a subscription list", mail.id),
                "remove list: only campaign mail honours list unsubscribes",
            );
        }
        if let Some(list) = &mail.list
            && !is_snake(list)
        {
            shape(
                "list",
                format!("list {list:?} is not snake_case"),
                "name the list in lowercase words joined by underscores, e.g. newsletter",
            );
        }
        match (mail.ai, campaign) {
            (Ai::Auto, _) => shape(
                "ai",
                format!("mail {:?} lets AI send it without asking", mail.id),
                "a send reaches people outside the tenant: use ai \"confirm\" (or \"never\")",
            ),
            (Ai::Confirm, true) => shape(
                "ai",
                format!("campaign mail {:?} lets AI propose sending it", mail.id),
                "campaigns are sent by people only: use ai \"never\"",
            ),
            _ => {}
        }
        if mail.to.is_empty() || mail.to.len() > MAX_MAIL_TO {
            shape(
                "to",
                format!("mail {:?} names {} recipient paths", mail.id, mail.to.len()),
                &format!("name 1 to {MAX_MAIL_TO} paths ending in an email field"),
            );
        }
        if mail.roles.is_empty() {
            shape(
                "roles",
                format!("mail {:?} names no role that may send it", mail.id),
                "list the roles that may send it",
            );
        }
        if is_blank(&mail.subject) {
            shape(
                "subject",
                format!("mail {:?} has a blank subject", mail.id),
                "write the subject, with {path} slots for record values",
            );
        }
        if let Some(s) = mail.expires_s
            && (s == 0 || s > MAX_MAIL_EXPIRES_S)
        {
            self.findings.push(
                Finding::error(
                    code::MAIL_EXPIRES,
                    module,
                    format!("{at}/expires_s"),
                    format!("mail {:?} expires after {s} seconds", mail.id),
                )
                .fix(format!(
                    "give up after 1 to {MAX_MAIL_EXPIRES_S} seconds (72 hours), or leave expires out"
                )),
            );
        }
    }
}
