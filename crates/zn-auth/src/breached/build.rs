//! `zn passwords build` and `zn passwords check`: a breached list from `SHA1HEX:COUNT` lines, and
//! the check of a built one (docs/decisions.md 7.9 "How it is updated").
//!
//! The input is one file or every file of a folder in name order, each of `SHA1HEX:COUNT` lines (40
//! hex digits in either case, a colon, a decimal count; a carriage return before the line feed and
//! a last line without one are accepted). The hashes must rise strictly across the whole input, as
//! the corpus is published, so shards are consecutive and one is held in memory at a time. A line
//! that breaks this is `ZN-A624` with its file and line, never skipped. A hash seen fewer than
//! `min_count` times is left out; padding rows (count 0) never count.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::Settings;
use super::format::{Header, SOURCE_MAX, Shard};
use super::fuse::{self, Scratch};
use crate::config::BREACHED_SHARDS_MAX;
use crate::error::AuthError;

/// The default most distinct keys of one shard (`--shard-entries`): about 140 to 180 MB while it
/// builds (docs/decisions.md 7.9 "As built").
pub const SHARD_ENTRIES: usize = 4_194_304;

/// The most `--shard-entries` accepted: 2^26 keys, about 2.8 GB while a shard builds.
pub const SHARD_ENTRIES_MAX: usize = 1 << 26;

/// Most bytes of one input line before it is refused (a line is 42 to 63 bytes).
const LINE_MAX: u64 = 128;

/// How `zn passwords build` builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOptions {
    /// Keep only hashes seen at least this often (at least 1).
    pub min_count: u64,
    /// Most distinct keys in one shard (1 to [`SHARD_ENTRIES_MAX`]).
    pub shard_entries: usize,
    /// What the list was built from, kept in its header (at most 1,024 bytes).
    pub source: String,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            min_count: 1,
            shard_entries: SHARD_ENTRIES,
            source: String::new(),
        }
    }
}

/// What a build read and wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Built {
    /// Lines read.
    pub lines: u64,
    /// Hashes kept (seen at least `min_count` times).
    pub kept: u64,
    /// Distinct keys (the first 8 bytes of each kept hash) in the filter.
    pub entries: u64,
    pub shards: usize,
    /// Bytes of the file written.
    pub bytes: u64,
}

/// What `zn passwords check` found in a verified list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub entries: u64,
    pub shards: usize,
    pub bytes: u64,
    /// The build time, Unix seconds.
    pub built_at: u64,
    pub source: String,
}

fn failed(what: impl std::fmt::Display) -> AuthError {
    AuthError::BreachedBuild(what.to_string())
}

/// The input files of `from`: the file itself, or every file of the folder in name order. A
/// symbolic link in the folder is followed (review of PR #403, N4): it counts when it leads to a
/// file, and one that leads nowhere is refused by name.
fn inputs(from: &Path) -> Result<Vec<PathBuf>, AuthError> {
    let meta =
        std::fs::metadata(from).map_err(|e| failed(format!("{}: {}", from.display(), e.kind())))?;
    if !meta.is_dir() {
        return Ok(vec![from.to_owned()]);
    }
    let mut files = Vec::new();
    for entry in
        std::fs::read_dir(from).map_err(|e| failed(format!("{}: {}", from.display(), e.kind())))?
    {
        let entry = entry.map_err(|e| failed(format!("{}: {}", from.display(), e.kind())))?;
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| failed(format!("{}: {}", path.display(), e.kind())))?;
        let file = if kind.is_symlink() {
            std::fs::metadata(&path)
                .map_err(|e| failed(format!("{}: a link to {}", path.display(), e.kind())))?
                .is_file()
        } else {
            kind.is_file()
        };
        if file {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The hash and count of one line, or why it is not one.
fn line(text: &[u8]) -> Result<([u8; 20], u64), &'static str> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    let (hex, count) = text
        .split_at_checked(40)
        .ok_or("not SHA1HEX:COUNT: shorter than a hash")?;
    let count = count
        .strip_prefix(b":")
        .ok_or("not SHA1HEX:COUNT: no colon after 40 hex digits")?;
    let mut hash = [0_u8; 20];
    let (pairs, _) = hex.as_chunks::<2>();
    for (out, &[hi, lo]) in hash.iter_mut().zip(pairs) {
        let digit = |b: u8| {
            char::from(b)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        match (digit(hi), digit(lo)) {
            (Some(hi), Some(lo)) => *out = hi << 4 | lo,
            _ => return Err("not SHA1HEX:COUNT: a character that is not a hex digit"),
        }
    }
    if count.is_empty() || !count.iter().all(u8::is_ascii_digit) {
        return Err("not SHA1HEX:COUNT: the count is not a decimal number");
    }
    let count = std::str::from_utf8(count)
        .ok()
        .and_then(|c| c.parse::<u64>().ok())
        .ok_or("not SHA1HEX:COUNT: the count is larger than 2^64")?;
    Ok((hash, count))
}

/// The filter key of a SHA-1: its first 8 bytes, big-endian.
pub(crate) fn key(sha1: &[u8; 20]) -> u64 {
    let mut first = [0_u8; 8];
    first.copy_from_slice(sha1.get(..8).unwrap_or(&[0; 8]));
    u64::from_be_bytes(first)
}

/// The output being written: the body so far, its checksum and the shards.
struct Out {
    file: BufWriter<File>,
    body: Sha256,
    offset: u64,
    shards: Vec<Shard>,
    entries: u64,
    scratch: Scratch,
    path: PathBuf,
    /// Most shards the list may have (the server reads at most [`BREACHED_SHARDS_MAX`]).
    max_shards: usize,
}

impl Out {
    /// Builds the filter of `keys` (rising, distinct) and appends it.
    fn shard(&mut self, keys: &[u64]) -> Result<(), AuthError> {
        let Some(&start) = keys.first() else {
            return Ok(());
        };
        if self.shards.len() >= self.max_shards {
            return Err(failed(format!(
                "the list would have more than {} shards, more than a server reads; raise \
                 --shard-entries",
                self.max_shards
            )));
        }
        let built = fuse::build(keys, &mut self.scratch).ok_or_else(|| {
            failed(format!(
                "the filter of the shard starting at {start:016x} did not build with any seed"
            ))
        })?;
        let mut bytes = Vec::with_capacity(built.fingerprints.len() * 2);
        for f in &built.fingerprints {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        self.file
            .write_all(&bytes)
            .map_err(|e| failed(format!("{}: {}", self.path.display(), e.kind())))?;
        self.body.update(&bytes);
        let shard = Shard {
            start,
            salt: built.salt,
            offset: self.offset,
            params: built.params,
        };
        self.offset = self.offset.saturating_add(shard.bytes());
        self.shards.push(shard);
        self.entries = self.entries.saturating_add(keys.len() as u64);
        Ok(())
    }
}

/// Builds the list of `from` into `out`: written to a new file, `out` with `.tmp` appended (never
/// one that exists: another build may be writing it), synced, then renamed over `out` and its
/// folder synced, so a reader never sees half a file and the rename survives a crash.
///
/// # Errors
/// `ZN-A624` for a line that is not `SHA1HEX:COUNT` or does not rise (file and line);
/// `ZN-A627` when an input cannot be read, the output cannot be written or its `.tmp` exists, a
/// shard does not build, the list would pass 1,048,576 shards, or an option is out of range.
pub fn build(from: &Path, out: &Path, options: &BuildOptions) -> Result<Built, AuthError> {
    build_capped(from, out, options, BREACHED_SHARDS_MAX)
}

/// [`build`] with at most `max_shards` shards (tests reach the limit with a few).
pub(super) fn build_capped(
    from: &Path,
    out: &Path,
    options: &BuildOptions,
    max_shards: usize,
) -> Result<Built, AuthError> {
    if options.min_count == 0 {
        return Err(failed("--min-count must be at least 1"));
    }
    if !(1..=SHARD_ENTRIES_MAX).contains(&options.shard_entries) {
        return Err(failed(format!(
            "--shard-entries must be 1 to {SHARD_ENTRIES_MAX}"
        )));
    }
    if options.source.len() > SOURCE_MAX {
        return Err(failed(format!(
            "the source text is longer than {SOURCE_MAX} bytes"
        )));
    }
    let files = inputs(from)?;
    let mut tmp = out.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A new file only: an existing one is another build's, or one a stopped build left (removed by
    // hand), and a link there is never followed (review of PR #403, N2).
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| {
            let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
                "it exists: another build is writing it, or a stopped one left it (remove it)"
                    .to_owned()
            } else {
                e.kind().to_string()
            };
            failed(format!("{}: {why}", tmp.display()))
        })?;
    let mut w = Out {
        file: BufWriter::with_capacity(1 << 20, file),
        body: Sha256::new(),
        offset: 0,
        shards: Vec::new(),
        entries: 0,
        scratch: Scratch::default(),
        path: tmp.clone(),
        max_shards,
    };
    let built = read_into(&files, options, &mut w);
    let built = built.and_then(|(lines, kept)| finish(w, options, &tmp, out, lines, kept));
    if built.is_err() {
        // Nothing half-built is left behind; a failure to remove it changes nothing else.
        let _ = std::fs::remove_file(&tmp);
    }
    built
}

/// Reads every line of `files` into shards of `w`; the lines read and the hashes kept.
fn read_into(
    files: &[PathBuf],
    options: &BuildOptions,
    w: &mut Out,
) -> Result<(u64, u64), AuthError> {
    let mut keys: Vec<u64> = Vec::new();
    let mut previous: Option<[u8; 20]> = None;
    let (mut lines, mut kept) = (0_u64, 0_u64);
    let mut buf = Vec::with_capacity(usize::try_from(LINE_MAX).unwrap_or(128));
    for path in files {
        let file =
            File::open(path).map_err(|e| failed(format!("{}: {}", path.display(), e.kind())))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut number = 0_u64;
        loop {
            buf.clear();
            let read = reader
                .by_ref()
                .take(LINE_MAX + 1)
                .read_until(b'\n', &mut buf)
                .map_err(|e| failed(format!("{}: {}", path.display(), e.kind())))?;
            if read == 0 {
                break;
            }
            number += 1;
            let refuse = |reason| AuthError::BreachedLine {
                file: path.display().to_string(),
                line: number,
                reason,
            };
            if buf.len() as u64 > LINE_MAX {
                return Err(refuse("not SHA1HEX:COUNT: the line is too long"));
            }
            let (hash, count) = line(&buf).map_err(refuse)?;
            if previous.is_some_and(|p| p >= hash) {
                return Err(refuse("the hashes must rise strictly"));
            }
            previous = Some(hash);
            lines += 1;
            if count < options.min_count {
                continue;
            }
            kept += 1;
            let k = key(&hash);
            if keys.last() == Some(&k) {
                continue;
            }
            if keys.len() == options.shard_entries {
                w.shard(&keys)?;
                keys.clear();
            }
            keys.push(k);
        }
    }
    w.shard(&keys)?;
    Ok((lines, kept))
}

/// Writes the header after the body, syncs and renames the file into place.
fn finish(
    mut w: Out,
    options: &BuildOptions,
    tmp: &Path,
    out: &Path,
    lines: u64,
    kept: u64,
) -> Result<Built, AuthError> {
    let header = Header {
        entries: w.entries,
        built_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        source: options.source.clone(),
        shards: std::mem::take(&mut w.shards),
        body_sha256: w.body.finalize().into(),
    };
    let bytes = header.encode();
    let io = |e: std::io::Error| failed(format!("{}: {}", tmp.display(), e.kind()));
    w.file.write_all(&bytes).map_err(io)?;
    let file = w.file.into_inner().map_err(|e| io(e.into_error()))?;
    file.sync_all().map_err(io)?;
    let size = w.offset.saturating_add(bytes.len() as u64);
    std::fs::rename(tmp, out).map_err(|e| failed(format!("{}: {}", out.display(), e.kind())))?;
    // The rename lives in the folder: synced too, or a crash may bring back the old list.
    let folder = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    File::open(folder).and_then(|f| f.sync_all()).map_err(|e| {
        failed(format!(
            "{}: the list is in place, but its folder did not sync: {}",
            folder.display(),
            e.kind()
        ))
    })?;
    Ok(Built {
        lines,
        kept,
        entries: header.entries,
        shards: header.shards.len(),
        bytes: size,
    })
}

/// Verifies the list at `path` as the server does before using one: the header, the length and
/// the body's SHA-256, within `settings`' bounds.
///
/// # Errors
/// `ZN-A622` naming what is wrong.
pub fn check(path: &Path, settings: &Settings) -> Result<Checked, AuthError> {
    super::Verified::open(path, settings).map(|v| v.summary())
}
