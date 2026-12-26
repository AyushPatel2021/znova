//! One checked open for every file that holds a secret: the master key (`ZN_KEY_FILE`, [`crate::keys`])
//! and the operator listener's token (`ZN_METRICS_TOKEN_FILE`, zn-server `metrics.rs`).
//!
//! [`open`] accepts a regular file or a symbolic link to one (secret mounts are links). It refuses
//! anything else before the open, so a FIFO, a device or a folder is never opened (an open could block
//! on a FIFO), opens without blocking, and then checks the open file itself, so nothing swapped in
//! between the checks and the open is read: still the file the path named, regular, owned by this
//! process's user or root, with no permission for other users and no write for the group. Each caller
//! maps a [`Refusal`] to its own error codes.

use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

/// Permission bits none may hold on a secret file: any for other users, and write for the group (a
/// group member who could write it could put a value of their own in place). The group may read it,
/// for a secret mount shared through a group.
pub const LOOSE: u32 = 0o027;

/// `O_NONBLOCK` for the open, so a FIFO swapped in between the kind check and the open cannot block
/// the start (the open file is checked again and refused). The value is the kernel's generic one,
/// used by every architecture listed; std has no constant for it and a C binding crate is not worth
/// one flag (CLAUDE.md rule 15). Elsewhere the flag is left out and only the kind check before the
/// open guards it.
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64",
        target_arch = "powerpc64"
    )
))]
const NONBLOCK: i32 = 0o4000;
#[cfg(not(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64",
        target_arch = "powerpc64"
    )
)))]
const NONBLOCK: i32 = 0;

/// Why [`open`] refused a file. It names no content; the caller adds the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The path, its target or the open file cannot be read (the I/O error's kind).
    Read(String),
    /// Not a regular file nor a link to one, or the open file is not the one the path named.
    Kind,
    /// Owned by `owner`, neither this process's user `user` nor root.
    Owner { owner: u32, user: u32 },
    /// The permission bits (`mode & 0o7777`) give others access or the group write.
    Mode(u32),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(reason) => write!(f, "cannot be read ({reason})"),
            Self::Kind => f.write_str("is not a regular file"),
            Self::Owner { owner, user } => write!(
                f,
                "is owned by user {owner}, neither the server's user {user} nor root"
            ),
            Self::Mode(mode) => write!(
                f,
                "has mode {mode:o}: others may read it or the group write it; chmod 600 or 640"
            ),
        }
    }
}

/// A secret file opened and checked, with the metadata of the open file.
#[derive(Debug)]
pub struct Opened {
    pub file: File,
    pub meta: Metadata,
}

/// Opens the secret file at `path`, checked for this process's user (see the module).
///
/// # Errors
/// As [`open_for`], and [`Refusal::Read`] when this process's user cannot be read.
pub fn open(path: &Path) -> Result<Opened, Refusal> {
    let user = process_user().map_err(|e| Refusal::Read(e.kind().to_string()))?;
    open_for(path, user)
}

/// [`open`] with `user` as the server's user (tests, and callers that read it once).
///
/// # Errors
/// [`Refusal::Read`], [`Refusal::Kind`], [`Refusal::Owner`] or [`Refusal::Mode`].
pub fn open_for(path: &Path, user: u32) -> Result<Opened, Refusal> {
    let read = |e: &std::io::Error| Refusal::Read(e.kind().to_string());
    let link = std::fs::symlink_metadata(path).map_err(|e| read(&e))?;
    if !link.file_type().is_file() && !link.file_type().is_symlink() {
        return Err(Refusal::Kind);
    }
    // Followed: the target must be a regular file. Checked before the open, so a FIFO or a device
    // is never opened (an open could block on it).
    let target = std::fs::metadata(path).map_err(|e| read(&e))?;
    if !target.is_file() {
        return Err(Refusal::Kind);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(NONBLOCK)
        .open(path)
        .map_err(|e| read(&e))?;
    // The open file decides: still the same regular file, owner and mode.
    let meta = file.metadata().map_err(|e| read(&e))?;
    if !meta.is_file() || meta.dev() != target.dev() || meta.ino() != target.ino() {
        return Err(Refusal::Kind);
    }
    if meta.uid() != user && meta.uid() != 0 {
        return Err(Refusal::Owner {
            owner: meta.uid(),
            user,
        });
    }
    if meta.mode() & LOOSE != 0 {
        return Err(Refusal::Mode(meta.mode() & 0o7777));
    }
    Ok(Opened { file, meta })
}

/// The effective user id of this process: the owner of `/proc/self` (Linux; the files of a process
/// belong to its effective user). Read without `unsafe` (CLAUDE.md rule 13).
///
/// # Errors
/// The I/O error when `/proc/self` cannot be read.
pub fn process_user() -> std::io::Result<u32> {
    std::fs::metadata("/proc/self").map(|m| m.uid())
}

#[cfg(test)]
mod tests;
