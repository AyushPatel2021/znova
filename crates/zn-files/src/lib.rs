//! The filestore (docs/decisions.md 7.8): the store driver and its local disk driver, uploads streamed
//! into a spool with hashing on the fly, blobs content-addressed per tenant, the type from the
//! content, names checked, size and rate limits as settings. Its SQL is zn-sql's
//! ([`zn_sql::files::blobs`], rule 7), its routes zn-server's.
//!
//! An upload, in order (the server's route drives it):
//! 1. [`Files::admit`]: an upload slot of the process, within the tenant's and the user's share
//!    (`503 ZN-F236`), never queued.
//! 2. [`Files::begin`]: the tenant's uploads per minute (`429 ZN-F249`), a spool file and its first
//!    spool step.
//! 3. [`Upload::push`] per body chunk under the server's [`Pace`], then [`Upload::finish`].
//! 4. [`Files::commit`]: wave 1 (1 round trip; a known blob ends here), the store write, wave 2 (1 round
//!    trip).
//! 5. [`Spooled::remove`]: the spool file goes, then the slot and the spool bytes come back. An upload
//!    that ends anywhere else is dropped, which does the same as a task of its own.

#![forbid(unsafe_code)]

mod commit;
pub mod error;
pub mod name;
pub mod pace;
mod rates;
pub mod settings;
pub mod sniff;
mod spool;
pub mod steps;
pub mod store;
pub mod types;
mod upload;

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use zn_fair::{Busy, Fair, FairStats};
use zn_sql::query::TenantId;

use crate::error::{Slots, spool_io, spool_step};
use crate::spool::Held;

pub use commit::{Meta, Stored};
pub use error::FilesError;
pub use pace::Pace;
pub use settings::{Settings, StoreKind};
pub use spool::Spool;
pub use steps::Steps;
pub use store::{BlobId, Store};
pub use upload::{Slot, Spooled, Upload};

/// What uploads did since start (rule 20).
#[derive(Debug, Default)]
pub(crate) struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    bytes: AtomicU64,
    store_puts: AtomicU64,
    store_micros: AtomicU64,
}

impl Counters {
    pub(crate) fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

/// The filestore's numbers for the metrics listener: the upload slots and the spool (fair shares),
/// and the counts since start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesStats {
    /// The upload slots (`ZN_FILES_UPLOADS`, a tenant at most `ZN_FILES_UPLOADS_PER_TENANT`).
    pub uploads: FairStats,
    /// The same slots by user (`ZN_FILES_UPLOADS_PER_USER`): a key is one user of one tenant. Its total
    /// is twice `uploads`', so a full process is refused and counted there.
    pub uploads_user: FairStats,
    /// The spool, in 1 MiB permits (`ZN_FILES_SPOOL_BYTES`, `ZN_FILES_SPOOL_TENANT_BYTES`).
    pub spool: FairStats,
    /// The blocking file steps (`ZN_FILES_STORE_STEPS`, `ZN_FILES_STORE_STEPS_PER_TENANT`).
    pub steps: FairStats,
    /// Uploads whose blob the tenant held already (1 round trip, nothing stored).
    pub hits: u64,
    /// Uploads that stored a new blob (2 round trips and the store write).
    pub misses: u64,
    /// Body bytes received into the spool.
    pub bytes: u64,
    /// Store writes and their time in microseconds.
    pub store_puts: u64,
    pub store_micros: u64,
}

/// The configured filestore of one process.
#[derive(Debug)]
pub struct Files {
    pub(crate) settings: Settings,
    pub(crate) store: Store,
    pub(crate) spool: Spool,
    slots: Fair<TenantId>,
    /// Each user's share of their tenant's upload slots; its total is no bound on the uploads.
    user_slots: Fair<(TenantId, i64)>,
    spool_share: Fair<TenantId>,
    /// The blocking file steps, shared with the store.
    pub(crate) steps: Steps,
    pub(crate) rates: rates::Rates,
    pub(crate) counters: Counters,
}

impl Files {
    /// The filestore `settings` describe, its spool directory and store opened; `None` when no
    /// store is configured (every files route answers `503 ZN-F230`).
    ///
    /// # Errors
    /// `ZN-F245` when a directory cannot be made, or the store and the spool are on two filesystems.
    pub fn open(settings: Settings) -> Result<Option<Self>, FilesError> {
        let Some(kind) = settings.store.clone() else {
            return Ok(None);
        };
        settings.consistent()?;
        let setting = |var: &'static str, e: zn_fair::FairError| FilesError::Setting {
            var,
            reason: e.to_string(),
        };
        let steps = Fair::new(settings.store_steps, settings.store_steps_per_tenant)
            .map_err(|e| setting("ZN_FILES_STORE_STEPS_PER_TENANT", e))?;
        let steps = Steps::new(steps, Steps::wait_for(settings.store_timeout));
        let slots = Fair::new(settings.uploads, settings.uploads_per_tenant)
            .map_err(|e| setting("ZN_FILES_UPLOADS_PER_TENANT", e))?;
        // Twice the slots, so that only `slots` ever says the process is full: a user's share is taken
        // first, and with the same total a full process would be refused and counted here instead.
        let user_slots = Fair::new(
            settings.uploads.saturating_mul(2),
            settings.uploads_per_user,
        )
        .map_err(|e| setting("ZN_FILES_UPLOADS_PER_USER", e))?;
        let (total, per_tenant) = settings.spool_permits();
        let spool_share =
            Fair::new(total, per_tenant).map_err(|e| setting("ZN_FILES_SPOOL_TENANT_BYTES", e))?;
        // After every share, so a refused one leaves no directory behind.
        let spool = Spool::open(&settings.spool_dir)?;
        let store = match kind {
            StoreKind::Local { dir } => {
                match store::Local::open(&dir, spool.dir(), steps.clone()) {
                    Ok(local) => Store::Local(local),
                    Err(e) => {
                        spool.close();
                        return Err(e);
                    }
                }
            }
        };
        let rates = rates::Rates::new(
            settings.tenant_uploads_per_minute,
            settings.tenant_upload_bytes_per_minute,
        );
        Ok(Some(Self {
            settings,
            store,
            spool,
            slots,
            user_slots,
            spool_share,
            steps,
            rates,
            counters: Counters::default(),
        }))
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The store, for the download path and the tests.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// An upload slot for `user` of `tenant`, now or never. The user's share is asked first, so a user
    /// at it never takes a slot of their tenant, not even for a moment.
    ///
    /// # Errors
    /// `ZN-F236`, saying whether the process, the tenant's share or the user's is full.
    pub fn admit(&self, tenant: TenantId, user: i64) -> Result<Slot, FilesError> {
        let refused = |busy: Busy, share: Slots| {
            FilesError::Busy(match busy {
                Busy::Total => Slots::Process,
                Busy::Key => share,
            })
        };
        let own = self
            .user_slots
            .try_acquire(&(tenant, user), 1)
            .map_err(|busy| refused(busy, Slots::User))?;
        let share = self
            .slots
            .try_acquire(&tenant, 1)
            .map_err(|busy| refused(busy, Slots::Tenant))?;
        Ok(Slot {
            tenant,
            _share: share,
            _user: own,
        })
    }

    /// Starts the upload in `slot`, of at most `limit` bytes, at `now`.
    ///
    /// # Errors
    /// `ZN-F249` past the tenant's uploads per minute, `ZN-F237` when the spool has no step free,
    /// `ZN-F250` when no file step is, or a spool failure.
    pub async fn begin(
        &self,
        slot: Slot,
        limit: u64,
        now: Instant,
    ) -> Result<Upload<'_>, FilesError> {
        self.begin_with(slot, limit, now, spool::create).await
    }

    /// [`Files::begin`], the spool file made by `create` (a test stalls it there).
    ///
    /// The slot and the spool bytes move into the blocking step: a caller cut meanwhile leaves them
    /// with the thread, and they come back once the file it makes is gone again. Until the step has its
    /// permit there is no file, so a refusal gives them back at once.
    async fn begin_with(
        &self,
        slot: Slot,
        limit: u64,
        now: Instant,
        create: impl FnOnce(&Path) -> io::Result<File> + Send + 'static,
    ) -> Result<Upload<'_>, FilesError> {
        self.rates.request(slot.tenant, now)?;
        let bytes = self
            .spool_share
            .try_acquire(&slot.tenant, 1)
            .map_err(|_| FilesError::SpoolFull)?;
        let path = self.spool.new_path()?;
        let permit = self.steps.permit(slot.tenant).await?;
        let steps = self.steps.clone();
        let held = permit
            .run(move || {
                let file = create(&path).map_err(|e| spool_io(&e))?;
                Ok(Held::new(file, path, bytes, slot, steps))
            })
            .await
            .map_err(spool_step)?;
        Ok(Upload {
            files: self,
            held,
            limit,
            hasher: aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256),
            len: 0,
        })
    }

    /// The upload slots, the spool and the counts since start.
    #[must_use]
    pub fn stats(&self) -> FilesStats {
        let c = &self.counters;
        FilesStats {
            uploads: self.slots.stats(),
            uploads_user: self.user_slots.stats(),
            spool: self.spool_share.stats(),
            steps: self.steps.stats(),
            hits: c.hits.load(Ordering::Relaxed),
            misses: c.misses.load(Ordering::Relaxed),
            bytes: c.bytes.load(Ordering::Relaxed),
            store_puts: c.store_puts.load(Ordering::Relaxed),
            store_micros: c.store_micros.load(Ordering::Relaxed),
        }
    }

    /// This instance's spool directory.
    #[must_use]
    pub fn spool_dir(&self) -> &std::path::Path {
        self.spool.dir()
    }

    /// Removes this instance's spool directory (at stop, once serving has ended). The one touch of the
    /// spool that is no file step: it blocks the thread that calls it.
    pub fn close(&self) {
        self.spool.close();
    }
}

#[cfg(test)]
mod tests;
