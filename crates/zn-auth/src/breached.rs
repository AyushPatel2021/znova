//! The offline breached-password list (docs/decisions.md 7.9 "Password rules").
//!
//! A new password is refused (`ZN-A620`) when its SHA-1 is in a list of passwords seen in breaches;
//! sign-in looks the password up too and marks the session. Nothing leaves the server. The list is
//! a sharded binary fuse filter ([`fuse`], laid out by [`format`], built by [`build`]) read from
//! disk: the server keeps the verified file open and its parsed header in memory, and each check
//! reads three 16-bit fingerprints with positional reads, on the blocking pool inside the password
//! set's hash slot, within `breached_timeout` (`ZN-A626` beyond it: fail closed).
//!
//! A file is used only once its body's SHA-256 matches its header, checked once per file identity
//! (device, inode, length, modification time): at start, and whenever the path names a new file.
//! Each check stats the path; a new identity is verified in the background, one file at a time,
//! while the old verified file keeps answering; once it passes it replaces the old one. One that
//! fails is logged and counted and the old one stays; a file refused for its content is not tried
//! again until the path names another file, while one whose read failed (a passing disk error) is
//! tried again after 1 s, doubling to at most 5 minutes. Until a file has passed, a password set
//! answers `503 ZN-A622` and sign-in leaves its mark off.

mod build;
mod format;
mod fuse;

use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::error::AuthError;
use crate::password::{Slot, run_in};
use format::{Header, TRAILER};

pub use build::{BuildOptions, Built, Checked, SHARD_ENTRIES, SHARD_ENTRIES_MAX, build, check};

/// Where the breached list comes from (`ZN_BREACHED_FILE`). The server has no default list: it
/// refuses to start with the variable unset (`ZN-A623`), and `Off` turns the check off on purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreachedFile {
    /// No breached check, on purpose (development, tests, a host that cannot hold the list).
    Off,
    /// The list at this path.
    Path(PathBuf),
}

/// The default most bytes of a list file (`ZN_BREACHED_MAX_BYTES`): 64 GiB, about 28 billion
/// entries.
pub const MAX_BYTES: u64 = 1 << 36;

/// The default most shards of a list file (`ZN_BREACHED_MAX_SHARDS`): a header of at most 2 MiB.
pub const MAX_SHARDS: usize = 65_536;

/// The bounds a list file must fit to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Most bytes of the file.
    pub max_bytes: u64,
    /// Most shards in its header.
    pub max_shards: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_bytes: MAX_BYTES,
            max_shards: MAX_SHARDS,
        }
    }
}

/// SHA-1 of `password`'s UTF-8 bytes, as the corpus lists them (case-sensitive). SHA-1 serves only
/// to match that format, never security (aws-lc-rs, decisions 7.9 "Dependency").
#[must_use]
pub fn sha1(password: &str) -> [u8; 20] {
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
        password.as_bytes(),
    );
    let mut out = [0_u8; 20];
    out.copy_from_slice(digest.as_ref().get(..20).unwrap_or(&[0; 20]));
    out
}

/// What names one file at the path: a rename in of another file changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Identity {
    dev: u64,
    ino: u64,
    pub len: u64,
    modified_s: i64,
    modified_ns: i64,
}

impl Identity {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.size(),
            modified_s: meta.mtime(),
            modified_ns: meta.mtime_nsec(),
        }
    }
}

/// `ZN-A622` for the list at `path`.
fn refused(path: &Path, why: impl std::fmt::Display) -> AuthError {
    AuthError::BreachedList(format!("{}: {why}", path.display()))
}

/// A list file opened with its header checked; its body is checked by [`Opened::verify_body`].
#[derive(Debug)]
pub(crate) struct Opened {
    file: File,
    pub header: Header,
    pub identity: Identity,
    path: PathBuf,
}

impl Opened {
    /// Opens `path` and checks what is cheap: its length within `settings`, the header's fields
    /// and checksum, and the length the header implies.
    ///
    /// # Errors
    /// `ZN-A622` naming the path and what is wrong.
    pub(crate) fn open(path: &Path, settings: &Settings) -> Result<Self, AuthError> {
        Self::try_open(path, settings).map_err(AuthError::from)
    }

    /// [`Opened::open`], saying whether a refusal passes (a read error) or is final.
    fn try_open(path: &Path, settings: &Settings) -> Result<Self, Refusal> {
        let io = |e: std::io::Error| Refusal::io(path, &e);
        let file = File::open(path).map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if !meta.is_file() {
            return Err(Refusal::last(path, "not a regular file"));
        }
        let identity = Identity::of(&meta);
        if identity.len > settings.max_bytes {
            return Err(Refusal::last(path, "larger than ZN_BREACHED_MAX_BYTES"));
        }
        let trailer_at = identity
            .len
            .checked_sub(TRAILER as u64)
            .ok_or_else(|| Refusal::last(path, "the file is too short"))?;
        let mut trailer = [0_u8; TRAILER];
        file.read_exact_at(&mut trailer, trailer_at).map_err(io)?;
        let len = format::header_len(&trailer, identity.len, settings.max_shards)
            .map_err(|why| Refusal::last(path, why))?;
        let mut bytes = vec![0_u8; usize::try_from(len).unwrap_or(0)];
        file.read_exact_at(&mut bytes, identity.len - len)
            .map_err(io)?;
        let header = format::parse(&bytes, identity.len, settings.max_shards)
            .map_err(|why| Refusal::last(path, why))?;
        Ok(Self {
            file,
            header,
            identity,
            path: path.to_owned(),
        })
    }

    /// Checks the body's SHA-256 against the header, reading it once from start to end; `stop`
    /// is read before each MiB, so a service shutting down does not wait for a whole list.
    ///
    /// # Errors
    /// `ZN-A622` when a read fails, the checksum does not match, or `stop` was set.
    pub(crate) fn verify_body(&self, stop: &AtomicBool) -> Result<(), AuthError> {
        self.check_body(stop).map_err(AuthError::from)
    }

    /// [`Opened::verify_body`], saying whether a refusal passes (a read error) or is final.
    fn check_body(&self, stop: &AtomicBool) -> Result<(), Refusal> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0_u8; 1 << 20];
        let (mut at, end) = (0_u64, self.header.body_len());
        while at < end {
            if stop.load(Ordering::Relaxed) {
                return Err(Refusal::last(&self.path, STOPPED));
            }
            let n = usize::try_from((end - at).min(buf.len() as u64)).unwrap_or(buf.len());
            let chunk = buf.get_mut(..n).unwrap_or_default();
            self.file
                .read_exact_at(chunk, at)
                .map_err(|e| Refusal::io(&self.path, &e))?;
            hasher.update(&*chunk);
            at += n as u64;
        }
        let body: [u8; 32] = hasher.finalize().into();
        if body == self.header.body_sha256 {
            Ok(())
        } else {
            Err(Refusal::last(
                &self.path,
                "the body's SHA-256 does not match the header",
            ))
        }
    }

    /// Whether the key of `sha1` is in the list: three positional reads of 2 bytes.
    ///
    /// # Errors
    /// A failed read.
    pub(crate) fn contains(&self, sha1: &[u8; 20]) -> std::io::Result<bool> {
        let key = build::key(sha1);
        let Some(shard) = self.header.shard_of(key) else {
            return Ok(false);
        };
        let (slots, fingerprint) = shard.params.place(fuse::mix(key, shard.salt));
        let mut value = fingerprint;
        let mut two = [0_u8; 2];
        for slot in slots {
            self.file
                .read_exact_at(&mut two, shard.offset + 2 * u64::from(slot))?;
            value ^= u16::from_le_bytes(two);
        }
        Ok(value == 0)
    }
}

/// What the path holds at a check, as last seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    File(Identity),
    /// The path could not be stated (missing, unreadable).
    Missing,
}

/// The counters of the list (rule 20).
#[derive(Debug, Default)]
struct Counters {
    clean: AtomicU64,
    breached: AtomicU64,
    error: AtomicU64,
    timeout: AtomicU64,
    verified: AtomicU64,
    rejected: AtomicU64,
    micros: AtomicU64,
}

/// The breached list's checks, files and the age of the one in use (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BreachedStats {
    /// Whether a list is configured (`ZN_BREACHED_FILE` not `off`).
    pub on: bool,
    /// Checks that found the password clean, found it breached, failed (an unverified list, a read
    /// error), or passed `breached_timeout`.
    pub clean: u64,
    pub breached: u64,
    pub error: u64,
    pub timeout: u64,
    /// Files whose body passed its check and replaced the one in use, and files refused.
    pub verified: u64,
    pub rejected: u64,
    /// Time spent in finished lookups, in microseconds.
    pub micros: u64,
    /// Seconds since the list in use was built; `None` while none is verified.
    pub age_seconds: Option<u64>,
}

/// A configured list file.
#[derive(Debug)]
pub(crate) struct List {
    path: PathBuf,
    settings: Settings,
    /// The verified file answering checks; `None` until one passed.
    current: RwLock<Option<Arc<Opened>>>,
    /// The last identity a verification started on, so each file is verified once, and when a
    /// read error (which passes) has it tried again.
    tried: Mutex<Option<Tried>>,
    /// A verification is running (one file at a time).
    verifying: AtomicBool,
    /// Woken when a verification ends, for [`Breached::verify`] waiting on one it did not start.
    ended: tokio::sync::Notify,
    counters: Counters,
    /// Set when the service is dropped ([`Breached::stop`]): a running body check ends at its
    /// next MiB.
    stop: AtomicBool,
}

/// The breached check of a sign-in service.
#[derive(Debug, Clone)]
pub(crate) enum Breached {
    Off,
    List { list: Arc<List>, timeout: Duration },
}

impl Breached {
    /// The check `file` names, its file opened and its header checked; the body is verified by
    /// [`Breached::verify`] or in the background on first use.
    ///
    /// # Errors
    /// `ZN-A622` when the file fails its cheap checks.
    pub(crate) fn open(
        file: &BreachedFile,
        settings: Settings,
        timeout: Duration,
    ) -> Result<Self, AuthError> {
        let path = match file {
            BreachedFile::Off => return Ok(Self::Off),
            BreachedFile::Path(path) => path,
        };
        let opened = Opened::open(path, &settings)?;
        let list = Arc::new(List {
            path: path.clone(),
            settings,
            // Not verified yet: [`Breached::verify`] or the first check starts that, reopening
            // the file then.
            current: RwLock::new(None),
            tried: Mutex::new(None),
            verifying: AtomicBool::new(false),
            ended: tokio::sync::Notify::new(),
            counters: Counters::default(),
            stop: AtomicBool::new(false),
        });
        drop(opened);
        Ok(Self::List { list, timeout })
    }

    /// Verifies the configured file's body for at most `deadline`; a verification still running
    /// then goes on in the background. `Ok(true)` once a verified file answers, `Ok(false)` when
    /// the deadline passed first (checks answer `ZN-A622` until it ends).
    ///
    /// # Errors
    /// `ZN-A622` when the file or its body fails its check.
    pub(crate) async fn verify(&self, deadline: Duration) -> Result<bool, AuthError> {
        let Self::List { list, .. } = self else {
            return Ok(true);
        };
        // Past the deadline the verification goes on: its blocking task is detached, not stopped.
        tokio::time::timeout(deadline, List::verify_current(list))
            .await
            .unwrap_or(Ok(false))
    }

    /// Whether the password of `sha1` is in the list (`false` when the check is off), looked up in
    /// `slot` within the timeout.
    ///
    /// # Errors
    /// `ZN-A622` when no verified file answers yet or a read fails, `ZN-A626` past the timeout.
    pub(crate) async fn contains(&self, slot: &Slot, sha1: [u8; 20]) -> Result<bool, AuthError> {
        let Self::List { list, timeout } = self else {
            return Ok(false);
        };
        let started = Instant::now();
        let looked = Arc::clone(list);
        let lookup = run_in(slot, move || Ok(looked.lookup(&sha1)));
        let (found, seen_new) = match tokio::time::timeout(*timeout, lookup).await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => (Err(e), false),
            Err(_) => {
                list.counters.timeout.fetch_add(1, Ordering::Relaxed);
                return Err(AuthError::BreachedTimeout);
            }
        };
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        list.counters.micros.fetch_add(micros, Ordering::Relaxed);
        let counter = match &found {
            Ok(true) => &list.counters.breached,
            Ok(false) => &list.counters.clean,
            Err(_) => &list.counters.error,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        if seen_new {
            // Detached on purpose: one at a time (`verifying`), and it ends on its own.
            drop(List::start_verifying(list));
        }
        found
    }

    /// The counters and the age of the list in use.
    pub(crate) fn stats(&self) -> BreachedStats {
        let Self::List { list, .. } = self else {
            return BreachedStats::default();
        };
        let c = &list.counters;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        BreachedStats {
            on: true,
            clean: c.clean.load(Ordering::Relaxed),
            breached: c.breached.load(Ordering::Relaxed),
            error: c.error.load(Ordering::Relaxed),
            timeout: c.timeout.load(Ordering::Relaxed),
            verified: c.verified.load(Ordering::Relaxed),
            rejected: c.rejected.load(Ordering::Relaxed),
            micros: c.micros.load(Ordering::Relaxed),
            age_seconds: list
                .verified()
                .map(|o| now.saturating_sub(o.header.built_at)),
        }
    }
}

impl List {
    /// The verified file in use.
    fn verified(&self) -> Option<Arc<Opened>> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// One check, on the blocking pool: stats the path, then reads the verified file. The second
    /// value is `true` when the path names a file not tried yet (the caller starts its
    /// verification).
    fn lookup(&self, sha1: &[u8; 20]) -> (Result<bool, AuthError>, bool) {
        let seen =
            std::fs::metadata(&self.path).map_or(Seen::Missing, |m| Seen::File(Identity::of(&m)));
        let current = self.verified();
        let in_use = current
            .as_ref()
            .is_some_and(|o| seen == Seen::File(o.identity));
        let tried = *self.tried.lock().unwrap_or_else(PoisonError::into_inner);
        let seen_new = !in_use && Tried::again(tried, seen, Instant::now());
        let found = match current {
            Some(opened) => opened
                .contains(sha1)
                .map_err(|e| refused(&self.path, e.kind())),
            None => Err(refused(
                &self.path,
                "no breached list file has passed its check yet",
            )),
        };
        (found, seen_new)
    }

    /// Starts verifying the file at the path in the background unless a verification runs; the
    /// handle ends with its outcome.
    fn start_verifying(list: &Arc<Self>) -> Option<tokio::task::JoinHandle<Result<(), AuthError>>> {
        if list.verifying.swap(true, Ordering::AcqRel) {
            return None;
        }
        // The guard ends the verification however the task ends: its outcome, a panic, or the
        // closure dropped unrun (a runtime shutting down), so waiters never hang on the flag.
        let ending = Ending(Arc::clone(list));
        Some(tokio::task::spawn_blocking(move || {
            let outcome = ending.0.verify_now();
            drop(ending);
            outcome
        }))
    }

    /// Until the file at the path is the verified one in use: `Ok(true)` once it is, the error of
    /// its verification when it fails. A verification some check started first is waited for, then
    /// the path is looked at again.
    async fn verify_current(list: &Arc<Self>) -> Result<bool, AuthError> {
        loop {
            let at_path = std::fs::metadata(&list.path).ok().map(|m| Identity::of(&m));
            if list.verified().is_some_and(|o| at_path == Some(o.identity)) {
                return Ok(true);
            }
            if let Some(task) = Self::start_verifying(list) {
                return match task.await {
                    Ok(outcome) => outcome.map(|()| true),
                    Err(_) => Err(refused(&list.path, "the verification did not finish")),
                };
            }
            let ended = list.ended.notified();
            let mut ended = std::pin::pin!(ended);
            // Registered before the flag is read again, so an end in between is not missed.
            ended.as_mut().enable();
            if list.verifying.load(Ordering::Acquire) {
                ended.await;
            }
        }
    }

    /// Opens and verifies the file at the path; replaces the one in use when it passes.
    fn verify_now(&self) -> Result<(), AuthError> {
        let opened = Opened::try_open(&self.path, &self.settings);
        let seen = match &opened {
            Ok(o) => Seen::File(o.identity),
            Err(_) => std::fs::metadata(&self.path)
                .map_or(Seen::Missing, |m| Seen::File(Identity::of(&m))),
        };
        // A panic inside the check puts the earlier state back, so the file is tried again.
        let trying = Trying::start(&self.tried, Tried { seen, retry: None });
        let verified = opened.and_then(|o| o.check_body(&self.stop).map(|()| o));
        let before = trying.disarm();
        match verified.map_err(|r| (r.error, r.passing)) {
            Err((e, _)) if self.stop.load(Ordering::Relaxed) => {
                // Not the file's fault: a later service verifies it again.
                *self.tried.lock().unwrap_or_else(PoisonError::into_inner) = None;
                tracing::info!(
                    "breached password list check stopped: the service is shutting down"
                );
                Err(e)
            }
            Ok(opened) => {
                let (entries, built_at) = (opened.header.entries, opened.header.built_at);
                *self.current.write().unwrap_or_else(PoisonError::into_inner) =
                    Some(Arc::new(opened));
                self.counters.verified.fetch_add(1, Ordering::Relaxed);
                tracing::info!(
                    path = %self.path.display(),
                    entries,
                    built_at,
                    "breached password list verified and in use"
                );
                Ok(())
            }
            Err((e, true)) => {
                // A read error is not the file's fault: tried again after a backoff, even when the
                // file stays the same (review of PR #403, N5).
                let retry = Retry::after(before, seen, Instant::now());
                if let Some(t) = self
                    .tried
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_mut()
                {
                    t.retry = Some(retry);
                }
                self.counters.rejected.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    code = e.code(),
                    error = %e,
                    retry_s = retry.delay.as_secs(),
                    "breached password list file not read; tried again after the delay, and the \
                     list in use (if any) keeps answering"
                );
                Err(e)
            }
            Err((e, false)) => {
                self.counters.rejected.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    code = e.code(),
                    error = %e,
                    "breached password list file refused; the list in use (if any) keeps answering"
                );
                Err(e)
            }
        }
    }
}

// ── One verified file, read directly ──

/// A list file whose header and body passed their checks, read without the server's slot,
/// timeout or file watching: what `zn passwords check` verifies and the bench reads.
#[derive(Debug)]
pub struct Verified(Opened);

impl Verified {
    /// Opens `path` within `settings` and verifies its header and body.
    ///
    /// # Errors
    /// `ZN-A622` naming the path and what is wrong.
    pub fn open(path: &Path, settings: &Settings) -> Result<Self, AuthError> {
        let opened = Opened::open(path, settings)?;
        opened.verify_body(&AtomicBool::new(false))?;
        Ok(Self(opened))
    }

    /// Whether the password of `sha1` ([`sha1`]) is in the list: three positional reads.
    ///
    /// # Errors
    /// `ZN-A622` when a read fails.
    pub fn contains(&self, sha1: &[u8; 20]) -> Result<bool, AuthError> {
        self.0
            .contains(sha1)
            .map_err(|e| refused(&self.0.path, e.kind()))
    }

    /// What [`check`] reports of it.
    #[must_use]
    pub fn summary(&self) -> Checked {
        let h = &self.0.header;
        Checked {
            entries: h.entries,
            shards: h.shards.len(),
            bytes: self.0.identity.len,
            built_at: h.built_at,
            source: h.source.clone(),
        }
    }
}

// ── Ending and stopping a verification | review of PR #403 ──

/// The reason a body check ended early.
const STOPPED: &str = "the check was stopped: the service is shutting down";

/// Clears [`List::verifying`] and wakes its waiters when dropped (review of PR #403, S2).
struct Ending(Arc<List>);

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.verifying.store(false, Ordering::Release);
        self.0.ended.notify_waiters();
    }
}

impl Breached {
    /// Stops a running body check at its next MiB and any later one: the service holding the list
    /// is going away (review of PR #403, S3).
    pub(crate) fn stop(&self) {
        if let Self::List { list, .. } = self {
            list.stop.store(true, Ordering::Relaxed);
        }
    }
}

// ── Read errors pass, refusals stay | review of PR #403, N5 ──

/// The first wait before a file whose read failed is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between tries of a file whose reads keep failing.
const RETRY_MAX: Duration = Duration::from_mins(5);

/// Why a list file was not taken: a read error passes (the disk, a descriptor limit, rights put
/// right later), so the same file is tried again; anything about its content stays until the path
/// names another file. A missing file is final too: the next one at the path has a new identity.
#[derive(Debug)]
struct Refusal {
    error: AuthError,
    passing: bool,
}

impl Refusal {
    fn io(path: &Path, e: &std::io::Error) -> Self {
        Self {
            error: refused(path, e.kind()),
            passing: e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn last(path: &Path, why: impl std::fmt::Display) -> Self {
        Self {
            error: refused(path, why),
            passing: false,
        }
    }
}

impl From<Refusal> for AuthError {
    fn from(r: Refusal) -> Self {
        r.error
    }
}

/// The file a verification last started on, and when one whose read failed is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tried {
    seen: Seen,
    retry: Option<Retry>,
}

impl Tried {
    /// Whether a check that sees `seen` at `now` starts a verification: a file not tried yet, or
    /// one whose read failed once its delay passed.
    fn again(tried: Option<Self>, seen: Seen, now: Instant) -> bool {
        tried.is_none_or(|t| t.seen != seen || t.retry.is_some_and(|r| now >= r.at))
    }
}

/// When a file whose read failed is tried again, and the delay that led there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retry {
    at: Instant,
    delay: Duration,
}

impl Retry {
    /// The next try after a read error of `seen` at `now`: [`RETRY_FIRST`], doubled for each
    /// failed try in a row of the same file, at most [`RETRY_MAX`].
    fn after(before: Option<Tried>, seen: Seen, now: Instant) -> Self {
        let delay = before
            .filter(|t| t.seen == seen)
            .and_then(|t| t.retry)
            .map_or(RETRY_FIRST, |r| r.delay.saturating_mul(2).min(RETRY_MAX));
        Self {
            at: now.checked_add(delay).unwrap_or(now),
            delay,
        }
    }
}

// ── A panicking check leaves the file to be tried again | review of PR #403 ──

/// Marks a file as tried for the length of its check. Dropped armed (a panic inside the check), it
/// puts the earlier state back, so the next check tries the file again instead of skipping it until
/// its identity changes; [`Trying::disarm`] keeps the mark on the normal paths.
struct Trying<'a> {
    tried: &'a Mutex<Option<Tried>>,
    /// The state before the mark.
    before: Option<Tried>,
    /// Until [`Trying::disarm`]: dropped while armed, `before` is put back.
    armed: bool,
}

impl<'a> Trying<'a> {
    fn start(tried: &'a Mutex<Option<Tried>>, now: Tried) -> Self {
        let before = tried
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(now);
        Self {
            tried,
            before,
            armed: true,
        }
    }

    /// Keeps the mark and returns the state before it.
    fn disarm(mut self) -> Option<Tried> {
        self.armed = false;
        self.before
    }
}

impl Drop for Trying<'_> {
    fn drop(&mut self) {
        if self.armed {
            *self.tried.lock().unwrap_or_else(PoisonError::into_inner) = self.before;
        }
    }
}

#[cfg(test)]
mod tests;
