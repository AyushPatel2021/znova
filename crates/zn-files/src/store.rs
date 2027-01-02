//! The store driver (docs/decisions.md 7.8 "The crate and the driver"): a trait this crate owns with no
//! third-party type in it, and the local disk driver. A [`Key`] is built only here, from a
//! [`TenantId`] and a [`BlobId`] (`t/<tenant id>/<blob id>`), so a key never comes from a file name or
//! a request, and traversal cannot be expressed. Every driver call runs under
//! `ZN_FILES_STORE_TIMEOUT_MS` (`ZN-F244` past it).

use std::future::Future;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zn_sql::query::TenantId;

use crate::error::FilesError;
use crate::spool::{device, private_dir};
use crate::steps::{Steps, Turns};

/// A blob's id (`zn_blob.id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobId(pub i64);

/// Where a blob's bytes live in the store: built only inside this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    tenant: TenantId,
    blob: BlobId,
}

impl Key {
    pub(crate) const fn new(tenant: TenantId, blob: BlobId) -> Self {
        Self { tenant, blob }
    }

    #[must_use]
    pub const fn tenant(&self) -> TenantId {
        self.tenant
    }

    #[must_use]
    pub const fn blob(&self) -> BlobId {
        self.blob
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "t/{}/{}", self.tenant.0, self.blob.0)
    }
}

/// A finished spool file: its path, its length and its SHA-256, so every driver writes a known
/// length and hash and can retry from the file.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub path: &'a Path,
    pub len: u64,
    pub sha256: &'a [u8; 32],
    /// The turns at the file: a driver holds one until nothing of its write reads the file any more, also
    /// past the caller's timeout, so the file is never removed under a write.
    pub turns: &'a Turns,
}

/// What the store holds under a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub len: u64,
}

/// One page of a tenant's keys, by blob id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub blobs: Vec<BlobId>,
    /// More keys follow the last one: ask again with it as `after`.
    pub more: bool,
}

/// The chunk a read hands out at most.
pub const CHUNK: usize = 64 * 1024;

/// Bytes read from the store, a chunk at a time, each read a file step of the key's tenant.
#[derive(Debug)]
pub struct ByteStream {
    file: std::fs::File,
    left: u64,
    key: Key,
    steps: Steps,
}

impl ByteStream {
    /// The next chunk (at most [`CHUNK`] bytes), `None` at the end.
    ///
    /// # Errors
    /// `ZN-F248` when the object ends before its range does, `ZN-F250` when no file step is free,
    /// `ZN-F244` for another failure.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, FilesError> {
        if self.left == 0 {
            return Ok(None);
        }
        let want = usize::try_from(self.left).unwrap_or(CHUNK).min(CHUNK);
        let mut file = self.file.try_clone().map_err(|e| store_io(&e))?;
        let read = self
            .steps
            .run(self.key.tenant, move || {
                let mut buf = vec![0; want];
                let mut done = 0;
                while done < want {
                    match file.read(&mut buf[done..]) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(store_io(&e)),
                    }
                }
                buf.truncate(done);
                Ok(buf)
            })
            .await?;
        if read.is_empty() {
            return Err(mismatch(self.key));
        }
        self.left -= read.len() as u64;
        Ok(Some(read))
    }
}

/// The calls every store answers (docs/decisions.md 7.8).
pub trait Driver {
    /// Stores the finished spool file under `key`; the same bytes stored twice are harmless.
    fn put(
        &self,
        key: Key,
        source: Source<'_>,
    ) -> impl Future<Output = Result<(), FilesError>> + Send;
    /// Reads `range` (`start..end`, the whole object when `None`).
    fn get(
        &self,
        key: Key,
        range: Option<std::ops::Range<u64>>,
    ) -> impl Future<Output = Result<ByteStream, FilesError>> + Send;
    /// What the store holds under `key`, `None` when nothing.
    fn head(&self, key: Key) -> impl Future<Output = Result<Option<Meta>, FilesError>> + Send;
    /// Deletes `keys`, all of one tenant (else [`FilesError::MixedTenants`], nothing deleted); a key
    /// already gone counts as deleted.
    fn delete(&self, keys: &[Key]) -> impl Future<Output = Result<(), FilesError>> + Send;
    /// Up to `limit` of `tenant`'s keys after `after`, by blob id (for `zn files reconcile`).
    fn list(
        &self,
        tenant: TenantId,
        after: BlobId,
        limit: usize,
    ) -> impl Future<Output = Result<Listed, FilesError>> + Send;
}

/// `ZN-F248` for the object at `key`, logged with its key where it is found.
fn mismatch(key: Key) -> FilesError {
    tracing::error!(code = crate::error::code::MISMATCH, key = %key, "a stored object is unlike its metadata");
    FilesError::Mismatch {
        key: key.to_string(),
    }
}

fn store_io(e: &io::Error) -> FilesError {
    FilesError::Store(e.kind().to_string())
}

/// `fsync` of a directory, so an entry made or renamed in it survives a crash.
fn sync_dir(path: &Path) -> io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

/// The local disk driver (`ZN_FILES_STORE=local`): objects under `ZN_FILES_DIR`, directories `0700`,
/// files `0600` (the spool file's own mode). Every call is a blocking file step of its key's tenant
/// ([`Steps::run`]): a blocking task cannot be cancelled, so past `ZN_FILES_STORE_TIMEOUT_MS` the
/// caller answers `ZN-F244` and lets go, while the thread finishes the step (an `fsync` on a stalled
/// disk) on its own, still holding its permit; such steps pile up to `ZN_FILES_STORE_STEPS`, never
/// to the blocking pool's size.
#[derive(Debug, Clone)]
pub struct Local {
    dir: PathBuf,
    steps: Steps,
}

impl Local {
    /// The driver over `dir` (created when missing), which must be on the same filesystem as
    /// `spool`, since a stored object is the spool file linked into place; its calls run under
    /// `steps`.
    ///
    /// # Errors
    /// `ZN-F245` when `dir` cannot be made or lies on another filesystem than `spool`.
    pub fn open(dir: &Path, spool: &Path, steps: Steps) -> Result<Self, FilesError> {
        let setting = |reason: String| FilesError::Setting {
            var: "ZN_FILES_DIR",
            reason,
        };
        private_dir(&dir.join("t"))
            .map_err(|e| setting(format!("cannot be made: {}", e.kind())))?;
        // A directory that already existed keeps its mode: made private here, or refused.
        for path in [dir.to_owned(), dir.join("t")] {
            tighten(&path).map_err(setting)?;
        }
        let (store, spooled) = (
            device(dir).map_err(|e| setting(format!("cannot be read: {}", e.kind())))?,
            device(spool)
                .map_err(|e| setting(format!("the spool cannot be read: {}", e.kind())))?,
        );
        if store != spooled {
            return Err(setting(
                "is on another filesystem than ZN_FILES_SPOOL_DIR; a stored file is the spool file \
                 linked into place, so both must share one"
                    .to_owned(),
            ));
        }
        Ok(Self {
            dir: dir.to_owned(),
            steps,
        })
    }

    fn tenant_dir(&self, tenant: TenantId) -> PathBuf {
        self.dir.join("t").join(tenant.0.to_string())
    }

    fn path(&self, key: Key) -> PathBuf {
        self.tenant_dir(key.tenant).join(key.blob.0.to_string())
    }
}

/// The local `put`: `fsync` of the spool file, a hard link under the key (never a partial object,
/// no copy; the spool file stays for a retry and its guard removes it), then `fsync` of the
/// directory. A key already present holds the same bytes (a blob id names one content), checked by
/// its length.
fn put_local(
    key: Key,
    tenant_dir: &Path,
    target: &Path,
    source: &Path,
    len: u64,
) -> Result<(), FilesError> {
    std::fs::File::open(source)
        .and_then(|f| f.sync_all())
        .map_err(|e| store_io(&e))?;
    let made = !tenant_dir.exists();
    private_dir(tenant_dir).map_err(|e| store_io(&e))?;
    if made && let Some(parent) = tenant_dir.parent() {
        sync_dir(parent).map_err(|e| store_io(&e))?;
    }
    match std::fs::hard_link(source, target) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let held = std::fs::metadata(target).map_err(|e| store_io(&e))?.len();
            if held != len {
                return Err(mismatch(key));
            }
        }
        Err(e) => return Err(store_io(&e)),
    }
    sync_dir(tenant_dir).map_err(|e| store_io(&e))
}

impl Driver for Local {
    async fn put(&self, key: Key, source: Source<'_>) -> Result<(), FilesError> {
        let (tenant_dir, target) = (self.tenant_dir(key.tenant), self.path(key));
        let (path, len) = (source.path.to_owned(), source.len);
        let turn = source.turns.take().await;
        self.steps
            .run(key.tenant, move || {
                let done = put_local(key, &tenant_dir, &target, &path, len);
                drop(turn);
                done
            })
            .await
    }

    async fn get(
        &self,
        key: Key,
        range: Option<std::ops::Range<u64>>,
    ) -> Result<ByteStream, FilesError> {
        let (path, steps) = (self.path(key), self.steps.clone());
        self.steps
            .run(key.tenant, move || {
                let mut file = std::fs::File::open(&path).map_err(|e| store_io(&e))?;
                let len = file.metadata().map_err(|e| store_io(&e))?.len();
                let range = range.unwrap_or(0..len);
                if range.start > range.end || range.end > len {
                    return Err(mismatch(key));
                }
                file.seek(SeekFrom::Start(range.start))
                    .map_err(|e| store_io(&e))?;
                Ok(ByteStream {
                    file,
                    left: range.end - range.start,
                    key,
                    steps,
                })
            })
            .await
    }

    async fn head(&self, key: Key) -> Result<Option<Meta>, FilesError> {
        let path = self.path(key);
        self.steps
            .run(key.tenant, move || match std::fs::metadata(&path) {
                Ok(m) => Ok(Some(Meta { len: m.len() })),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(store_io(&e)),
            })
            .await
    }

    async fn delete(&self, keys: &[Key]) -> Result<(), FilesError> {
        // One step under the keys' tenant: a batch of several tenants' keys would charge them all
        // to one tenant's share, so it is refused before any step.
        let Some(first) = keys.first() else {
            return Ok(());
        };
        if keys.iter().any(|k| k.tenant != first.tenant) {
            return Err(FilesError::MixedTenants);
        }
        let paths: Vec<PathBuf> = keys.iter().map(|k| self.path(*k)).collect();
        self.steps
            .run(first.tenant, move || {
                for path in paths {
                    match std::fs::remove_file(&path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(store_io(&e)),
                    }
                }
                Ok(())
            })
            .await
    }

    async fn list(
        &self,
        tenant: TenantId,
        after: BlobId,
        limit: usize,
    ) -> Result<Listed, FilesError> {
        let dir = self.tenant_dir(tenant);
        self.steps
            .run(tenant, move || {
                let entries = match std::fs::read_dir(&dir) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Ok(Listed {
                            blobs: Vec::new(),
                            more: false,
                        });
                    }
                    Err(e) => return Err(store_io(&e)),
                };
                // The smallest `limit + 1` ids after `after`, kept in a bounded heap: memory is the
                // page, whatever the directory holds.
                let mut heap = std::collections::BinaryHeap::with_capacity(limit + 1);
                for entry in entries {
                    let entry = entry.map_err(|e| store_io(&e))?;
                    let Some(id) = entry
                        .file_name()
                        .to_str()
                        .and_then(|n| n.parse::<i64>().ok())
                    else {
                        continue;
                    };
                    if id <= after.0 {
                        continue;
                    }
                    heap.push(id);
                    if heap.len() > limit + 1 {
                        heap.pop();
                    }
                }
                let mut ids = heap.into_sorted_vec();
                let more = ids.len() > limit;
                ids.truncate(limit);
                Ok(Listed {
                    blobs: ids.into_iter().map(BlobId).collect(),
                    more,
                })
            })
            .await
    }
}

/// The configured store: the one dispatch point drivers plug into (S3 joins with build step 5).
#[derive(Debug, Clone)]
pub enum Store {
    Local(Local),
}

impl Store {
    /// `put` under `timeout`.
    ///
    /// # Errors
    /// The driver's error, `ZN-F244` past `timeout`.
    pub async fn put(
        &self,
        key: Key,
        source: Source<'_>,
        timeout: Duration,
    ) -> Result<(), FilesError> {
        let Self::Local(d) = self;
        within(timeout, d.put(key, source)).await
    }

    /// `get` under `timeout` (the open; each chunk is the reader's own to bound).
    ///
    /// # Errors
    /// As [`Driver::get`], `ZN-F244` past `timeout`.
    pub async fn get(
        &self,
        key: Key,
        range: Option<std::ops::Range<u64>>,
        timeout: Duration,
    ) -> Result<ByteStream, FilesError> {
        let Self::Local(d) = self;
        within(timeout, d.get(key, range)).await
    }

    /// `head` under `timeout`.
    ///
    /// # Errors
    /// As [`Driver::head`], `ZN-F244` past `timeout`.
    pub async fn head(&self, key: Key, timeout: Duration) -> Result<Option<Meta>, FilesError> {
        let Self::Local(d) = self;
        within(timeout, d.head(key)).await
    }

    /// `delete` under `timeout`.
    ///
    /// # Errors
    /// As [`Driver::delete`], `ZN-F244` past `timeout`.
    pub async fn delete(&self, keys: &[Key], timeout: Duration) -> Result<(), FilesError> {
        let Self::Local(d) = self;
        within(timeout, d.delete(keys)).await
    }

    /// `list` under `timeout`.
    ///
    /// # Errors
    /// As [`Driver::list`], `ZN-F244` past `timeout`.
    pub async fn list(
        &self,
        tenant: TenantId,
        after: BlobId,
        limit: usize,
        timeout: Duration,
    ) -> Result<Listed, FilesError> {
        let Self::Local(d) = self;
        within(timeout, d.list(tenant, after, limit)).await
    }
}

async fn within<T>(
    timeout: Duration,
    f: impl Future<Output = Result<T, FilesError>>,
) -> Result<T, FilesError> {
    tokio::time::timeout(timeout, f)
        .await
        .map_err(|_| FilesError::Store("past ZN_FILES_STORE_TIMEOUT_MS".to_owned()))?
}

// ── An existing store directory made private | review of #435 ──

/// Makes `path` `0700` when group or others hold any right on it (an existing `ZN_FILES_DIR` keeps
/// its mode otherwise); the reason when it cannot be read or changed.
fn tighten(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("cannot be read: {}", e.kind()))?
        .permissions()
        .mode();
    // Group and others hold no right: the low six bits (0o077) are clear.
    if mode.trailing_zeros() >= 6 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        format!(
            "is open to other users (mode {:o}) and cannot be made 0700: {}",
            mode & 0o777,
            e.kind()
        )
    })?;
    tracing::info!(
        path = %path.display(),
        was = format!("{:o}", mode & 0o777),
        "a files store directory open to other users was made 0700"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
