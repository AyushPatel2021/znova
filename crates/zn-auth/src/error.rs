//! Typed errors of this crate. Every variant carries a stable `ZN-A5xx` or `ZN-A6xx` code listed in
//! `docs/error-codes.md`. Messages never contain passwords, tokens or login names, so they are safe to
//! log; the text sent to a client ([`AuthError::public_message`]) also hides internals.

use std::fmt;
use std::time::Duration;

use zn_sql::DbError;
use zn_sql::audit::AuditError;

/// Why a password cannot be set (`ZN-A509`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordRule {
    /// Fewer code points than the minimum (15 single-factor, 8 with a second factor).
    TooShort { min: usize },
    /// More code points than the maximum (256).
    TooLong { max: usize },
}

/// Why a login name is refused (`ZN-A510`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginRule {
    Empty,
    TooLong {
        max: usize,
    },
    /// Contains a control character.
    Control,
}

/// Why a new password is refused as guessable (`ZN-A621`; docs/decisions.md 7.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrengthRule {
    /// Without the login, its part before `@`, the host's first label and `znova`, too short.
    ContextWord,
    /// Too few characters count once repeats, runs of one up or down and a repeated unit are not.
    Runs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// `ZN-A501`: unknown login, wrong password or locked account; deliberately one answer for all.
    InvalidCredentials,
    /// `ZN-A502`: no session cookie, or the session expired or was revoked.
    NotSignedIn,
    /// `ZN-A503`: Fetch Metadata or `Origin` says the request comes from another site.
    CrossSite,
    /// `ZN-A504`: too many sign-in attempts for this login or address; retry after the delay.
    TooManyAttempts { retry_after: Duration },
    /// `ZN-A505`: every password-hashing slot stayed busy for the configured wait.
    Busy,
    /// `ZN-A506`: the request body is not the expected JSON shape; `pointer` locates the problem.
    BadRequest {
        message: &'static str,
        pointer: String,
    },
    /// `ZN-A507`: the request body is not declared as `application/json`.
    NotJson,
    /// `ZN-A508`: the request body is larger than the limit.
    BodyTooLarge { limit: usize },
    /// `ZN-A509`: a new password breaks the length rules.
    WeakPassword(PasswordRule),
    /// `ZN-A510`: a login name is empty, too long or has control characters.
    InvalidLogin(LoginRule),
    /// `ZN-A511`: the request reached the auth layer without its tenant or client address (`what`);
    /// a server wiring bug.
    MissingContext(&'static str),
    /// `ZN-A512`: the database failed; carries the `ZN-S3xx` error.
    Database(DbError),
    /// `ZN-A513`: the password hasher failed (bad parameters or a stored hash it cannot read).
    Hash(String),
    /// `ZN-A514`: a stored row does not have the shape this crate writes.
    Corrupt(&'static str),
    /// `ZN-A515`: a compare-and-swap update kept losing to concurrent writers.
    Contention,
    /// `ZN-A516`: the operating system's random source failed.
    Random,
    /// `ZN-A517`: the login name already belongs to another user of the tenant.
    LoginTaken,
    /// `ZN-A518`: configuration outside the allowed range (`what` names the setting).
    Config(&'static str),
    /// `ZN-A532`: the tenant's share of the password-hashing slots (`hash_per_tenant`) stayed full
    /// for the configured wait; answered like `ZN-A505`.
    TenantBusy,
    /// `ZN-A533`: the client's network has no session lookup that finds no session left
    /// (`unknown_per_network`); retry after the delay. Nothing was sent to the database.
    TooManyLookups { retry_after: Duration },
    /// `ZN-A620`: a new password is in the breached list.
    BreachedPassword,
    /// `ZN-A621`: a new password is built around a context word or of repeated or sequential
    /// characters.
    GuessablePassword(StrengthRule),
    /// `ZN-A622`: the breached list file is missing, unreadable or malformed, or no file has passed
    /// its body check yet (the text names the path and what is wrong, never a password).
    BreachedList(String),
    /// `ZN-A624`: `zn passwords build` met a line that is not `SHA1HEX:COUNT` or does not rise.
    BreachedLine {
        file: String,
        line: u64,
        reason: &'static str,
    },
    /// `ZN-A626`: a breached-list check took longer than `breached_timeout`.
    BreachedTimeout,
    /// `ZN-A627`: `zn passwords build` could not read its input, write its output or build a
    /// shard, or was given an option out of range.
    BreachedBuild(String),
    /// The audit record of a password change was refused or failed, so the change was not made
    /// (its own code: `ZN-A561` no audit head, `ZN-A562`, `ZN-A563`, `ZN-A564`, `ZN-A565`).
    Audit(AuditError),
    /// `ZN-A504` too, the same refusal as too many sign-ins: the signed-in user set more passwords
    /// than `password_sets_per_actor` allows; retry after the delay. Nothing was checked or hashed.
    TooManySets { retry_after: Duration },
}

impl AuthError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidCredentials => "ZN-A501",
            Self::NotSignedIn => "ZN-A502",
            Self::CrossSite => "ZN-A503",
            Self::TooManyAttempts { .. } | Self::TooManySets { .. } => "ZN-A504",
            Self::Busy => "ZN-A505",
            Self::BadRequest { .. } => "ZN-A506",
            Self::NotJson => "ZN-A507",
            Self::BodyTooLarge { .. } => "ZN-A508",
            Self::WeakPassword(_) => "ZN-A509",
            Self::InvalidLogin(_) => "ZN-A510",
            Self::MissingContext(_) => "ZN-A511",
            Self::Database(_) => "ZN-A512",
            Self::Hash(_) => "ZN-A513",
            Self::Corrupt(_) => "ZN-A514",
            Self::Contention => "ZN-A515",
            Self::Random => "ZN-A516",
            Self::LoginTaken => "ZN-A517",
            Self::Config(_) => "ZN-A518",
            Self::TenantBusy => "ZN-A532",
            Self::TooManyLookups { .. } => "ZN-A533",
            Self::BreachedPassword => "ZN-A620",
            Self::GuessablePassword(_) => "ZN-A621",
            Self::BreachedList(_) => "ZN-A622",
            Self::BreachedLine { .. } => "ZN-A624",
            Self::BreachedTimeout => "ZN-A626",
            Self::BreachedBuild(_) => "ZN-A627",
            Self::Audit(e) => e.code(),
        }
    }

    /// The HTTP status this error maps to.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidCredentials | Self::NotSignedIn => 401,
            Self::CrossSite => 403,
            Self::TooManyAttempts { .. }
            | Self::TooManyLookups { .. }
            | Self::TooManySets { .. } => 429,
            Self::Busy
            | Self::TenantBusy
            | Self::Database(_)
            | Self::Contention
            | Self::BreachedList(_)
            | Self::BreachedTimeout => 503,
            Self::BadRequest { .. } => 400,
            Self::NotJson => 415,
            Self::BodyTooLarge { .. } => 413,
            Self::WeakPassword(_)
            | Self::InvalidLogin(_)
            | Self::BreachedPassword
            | Self::GuessablePassword(_)
            | Self::BreachedLine { .. } => 422,
            Self::LoginTaken => 409,
            Self::MissingContext(_)
            | Self::Hash(_)
            | Self::Corrupt(_)
            | Self::Random
            | Self::Config(_)
            | Self::BreachedBuild(_)
            | Self::Audit(_) => 500,
        }
    }

    /// The message for a client: the full one for client errors, a generic one for server faults,
    /// whose details belong in the server log only.
    #[must_use]
    pub fn public_message(&self) -> String {
        match self {
            Self::Database(_) | Self::Contention | Self::BreachedList(_) => {
                "the service is temporarily unavailable".to_owned()
            }
            Self::MissingContext(_)
            | Self::Hash(_)
            | Self::Corrupt(_)
            | Self::Random
            | Self::Config(_)
            | Self::BreachedBuild(_)
            | Self::Audit(_) => "internal error".to_owned(),
            _ => self.detail(),
        }
    }

    /// A JSON pointer into the request body, when the error is about one place in it.
    #[must_use]
    pub fn pointer(&self) -> Option<&str> {
        match self {
            Self::BadRequest { pointer, .. } => Some(pointer),
            _ => None,
        }
    }

    /// What the caller can do about it, when there is something.
    #[must_use]
    pub fn fix(&self) -> Option<&'static str> {
        match self {
            Self::InvalidCredentials => Some("check the login and password"),
            Self::NotSignedIn => Some("sign in again"),
            Self::CrossSite => Some("send the request from the application's own origin"),
            Self::TooManyAttempts { .. }
            | Self::TooManyLookups { .. }
            | Self::TooManySets { .. } => Some("wait for the Retry-After delay"),
            Self::Busy
            | Self::TenantBusy
            | Self::Contention
            | Self::Database(_)
            | Self::BreachedList(_)
            | Self::BreachedTimeout => Some("retry shortly"),
            Self::BadRequest { .. } => Some("send {\"login\": string, \"password\": string}"),
            Self::NotJson => Some("send Content-Type: application/json"),
            Self::BodyTooLarge { .. } => Some("send a smaller body"),
            Self::WeakPassword(PasswordRule::TooShort { .. }) => {
                Some("choose a longer password; a passphrase of several words works well")
            }
            Self::WeakPassword(PasswordRule::TooLong { .. }) => Some("choose a shorter password"),
            Self::InvalidLogin(_) => Some("use a login of printable characters"),
            Self::LoginTaken => Some("choose another login"),
            Self::BreachedPassword => Some(
                "choose another password: this one is known from data breaches and is tried \
                 first by attackers",
            ),
            Self::GuessablePassword(StrengthRule::ContextWord) => Some(
                "choose a password that does not lean on your login, the site's name or the \
                 product's name",
            ),
            Self::GuessablePassword(StrengthRule::Runs) => Some(
                "choose a password without repeated characters, runs such as abcd, or one word \
                 repeated; a passphrase of several words works well",
            ),
            Self::BreachedLine { .. } => Some(
                "give lines of 40 hex digits, a colon and a count, the hashes rising as the corpus \
                 is published",
            ),
            Self::MissingContext(_)
            | Self::Hash(_)
            | Self::Corrupt(_)
            | Self::Random
            | Self::Config(_)
            | Self::BreachedBuild(_)
            | Self::Audit(_) => None,
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::InvalidCredentials => "the login or password is wrong".to_owned(),
            Self::NotSignedIn => "not signed in, or the session has ended".to_owned(),
            Self::CrossSite => "cross-site request refused".to_owned(),
            Self::TooManyAttempts { retry_after } => format!(
                "too many sign-in attempts; retry in {} s",
                whole_seconds(*retry_after)
            ),
            Self::Busy | Self::TenantBusy => "too many sign-ins at once".to_owned(),
            Self::BadRequest { message, .. } => (*message).to_owned(),
            Self::NotJson => "the body must be JSON".to_owned(),
            Self::BodyTooLarge { limit } => format!("the body is larger than {limit} bytes"),
            Self::WeakPassword(PasswordRule::TooShort { min }) => {
                format!("the password needs at least {min} characters")
            }
            Self::WeakPassword(PasswordRule::TooLong { max }) => {
                format!("the password may have at most {max} characters")
            }
            Self::InvalidLogin(LoginRule::Empty) => "the login is empty".to_owned(),
            Self::InvalidLogin(LoginRule::TooLong { max }) => {
                format!("the login may have at most {max} characters")
            }
            Self::InvalidLogin(LoginRule::Control) => {
                "the login contains a control character".to_owned()
            }
            Self::MissingContext(what) => format!("the request has no {what}"),
            Self::Database(e) => format!("database error: {e}"),
            Self::Hash(e) => format!("password hashing failed: {e}"),
            Self::Corrupt(what) => format!("unexpected stored value: {what}"),
            Self::Contention => {
                "the update kept conflicting with concurrent writes, or the user changed meanwhile"
                    .to_owned()
            }
            Self::Random => "the operating system random source failed".to_owned(),
            Self::LoginTaken => "the login is already in use".to_owned(),
            Self::Config(what) => format!("invalid configuration: {what}"),
            Self::TooManyLookups { retry_after } => format!(
                "too many requests with a session that does not exist from this network; retry in {} s",
                whole_seconds(*retry_after)
            ),
            Self::TooManySets { retry_after } => format!(
                "too many password changes by this user; retry in {} s",
                whole_seconds(*retry_after)
            ),
            Self::BreachedPassword => "the password is in a list of breached passwords".to_owned(),
            Self::GuessablePassword(StrengthRule::ContextWord) => {
                "the password is too short once the login, the site's name and the product's name \
                 are left out"
                    .to_owned()
            }
            Self::GuessablePassword(StrengthRule::Runs) => {
                "the password is mostly repeated or sequential characters".to_owned()
            }
            Self::BreachedList(what) => {
                format!("the breached password list cannot be used: {what}")
            }
            Self::BreachedLine { file, line, reason } => format!("{file}:{line}: {reason}"),
            Self::BreachedTimeout => {
                "the breached password list did not answer in time; the password was not set"
                    .to_owned()
            }
            Self::BreachedBuild(what) => {
                format!("building the breached password list failed: {what}")
            }
            // The audit error's own text after its code, which `Display` writes once.
            Self::Audit(e) => {
                let shown = e.to_string();
                shown
                    .strip_prefix(e.code())
                    .and_then(|rest| rest.strip_prefix(": "))
                    .unwrap_or(&shown)
                    .to_owned()
            }
        }
    }

    /// The delay a rate-limit refusal carries (`Retry-After`): whole seconds rounded up, at least
    /// one, so a client that waits it out is never refused again for retrying a fraction early.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::TooManyAttempts { retry_after }
            | Self::TooManyLookups { retry_after }
            | Self::TooManySets { retry_after } => {
                Some(Duration::from_secs(whole_seconds(*retry_after)))
            }
            _ => None,
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail())
    }
}

impl std::error::Error for AuthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(e) => Some(e),
            Self::Audit(e) => Some(e),
            _ => None,
        }
    }
}

impl From<DbError> for AuthError {
    fn from(e: DbError) -> Self {
        Self::Database(e)
    }
}

/// `wait` in whole seconds, rounded up and at least one: what a refusal tells the client to wait.
fn whole_seconds(wait: Duration) -> u64 {
    let up = u64::from(wait.subsec_nanos() > 0);
    wait.as_secs().saturating_add(up).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<AuthError> {
        vec![
            AuthError::InvalidCredentials,
            AuthError::NotSignedIn,
            AuthError::CrossSite,
            AuthError::TooManyAttempts {
                retry_after: Duration::from_millis(10),
            },
            AuthError::Busy,
            AuthError::BadRequest {
                message: "missing login",
                pointer: "/login".to_owned(),
            },
            AuthError::NotJson,
            AuthError::BodyTooLarge { limit: 8 },
            AuthError::WeakPassword(PasswordRule::TooShort { min: 15 }),
            AuthError::InvalidLogin(LoginRule::Empty),
            AuthError::MissingContext("tenant"),
            AuthError::Database(DbError::Connect("refused".to_owned())),
            AuthError::Hash("bad".to_owned()),
            AuthError::Corrupt("zn_credential.user"),
            AuthError::Contention,
            AuthError::Random,
            AuthError::LoginTaken,
            AuthError::Config("hash_concurrency"),
            AuthError::TenantBusy,
            AuthError::TooManyLookups {
                retry_after: Duration::from_millis(10),
            },
            AuthError::BreachedPassword,
            AuthError::GuessablePassword(StrengthRule::ContextWord),
            AuthError::BreachedList("/srv/list: the file is too short".to_owned()),
            AuthError::BreachedLine {
                file: "ranges/00000".to_owned(),
                line: 3,
                reason: "the hashes must rise strictly",
            },
            AuthError::BreachedTimeout,
            AuthError::BreachedBuild("out.bin: refused".to_owned()),
            AuthError::Audit(AuditError::MissingHead),
        ]
    }

    #[test]
    fn codes_are_unique_and_in_order() {
        let codes: Vec<&str> = all().iter().map(AuthError::code).collect();
        let expected: Vec<String> = (501..=518)
            .chain([532, 533])
            .chain(620..=622)
            .chain([624, 626, 627, 561])
            .map(|n| format!("ZN-A{n}"))
            .collect();
        assert_eq!(codes, expected);
    }

    #[test]
    fn display_starts_with_the_code() {
        for e in all() {
            let shown = e.to_string();
            assert!(shown.starts_with(&format!("{}: ", e.code())), "{shown}");
        }
    }

    #[test]
    fn statuses() {
        let statuses: Vec<u16> = all().iter().map(AuthError::status).collect();
        assert_eq!(
            statuses,
            [
                401, 401, 403, 429, 503, 400, 415, 413, 422, 422, 500, 503, 500, 500, 503, 500,
                409, 500, 503, 429, 422, 422, 503, 422, 503, 500, 500
            ]
        );
    }

    #[test]
    fn server_faults_hide_details_from_clients() {
        for e in all() {
            let public = e.public_message();
            if e.status() >= 500 {
                assert!(
                    !public.contains("refused") && !public.contains("bad"),
                    "{public}"
                );
                assert!(!public.contains("zn_credential"), "{public}");
            } else {
                assert_eq!(public, e.detail());
            }
        }
    }

    #[test]
    fn pointer_fix_and_source() {
        let errors = all();
        assert_eq!(errors[5].pointer(), Some("/login"));
        assert_eq!(errors.iter().filter(|e| e.pointer().is_some()).count(), 1);
        for e in &errors {
            assert_eq!(e.fix().is_none(), e.status() == 500, "{e}");
        }
        assert!(std::error::Error::source(&errors[11]).is_some());
        assert!(std::error::Error::source(&errors[0]).is_none());
        let from: AuthError = DbError::Connect("x".to_owned()).into();
        assert_eq!(from.code(), "ZN-A512");
    }

    #[test]
    fn every_detail_variant_renders() {
        let more = [
            AuthError::WeakPassword(PasswordRule::TooLong { max: 256 }),
            AuthError::InvalidLogin(LoginRule::TooLong { max: 254 }),
            AuthError::InvalidLogin(LoginRule::Control),
        ];
        let texts: Vec<String> = more.iter().map(ToString::to_string).collect();
        assert!(texts[0].contains("at most 256"));
        assert!(texts[1].contains("at most 254"));
        assert!(texts[2].contains("control character"));
        // One answer shape for both busy codes.
        let (busy, share) = (AuthError::Busy, AuthError::TenantBusy);
        assert_eq!(
            (busy.status(), busy.public_message(), busy.fix()),
            (share.status(), share.public_message(), share.fix())
        );
        assert!(more.iter().all(|e| e.fix().is_some()));
        assert!(
            AuthError::TooManyAttempts {
                retry_after: Duration::from_secs(30)
            }
            .public_message()
            .contains("30 s")
        );
    }

    #[test]
    fn too_many_password_changes_is_the_sign_in_limit_code_with_its_own_text() {
        let sets = AuthError::TooManySets {
            retry_after: Duration::from_millis(1500),
        };
        let sign_in = AuthError::TooManyAttempts {
            retry_after: Duration::from_millis(10),
        };
        assert_eq!(
            (sets.code(), sets.status()),
            (sign_in.code(), sign_in.status())
        );
        assert_eq!(sets.fix(), sign_in.fix());
        assert_eq!(
            sets.public_message(),
            "too many password changes by this user; retry in 2 s"
        );
        assert_eq!(
            sets.to_string(),
            format!("ZN-A504: {}", sets.public_message())
        );
        assert!(sets.pointer().is_none());
        // Whole seconds rounded up, at least one, for every rate-limit refusal; none for the rest.
        assert_eq!(sets.retry_after(), Some(Duration::from_secs(2)));
        assert_eq!(sign_in.retry_after(), Some(Duration::from_secs(1)));
        let lookups = AuthError::TooManyLookups {
            retry_after: Duration::from_secs(42),
        };
        assert_eq!(lookups.retry_after(), Some(Duration::from_secs(42)));
        let zero = AuthError::TooManyLookups {
            retry_after: Duration::ZERO,
        };
        assert_eq!(zero.retry_after(), Some(Duration::from_secs(1)));
        assert_eq!(whole_seconds(Duration::from_nanos(42_000_000_001)), 43);
        assert_eq!(whole_seconds(Duration::MAX), u64::MAX);
        assert!(
            all()
                .iter()
                .all(|e| e.retry_after().is_some() == (e.status() == 429))
        );
    }
}
