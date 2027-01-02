//! One upload in flight (docs/decisions.md 7.8 "The upload path", step 2): the body streams into a
//! spool file, each chunk counted (past the limit `413 ZN-F231`), counted against the tenant's
//! bytes per minute (`429 ZN-F249`), hashed (SHA-256 of the whole) and written; spool bytes are
//! reserved in 1 MiB steps against `ZN_FILES_SPOOL_BYTES` and the tenant's share (`503 ZN-F237`).
//! Memory is the chunk in hand and one hash state, whatever the size. Once the body is in,
//! [`Upload::finish`] reads the type and an image's size from the spool file (at most
//! `ZN_FILES_SNIFF_BYTES`). Every touch of the spool file (made, written, sniffed, removed) is a
//! blocking file step of the tenant ([`crate::Steps`]), so a stalled disk ties up permits, never an
//! async thread and never the whole blocking pool.

use std::io::Write as _;
use std::time::Instant;

use zn_fair::Share;
use zn_sql::query::TenantId;

use crate::error::FilesError;
use crate::settings::SPOOL_STEP;
use crate::sniff::{self, Sniffed};
use crate::spool::{Held, REMOVE_WAIT};
use crate::{Counters, Files};

/// An upload slot, taken before the body is read (`503 ZN-F236` when none is free): one of the
/// process's and its tenant's, and one of its user's.
#[derive(Debug)]
pub struct Slot {
    pub(crate) tenant: TenantId,
    pub(crate) _share: Share<TenantId>,
    pub(crate) _user: Share<(TenantId, i64)>,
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
    pub(crate) held: Held,
    pub(crate) limit: u64,
    pub(crate) hasher: aws_lc_rs::digest::Context,
    pub(crate) len: u64,
}

impl std::fmt::Debug for Upload<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload")
            .field("tenant", &self.held.tenant())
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
        self.files.rates.bytes(self.held.tenant(), n, now)?;
        self.held.reserve(permits_for(len)).await?;
        let owned = chunk.to_vec();
        self.held
            .step(move |mut file| file.write_all(&owned))
            .await?;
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
        let cap = self.files.settings.sniff_bytes;
        let sniffed = self.held.step(move |file| sniff::sniff(file, cap)).await?;
        let digest = self.hasher.finish();
        let mut sha256 = [0_u8; 32];
        sha256.copy_from_slice(digest.as_ref());
        Ok(Spooled {
            held: self.held,
            len: self.len,
            sha256,
            sniffed,
        })
    }
}

/// A body fully in its spool file, until the upload is committed: then [`Spooled::remove`]. Dropping it
/// instead (a refusal, a request cut) removes the file too, and gives back its slot and spool bytes, as
/// a task of its own.
pub struct Spooled {
    pub(crate) held: Held,
    pub len: u64,
    pub sha256: [u8; 32],
    pub sniffed: Sniffed,
}

impl std::fmt::Debug for Spooled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spooled")
            .field("tenant", &self.held.tenant())
            .field("len", &self.len)
            .field("sniffed", &self.sniffed)
            .finish_non_exhaustive()
    }
}

impl Spooled {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.held.tenant()
    }

    /// The upload is stored: removes its spool file and gives back its slot and spool bytes, so they are
    /// free when the client sends its next file. Waits a second for it at most and never fails: the
    /// file is stored whatever becomes of the spool's copy, and a slow removal goes on by itself.
    pub async fn remove(self) {
        self.held.remove(REMOVE_WAIT).await;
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
}
