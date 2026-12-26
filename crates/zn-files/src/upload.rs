//! One upload in flight (docs/decisions.md 7.8 "The upload path", step 2): the body streams into a
//! spool file, each chunk counted (past the limit `413 ZN-F231`), counted against the tenant's
//! bytes per minute (`429 ZN-F249`), hashed (SHA-256 of the whole) and written; spool bytes are
//! reserved in 1 MiB steps against `ZN_FILES_SPOOL_BYTES` and the tenant's share (`503 ZN-F237`).
//! Memory is the chunk in hand and one hash state, whatever the size. Once the body is in,
//! [`Upload::finish`] reads the type and an image's size from the spool file (at most
//! `ZN_FILES_SNIFF_BYTES`). Each spool write and the sniff are blocking file steps of the tenant
//! ([`crate::Steps`]), so a stalled disk ties up permits, never the whole blocking pool.

use std::io::Write as _;
use std::sync::Arc;
use std::time::Instant;

use zn_fair::Share;
use zn_sql::query::TenantId;

use crate::error::{FilesError, spool_io};
use crate::settings::SPOOL_STEP;
use crate::sniff::{self, Sniffed};
use crate::spool::Removal;
use crate::{Counters, Files};

/// An upload slot, taken before the body is read (`503 ZN-F236` when none is free).
#[derive(Debug)]
pub struct Slot {
    pub(crate) tenant: TenantId,
    pub(crate) _share: Share<TenantId>,
}

impl Slot {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }
}

/// The body arriving into its spool file.
pub struct Upload<'a> {
    pub(crate) files: &'a Files,
    pub(crate) slot: Slot,
    pub(crate) limit: u64,
    pub(crate) spool: Share<TenantId>,
    pub(crate) file: Arc<std::fs::File>,
    pub(crate) removal: Removal,
    pub(crate) hasher: aws_lc_rs::digest::Context,
    pub(crate) len: u64,
}

impl std::fmt::Debug for Upload<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload")
            .field("tenant", &self.slot.tenant)
            .field("limit", &self.limit)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Spool permits that hold `len` bytes.
pub(crate) fn permits_for(len: u64) -> u32 {
    u32::try_from(len.div_ceil(SPOOL_STEP))
        .unwrap_or(u32::MAX)
        .max(1)
}

impl Upload<'_> {
    /// `chunk` arrived at `now`: counted, hashed and written.
    ///
    /// # Errors
    /// `ZN-F231` past the limit (nothing of the chunk is written), `ZN-F249` past the tenant's bytes
    /// per minute, `ZN-F237` when the spool or the tenant's share of it is full, `ZN-F250` when no
    /// file step is free, or a spool write failure.
    pub async fn push(&mut self, chunk: &[u8], now: Instant) -> Result<(), FilesError> {
        let n = chunk.len() as u64;
        let len = self.len.saturating_add(n);
        if len > self.limit {
            return Err(FilesError::TooLarge { limit: self.limit });
        }
        self.files.rates.bytes(self.slot.tenant, n, now)?;
        let need = permits_for(len);
        if need > self.spool.permits() {
            self.spool
                .grow(need - self.spool.permits(), std::time::Duration::ZERO)
                .await
                .map_err(|_| FilesError::SpoolFull)?;
        }
        let (file, owned) = (self.file.clone(), chunk.to_vec());
        self.files
            .steps
            .run(self.slot.tenant, move || {
                (&*file).write_all(&owned).map_err(|e| spool_io(&e))
            })
            .await
            .map_err(spool_step)?;
        self.hasher.update(chunk);
        self.len = len;
        Counters::add(&self.files.counters.bytes, n);
        Ok(())
    }

    /// Bytes received so far.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The body is in (every write was awaited, so the spool file holds it): its hash finished, its
    /// head sniffed.
    ///
    /// # Errors
    /// `ZN-F250` when no file step is free, or a spool read failure.
    pub async fn finish(self) -> Result<Spooled, FilesError> {
        let (file, cap) = (self.file.clone(), self.files.settings.sniff_bytes);
        let sniffed = self
            .files
            .steps
            .run(self.slot.tenant, move || {
                sniff::sniff(&*file, cap).map_err(|e| spool_io(&e))
            })
            .await
            .map_err(spool_step)?;
        let digest = self.hasher.finish();
        let mut sha256 = [0_u8; 32];
        sha256.copy_from_slice(digest.as_ref());
        Ok(Spooled {
            slot: self.slot,
            _spool: self.spool,
            removal: self.removal,
            len: self.len,
            sha256,
            sniffed,
        })
    }
}

/// A body fully in its spool file, until the upload is committed; dropping it removes the file and
/// gives back its slot and spool bytes.
pub struct Spooled {
    pub(crate) slot: Slot,
    pub(crate) _spool: Share<TenantId>,
    pub(crate) removal: Removal,
    pub len: u64,
    pub sha256: [u8; 32],
    pub sniffed: Sniffed,
}

impl std::fmt::Debug for Spooled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spooled")
            .field("tenant", &self.slot.tenant)
            .field("len", &self.len)
            .field("sniffed", &self.sniffed)
            .finish_non_exhaustive()
    }
}

impl Spooled {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.slot.tenant
    }
}

/// A spool step that panicked is the spool failing (an internal error), not the store.
fn spool_step(e: FilesError) -> FilesError {
    match e {
        FilesError::Store(_) => FilesError::Spool(std::io::ErrorKind::Other),
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spool_permits_round_up_to_whole_steps() {
        assert_eq!(permits_for(0), 1);
        assert_eq!(permits_for(1), 1);
        assert_eq!(permits_for(SPOOL_STEP), 1);
        assert_eq!(permits_for(SPOOL_STEP + 1), 2);
        assert_eq!(permits_for(u64::MAX), u32::MAX);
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
}
