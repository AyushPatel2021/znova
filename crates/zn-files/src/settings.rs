//! The filestore's settings (docs/decisions.md 7.8 "Limits"; `docs/structure.md` section 7): each a
//! named `ZN_FILES_*` variable with a default and a checked range, `ZN-F245` outside it at start.
//! Protection limits only: what a tenant stores in all is never limited (CLAUDE.md rule 18).

use std::path::PathBuf;
use std::time::Duration;

use crate::error::FilesError;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

/// The step spool bytes are reserved in.
pub const SPOOL_STEP: u64 = MIB;
/// The window `ZN_FILES_UPLOAD_MIN_RATE` is measured over.
pub const RATE_WINDOW: Duration = Duration::from_secs(30);

/// Where blobs are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreKind {
    /// `ZN_FILES_STORE=local`: objects under `ZN_FILES_DIR`.
    Local { dir: PathBuf },
}

/// Every `ZN_FILES_*` setting this server reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `ZN_FILES_STORE` (`local`; unset: no store, every files route answers `503 ZN-F230`).
    pub store: Option<StoreKind>,
    /// `ZN_FILES_SPOOL_DIR`: the parent of this instance's spool directory (required with a store,
    /// absolute, on the same filesystem as `ZN_FILES_DIR`).
    pub spool_dir: PathBuf,
    /// `ZN_FILES_MAX_BYTES` (256 MiB, 1 KiB to 5 TiB): one file; a field's `max_bytes` lowers it.
    pub max_bytes: u64,
    /// `ZN_FILES_UPLOAD_TIMEOUT_MS` (90 minutes, 10 s to 24 h): the whole upload request.
    pub upload_timeout: Duration,
    /// `ZN_FILES_UPLOAD_MIN_RATE` (65,536 bytes a second, 1 KiB to 1 GiB) over each
    /// [`RATE_WINDOW`].
    pub upload_min_rate: u64,
    /// `ZN_FILES_UPLOADS` (32, 1 to 4,096): uploads at once in this process.
    pub uploads: u32,
    /// `ZN_FILES_UPLOADS_PER_TENANT` (8, 1 to 4,096, at most `ZN_FILES_UPLOADS`).
    pub uploads_per_tenant: u32,
    /// `ZN_FILES_UPLOADS_PER_USER` (half of `ZN_FILES_UPLOADS_PER_TENANT` and at least 1, so 4; 1 to
    /// `ZN_FILES_UPLOADS_PER_TENANT`): one user's share of their tenant's, so slow uploads of one
    /// person leave slots to their colleagues.
    pub uploads_per_user: u32,
    /// `ZN_FILES_SPOOL_BYTES` (4 GiB, 64 MiB to 16 TiB): spool bytes reserved at once.
    pub spool_bytes: u64,
    /// `ZN_FILES_SPOOL_TENANT_BYTES` (1 GiB, 64 MiB to `ZN_FILES_SPOOL_BYTES`): a tenant's share.
    pub spool_tenant_bytes: u64,
    /// `ZN_FILES_TENANT_UPLOADS_PER_MINUTE` (600, 1 to 1,000,000), per process.
    pub tenant_uploads_per_minute: u64,
    /// `ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE` (4 GiB, 1 MiB to 1 TiB), per process.
    pub tenant_upload_bytes_per_minute: u64,
    /// `ZN_FILES_STORE_TIMEOUT_MS` (60 s, 1 s to 1 h): one store request.
    pub store_timeout: Duration,
    /// `ZN_FILES_SNIFF_BYTES` (1 MiB, 4 KiB to 64 MiB): how far the type and an image's size are
    /// looked for, read from the spool file.
    pub sniff_bytes: u64,
    /// `ZN_FILES_NAME_BYTES` (255, 1 to 1,024): a name's longest length after NFC.
    pub name_bytes: u32,
    /// `ZN_FILES_IMAGE_PIXELS` (64,000,000, 1 to 1,000,000,000).
    pub image_pixels: u64,
    /// `ZN_FILES_IMAGE_SIDE` (32,768, 1 to 1,000,000).
    pub image_side: u64,
    /// `ZN_FILES_UNUSED_GRACE_S` (86,400 s, 3,600 s to 30 days): how long an upload may be attached
    /// to a record; collection takes a file no record references only after this and an hour more.
    pub unused_grace: Duration,
    /// `ZN_FILES_STORE_STEPS` (64, 1 to 4,096): blocking file steps at once in this process (store
    /// calls, chunk reads, a spool file made, written, sniffed or removed), each holding its permit until its thread is done
    /// (`crate::steps`); with `ZN_FILES_UPLOADS` at most half the server's `ZN_BLOCKING_THREADS`.
    pub store_steps: u32,
    /// `ZN_FILES_STORE_STEPS_PER_TENANT` (16, 1 to `ZN_FILES_STORE_STEPS`): one tenant's share.
    pub store_steps_per_tenant: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            store: None,
            spool_dir: PathBuf::new(),
            max_bytes: 256 * MIB,
            upload_timeout: Duration::from_mins(90),
            upload_min_rate: 64 * KIB,
            uploads: 32,
            uploads_per_tenant: 8,
            uploads_per_user: user_share(8),
            spool_bytes: 4 * GIB,
            spool_tenant_bytes: GIB,
            tenant_uploads_per_minute: 600,
            tenant_upload_bytes_per_minute: 4 * GIB,
            store_timeout: Duration::from_mins(1),
            sniff_bytes: MIB,
            name_bytes: 255,
            image_pixels: 64_000_000,
            image_side: 32_768,
            unused_grace: Duration::from_hours(24),
            store_steps: 64,
            store_steps_per_tenant: 16,
        }
    }
}

fn setting(var: &'static str, reason: impl Into<String>) -> FilesError {
    FilesError::Setting {
        var,
        reason: reason.into(),
    }
}

/// A whole number from `var`, `default` when unset; must lie in `min..=max`.
fn number(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, FilesError> {
    let Some(text) = get(var) else {
        return Ok(default);
    };
    match text.trim().parse::<u64>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(setting(
            var,
            format!("expected a whole number from {min} to {max}"),
        )),
    }
}

fn count(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: u32,
    max: u32,
) -> Result<u32, FilesError> {
    let n = number(get, var, u64::from(default), 1, u64::from(max))?;
    u32::try_from(n).map_err(|_| setting(var, "is out of range"))
}

/// An absolute directory from `var`.
fn dir(get: &impl Fn(&str) -> Option<String>, var: &'static str) -> Result<PathBuf, FilesError> {
    match get(var) {
        None => Err(setting(var, "is required with ZN_FILES_STORE")),
        Some(p) if p.trim().is_empty() => Err(setting(var, "is empty")),
        Some(p) => {
            let path = PathBuf::from(p);
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(setting(var, "must be an absolute path"))
            }
        }
    }
}

impl Settings {
    /// The settings `get` gives (an environment lookup); unset is the default.
    ///
    /// # Errors
    /// `ZN-F245` naming the first setting out of range, not a number, a store this build has no
    /// driver for, a missing or relative directory, or two settings that disagree (the largest file
    /// must arrive within the upload timeout at the minimum rate and fit its tenant's spool share).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, FilesError> {
        let d = Self::default();
        let store = store_kind(&get)?;
        let spool_dir = if store.is_some() {
            dir(&get, "ZN_FILES_SPOOL_DIR")?
        } else {
            PathBuf::new()
        };
        let (uploads, uploads_per_tenant, uploads_per_user) = uploads(&get, &d)?;
        let (store_steps, store_steps_per_tenant) = steps(&get, &d)?;
        let spool_bytes = number(
            &get,
            "ZN_FILES_SPOOL_BYTES",
            d.spool_bytes,
            64 * MIB,
            16 * TIB,
        )?;
        let settings = Self {
            store,
            spool_dir,
            max_bytes: number(&get, "ZN_FILES_MAX_BYTES", d.max_bytes, KIB, 5 * TIB)?,
            upload_timeout: Duration::from_millis(number(
                &get,
                "ZN_FILES_UPLOAD_TIMEOUT_MS",
                5_400_000,
                10_000,
                86_400_000,
            )?),
            upload_min_rate: number(
                &get,
                "ZN_FILES_UPLOAD_MIN_RATE",
                d.upload_min_rate,
                KIB,
                GIB,
            )?,
            uploads,
            uploads_per_tenant,
            uploads_per_user,
            spool_bytes,
            spool_tenant_bytes: number(
                &get,
                "ZN_FILES_SPOOL_TENANT_BYTES",
                d.spool_tenant_bytes.min(spool_bytes),
                64 * MIB,
                spool_bytes,
            )?,
            tenant_uploads_per_minute: number(
                &get,
                "ZN_FILES_TENANT_UPLOADS_PER_MINUTE",
                d.tenant_uploads_per_minute,
                1,
                1_000_000,
            )?,
            tenant_upload_bytes_per_minute: number(
                &get,
                "ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE",
                d.tenant_upload_bytes_per_minute,
                MIB,
                TIB,
            )?,
            store_timeout: Duration::from_millis(number(
                &get,
                "ZN_FILES_STORE_TIMEOUT_MS",
                60_000,
                1_000,
                3_600_000,
            )?),
            sniff_bytes: number(
                &get,
                "ZN_FILES_SNIFF_BYTES",
                d.sniff_bytes,
                4 * KIB,
                64 * MIB,
            )?,
            name_bytes: count(&get, "ZN_FILES_NAME_BYTES", d.name_bytes, 1024)?,
            image_pixels: number(
                &get,
                "ZN_FILES_IMAGE_PIXELS",
                d.image_pixels,
                1,
                1_000_000_000,
            )?,
            image_side: number(&get, "ZN_FILES_IMAGE_SIDE", d.image_side, 1, 1_000_000)?,
            unused_grace: Duration::from_secs(number(
                &get,
                "ZN_FILES_UNUSED_GRACE_S",
                d.unused_grace.as_secs(),
                3_600,
                2_592_000,
            )?),
            store_steps,
            store_steps_per_tenant,
        };
        settings.consistent()?;
        Ok(settings)
    }

    /// The start checks between settings (docs/decisions.md 7.8 "Start checks").
    ///
    /// # Errors
    /// `ZN-F245` when a user's upload slots are more than their tenant's, when the largest file cannot
    /// arrive within the upload timeout at the minimum rate, does not fit its tenant's spool share in
    /// whole permits, or when the tenant's bytes per minute are below what one upload at the minimum
    /// rate brings in a minute.
    pub fn consistent(&self) -> Result<(), FilesError> {
        if self.uploads_per_user > self.uploads_per_tenant {
            return Err(setting(
                "ZN_FILES_UPLOADS_PER_USER",
                format!(
                    "is above ZN_FILES_UPLOADS_PER_TENANT ({}): a user's upload slots are a share of \
                     their tenant's",
                    self.uploads_per_tenant
                ),
            ));
        }
        // Whole seconds the largest file needs at the minimum rate, rounded up.
        let needs = self.max_bytes.div_ceil(self.upload_min_rate);
        if u128::from(needs) * 1000 > self.upload_timeout.as_millis() {
            return Err(setting(
                "ZN_FILES_MAX_BYTES",
                format!(
                    "takes {needs} s at ZN_FILES_UPLOAD_MIN_RATE, longer than \
                     ZN_FILES_UPLOAD_TIMEOUT_MS; raise the timeout or lower the size"
                ),
            ));
        }
        // In the permits an upload takes (whole steps, rounded up), not raw bytes: a share that is
        // not a whole number of steps holds less than its bytes say.
        if crate::upload::permits_for(self.max_bytes) > self.spool_permits().1 {
            return Err(setting(
                "ZN_FILES_MAX_BYTES",
                "is larger than ZN_FILES_SPOOL_TENANT_BYTES in whole MiB: one file must fit its \
                 tenant's spool",
            ));
        }
        // One upload at the minimum pace must not pass its tenant's bytes per minute, or every
        // upload kept at that pace would be refused with 429 rather than finish.
        let paced = self.upload_min_rate.saturating_mul(60);
        if self.tenant_upload_bytes_per_minute < paced {
            return Err(setting(
                "ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE",
                format!(
                    "is below ZN_FILES_UPLOAD_MIN_RATE times 60 ({paced}): one upload at the \
                     minimum rate would pass it"
                ),
            ));
        }
        Ok(())
    }

    /// The spool's permits ([`SPOOL_STEP`] each): the whole, and a tenant's share.
    #[must_use]
    pub fn spool_permits(&self) -> (u32, u32) {
        let permits = |bytes: u64| u32::try_from(bytes / SPOOL_STEP).unwrap_or(u32::MAX);
        (
            permits(self.spool_bytes),
            permits(self.spool_tenant_bytes).max(1),
        )
    }
}

/// `ZN_FILES_STORE`: none when unset, the local store with its directory, else refused.
fn store_kind(get: &impl Fn(&str) -> Option<String>) -> Result<Option<StoreKind>, FilesError> {
    match get("ZN_FILES_STORE").as_deref().map(str::trim) {
        None => Ok(None),
        Some("local") => Ok(Some(StoreKind::Local {
            dir: dir(get, "ZN_FILES_DIR")?,
        })),
        Some("s3") => Err(setting(
            "ZN_FILES_STORE",
            "s3 has no driver in this build yet; use local",
        )),
        Some(_) => Err(setting("ZN_FILES_STORE", "expected local")),
    }
}

/// `ZN_FILES_STORE_STEPS` and `ZN_FILES_STORE_STEPS_PER_TENANT` (at most the first; its default
/// lowered to it).
fn steps(get: &impl Fn(&str) -> Option<String>, d: &Settings) -> Result<(u32, u32), FilesError> {
    let total = count(get, "ZN_FILES_STORE_STEPS", d.store_steps, 4096)?;
    let per_tenant = count(
        get,
        "ZN_FILES_STORE_STEPS_PER_TENANT",
        d.store_steps_per_tenant.min(total),
        total,
    )?;
    Ok((total, per_tenant))
}

/// A user's share of `per_tenant` upload slots when none is set: half of them, at least one.
fn user_share(per_tenant: u32) -> u32 {
    (per_tenant / 2).max(1)
}

/// `ZN_FILES_UPLOADS`, `ZN_FILES_UPLOADS_PER_TENANT` and `ZN_FILES_UPLOADS_PER_USER`, each at most the
/// one before it, its default lowered with it.
fn uploads(
    get: &impl Fn(&str) -> Option<String>,
    d: &Settings,
) -> Result<(u32, u32, u32), FilesError> {
    let total = count(get, "ZN_FILES_UPLOADS", d.uploads, 4096)?;
    let per_tenant = count(
        get,
        "ZN_FILES_UPLOADS_PER_TENANT",
        d.uploads_per_tenant.min(total),
        total,
    )?;
    let per_user = count(
        get,
        "ZN_FILES_UPLOADS_PER_USER",
        user_share(per_tenant),
        per_tenant,
    )?;
    Ok((total, per_tenant, per_user))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn with(vars: &[(&str, &str)]) -> Result<Settings, FilesError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Settings::from_vars(|k| map.get(k).cloned())
    }

    fn refused(vars: &[(&str, &str)]) -> String {
        match with(vars) {
            Err(FilesError::Setting { var, reason }) => format!("{var}: {reason}"),
            other => panic!("expected ZN-F245 for {vars:?}, got {other:?}"),
        }
    }

    const LOCAL: [(&str, &str); 3] = [
        ("ZN_FILES_STORE", "local"),
        ("ZN_FILES_DIR", "/srv/files"),
        ("ZN_FILES_SPOOL_DIR", "/srv/spool"),
    ];

    #[test]
    fn unset_is_no_store_with_the_documented_defaults() {
        let s = with(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(s, Settings::default());
        assert_eq!(s.store, None);
        assert_eq!(s.max_bytes, 268_435_456);
        assert_eq!(s.upload_timeout, Duration::from_mins(90));
        assert_eq!(s.upload_min_rate, 65_536);
        assert_eq!(
            (s.uploads, s.uploads_per_tenant, s.uploads_per_user),
            (32, 8, 4)
        );
        assert_eq!(s.spool_bytes, 4 << 30);
        assert_eq!(s.spool_tenant_bytes, 1 << 30);
        assert_eq!(s.tenant_uploads_per_minute, 600);
        assert_eq!(s.tenant_upload_bytes_per_minute, 4 << 30);
        assert_eq!(s.store_timeout, Duration::from_secs(60));
        assert_eq!(s.sniff_bytes, 1 << 20);
        assert_eq!(s.name_bytes, 255);
        assert_eq!((s.image_pixels, s.image_side), (64_000_000, 32_768));
        assert_eq!(s.unused_grace, Duration::from_hours(24));
        assert_eq!((s.store_steps, s.store_steps_per_tenant), (64, 16));
        assert_eq!(s.spool_permits(), (4096, 1024));
        assert!(s.consistent().is_ok());
    }

    #[test]
    fn a_local_store_needs_both_directories_absolute() {
        let s = with(&LOCAL).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            s.store,
            Some(StoreKind::Local {
                dir: PathBuf::from("/srv/files")
            })
        );
        assert_eq!(s.spool_dir, PathBuf::from("/srv/spool"));
        assert!(refused(&LOCAL[..2]).starts_with("ZN_FILES_SPOOL_DIR: is required"));
        assert!(refused(&[LOCAL[0], LOCAL[2]]).starts_with("ZN_FILES_DIR: is required"));
        assert!(
            refused(&[LOCAL[0], ("ZN_FILES_DIR", "files"), LOCAL[2]])
                .starts_with("ZN_FILES_DIR: must be an absolute path")
        );
        assert!(
            refused(&[LOCAL[0], LOCAL[1], ("ZN_FILES_SPOOL_DIR", " ")])
                .starts_with("ZN_FILES_SPOOL_DIR: is empty")
        );
        assert!(refused(&[("ZN_FILES_STORE", "s3")]).contains("no driver"));
        assert!(refused(&[("ZN_FILES_STORE", "disk")]).contains("expected local"));
    }

    /// Every numeric setting at both edges of its range and one past each, beside a 1 KiB largest
    /// file so the checks between settings never answer first.
    #[test]
    fn every_number_is_taken_at_its_edges_and_refused_past_them() {
        // A setting whose edge a start check would refuse at the defaults gets the other side moved.
        let lenient: [(&str, &str); 2] = [
            ("ZN_FILES_UPLOAD_MIN_RATE", "1024"),
            ("ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE", "1099511627776"),
        ];
        let cases: [(&str, u64, u64); 17] = [
            ("ZN_FILES_UPLOADS", 1, 4096),
            ("ZN_FILES_UPLOADS_PER_TENANT", 1, 32),
            ("ZN_FILES_UPLOADS_PER_USER", 1, 8),
            ("ZN_FILES_SPOOL_BYTES", 64 << 20, 16 << 40),
            ("ZN_FILES_SPOOL_TENANT_BYTES", 64 << 20, 4 << 30),
            ("ZN_FILES_TENANT_UPLOADS_PER_MINUTE", 1, 1_000_000),
            ("ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE", 1 << 20, 1 << 40),
            ("ZN_FILES_STORE_TIMEOUT_MS", 1_000, 3_600_000),
            ("ZN_FILES_SNIFF_BYTES", 4096, 64 << 20),
            ("ZN_FILES_NAME_BYTES", 1, 1024),
            ("ZN_FILES_IMAGE_PIXELS", 1, 1_000_000_000),
            ("ZN_FILES_IMAGE_SIDE", 1, 1_000_000),
            ("ZN_FILES_UPLOAD_MIN_RATE", 1024, 1 << 30),
            ("ZN_FILES_UPLOAD_TIMEOUT_MS", 10_000, 86_400_000),
            ("ZN_FILES_UNUSED_GRACE_S", 3_600, 2_592_000),
            ("ZN_FILES_STORE_STEPS", 1, 4096),
            ("ZN_FILES_STORE_STEPS_PER_TENANT", 1, 64),
        ];
        let small = ("ZN_FILES_MAX_BYTES", "1024");
        for (var, min, max) in cases {
            for ok in [min, max] {
                let text = ok.to_string();
                let other = lenient.iter().copied().filter(|(v, _)| *v != var);
                let vars: Vec<(&str, &str)> = [small, (var, text.as_str())]
                    .into_iter()
                    .chain(other)
                    .collect();
                assert!(with(&vars).is_ok(), "{var}={ok}");
            }
            let below = (min - 1).to_string();
            let above = (max + 1).to_string();
            for bad in [below.as_str(), above.as_str(), "x", "-1"] {
                assert!(
                    refused(&[small, (var, bad)]).starts_with(var),
                    "{var}={bad}"
                );
            }
        }
        assert!(refused(&[("ZN_FILES_MAX_BYTES", "1023")]).starts_with("ZN_FILES_MAX_BYTES"));
        assert!(
            with(&[("ZN_FILES_MAX_BYTES", "1024")]).is_ok(),
            "the smallest file size"
        );
        let five_tib = (5_u64 << 40).to_string();
        let past = ((5_u64 << 40) + 1).to_string();
        assert!(
            refused(&[("ZN_FILES_MAX_BYTES", &past)]).contains("from 1024 to 5497558138880"),
            "the largest file size"
        );
        // 5 TiB is in range, then refused for its spool share and its time.
        assert!(
            refused(&[("ZN_FILES_MAX_BYTES", &five_tib)]).starts_with("ZN_FILES_MAX_BYTES: takes")
        );
        // A share above its whole is refused.
        assert!(
            refused(&[
                ("ZN_FILES_UPLOADS", "4"),
                ("ZN_FILES_UPLOADS_PER_TENANT", "5")
            ])
            .starts_with("ZN_FILES_UPLOADS_PER_TENANT")
        );
        assert!(
            refused(&[
                ("ZN_FILES_STORE_STEPS", "4"),
                ("ZN_FILES_STORE_STEPS_PER_TENANT", "5")
            ])
            .starts_with("ZN_FILES_STORE_STEPS_PER_TENANT")
        );
        // A smaller whole lowers the default share with it.
        let few = with(&[("ZN_FILES_STORE_STEPS", "4")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((few.store_steps, few.store_steps_per_tenant), (4, 4));
        assert!(
            refused(&[
                ("ZN_FILES_SPOOL_BYTES", "134217728"),
                ("ZN_FILES_SPOOL_TENANT_BYTES", "134217729"),
                ("ZN_FILES_MAX_BYTES", "1024"),
            ])
            .starts_with("ZN_FILES_SPOOL_TENANT_BYTES")
        );
        // A smaller whole lowers the default share to fit it.
        let small = with(&[("ZN_FILES_UPLOADS", "4"), ("ZN_FILES_MAX_BYTES", "1024")])
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(small.uploads_per_tenant, 4);
        let small = with(&[
            ("ZN_FILES_SPOOL_BYTES", "134217728"),
            ("ZN_FILES_MAX_BYTES", "1024"),
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(small.spool_tenant_bytes, 134_217_728);
    }

    #[test]
    fn a_users_share_follows_their_tenants_and_never_passes_it() {
        // Unset: half the tenant's slots, rounded down, and never none.
        for (tenant, user) in [("1", 1), ("2", 1), ("3", 1), ("8", 4), ("32", 16)] {
            let s =
                with(&[("ZN_FILES_UPLOADS_PER_TENANT", tenant)]).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(s.uploads_per_user, user, "of {tenant}");
        }
        // A smaller whole lowers the tenant's default, and the user's with it.
        let few = with(&[("ZN_FILES_UPLOADS", "4")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((few.uploads_per_tenant, few.uploads_per_user), (4, 2));
        // All of the tenant's is allowed, one more is not.
        let tenant = ("ZN_FILES_UPLOADS_PER_TENANT", "2");
        let all =
            with(&[tenant, ("ZN_FILES_UPLOADS_PER_USER", "2")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(all.uploads_per_user, 2);
        assert!(
            refused(&[tenant, ("ZN_FILES_UPLOADS_PER_USER", "3")])
                .starts_with("ZN_FILES_UPLOADS_PER_USER: expected a whole number from 1 to 2")
        );
        // Settings built by hand are held to it too.
        let above = Settings {
            uploads_per_user: 9,
            ..Settings::default()
        };
        match above.consistent() {
            Err(FilesError::Setting { var, reason }) => {
                assert_eq!(var, "ZN_FILES_UPLOADS_PER_USER");
                assert!(
                    reason.contains("ZN_FILES_UPLOADS_PER_TENANT (8)"),
                    "{reason}"
                );
            }
            other => panic!("expected ZN-F245, got {other:?}"),
        }
    }

    #[test]
    fn the_largest_file_must_arrive_in_time_and_fit_its_spool_share() {
        // 256 MiB at 64 KiB/s is 4,096 s: inside 90 minutes, and exactly at a 4,096 s timeout.
        assert!(with(&[("ZN_FILES_UPLOAD_TIMEOUT_MS", "4096000")]).is_ok());
        assert!(
            refused(&[("ZN_FILES_UPLOAD_TIMEOUT_MS", "4095999")])
                .starts_with("ZN_FILES_MAX_BYTES: takes 4096 s")
        );
        // One byte a second slower: 4,097 s, past that timeout.
        assert!(
            refused(&[
                ("ZN_FILES_UPLOAD_TIMEOUT_MS", "4096000"),
                ("ZN_FILES_UPLOAD_MIN_RATE", "65535"),
            ])
            .starts_with("ZN_FILES_MAX_BYTES: takes 4097 s")
        );
        // At its tenant's share exactly, and one byte past it.
        assert!(
            with(&[
                ("ZN_FILES_SPOOL_TENANT_BYTES", "268435456"),
                ("ZN_FILES_MAX_BYTES", "268435456"),
            ])
            .is_ok()
        );
        assert!(
            refused(&[
                ("ZN_FILES_SPOOL_TENANT_BYTES", "268435456"),
                ("ZN_FILES_MAX_BYTES", "268435457"),
            ])
            .contains("ZN_FILES_SPOOL_TENANT_BYTES")
        );
    }

    #[test]
    fn the_spool_share_is_compared_in_whole_permits() {
        // 64 MiB and a half: 64 whole permits, so a 64 MiB file fits and one byte more does not,
        // although the raw bytes would hold it.
        let share = ((64_u64 << 20) + (1 << 19)).to_string();
        assert!(
            with(&[
                ("ZN_FILES_SPOOL_TENANT_BYTES", &share),
                ("ZN_FILES_MAX_BYTES", "67108864"),
            ])
            .is_ok()
        );
        assert!(
            refused(&[
                ("ZN_FILES_SPOOL_TENANT_BYTES", &share),
                ("ZN_FILES_MAX_BYTES", "67108865"),
            ])
            .starts_with("ZN_FILES_MAX_BYTES: is larger than ZN_FILES_SPOOL_TENANT_BYTES")
        );
    }

    #[test]
    fn the_tenant_bytes_per_minute_carry_one_upload_at_the_minimum_rate() {
        // 64 KiB/s for a minute is 3,932,160 bytes: at it, and one byte below.
        assert!(with(&[("ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE", "3932160")]).is_ok());
        assert!(
            refused(&[("ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE", "3932159")])
                .starts_with("ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE: is below")
        );
    }
}
