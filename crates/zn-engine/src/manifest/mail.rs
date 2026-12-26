//! Mail in the manifest (docs/decisions.md section 4 "Mail definitions"): the mail a module sends
//! (`mail/<name>/<name>.ts`, `mails`), the inbound handlers it offers (`mailboxes.ts`, `mailboxes`) and
//! the timeline option of a model. The definitions are data: rendering, sending and routing are the
//! framework's (zn-mail); `zn check` (`check::mail`) checks every path, role and combination here.

use serde::{Deserialize, Deserializer, Serialize};

use super::Ai;

/// Longest `expires_s`: 72 hours. A mail still undelivered after it is given up; a longer
/// window would keep a stale message (a quote, a reset link) going out days after it was asked for.
pub const MAX_MAIL_EXPIRES_S: u32 = 72 * 3600;

/// Most addresses one definition's `to` may name. Each is one read path of the compose job.
pub const MAX_MAIL_TO: usize = 10;

/// A mail a module sends (`mail("<module>:<name>", {...})`). Sent by an action (`ctx.after.mail`, the
/// write-set op `send_mail`, declared in the action's `sends`), by the HTTP route or by AI as the user;
/// composed after commit as the caller, so every path reads through the caller's scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mail {
    /// `<module>:<name>`; the module part is the declaring module, the name `snake_case`.
    pub id: String,
    pub label: String,
    pub help: String,
    /// The model whose records the mail is about.
    pub model: String,
    /// `one` record per send (transactional) or `many` (a campaign over a filter of records).
    pub records: MailRecords,
    pub stream: Stream,
    /// Paths from `model` ending in an `email` field: the recipients. One to [`MAX_MAIL_TO`].
    pub to: Vec<String>,
    /// Path ending in a `string` or `enum` field holding the recipient's language code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Path ending in a `ref` to the company whose brand and sender identity the mail uses; without
    /// it, the caller's current company.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,
    /// Who the mail is from.
    #[serde(default, skip_serializing_if = "MailFrom::is_default")]
    pub from: MailFrom,
    /// Whether the mail carries a reply token, and whose replies post onto the record's thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<Replies>,
    /// Any one of these roles may send it (implied roles count). Never empty.
    pub roles: Vec<String>,
    /// Roles that may also add addresses of their own (`to`, `cc`, `bcc` on the op); transactional
    /// mail only. Free addressing is the spam vector, so it is a grant of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<String>,
    /// The subject: a text template with `{path}` slots (docs/decisions.md 7.24 part 3).
    pub subject: String,
    /// Field paths `data` reads; the body's and the subject's own paths are derived from them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Exported logic function giving extra template values per record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Campaign mail only: the subscription list whose unsubscribes it honours (`snake_case`; the
    /// suppression scope is `list:<module>:<list>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
    /// Seconds after which an undelivered message is given up; at most [`MAX_MAIL_EXPIRES_S`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_s: Option<u32>,
    /// The sent message is posted on the record's timeline.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub timeline: bool,
    /// What AI may do with a send of this mail: `confirm` or `never` (`auto` is refused, and campaigns
    /// take `never`).
    pub ai: Ai,
    /// Roles that may save a tenant's override of it, besides account-wide administrators (7.24).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub customize: Vec<String>,
    /// The body (`<name>.html`), in the template language.
    pub html: String,
    /// The body's stylesheet (`<name>.css`), inlined at send.
    pub css: String,
    /// A text part written by hand (`<name>.txt`); without it the text part is derived from the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// How many records one send of a mail covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailRecords {
    One,
    Many,
}

/// Transactional mail (one record, sent at once, never held up by campaigns) or campaign mail (many
/// recipients, its own lane, unsubscribe headers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Transactional,
    Campaign,
}

/// The sender identity of a mail.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MailFrom {
    /// The company's sender address (the default).
    #[default]
    Company,
    /// The calling user's address, on a verified domain.
    User,
    /// An `email` field of the record: `{ "path": "salesperson.email" }`.
    Path(String),
}

impl MailFrom {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Company
    }
}

/// Whose replies post onto the record's thread through the reply token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Replies {
    /// Every reply is posted; one from another sender than the recipient is flagged.
    Anyone,
    /// Only the recipients' replies are posted; others are held for the record's followers.
    Recipients,
}

/// An inbound handler (`mailboxes.ts`): aliases bound to it turn messages into records of `model`.
/// Its functions run once per message in the sandbox as `role`, their writes limited to `writes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mailbox {
    /// `<module>:<name>`; the module part is the declaring module, the name `snake_case`.
    pub id: String,
    pub label: String,
    pub help: String,
    /// The model the mailbox creates records of; their threads take the messages.
    pub model: String,
    /// The role the functions run as (a role run): never a user's rights.
    pub role: String,
    /// Which senders an alias bound to it accepts by default.
    #[serde(default, skip_serializing_if = "Accept::is_default")]
    pub accept: Accept,
    /// Exported logic function for a new conversation: creates the record.
    pub create: String,
    /// Exported logic function for a reply on one of the model's threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// A transactional mail on `model` the framework sends to the sender once per day at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledge: Option<String>,
    /// The fields of `model` the functions may set, sorted; never empty.
    pub writes: Vec<String>,
}

/// Which senders an inbound alias accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accept {
    /// Anyone (the default).
    #[default]
    Anyone,
    /// A participant of a thread, or a sender matched to a known contact.
    Known,
    /// A sender whose domain authentication aligns with a verified domain of the tenant.
    Aligned,
}

impl Accept {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `capabilities.timeline`: messages, notes and threads on each record. `true` in older manifests
/// reads as no roles given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    /// The role that may post notes and free-form mail; without it, the model's update right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// The role that sees and writes internal notes; without it, nobody sees them but their author.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<String>,
}

/// Reads `capabilities.timeline`: an object, or the older `true` / `false`.
pub(super) fn timeline<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timeline>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Form {
        Flag(bool),
        Roles(Timeline),
    }
    Ok(match Form::deserialize(d)? {
        Form::Flag(on) => on.then(Timeline::default),
        Form::Roles(t) => Some(t),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn quote() -> serde_json::Value {
        json!({"id": "sales:quote_sent", "label": "Quote sent", "help": "Sends the quote",
               "model": "sales:order", "records": "one", "stream": "transactional",
               "to": ["customer.email"], "roles": ["sales:user"], "subject": "Quote {name}",
               "reads": ["name"], "ai": "confirm", "html": "<p>Hello</p>", "css": ""})
    }

    #[test]
    fn a_mail_round_trips_without_defaults() {
        let src = quote();
        let mail: Mail = serde_json::from_value(src.clone()).expect("valid mail");
        assert_eq!(mail.from, MailFrom::Company);
        assert_eq!(serde_json::to_value(&mail).expect("serializes"), src);
        let mut full = src;
        full["from"] = json!({"path": "salesperson.email"});
        full["replies"] = json!("recipients");
        full["expires_s"] = json!(3600);
        full["timeline"] = json!(true);
        let mail: Mail = serde_json::from_value(full.clone()).expect("valid mail");
        assert_eq!(mail.from, MailFrom::Path("salesperson.email".into()));
        assert_eq!(serde_json::to_value(&mail).expect("serializes"), full);
        let mut user = quote();
        user["from"] = json!("user");
        let mail: Mail = serde_json::from_value(user).expect("valid mail");
        assert_eq!(mail.from, MailFrom::User);
    }

    #[test]
    fn a_mail_refuses_unknown_keys_and_values() {
        for (key, value) in [
            ("tracking", json!(true)),
            ("stream", json!("bulk")),
            ("from", json!({"field": "email"})),
            ("replies", json!(true)),
            ("ai", json!("sometimes")),
        ] {
            let mut bad = quote();
            bad[key] = value;
            assert!(serde_json::from_value::<Mail>(bad).is_err(), "{key}");
        }
    }

    #[test]
    fn a_mailbox_round_trips_without_defaults() {
        let src = json!({"id": "desk:support", "label": "Support", "help": "Turns mail into tickets",
                         "model": "desk:ticket", "role": "desk:intake", "create": "ticketFromMail",
                         "writes": ["description", "title"]});
        let mailbox: Mailbox = serde_json::from_value(src.clone()).expect("valid mailbox");
        assert_eq!(mailbox.accept, Accept::Anyone);
        assert_eq!(serde_json::to_value(&mailbox).expect("serializes"), src);
        let mut known = src;
        known["accept"] = json!("known");
        let mailbox: Mailbox = serde_json::from_value(known).expect("valid mailbox");
        assert_eq!(mailbox.accept, Accept::Known);
    }
}
