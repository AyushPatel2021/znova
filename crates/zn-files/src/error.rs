//! The filestore's refusals, each with its stable `ZN-F2xx` code (`docs/error-codes.md`, range
//! `F230`-`F250`, docs/decisions.md 7.8 "Codes"). Messages never carry a file's bytes, a store key or
//! a path below the configured directories.

use std::fmt;
use std::time::Duration;

use zn_sql::DbError;

/// Why the filestore refused or failed.
#[derive(Debug)]
pub enum FilesError {
    /// `ZN-F230`: no store is configured (`ZN_FILES_STORE` unset).
    NotConfigured,
    /// `ZN-F231`: the file is larger than `limit` bytes (the declared length, or the bytes counted).
    TooLarge { limit: u64 },
    /// `ZN-F232`: the checked type is not one the field accepts.
    TypeNotAllowed { found: String },
    /// `ZN-F233`: the name is refused, with the rule it breaks.
    Name(&'static str),
    /// `ZN-F234`: the name's extension names a type of another family than the content's.
    Extension { extension: String, found: String },
    /// `ZN-F235`: the body came slower than `ZN_FILES_UPLOAD_MIN_RATE` over a window, or passed
    /// `ZN_FILES_UPLOAD_TIMEOUT_MS`.
    TooSlow { setting: &'static str },
    /// `ZN-F236`: no upload slot, and which bound on them refused.
    Busy(Slots),
    /// `ZN-F237`: the spool (or the tenant's share of it) is full, or its disk is.
    SpoolFull,
    /// `ZN-F238`: an image over `ZN_FILES_IMAGE_PIXELS` or `ZN_FILES_IMAGE_SIDE`.
    Image { setting: &'static str },
    /// `ZN-F239`: the request body carries a `Content-Encoding`.
    Encoded,
    /// `ZN-F241`: the same bytes were already judged and rejected, with the reason.
    Rejected { reason: String },
    /// `ZN-F244`: the store failed or passed `ZN_FILES_STORE_TIMEOUT_MS`; the detail is for the log.
    Store(String),
    /// `ZN-F245`: a files setting out of range or inconsistent, or the store's directories unusable.
    Setting { var: &'static str, reason: String },
    /// `ZN-F248`: the object at `key` (`t/<tenant>/<blob>`) is unlike its metadata (its length
    /// differs). The key is for the log; the message leaves it out.
    Mismatch { key: String },
    /// `ZN-F249`: a tenant's uploads or bytes per minute passed `setting`; retry after `retry`.
    Rate {
        setting: &'static str,
        retry: Duration,
    },
    /// `ZN-F250`: no file step on the blocking pool came free in time, for the process (`total`) or
    /// for the tenant's share (`ZN_FILES_STORE_STEPS`, `ZN_FILES_STORE_STEPS_PER_TENANT`).
    Steps { tenant: bool },
    /// The spool could not be written or read: not a refusal of the caller (logged, answered as an
    /// internal error), the I/O kind only.
    Spool(std::io::ErrorKind),
    /// The upload met another upload of the same bytes twice in a row (a blob collected between
    /// its two waves, twice): answered as an internal error, never expected.
    Raced,
    /// A database failure, with its own `ZN-S` code.
    Db(DbError),
    /// A store call named keys of more than one tenant: a caller's bug, refused before any step
    /// (each step runs under one tenant's share), answered as an internal error.
    MixedTenants,
}

/// A bound on the uploads at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slots {
    /// Every slot of the process is taken.
    Process,
    /// The tenant holds its share of them.
    Tenant,
    /// The user holds their share of the tenant's.
    User,
}

impl Slots {
    /// The setting that says how many.
    #[must_use]
    pub fn setting(self) -> &'static str {
        match self {
            Self::Process => "ZN_FILES_UPLOADS",
            Self::Tenant => "ZN_FILES_UPLOADS_PER_TENANT",
            Self::User => "ZN_FILES_UPLOADS_PER_USER",
        }
    }
}

/// The register's codes, so the server and the tests name them once.
pub mod code {
    pub const NOT_CONFIGURED: &str = "ZN-F230";
    pub const TOO_LARGE: &str = "ZN-F231";
    pub const TYPE_NOT_ALLOWED: &str = "ZN-F232";
    pub const NAME: &str = "ZN-F233";
    pub const EXTENSION: &str = "ZN-F234";
    pub const TOO_SLOW: &str = "ZN-F235";
    pub const BUSY: &str = "ZN-F236";
    pub const SPOOL_FULL: &str = "ZN-F237";
    pub const IMAGE: &str = "ZN-F238";
    pub const ENCODED: &str = "ZN-F239";
    pub const REJECTED: &str = "ZN-F241";
    pub const STORE: &str = "ZN-F244";
    pub const SETTING: &str = "ZN-F245";
    pub const NO_TARGET: &str = "ZN-F246";
    pub const MISMATCH: &str = "ZN-F248";
    pub const RATE: &str = "ZN-F249";
    pub const STEPS: &str = "ZN-F250";
}

impl FilesError {
    /// The stable code; `None` for the failures the server answers with its own code (the spool's
    /// I/O, a race, the database's `ZN-S` codes).
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        Some(match self {
            Self::NotConfigured => code::NOT_CONFIGURED,
            Self::TooLarge { .. } => code::TOO_LARGE,
            Self::TypeNotAllowed { .. } => code::TYPE_NOT_ALLOWED,
            Self::Name(_) => code::NAME,
            Self::Extension { .. } => code::EXTENSION,
            Self::TooSlow { .. } => code::TOO_SLOW,
            Self::Busy(_) => code::BUSY,
            Self::SpoolFull => code::SPOOL_FULL,
            Self::Image { .. } => code::IMAGE,
            Self::Encoded => code::ENCODED,
            Self::Rejected { .. } => code::REJECTED,
            Self::Store(_) => code::STORE,
            Self::Setting { .. } => code::SETTING,
            Self::Mismatch { .. } => code::MISMATCH,
            Self::Rate { .. } => code::RATE,
            Self::Steps { .. } => code::STEPS,
            Self::Spool(_) | Self::Raced | Self::Db(_) | Self::MixedTenants => return None,
        })
    }

    /// The `Retry-After` a refusal carries: a busy slot or spool at once (one second), a rate
    /// limit when its window ends.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Busy(_) | Self::SpoolFull | Self::Store(_) | Self::Steps { .. } => {
                Some(Duration::from_secs(1))
            }
            Self::Rate { retry, .. } => Some(*retry),
            _ => None,
        }
    }
}

impl fmt::Display for FilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => write!(
                f,
                "{}: files are not configured on this server (ZN_FILES_STORE is unset)",
                code::NOT_CONFIGURED
            ),
            Self::TooLarge { limit } => write!(
                f,
                "{}: the file is larger than the {limit} bytes this field accepts",
                code::TOO_LARGE
            ),
            Self::TypeNotAllowed { found } => write!(
                f,
                "{}: the file's content is {found}, which this field does not accept",
                code::TYPE_NOT_ALLOWED
            ),
            Self::Name(why) => write!(f, "{}: the file name {why}", code::NAME),
            Self::Extension { extension, found } => write!(
                f,
                "{}: the name ends in .{extension} but the content is {found}",
                code::EXTENSION
            ),
            Self::TooSlow { setting } => write!(
                f,
                "{}: the upload was too slow and was stopped ({setting})",
                code::TOO_SLOW
            ),
            Self::Busy(slots) => write!(
                f,
                "{}: {} ({}); retry shortly",
                code::BUSY,
                match slots {
                    Slots::Process => "every upload slot is in use",
                    Slots::Tenant => "this tenant holds its share of the upload slots",
                    Slots::User => "this user holds their share of the upload slots",
                },
                slots.setting()
            ),
            Self::SpoolFull => write!(
                f,
                "{}: the upload spool is full; retry shortly",
                code::SPOOL_FULL
            ),
            Self::Image { setting } => write!(
                f,
                "{}: the image is larger than this server accepts ({setting})",
                code::IMAGE
            ),
            Self::Encoded => write!(
                f,
                "{}: the body carries a Content-Encoding; send the file's bytes as they are",
                code::ENCODED
            ),
            Self::Rejected { reason } => write!(
                f,
                "{}: the file was rejected by its checks ({reason})",
                code::REJECTED
            ),
            Self::Store(_) => write!(
                f,
                "{}: the file store is unavailable; retry later",
                code::STORE
            ),
            Self::Setting { var, reason } => write!(f, "{}: {var} {reason}", code::SETTING),
            Self::Mismatch { .. } => write!(
                f,
                "{}: a stored object is unlike its metadata",
                code::MISMATCH
            ),
            Self::Rate { setting, .. } => write!(
                f,
                "{}: this tenant passed its upload rate ({setting}); retry later",
                code::RATE
            ),
            Self::Steps { tenant } => write!(
                f,
                "{}: {}; retry shortly",
                code::STEPS,
                if *tenant {
                    "this tenant holds its share of the file steps"
                } else {
                    "every file step is in use"
                }
            ),
            Self::Spool(kind) => write!(f, "the upload spool failed: {kind}"),
            Self::Raced => f.write_str("the upload met a collected blob twice in a row"),
            Self::Db(e) => e.fmt(f),
            Self::MixedTenants => f.write_str("a store call named keys of more than one tenant"),
        }
    }
}

impl std::error::Error for FilesError {}

impl From<DbError> for FilesError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

/// An I/O failure of the spool: a full disk is the spool being full, anything else an internal
/// failure.
pub(crate) fn spool_io(e: &std::io::Error) -> FilesError {
    if e.kind() == std::io::ErrorKind::StorageFull {
        FilesError::SpoolFull
    } else {
        FilesError::Spool(e.kind())
    }
}

/// A failed spool step: one that panicked is the spool failing (an internal error), not the store.
pub(crate) fn spool_step(e: FilesError) -> FilesError {
    match e {
        FilesError::Store(_) => FilesError::Spool(std::io::ErrorKind::Other),
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_has_its_code_and_says_it_first() {
        let cases: Vec<(FilesError, Option<&str>)> = vec![
            (FilesError::NotConfigured, Some("ZN-F230")),
            (FilesError::TooLarge { limit: 9 }, Some("ZN-F231")),
            (
                FilesError::TypeNotAllowed {
                    found: "image/gif".into(),
                },
                Some("ZN-F232"),
            ),
            (FilesError::Name("is empty"), Some("ZN-F233")),
            (
                FilesError::Extension {
                    extension: "pdf".into(),
                    found: "application/zip".into(),
                },
                Some("ZN-F234"),
            ),
            (FilesError::TooSlow { setting: "x" }, Some("ZN-F235")),
            (FilesError::Busy(Slots::Process), Some("ZN-F236")),
            (FilesError::Busy(Slots::Tenant), Some("ZN-F236")),
            (FilesError::Busy(Slots::User), Some("ZN-F236")),
            (FilesError::SpoolFull, Some("ZN-F237")),
            (FilesError::Image { setting: "x" }, Some("ZN-F238")),
            (FilesError::Encoded, Some("ZN-F239")),
            (
                FilesError::Rejected {
                    reason: "type".into(),
                },
                Some("ZN-F241"),
            ),
            (FilesError::Store("detail".into()), Some("ZN-F244")),
            (
                FilesError::Setting {
                    var: "ZN_FILES_DIR",
                    reason: "is unset".into(),
                },
                Some("ZN-F245"),
            ),
            (
                FilesError::Mismatch {
                    key: "t/1/2".into(),
                },
                Some("ZN-F248"),
            ),
            (
                FilesError::Rate {
                    setting: "x",
                    retry: Duration::from_secs(3),
                },
                Some("ZN-F249"),
            ),
            (FilesError::Steps { tenant: true }, Some("ZN-F250")),
            (FilesError::Steps { tenant: false }, Some("ZN-F250")),
            (FilesError::Spool(std::io::ErrorKind::Other), None),
            (FilesError::Raced, None),
            (FilesError::MixedTenants, None),
            (FilesError::Db(DbError::Decode("x".into())), None),
        ];
        for (e, want) in cases {
            assert_eq!(e.code(), want, "{e}");
            if let Some(code) = want {
                assert!(e.to_string().starts_with(code), "{e}");
            }
        }
    }

    #[test]
    fn the_store_detail_never_reaches_the_message() {
        let e = FilesError::Store("/srv/files/t/1/2: permission denied".into());
        assert!(!e.to_string().contains("/srv"), "{e}");
    }

    #[test]
    fn busy_and_rates_say_when_to_retry() {
        assert_eq!(
            FilesError::Busy(Slots::User).retry_after(),
            Some(Duration::from_secs(1))
        );
        // Each bound names its own setting, so the operator knows which one to raise.
        for (slots, whose, setting) in [
            (Slots::Process, "every upload slot", "(ZN_FILES_UPLOADS)"),
            (
                Slots::Tenant,
                "this tenant",
                "(ZN_FILES_UPLOADS_PER_TENANT)",
            ),
            (Slots::User, "this user", "(ZN_FILES_UPLOADS_PER_USER)"),
        ] {
            let text = FilesError::Busy(slots).to_string();
            assert!(text.contains(whose) && text.contains(setting), "{text}");
        }
        assert_eq!(
            FilesError::SpoolFull.retry_after(),
            Some(Duration::from_secs(1))
        );
        let steps = FilesError::Steps { tenant: true };
        assert_eq!(steps.retry_after(), Some(Duration::from_secs(1)));
        assert!(steps.to_string().contains("this tenant"), "{steps}");
        let all = FilesError::Steps { tenant: false };
        assert!(all.to_string().contains("every file step"), "{all}");
        assert_eq!(
            FilesError::Rate {
                setting: "x",
                retry: Duration::from_secs(42)
            }
            .retry_after(),
            Some(Duration::from_secs(42))
        );
        assert_eq!(FilesError::Encoded.retry_after(), None);
        let mismatch = FilesError::Mismatch {
            key: "t/1/2".into(),
        };
        assert_eq!(mismatch.retry_after(), None);
        assert!(
            !mismatch.to_string().contains("t/1/2"),
            "the key stays in the log"
        );
    }

    #[test]
    fn a_spool_step_that_panicked_is_the_spool_failing() {
        let panicked = spool_step(FilesError::Store("stopped".into()));
        assert!(matches!(
            panicked,
            FilesError::Spool(std::io::ErrorKind::Other)
        ));
        let busy = spool_step(FilesError::Steps { tenant: true });
        assert!(matches!(busy, FilesError::Steps { tenant: true }));
    }

    #[test]
    fn a_full_disk_is_a_full_spool() {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(matches!(spool_io(&full), FilesError::SpoolFull));
        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(
            spool_io(&other),
            FilesError::Spool(std::io::ErrorKind::PermissionDenied)
        ));
    }
}
