//! Typed errors of stored secrets, each with a stable code (`docs/error-codes.md`, from `ZN-G840`
//! in the range kept for secrets). No message ever holds a key, a secret value, a sealed value or a wrapped key: only
//! names, lengths, counts, versions, paths and modes.

use std::fmt;
use std::path::PathBuf;

use zn_sql::DbError;
use zn_sql::audit::AuditError;

/// A refused or failed secret operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// `ZN-G840`: `ZN_KEY_FILE` is not set, so no secret can be stored or opened.
    KeyFileUnset,
    /// `ZN-G841`: the key file cannot be opened or read (the I/O error's kind only).
    KeyFileRead { path: PathBuf, reason: String },
    /// `ZN-G842`: the key file is not a regular file nor a symbolic link to one, or it changed
    /// between the checks and the open.
    KeyFileKind { path: PathBuf },
    /// `ZN-G843`: the key file is owned by another user than the server's and root.
    KeyFileOwner {
        path: PathBuf,
        owner: u32,
        user: u32,
    },
    /// `ZN-G844`: other users have a permission on the key file, or its group may write it (its
    /// mode is shown).
    KeyFileMode { path: PathBuf, mode: u32 },
    /// `ZN-G845`: the key file does not hold exactly 32 bytes.
    KeyFileLength { path: PathBuf, bytes: u64 },
    /// `ZN-G846`: the master key does not open its version's check value in the control database:
    /// another key file was used first for this version.
    WrongKey { version: u32 },
    /// `ZN-G847`: the cipher could not be set up or no random bytes could be drawn.
    Crypto,
    /// `ZN-G848`: a sealed value or wrapped key does not open: it was moved to another row, name or
    /// tenant, its origins or uses were edited, or it was sealed under another key.
    Open { what: &'static str },
    /// `ZN-G849`: a sealed value or wrapped key has an unknown algorithm id or is too short.
    Format { what: &'static str },
    /// `ZN-G850`: a secret's name is empty, too long or holds a character outside `a-z`, `0-9`,
    /// `_`, `.` and `-` (or does not start with a letter or digit).
    Name { reason: String },
    /// `ZN-G851`: an origin is not `scheme://host[:port]` with a scheme a secret may travel over.
    Origin { reason: String },
    /// `ZN-G852`: a secret has no origin, or more than `ZN_SECRET_ORIGINS`.
    Origins { count: usize, max: usize },
    /// `ZN-G853`: a use is empty, too long or holds a character outside `a-z`, `0-9`, `_`, `.`,
    /// `:` and `-`.
    Use { reason: String },
    /// `ZN-G854`: a secret has no use, or more than `ZN_SECRET_USES`.
    Uses { count: usize, max: usize },
    /// `ZN-G855`: a secret's value is empty or larger than `ZN_SECRET_MAX_BYTES`.
    ValueSize { bytes: usize, max: usize },
    /// `ZN-G856`: a secrets setting (`ZN_KEY_*`, `ZN_SECRET_*`) is out of its range.
    Setting { var: &'static str, reason: String },
    /// `ZN-G857`: `zn secret keygen` refused to replace a file that exists.
    KeygenExists { path: PathBuf },
    /// `ZN-G858`: `zn secret keygen` could not write the key file (the I/O error's kind only).
    KeygenWrite { path: PathBuf, reason: String },
    /// `ZN-G859`: no secret of this name exists in the tenant.
    NotFound { name: String },
    /// `ZN-G860`: the tenant's data key is wrapped under a master key version this process was not
    /// given.
    MasterVersion { wrapped: u32, given: u32 },
    /// `ZN-G861`: the database answered a secret statement with another shape than expected (a
    /// framework bug), or no check value came back.
    Shape(String),
    /// `ZN-G862`: the control database holds the key check of another master key version: until
    /// rotation exists, one version is checked, and a start with another one (often a mistyped
    /// `ZN_KEY_VERSION`) is refused instead of leaving a second check row behind.
    CheckVersion { stored: u32, given: u32 },
    /// `ZN-G863`: `zn secret set` reads the value from standard input, which is a terminal.
    Terminal,
    /// `ZN-G864`: a `zn secret` command found no key check value in the control database. Only the
    /// server's start stores it, so the deployment's key is fixed by the deployment, never by the
    /// first command run with some other key file.
    NoCheck { version: u32 },
    /// A database error, with its own `ZN-S` code.
    Db(DbError),
    /// The action's audit record was refused (a body over `ZN_AUDIT_BODY_BYTES`, a tenant without
    /// its audit head, ...), with its own `ZN-A` code; the action was not done.
    Audit(AuditError),
}

impl SecretError {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::KeyFileUnset => "ZN-G840",
            Self::KeyFileRead { .. } => "ZN-G841",
            Self::KeyFileKind { .. } => "ZN-G842",
            Self::KeyFileOwner { .. } => "ZN-G843",
            Self::KeyFileMode { .. } => "ZN-G844",
            Self::KeyFileLength { .. } => "ZN-G845",
            Self::WrongKey { .. } => "ZN-G846",
            Self::Crypto => "ZN-G847",
            Self::Open { .. } => "ZN-G848",
            Self::Format { .. } => "ZN-G849",
            Self::Name { .. } => "ZN-G850",
            Self::Origin { .. } => "ZN-G851",
            Self::Origins { .. } => "ZN-G852",
            Self::Use { .. } => "ZN-G853",
            Self::Uses { .. } => "ZN-G854",
            Self::ValueSize { .. } => "ZN-G855",
            Self::Setting { .. } => "ZN-G856",
            Self::KeygenExists { .. } => "ZN-G857",
            Self::KeygenWrite { .. } => "ZN-G858",
            Self::NotFound { .. } => "ZN-G859",
            Self::MasterVersion { .. } => "ZN-G860",
            Self::Shape(_) => "ZN-G861",
            Self::CheckVersion { .. } => "ZN-G862",
            Self::Terminal => "ZN-G863",
            Self::NoCheck { .. } => "ZN-G864",
            Self::Db(e) => e.code(),
            Self::Audit(e) => e.code(),
        }
    }
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Db(e) = self {
            return e.fmt(f);
        }
        if let Self::Audit(e) = self {
            return e.fmt(f);
        }
        write!(f, "{}: ", self.code())?;
        match self {
            Self::KeyFileUnset => f.write_str(
                "ZN_KEY_FILE is not set, so secrets cannot be stored or used; write a key file \
                 with zn secret keygen <path> and set ZN_KEY_FILE to it",
            ),
            Self::KeyFileRead { path, reason } => write!(
                f,
                "the key file {} cannot be read: {reason}",
                path.display()
            ),
            Self::KeyFileKind { path } => write!(
                f,
                "the key file {} is not a regular file or a symbolic link to one, or it changed \
                 while it was opened",
                path.display()
            ),
            Self::KeyFileOwner { path, owner, user } => write!(
                f,
                "the key file {} is owned by user {owner}; only the server's user ({user}) or root \
                 may own it",
                path.display()
            ),
            Self::KeyFileMode { path, mode } => write!(
                f,
                "the key file {} has mode {mode:04o}: other users must have no permission on it \
                 and its group no write (chmod 600, 400 or 640)",
                path.display()
            ),
            Self::KeyFileLength { path, bytes } => write!(
                f,
                "the key file {} holds {bytes} bytes, not exactly 32; write it with zn secret \
                 keygen (raw bytes, no hex, no newline)",
                path.display()
            ),
            Self::WrongKey { version } => write!(
                f,
                "the key file does not open the check value of master key version {version} in \
                 the control database: another key was used first for this version; every \
                 secret use is refused until the right key file is given"
            ),
            Self::Crypto => f.write_str("the cipher could not be set up or random bytes drawn"),
            Self::Open { what } => write!(
                f,
                "a {what} does not open: it was moved to another row, name or tenant, edited \
                 without the key, or sealed under another key"
            ),
            Self::Format { what } => write!(f, "a {what} has an unknown algorithm or is too short"),
            Self::Name { reason } => write!(f, "the secret's name {reason}"),
            Self::Origin { reason } => write!(f, "an origin {reason}"),
            Self::Origins { count, max } => write!(
                f,
                "a secret needs 1 to {max} origins (ZN_SECRET_ORIGINS); {count} given"
            ),
            Self::Use { reason } => write!(f, "a use {reason}"),
            Self::Uses { count, max } => write!(
                f,
                "a secret needs 1 to {max} uses (ZN_SECRET_USES); {count} given"
            ),
            Self::ValueSize { bytes, max } => write!(
                f,
                "a secret's value is 1 to {max} bytes (ZN_SECRET_MAX_BYTES); {bytes} given"
            ),
            Self::Setting { var, reason } => write!(f, "{var}: {reason}"),
            Self::KeygenExists { path } => write!(
                f,
                "{} exists; zn secret keygen never replaces a key file (losing a key loses every \
                 secret stored under it)",
                path.display()
            ),
            Self::KeygenWrite { path, reason } => write!(
                f,
                "the key file {} cannot be written: {reason}",
                path.display()
            ),
            Self::NotFound { name } => write!(f, "no secret is named {name:?}"),
            Self::MasterVersion { wrapped, given } => write!(
                f,
                "the tenant's data key is wrapped under master key version {wrapped}, but this \
                 process has version {given}"
            ),
            Self::Shape(m) => write!(f, "a secret statement answered another shape: {m}"),
            Self::CheckVersion { .. } | Self::Terminal | Self::NoCheck { .. } => self.fmt_check(f),
            Self::Db(_) | Self::Audit(_) => Ok(()),
        }
    }
}

impl SecretError {
    /// The messages of the key check and of `zn secret set`'s input, after the code.
    fn fmt_check(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CheckVersion { stored, given } => write!(
                f,
                "the control database checks master key version {stored}, but ZN_KEY_VERSION is \
                 {given}: one version is checked until rotation exists; set ZN_KEY_VERSION={stored} \
                 with its key file"
            ),
            Self::Terminal => f.write_str(
                "the secret's value is read from standard input, which is a terminal: pipe it in \
                 (zn secret set <host> <name> ... < file), so it never shows on the screen or in the \
                 shell's history",
            ),
            Self::NoCheck { version } => write!(
                f,
                "the control database holds no key check value for master key version {version} \
                 yet, so this key file cannot be verified as the deployment's; start the server \
                 once with the deployment's key file (ZN_KEY_FILE) first: only its start stores \
                 the check"
            ),
            _ => Ok(()),
        }
    }
}

impl std::error::Error for SecretError {}

impl From<DbError> for SecretError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_starts_with_its_code() {
        let path = PathBuf::from("/run/key");
        let all = [
            SecretError::KeyFileUnset,
            SecretError::KeyFileRead {
                path: path.clone(),
                reason: "not found".into(),
            },
            SecretError::KeyFileKind { path: path.clone() },
            SecretError::KeyFileOwner {
                path: path.clone(),
                owner: 7,
                user: 1000,
            },
            SecretError::KeyFileMode {
                path: path.clone(),
                mode: 0o644,
            },
            SecretError::KeyFileLength {
                path: path.clone(),
                bytes: 33,
            },
            SecretError::WrongKey { version: 1 },
            SecretError::Crypto,
            SecretError::Open {
                what: "sealed value",
            },
            SecretError::Format {
                what: "wrapped key",
            },
            SecretError::Name {
                reason: "is empty".into(),
            },
            SecretError::Origin {
                reason: "has a path".into(),
            },
            SecretError::Origins { count: 0, max: 16 },
            SecretError::Use {
                reason: "is empty".into(),
            },
            SecretError::Uses { count: 65, max: 64 },
            SecretError::ValueSize {
                bytes: 0,
                max: 8192,
            },
            SecretError::Setting {
                var: "ZN_SECRET_USES",
                reason: "x".into(),
            },
            SecretError::KeygenExists { path: path.clone() },
            SecretError::KeygenWrite {
                path,
                reason: "denied".into(),
            },
            SecretError::NotFound { name: "api".into() },
            SecretError::MasterVersion {
                wrapped: 2,
                given: 1,
            },
            SecretError::Shape("x".into()),
            SecretError::CheckVersion {
                stored: 1,
                given: 2,
            },
            SecretError::Terminal,
            SecretError::NoCheck { version: 1 },
        ];
        let mut codes = Vec::new();
        for e in &all {
            let text = e.to_string();
            assert!(text.starts_with(&format!("{}: ", e.code())), "{text}");
            codes.push(e.code());
        }
        let mut unique = codes.clone();
        unique.dedup();
        assert_eq!(unique, codes, "one code each, in order");
        assert_eq!(codes.first(), Some(&"ZN-G840"));
        assert_eq!(codes.last(), Some(&"ZN-G864"));
        let mode = SecretError::KeyFileMode {
            path: PathBuf::from("/k"),
            mode: 0o644,
        };
        assert!(mode.to_string().contains("mode 0644"), "{mode}");
        let db = SecretError::from(DbError::Connect("down".into()));
        assert_eq!(db.code(), "ZN-S320");
        assert!(db.to_string().starts_with("ZN-S320"), "{db}");
    }
}
