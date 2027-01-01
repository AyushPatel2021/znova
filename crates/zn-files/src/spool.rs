//! The upload spool (docs/decisions.md 7.8 "The upload path", step 2): a directory of this instance's
//! own under `ZN_FILES_SPOOL_DIR`, named by a random instance id made at start (`0700`), holding one
//! `0600` file with a random name per upload in flight. A spool file is removed on every exit path
//! ([`Held`], a drop guard that unlinks on the blocking pool); the directory is removed at stop
//! ([`Spool::close`]). Nothing here reads another instance's directory, so a spool on a shared mount
//! is safe; `zn maintain` clears the directories of dead instances (a later step).

use std::fmt::Write as _;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use zn_fair::Share;
use zn_sql::query::TenantId;

use crate::error::{FilesError, spool_io, spool_step};
use crate::steps::{Steps, Turns};
use crate::upload::Slot;

/// `count` random bytes as lowercase hex.
pub(crate) fn random_hex(count: usize) -> Result<String, FilesError> {
    let mut bytes = vec![0_u8; count];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| FilesError::Spool(io::ErrorKind::Other))?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(count * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        }))
}

/// Creates `path` and its missing parents, each `0700`.
pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// The filesystem `path` lives on.
pub(crate) fn device(path: &Path) -> io::Result<u64> {
    std::fs::metadata(path).map(|m| m.dev())
}

/// This instance's spool directory.
#[derive(Debug)]
pub struct Spool {
    dir: PathBuf,
}

impl Spool {
    /// Makes this instance's directory under `parent` (created when missing, `0700`).
    ///
    /// # Errors
    /// `ZN-F245` when the directory cannot be made.
    pub fn open(parent: &Path) -> Result<Self, FilesError> {
        let dir = parent.join(random_hex(16)?);
        private_dir(&dir).map_err(|e| FilesError::Setting {
            var: "ZN_FILES_SPOOL_DIR",
            reason: format!("cannot hold this instance's spool: {}", e.kind()),
        })?;
        Ok(Self { dir })
    }

    /// The directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path of a new spool file: a random name in this directory.
    pub(crate) fn new_path(&self) -> Result<PathBuf, FilesError> {
        Ok(self.dir.join(random_hex(16)?))
    }

    /// Removes the directory and whatever is left in it (at stop, once no upload is in flight). It blocks
    /// the thread that calls it: no request is served any more, so there is none to hold up.
    pub fn close(&self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e.kind(), "the upload spool directory could not be removed");
        }
    }
}

/// Makes the empty spool file `path`, `0600`; an existing one is refused.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// How long the end of a stored upload waits for its spool file to go ([`Held::remove`]). Its slot comes
/// back with the file, so waiting lets a client that sends one file after another find its slot free. On
/// a working disk an unlink takes far less; on a stalled one the answer of a file already stored must not
/// hang, so past this the removal goes on by itself. One second, the time a refused upload is told to
/// wait before it tries again (`Retry-After` of `ZN-F236`).
pub(crate) const REMOVE_WAIT: Duration = Duration::from_secs(1);

/// The pause before a removal that got no file step asks again. Each try already waits half the store
/// timeout for its permit; this keeps a removal from spinning should that wait ever be zero.
const ASK_AGAIN: Duration = Duration::from_millis(100);

/// What one upload holds until its spool file is gone: the file, its path, the reserved spool bytes and
/// the upload slot, as one value. Whoever ends the upload, the file is unlinked and closed on the
/// blocking pool under a file step's permit, and only then do the slot and the bytes come back: a disk
/// that stalls holds up this upload's slot, never an async thread, and removals waiting for a permit are
/// at most as many as there are slots.
///
/// A step that outlives its caller (a request cut in the middle of a write) still has the file open, so
/// the removal waits for that step's turn to end before it asks for a permit: nothing comes back while
/// any step is on the file.
pub(crate) struct Held {
    tenant: TenantId,
    steps: Steps,
    /// The steps on the file, one at a time, the removal last.
    turns: Turns,
    /// `None` once the removal took them.
    parts: Option<Parts>,
}

struct Parts {
    /// Shared with the blocking step that is writing or reading it.
    file: Arc<File>,
    path: PathBuf,
    bytes: Share<TenantId>,
    slot: Slot,
}

impl Parts {
    /// Unlinks the file, closes it (the last close frees its blocks) and gives the rest back.
    fn remove(self) {
        if let Err(e) = std::fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e.kind(), "a spool file could not be removed");
        }
        drop(self.file);
        drop(self.bytes);
        drop(self.slot);
    }

    /// [`Parts::remove`] as a blocking file step, once the step before it has ended, asked for until a
    /// permit comes free.
    async fn remove_in_step(self, steps: Steps, turns: Turns) {
        let _turn = turns.take().await;
        let permit = loop {
            match steps.permit(self.slot.tenant).await {
                Ok(permit) => break permit,
                Err(_) => tokio::time::sleep(ASK_AGAIN).await,
            }
        };
        let removed = permit
            .run(move || {
                self.remove();
                Ok(())
            })
            .await;
        if let Err(e) = removed {
            tracing::warn!(error = %e, "the removal of a spool file stopped");
        }
    }
}

/// The step a used-up [`Held`] refuses: nothing calls one after the removal.
fn gone() -> FilesError {
    FilesError::Spool(io::ErrorKind::NotFound)
}

impl Held {
    /// The spool file `file` at `path`, with the `slot` and the `bytes` reserved for it.
    pub(crate) fn new(
        file: File,
        path: PathBuf,
        bytes: Share<TenantId>,
        slot: Slot,
        steps: Steps,
    ) -> Self {
        Self {
            tenant: slot.tenant,
            steps,
            turns: Turns::default(),
            parts: Some(Parts {
                file: Arc::new(file),
                path,
                bytes,
                slot,
            }),
        }
    }

    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub(crate) fn path(&self) -> &Path {
        self.parts
            .as_ref()
            .map_or_else(|| Path::new(""), |p| p.path.as_path())
    }

    /// The turns at the file, for the store's write of it, which is a step of the driver's.
    pub(crate) fn turns(&self) -> &Turns {
        &self.turns
    }

    /// Reserves spool bytes up to `permits` in all, now or never.
    ///
    /// # Errors
    /// `ZN-F237` when the spool or the tenant's share of it is full.
    pub(crate) async fn reserve(&mut self, permits: u32) -> Result<(), FilesError> {
        let bytes = &mut self.parts.as_mut().ok_or_else(gone)?.bytes;
        let more = permits.saturating_sub(bytes.permits());
        bytes
            .grow(more, Duration::ZERO)
            .await
            .map_err(|_| FilesError::SpoolFull)
    }

    /// Runs `f` on the file as one blocking step of the tenant, after the step before it. A caller that
    /// lets go meanwhile leaves the file to the thread until `f` returns.
    ///
    /// # Errors
    /// `ZN-F250` when no file step is free, or the spool's own failure.
    pub(crate) async fn step<T: Send + 'static>(
        &self,
        f: impl FnOnce(&File) -> io::Result<T> + Send + 'static,
    ) -> Result<T, FilesError> {
        let file = self.parts.as_ref().ok_or_else(gone)?.file.clone();
        let turn = self.turns.take().await;
        self.steps
            .run(self.tenant, move || {
                let done = f(&file).map_err(|e| spool_io(&e));
                // Before the turn ends, so the last close is the removal's.
                drop(file);
                drop(turn);
                done
            })
            .await
            .map_err(spool_step)
    }

    /// Removes the file and gives the slot and the bytes back, waiting for it at most `wait`; past that,
    /// or when the caller is cut, the removal goes on by itself.
    pub(crate) async fn remove(mut self, wait: Duration) {
        if let Some(removal) = self.start() {
            let _ = tokio::time::timeout(wait, removal).await;
        }
    }

    /// Starts the removal as a task of its own, once; without a runtime (a stop, a synchronous test) it
    /// is done here. A task that a stopping runtime drops leaves the file to [`Spool::close`].
    fn start(&mut self) -> Option<JoinHandle<()>> {
        let parts = self.parts.take()?;
        if let Ok(runtime) = Handle::try_current() {
            Some(runtime.spawn(parts.remove_in_step(self.steps.clone(), self.turns.clone())))
        } else {
            parts.remove();
            None
        }
    }
}

impl Drop for Held {
    /// Every end but a stored upload's: a refusal, a client that left, a request cut by its timeout.
    fn drop(&mut self) {
        drop(self.start());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use zn_fair::Fair;

    use super::*;

    const TENANT: TenantId = TenantId(1);

    /// One of one permit for `key`.
    fn only<K: Eq + std::hash::Hash + Clone>(key: &K) -> Share<K> {
        let fair = Fair::new(1, 1).unwrap_or_else(|e| panic!("{e}"));
        fair.try_acquire(key, 1).unwrap_or_else(|e| panic!("{e}"))
    }

    /// An upload's holdings over a new spool file of `spool`.
    fn held(spool: &Spool) -> Held {
        let path = spool.new_path().unwrap_or_else(|e| panic!("{e}"));
        let file = create(&path).unwrap_or_else(|e| panic!("{e}"));
        let slot = Slot {
            tenant: TENANT,
            _share: only(&TENANT),
            _user: only(&(TENANT, 1)),
        };
        let steps = Fair::new(1, 1).unwrap_or_else(|e| panic!("{e}"));
        let steps = Steps::new(steps, Duration::ZERO);
        Held::new(file, path, only(&TENANT), slot, steps)
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zn-files-spool-{name}-{}", std::process::id()))
    }

    #[test]
    fn each_instance_gets_its_own_private_directory_and_files() {
        let parent = temp("own");
        let a = Spool::open(&parent).unwrap_or_else(|e| panic!("{e}"));
        let b = Spool::open(&parent).unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(a.dir(), b.dir());
        let mode = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777);
        assert_eq!(mode(a.dir()), 0o700);
        // Without a runtime (this test has none) the drop guard removes the file in place.
        let upload = held(&a);
        let path = upload.path().to_owned();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(path.parent(), Some(a.dir()));
        assert_eq!(
            create(&path).err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists),
            "a name in use is never taken over"
        );
        drop(upload);
        assert!(!path.exists(), "the drop guard removes the spool file");
        // Dropping a guard whose file is gone already is quiet.
        let upload = held(&a);
        std::fs::remove_file(upload.path()).unwrap_or_else(|e| panic!("{e}"));
        drop(upload);
        a.close();
        assert!(!a.dir().exists());
        a.close();
        b.close();
        std::fs::remove_dir_all(&parent).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn nothing_runs_on_an_upload_whose_removal_started() {
        let parent = temp("used");
        let spool = Spool::open(&parent).unwrap_or_else(|e| panic!("{e}"));
        let mut upload = held(&spool);
        assert!(upload.start().is_none(), "removed in place, no task");
        assert_eq!(upload.path(), Path::new(""));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        rt.block_on(async {
            let gone = |r: Result<(), FilesError>| {
                matches!(r, Err(FilesError::Spool(io::ErrorKind::NotFound)))
            };
            assert!(gone(upload.reserve(1).await));
            assert!(gone(upload.step(|_| Ok(())).await));
            // Nothing is left to remove or to wait for.
            upload.remove(Duration::ZERO).await;
        });
        assert_eq!(std::fs::read_dir(spool.dir()).map_or(0, Iterator::count), 0);
        spool.close();
        std::fs::remove_dir_all(&parent).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn an_unusable_parent_is_refused_at_start() {
        let file = temp("file");
        std::fs::write(&file, b"x").unwrap_or_else(|e| panic!("{e}"));
        let refused = Spool::open(&file);
        assert!(
            matches!(
                &refused,
                Err(FilesError::Setting {
                    var: "ZN_FILES_SPOOL_DIR",
                    ..
                })
            ),
            "{refused:?}"
        );
        std::fs::remove_file(&file).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(random_hex(4).map(|h| h.len()).ok(), Some(8));
        assert!(device(&std::env::temp_dir()).is_ok());
    }
}
