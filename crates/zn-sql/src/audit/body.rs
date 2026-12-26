//! A record as its action states it ([`Body`]), the bytes that are hashed, and the one statement an
//! action sends to append it ([`append`]; docs/decisions.md 7.7 "Body", "Round trips and ordering").
//!
//! A body is canonical JSON: an object of `actor`, `detail`, `kind`, `subject` and `via`, keys sorted
//! at every level, no white space, and every character past ASCII, and DEL (`0x7F`, the one ASCII
//! control `serde_json` leaves raw), written as a `\u` escape, so the bytes are printable ASCII.
//! The writer refuses any other byte, and verification reads a body only after that check, so a
//! damaged body is reported as a break rather than failing the read. A body holds ids and
//! framework names only (`actor` a user id, `subject` a model and id or a framework name); the one
//! exception is `via` `cli:<operator>`, the operator's name on the machine. It never holds a
//! secret, a token or a password, even hashed (rules 11 and 19): each kind's constructor takes
//! only what its record keeps.

use std::fmt::{self, Write as _};

use serde_json::{Map, Value as Json};

use super::AuditError;
use crate::db::{Answer, Fixed};
use crate::error::DbError;
use crate::query::{Statement, TenantId, Value};

/// The longest `via`: `cli:` and an operator's name, a copied hold release's included (its name
/// took up to 2,000 characters before the audit log).
pub const VIA_CHARS_MAX: u32 = 2_048;
/// The longest `subject`: a model and an id, or a framework name.
pub const SUBJECT_CHARS_MAX: u32 = 256;
/// The longest operator name and reason of a hold release (`zn tenant release`), so its largest
/// record, every character written as the widest escape, fits the default `ZN_AUDIT_BODY_BYTES`.
pub const HOLD_RELEASE_TEXT_MAX: usize = 500;
/// The longest hold code, hold time and database role name a hold release record keeps.
pub const HOLD_RELEASE_NAME_MAX: usize = 64;
/// The longest model or module name a record names: a module and a model of at most 63 bytes
/// each, joined by `:`.
pub const MODEL_CHARS_MAX: usize = 127;
/// The longest module version a `module.install` record keeps, so its largest body fits
/// [`BodyLimit::MIN`] whatever the setting.
pub const MODULE_VERSION_MAX: usize = 128;
/// The most role ids one list of a user write names: the record API's `MAX_IDS`, which zn-server
/// holds at or below this at build time, so [`BodyLimit::DEFAULT`] grows with it (#631).
pub const ROLE_IDS_MAX: u32 = 1_000;
/// The largest `user.roles` body any valid write makes ([`Body::user_roles`]): an add and a remove of
/// [`ROLE_IDS_MAX`] ids each, every id apart from the next and at the largest id, so each is its own
/// run; the longest `via`, every character past the Basic Multilingual Plane; the longest model and
/// user; the keys, the kind and the actor. A `user.companies` body has the same shape and bounds
/// and a kind four bytes longer, inside [`ENVELOPE_BYTES`], so this bounds it too (#669). The
/// largest body of every other kind is smaller, and [`BodyLimit::DEFAULT`] is the next power of two
/// above this (docs/decisions.md 7.7 "Limits").
pub const ROLES_BODY_MAX: u32 = 2 * ROLE_IDS_MAX * WIDEST_RUN_BYTES
    + VIA_CHARS_MAX * WIDEST_CHAR_BYTES
    + SUBJECT_CHARS_MAX
    + ENVELOPE_BYTES;
/// A run `[first,last]` at the largest id (19 digits each) and the comma before it.
const WIDEST_RUN_BYTES: u32 = 2 * 19 + 4;
/// A character past the Basic Multilingual Plane, written as two `\u` escapes.
const WIDEST_CHAR_BYTES: u32 = 12;
/// The keys, quotes and punctuation of a body, its kind and its actor, generously.
const ENVELOPE_BYTES: u32 = 512;

/// The kinds of record (docs/decisions.md 7.7 "Body"): framework names, each with its test; a new
/// kind is added here and to [`KINDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    PasswordSet,
    PasswordReset,
    SessionRevoke,
    UserCreate,
    UserRoles,
    UserDisable,
    SecretSet,
    SecretOrigins,
    SecretUses,
    SecretDelete,
    SecretRotate,
    KeyRewrap,
    TenantHoldRelease,
    ModuleInstall,
    /// Retention dropped a month of the chain (`zn maintain`): the record names the last dropped
    /// `seq` and hash, which the first kept record binds to (docs/decisions.md 7.7 "Drop records").
    AuditDrop,
    /// A create kept numbers its caller gave to numbered fields (docs/decisions.md 7.17 part 5).
    SequenceExplicit,
    /// A user record made active again (`user.disable`'s other way, docs/decisions.md 7.7).
    UserEnable,
    /// A user record's login changed (#669): never the login itself (7.7 "Personal data").
    UserLogin,
    /// A user record deleted, its credential with it (#669).
    UserDelete,
    /// A user record's companies changed (#669).
    UserCompanies,
    /// A page of dead jobs made ready again by an operator (docs/decisions.md 2.3 "Requeue of a dead
    /// job", #660).
    JobRequeue,
}

/// Every kind, the fixed label set of `zn_audit_writes_total{kind}` (rule 20).
pub const KINDS: [Kind; 21] = [
    Kind::PasswordSet,
    Kind::PasswordReset,
    Kind::SessionRevoke,
    Kind::UserCreate,
    Kind::UserRoles,
    Kind::UserDisable,
    Kind::SecretSet,
    Kind::SecretOrigins,
    Kind::SecretUses,
    Kind::SecretDelete,
    Kind::SecretRotate,
    Kind::KeyRewrap,
    Kind::TenantHoldRelease,
    Kind::ModuleInstall,
    Kind::AuditDrop,
    Kind::SequenceExplicit,
    Kind::UserEnable,
    Kind::UserLogin,
    Kind::UserDelete,
    Kind::UserCompanies,
    Kind::JobRequeue,
];

impl Kind {
    /// Its place in [`KINDS`] (declaration order, which a test holds to it).
    #[must_use]
    pub(crate) const fn place(self) -> usize {
        self as usize
    }

    /// The name the log stores.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PasswordSet => "password.set",
            Self::PasswordReset => "password.reset",
            Self::SessionRevoke => "session.revoke",
            Self::UserCreate => "user.create",
            Self::UserRoles => "user.roles",
            Self::UserDisable => "user.disable",
            Self::SecretSet => "secret.set",
            Self::SecretOrigins => "secret.origins",
            Self::SecretUses => "secret.uses",
            Self::SecretDelete => "secret.delete",
            Self::SecretRotate => "secret.rotate",
            Self::KeyRewrap => "key.rewrap",
            Self::TenantHoldRelease => "tenant.hold_release",
            Self::ModuleInstall => "module.install",
            Self::AuditDrop => "audit.drop",
            Self::SequenceExplicit => "sequence.explicit",
            Self::UserEnable => "user.enable",
            Self::UserLogin => "user.login",
            Self::UserDelete => "user.delete",
            Self::UserCompanies => "user.companies",
            Self::JobRequeue => "job.requeue",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Through what the action came: `cli:<operator>` for a `zn` command, or a framework name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Via(String);

impl Via {
    /// `cli:<operator>`: `operator` trimmed, not empty, no NUL, the whole at most
    /// [`VIA_CHARS_MAX`] characters.
    ///
    /// # Errors
    /// `ZN-A562`.
    pub fn cli(operator: &str) -> Result<Self, AuditError> {
        let operator = operator.trim();
        if operator.is_empty() {
            return Err(AuditError::Body("the operator's name is empty".to_owned()));
        }
        Self::checked(format!("cli:{operator}"))
    }

    /// A framework name, such as `maintain`: lowercase letters, digits, `_`, `.` and `:` only.
    ///
    /// # Errors
    /// `ZN-A562` for any other character or an empty name.
    pub fn named(name: &str) -> Result<Self, AuditError> {
        let fit = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.:".contains(&b));
        if !fit {
            return Err(AuditError::Body(format!(
                "{name:?} is no framework name for via"
            )));
        }
        Self::checked(name.to_owned())
    }

    fn checked(text: String) -> Result<Self, AuditError> {
        let chars = text.chars().count();
        if chars > VIA_CHARS_MAX as usize {
            return Err(AuditError::Body(format!(
                "via is {chars} characters, above {VIA_CHARS_MAX}"
            )));
        }
        if text.contains('\0') {
            return Err(AuditError::Body("via holds NUL".to_owned()));
        }
        Ok(Self(text))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One record as its action states it. The writer derives every column from its bytes
/// ([`Body::bytes`]), so the columns can never disagree with what is hashed.
#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    kind: Kind,
    actor: Option<i64>,
    via: Via,
    subject: Option<String>,
    detail: Map<String, Json>,
}

impl Body {
    /// A record of `kind` by the user `actor` (none for an operator or a framework run), through
    /// `via`, about `subject`, with the kind's `detail`.
    ///
    /// # Errors
    /// `ZN-A562`: an actor below 1, a subject longer than [`SUBJECT_CHARS_MAX`] characters, or a
    /// NUL in the subject or anywhere in the detail (the log keeps none).
    pub fn new(
        kind: Kind,
        actor: Option<i64>,
        via: Via,
        subject: Option<&str>,
        detail: Map<String, Json>,
    ) -> Result<Self, AuditError> {
        if actor.is_some_and(|a| a < 1) {
            return Err(AuditError::Body("an actor is a user id from 1".to_owned()));
        }
        if let Some(s) = subject {
            let chars = s.chars().count();
            if chars > SUBJECT_CHARS_MAX as usize || s.contains('\0') {
                return Err(AuditError::Body(format!(
                    "a subject is at most {SUBJECT_CHARS_MAX} characters without NUL"
                )));
            }
        }
        if detail.values().any(holds_nul) || detail.keys().any(|k| k.contains('\0')) {
            return Err(AuditError::Body("the detail holds NUL".to_owned()));
        }
        Ok(Self {
            kind,
            actor,
            via,
            subject: subject.map(str::to_owned),
            detail,
        })
    }

    /// The record of an operator's hold release (`zn tenant release`, docs/decisions.md 5
    /// "Releasing a hold"): through `cli:<by>`, about the tenant, with the hold's code and time, the
    /// reason and the database role the release logged in as. The hold's message stays in the hold
    /// row (it may be long, and a release must never be refused for it).
    ///
    /// # Errors
    /// `ZN-A562`: `by` or `reason` over [`HOLD_RELEASE_TEXT_MAX`] characters, or `code`, `held_at`
    /// or `released_as` over [`HOLD_RELEASE_NAME_MAX`].
    pub fn hold_release(
        by: &str,
        code: &str,
        held_at: &str,
        reason: &str,
        released_as: &str,
    ) -> Result<Self, AuditError> {
        let fields = [
            ("operator", by, HOLD_RELEASE_TEXT_MAX),
            ("reason", reason, HOLD_RELEASE_TEXT_MAX),
            ("code", code, HOLD_RELEASE_NAME_MAX),
            ("hold time", held_at, HOLD_RELEASE_NAME_MAX),
            ("role", released_as, HOLD_RELEASE_NAME_MAX),
        ];
        for (what, text, max) in fields {
            let chars = text.chars().count();
            if chars > max {
                return Err(AuditError::Body(format!(
                    "a hold release's {what} is {chars} characters, above {max}"
                )));
            }
        }
        let mut detail = Map::new();
        detail.insert("code".to_owned(), Json::from(code));
        detail.insert("held_at".to_owned(), Json::from(held_at));
        detail.insert("reason".to_owned(), Json::from(reason));
        detail.insert("released_as".to_owned(), Json::from(released_as));
        Self::new(
            Kind::TenantHoldRelease,
            None,
            Via::cli(by)?,
            Some("tenant"),
            detail,
        )
    }

    /// The record of a month of the chain that retention drops (`zn maintain`, docs/decisions.md 7.7
    /// "Drop records"): no actor, through `maintain`, about the partition, with the last dropped
    /// record's `seq` and hash (`through_seq`, `through_hash` in lowercase hex) and the first
    /// instant kept (`before`, UTC). Written in the tenant's chain before the partition goes, so the
    /// first kept record's `seq` and `prev_hash` bind to it.
    ///
    /// # Errors
    /// `ZN-A562`: a `through_seq` below 1, or a partition or time that is no framework name.
    pub fn audit_drop(
        partition: &str,
        through_seq: i64,
        through_hash: &[u8; 32],
        before: &str,
    ) -> Result<Self, AuditError> {
        if through_seq < 1 {
            return Err(AuditError::Body(
                "a dropped month holds records from seq 1".to_owned(),
            ));
        }
        let named = |t: &str| {
            !t.is_empty()
                && t.len() <= 64
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-:.".contains(&b))
        };
        if !named(partition) || !named(before) {
            return Err(AuditError::Body(
                "a drop record names a partition and a time".to_owned(),
            ));
        }
        let mut detail = Map::new();
        detail.insert("before".to_owned(), Json::from(before));
        detail.insert(
            "through_hash".to_owned(),
            Json::from(super::verify::lower_hex(through_hash)),
        );
        detail.insert("through_seq".to_owned(), Json::from(through_seq));
        Self::new(
            Kind::AuditDrop,
            None,
            Via::named("maintain")?,
            Some(partition),
            detail,
        )
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The canonical bytes ([module docs](self)): what the writer stores and hashes.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        let mut doc = Map::new();
        doc.insert(
            "actor".to_owned(),
            self.actor.map_or(Json::Null, Json::from),
        );
        doc.insert("detail".to_owned(), Json::Object(self.detail.clone()));
        doc.insert("kind".to_owned(), Json::from(self.kind.as_str()));
        doc.insert(
            "subject".to_owned(),
            self.subject.clone().map_or(Json::Null, Json::from),
        );
        doc.insert("via".to_owned(), Json::from(self.via.as_str()));
        // serde_json's compact form with sorted keys; a character past ASCII, or DEL (serde_json
        // escapes the controls below 0x20 only), can only stand in a string, where its `\u` escape
        // (a pair past the Basic Multilingual Plane) means the same.
        let text = Json::Object(doc).to_string();
        let mut out = String::with_capacity(text.len());
        let mut units = [0_u16; 2];
        for c in text.chars() {
            if c.is_ascii() && c != '\x7f' {
                out.push(c);
            } else {
                for unit in c.encode_utf16(&mut units) {
                    // Writing into a `String` cannot fail.
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
        out.into_bytes()
    }

    // ── The admin writers' records | AUDIT-1 part 2 (docs/decisions.md 7.7 "What writes it") ──

    /// A password of the principal record `model` `user` set by that user (`password.set`) or by
    /// anyone else, another user or an operator (`password.reset`): about `<model>/<user>`, with
    /// whether the credential was `created` (the user had none). Never the login, the password or
    /// its hash.
    ///
    /// # Errors
    /// `ZN-A562`: a user below 1, a model that is no framework name, or as [`Body::new`].
    pub fn password(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        created: bool,
    ) -> Result<Self, AuditError> {
        if user < 1 {
            return Err(AuditError::Body("a user is a record id from 1".to_owned()));
        }
        if !framework_name(model, MODEL_CHARS_MAX, b"_:") {
            return Err(AuditError::Body(format!(
                "{model:?} is no model name for a password record"
            )));
        }
        let kind = if actor == Some(user) {
            Kind::PasswordSet
        } else {
            Kind::PasswordReset
        };
        let mut detail = Map::new();
        detail.insert("created".to_owned(), Json::from(created));
        Self::new(kind, actor, via, Some(&format!("{model}/{user}")), detail)
    }

    /// A secret stored by the operator `by` (`zn secret set`, a new one or a replaced one): about
    /// its name, with the origins and uses it is bound to. Never its value.
    ///
    /// # Errors
    /// `ZN-A562`: an empty name, or as [`Via::cli`] and [`Body::new`].
    pub fn secret_set(
        by: &str,
        name: &str,
        origins: &[String],
        uses: &[String],
    ) -> Result<Self, AuditError> {
        let strings =
            |items: &[String]| Json::Array(items.iter().map(|s| Json::from(s.as_str())).collect());
        let mut detail = Map::new();
        detail.insert("origins".to_owned(), strings(origins));
        detail.insert("uses".to_owned(), strings(uses));
        Self::secret(Kind::SecretSet, by, name, detail)
    }

    /// A secret deleted by the operator `by` (`zn secret delete`): about its name.
    ///
    /// # Errors
    /// As [`Body::secret_set`].
    pub fn secret_delete(by: &str, name: &str) -> Result<Self, AuditError> {
        Self::secret(Kind::SecretDelete, by, name, Map::new())
    }

    fn secret(
        kind: Kind,
        by: &str,
        name: &str,
        detail: Map<String, Json>,
    ) -> Result<Self, AuditError> {
        if name.is_empty() {
            return Err(AuditError::Body(
                "a secret record names its secret".to_owned(),
            ));
        }
        Self::new(kind, None, Via::cli(by)?, Some(name), detail)
    }

    /// A module installed, upgraded or removed for the tenant by the install executor
    /// (`module.install`, through `install`): about the module, with the version it had (`from`,
    /// none for a first install), the version it has now (`to`, none for a removal) and the SHA-256
    /// of the manifest installed (none for a removal). The install run writes it in its data half,
    /// so a change to what this writes must raise zn-install's `SYNC_VERSION` (docs/decisions.md 5).
    ///
    /// # Errors
    /// `ZN-A562`: a module that is no framework name, a version over [`MODULE_VERSION_MAX`]
    /// characters or of other characters than a version's, neither version, or a digest that is no
    /// 64 lowercase hex digits.
    pub fn module_install(
        module: &str,
        from: Option<&str>,
        to: Option<&str>,
        manifest_sha256: Option<&str>,
    ) -> Result<Self, AuditError> {
        if !framework_name(module, MODEL_CHARS_MAX, b"_") {
            return Err(AuditError::Body(format!(
                "{module:?} is no module name for a module record"
            )));
        }
        let version = |v: &str| {
            !v.is_empty()
                && v.chars().count() <= MODULE_VERSION_MAX
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        };
        if from.is_none() && to.is_none() || !from.into_iter().chain(to).all(version) {
            return Err(AuditError::Body(format!(
                "a module record holds a version it had or has, each at most \
                 {MODULE_VERSION_MAX} characters of a version"
            )));
        }
        let digest = |d: &str| {
            d.len() == 64
                && d.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !manifest_sha256.is_none_or(digest) {
            return Err(AuditError::Body(
                "a module record's manifest digest is 64 lowercase hex digits".to_owned(),
            ));
        }
        let text = |v: Option<&str>| v.map_or(Json::Null, Json::from);
        let mut detail = Map::new();
        detail.insert("from".to_owned(), text(from));
        detail.insert("manifest_sha256".to_owned(), text(manifest_sha256));
        detail.insert("to".to_owned(), text(to));
        Self::new(
            Kind::ModuleInstall,
            None,
            Via::named("install")?,
            Some(module),
            detail,
        )
    }

    // ── Numbers given on a create | docs/decisions.md 7.17 part 5 ──

    /// The numbers the user `actor` gave to numbered fields on one write (`sequence.explicit`, one
    /// record per write, never one per row), through `via`: about the first field's model, with per
    /// field its model, its name, the records (`ids` as runs `[first, last]`, ascending, so a create
    /// of consecutive records stays two numbers long) and how many given numbers match the format
    /// (`kept`: each raises its series' counter past it when the counter is below; one that does not
    /// match is kept as given and moves none).
    ///
    /// # Errors
    /// `ZN-A562`: no field, a field without records, a model or field that is no framework name, a
    /// record id below 1, or as [`Body::new`].
    pub fn sequence_explicit(
        actor: Option<i64>,
        via: Via,
        given: &[GivenNumbers<'_>],
    ) -> Result<Self, AuditError> {
        let Some(first) = given.first() else {
            return Err(AuditError::Body(
                "a sequence.explicit record names a field".to_owned(),
            ));
        };
        let mut fields = Vec::with_capacity(given.len());
        for g in given {
            if !framework_name(g.model, MODEL_CHARS_MAX, b"_:")
                || !framework_name(g.field, MODEL_CHARS_MAX, b"_")
            {
                return Err(AuditError::Body(format!(
                    "{:?} {:?} is no model and field for a sequence record",
                    g.model, g.field
                )));
            }
            if g.ids.is_empty() || g.ids.iter().any(|id| *id < 1) {
                return Err(AuditError::Body(
                    "a sequence record names its records, each an id from 1".to_owned(),
                ));
            }
            let mut field = Map::new();
            field.insert("field".to_owned(), Json::from(g.field));
            field.insert("ids".to_owned(), runs(g.ids));
            field.insert("kept".to_owned(), Json::from(g.kept));
            field.insert("model".to_owned(), Json::from(g.model));
            fields.push(Json::Object(field));
        }
        let mut detail = Map::new();
        detail.insert("fields".to_owned(), Json::Array(fields));
        Self::new(
            Kind::SequenceExplicit,
            actor,
            via,
            Some(first.model),
            detail,
        )
    }

    // ── Writes of user records | docs/decisions.md 7.7 "As built (AUDIT-1, the user writers)" ──

    /// A user record `user` of the principal model `model` created by the user `actor` through
    /// `via` (`user.create`): about `<model>/<user>`, with whether it may sign in and the role
    /// records it was given (ids as runs `[first, last]`, ascending).
    ///
    /// # Errors
    /// `ZN-A562`: as [`Body::user_roles`].
    pub fn user_create(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        (active, roles): (bool, &[i64]),
    ) -> Result<Self, AuditError> {
        let subject = user_subject(model, user, roles)?;
        let mut detail = Map::new();
        detail.insert("active".to_owned(), Json::from(active));
        detail.insert("roles".to_owned(), runs(roles));
        Self::new(Kind::UserCreate, actor, via, Some(&subject), detail)
    }

    /// The roles of user record `user` changed by `actor` through `via` (`user.roles`): about
    /// `<model>/<user>`, with what the write gave, as runs: the whole new list (`set`), or the roles
    /// added and removed (`add`, `remove`). Written only when the links changed.
    ///
    /// # Errors
    /// `ZN-A562`: a model that is no framework name, a user or role id below 1, or as
    /// [`Body::new`].
    pub fn user_roles(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        change: RolesChange<'_>,
    ) -> Result<Self, AuditError> {
        let mut detail = Map::new();
        let subject = match change {
            RolesChange::Set(set) => {
                detail.insert("set".to_owned(), runs(set));
                user_subject(model, user, set)?
            }
            RolesChange::Delta { add, remove } => {
                detail.insert("add".to_owned(), runs(add));
                detail.insert("remove".to_owned(), runs(remove));
                user_subject(model, user, remove)?;
                user_subject(model, user, add)?
            }
        };
        Self::new(Kind::UserRoles, actor, via, Some(&subject), detail)
    }

    /// User record `user` made unable (`user.disable`) or able (`user.enable`) to sign in by `actor`
    /// through `via`: about `<model>/<user>`, no detail. Written only when the value changed.
    ///
    /// # Errors
    /// `ZN-A562`: as [`Body::user_roles`].
    pub fn user_active(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        active: bool,
    ) -> Result<Self, AuditError> {
        let subject = user_subject(model, user, &[])?;
        let kind = if active {
            Kind::UserEnable
        } else {
            Kind::UserDisable
        };
        Self::new(kind, actor, via, Some(&subject), Map::new())
    }

    // ── Sessions ended | #618 ──

    /// Every session of user record `user` ended by `actor` through `via` (`session.revoke`, the
    /// auth epoch bumped): about `<model>/<user>`, with whether the user's keys were revoked too
    /// (`keys`). Never a token or a session id.
    ///
    /// # Errors
    /// `ZN-A562`: as [`Body::user_roles`].
    pub fn session_revoke(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        keys: bool,
    ) -> Result<Self, AuditError> {
        let subject = user_subject(model, user, &[])?;
        let mut detail = Map::new();
        detail.insert("keys".to_owned(), Json::from(keys));
        Self::new(Kind::SessionRevoke, actor, via, Some(&subject), detail)
    }

    // ── Logins, deletes and companies of user records | #669 ──

    /// The login of user record `user` changed by `actor` through `via` (`user.login`): about
    /// `<model>/<user>`, with whether the user's credential, the name they sign in with, was renamed
    /// with it (`credential`; false for a user who has none yet, or whose sign-in name is already
    /// the new one once normalized). Never the login, old or new: a login is personal data (7.7
    /// "Personal data"), and the record's own history keeps the values.
    ///
    /// # Errors
    /// `ZN-A562`: as [`Body::user_roles`].
    pub fn user_login(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        credential: bool,
    ) -> Result<Self, AuditError> {
        let subject = user_subject(model, user, &[])?;
        let mut detail = Map::new();
        detail.insert("credential".to_owned(), Json::from(credential));
        Self::new(Kind::UserLogin, actor, via, Some(&subject), detail)
    }

    /// User record `user` deleted by `actor` through `via` (`user.delete`, one record per user):
    /// about `<model>/<user>`, with whether a credential, and with it every session and sign-in
    /// failure of the user, went with the record (`credential`).
    ///
    /// # Errors
    /// `ZN-A562`: as [`Body::user_roles`].
    pub fn user_delete(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        credential: bool,
    ) -> Result<Self, AuditError> {
        let subject = user_subject(model, user, &[])?;
        let mut detail = Map::new();
        detail.insert("credential".to_owned(), Json::from(credential));
        Self::new(Kind::UserDelete, actor, via, Some(&subject), detail)
    }

    /// The companies of user record `user` changed by `actor` through `via` (`user.companies`):
    /// about `<model>/<user>`, with what the write gave as company record ids in runs, the same
    /// shape as [`Body::user_roles`]: the whole new list (`set`), or the companies added and
    /// removed (`add`, `remove`). Written only when the links changed. A list is bounded as a role
    /// list is ([`ROLE_IDS_MAX`]), so its largest body fits under [`ROLES_BODY_MAX`] too.
    ///
    /// # Errors
    /// `ZN-A562`: a model that is no framework name, a user or company id below 1, or as
    /// [`Body::new`].
    pub fn user_companies(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        change: RolesChange<'_>,
    ) -> Result<Self, AuditError> {
        let mut body = Self::user_roles(actor, via, model, user, change)?;
        body.kind = Kind::UserCompanies;
        Ok(body)
    }

    // ── Dead jobs requeued | #660 ──

    /// One page of dead jobs of `kind` made ready again through `via` (`job.requeue`, no actor from the
    /// command): about the kind, with exactly the page's `ids` and how they were chosen (`scope`: by
    /// id or by kind). Ids only: never a payload, a key or a job's last error.
    ///
    /// # Errors
    /// `ZN-A562`: a kind over [`SUBJECT_CHARS_MAX`] characters or holding NUL.
    pub fn job_requeue(
        actor: Option<i64>,
        via: Via,
        kind: &str,
        ids: &[i64],
        scope: RequeuedBy,
    ) -> Result<Self, AuditError> {
        let mut detail = Map::new();
        detail.insert("ids".to_owned(), Json::from(ids.to_vec()));
        detail.insert("scope".to_owned(), Json::from(scope.as_str()));
        Self::new(Kind::JobRequeue, actor, via, Some(kind), detail)
    }
}

/// What a write gave a user's roles ([`Body::user_roles`]) or companies ([`Body::user_companies`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolesChange<'a> {
    /// The whole new list.
    Set(&'a [i64]),
    /// Roles added and removed; every other role stays.
    Delta { add: &'a [i64], remove: &'a [i64] },
}

/// `<model>/<user>`, once `model` is a framework name and `user` and every role id are from 1.
fn user_subject(model: &str, user: i64, roles: &[i64]) -> Result<String, AuditError> {
    if !framework_name(model, MODEL_CHARS_MAX, b"_:") {
        return Err(AuditError::Body(format!(
            "{model:?} is no model name for a user record"
        )));
    }
    if user < 1 || roles.iter().any(|r| *r < 1) {
        return Err(AuditError::Body(
            "a user record names its user and roles, each an id from 1".to_owned(),
        ));
    }
    Ok(format!("{model}/{user}"))
}

/// `text` is 1 to `max` characters of lowercase letters, digits and `extra`.
fn framework_name(text: &str, max: usize, extra: &[u8]) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
}

fn holds_nul(value: &Json) -> bool {
    match value {
        Json::String(s) => s.contains('\0'),
        Json::Array(items) => items.iter().any(holds_nul),
        Json::Object(map) => map.keys().any(|k| k.contains('\0')) || map.values().any(holds_nul),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

/// The most bytes one body may have: `ZN_AUDIT_BODY_BYTES`, 131,072 by default (the next power of two
/// above [`ROLES_BODY_MAX`]), 1,024 to 1,048,576 (rule 18). A body over it refuses its action, never
/// truncated; every kind's inputs are bounded so its largest body fits the default, so no valid write
/// is refused for its record under the default (#631).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BodyLimit(u32);

impl BodyLimit {
    pub const VAR: &'static str = "ZN_AUDIT_BODY_BYTES";
    pub const MIN: u32 = 1_024;
    pub const MAX: u32 = super::BODY_CEILING;
    pub const DEFAULT: Self = Self(ROLES_BODY_MAX.next_power_of_two());

    /// # Errors
    /// `ZN-A560` outside [`BodyLimit::MIN`] to [`BodyLimit::MAX`].
    pub fn new(bytes: u32) -> Result<Self, AuditError> {
        if (Self::MIN..=Self::MAX).contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(AuditError::BodyLimit {
                given: bytes.to_string(),
            })
        }
    }

    /// The setting as written: decimal digits, surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-A560`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, AuditError> {
        let given: String = text.trim().chars().take(32).collect();
        super::verify::whole(text)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| Self::new(n).ok())
            .ok_or(AuditError::BodyLimit { given })
    }

    /// From the environment through `get` (unset: [`BodyLimit::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-A560`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, AuditError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

const _: () = assert!(
    BodyLimit::DEFAULT.get() <= BodyLimit::MAX,
    "the largest user.roles body no longer fits the table's ceiling"
);

impl Default for BodyLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The one statement that appends `body` to `tenant`'s chain: `zn_audit_append` with the bytes,
/// pushed last in the action's own wave (one statement more, no round trip more; the head lock is
/// the last lock its transaction takes). Answers the new `seq` ([`appended`]).
///
/// # Errors
/// `ZN-A563` for a body over `limit`, refused before anything is sent.
pub fn append(tenant: TenantId, body: &Body, limit: BodyLimit) -> Result<Fixed, AuditError> {
    let bytes = body.bytes();
    if bytes.len() > limit.get() as usize {
        return Err(AuditError::TooLarge {
            bytes: bytes.len(),
            limit: limit.get(),
        });
    }
    Ok(Fixed {
        tenant,
        statement: Statement {
            sql: format!("SELECT {}($1::bytea)", super::APPEND_FUNCTION),
            params: vec![Some(super::verify::hex(&bytes))],
        },
        rows: true,
        what: "audit append",
        audit: Some(body.kind),
    })
}

/// The `seq` an [`append`] answered.
///
/// # Errors
/// `ZN-A565` when the answer is not one row with one integer.
pub fn appended(answer: Option<&Answer>) -> Result<i64, AuditError> {
    match answer {
        Some(Answer::Rows(rows)) => match rows.as_slice() {
            [row] => match row.as_slice() {
                [Some(Value::Int(seq))] => Ok(*seq),
                _ => Err(shape()),
            },
            _ => Err(shape()),
        },
        _ => Err(shape()),
    }
}

fn shape() -> AuditError {
    AuditError::Append(DbError::Decode(
        "the audit append answered another shape than one seq".to_owned(),
    ))
}

/// The audit refusal a failed append raised, if it is one: `ZN-A561` for a missing head (`ZA561`),
/// `ZN-A562` for a body the writer refused (`ZA562`), `ZN-A564` for a time no partition holds
/// (`23514` without a constraint: Postgres found no partition for the row). `None` for any other
/// error, which the caller reports as its own.
#[must_use]
pub fn body_error(e: &DbError) -> Option<AuditError> {
    match (e.sqlstate(), e) {
        (Some("ZA561"), _) => Some(AuditError::MissingHead),
        (Some("ZA562"), _) => Some(AuditError::Body(
            "the writer refused the body's shape".to_owned(),
        )),
        (
            Some("23514"),
            DbError::Query {
                constraint: None, ..
            },
        ) => Some(AuditError::NoPartition),
        _ => None,
    }
}

// ── Numbers given on a create | docs/decisions.md 7.17 part 5 ──

/// One numbered field's numbers a write kept as given ([`Body::sequence_explicit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GivenNumbers<'a> {
    /// The model's name (`<module>:<model>`).
    pub model: &'a str,
    /// The numbered field's name.
    pub field: &'a str,
    /// The records that gave a number, in any order.
    pub ids: &'a [i64],
    /// How many of the given numbers match the field's format.
    pub kept: usize,
}

/// `ids` as ascending runs `[first, last]`, each id once.
fn runs(ids: &[i64]) -> Json {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for id in sorted {
        match out.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(id) => *last = id,
            _ => out.push((id, id)),
        }
    }
    Json::Array(
        out.into_iter()
            .map(|(a, b)| Json::Array(vec![Json::from(a), Json::from(b)]))
            .collect(),
    )
}

/// How a requeue chose its jobs ([`Body::job_requeue`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequeuedBy {
    /// One job named by its id.
    Id,
    /// The jobs of one kind.
    Kind,
}

impl RequeuedBy {
    /// The name the record stores.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Kind => "kind",
        }
    }
}
