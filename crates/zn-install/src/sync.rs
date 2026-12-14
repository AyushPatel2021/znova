//! Tenants already up to date (`docs/decisions.md` section 5 "Tenants already up to date"): the key of
//! everything a tenant's data half reads besides the tenant's own rows, so a run moves only the tenants
//! whose last finished target had another key.
//!
//! The key is the SHA-256 of, each part length-prefixed so no two inputs run together:
//!
//! - the code: this crate's version and [`SYNC_VERSION`], which is raised whenever the data half
//!   changes what it writes for the same target (role records, schedule states, shipped data,
//!   recomputes, `zn_module` records);
//! - whether `demo/` files load;
//! - the framework's own schedule (the sweep), which every tenant's schedule states hold;
//! - every target module, by name: the SHA-256 of its manifest as installed (its version, models,
//!   roles, schedules and its `logic.sha256` with it), so a module added, removed or changed, or its
//!   logic changed, changes the key;
//! - every shipped file a run loads (`data/`, and `demo/` with `demo`), by path: its text.
//!
//! What only a tenant's own rows can tell (a stopped run's step cursors, a hold, a new tenant) is kept
//! apart by the invariant of `zn_tenant_sync`: a tenant gets its row only after its data half
//! finished, and a run deletes the rows of the tenants it is about to move before it touches any of
//! them.

use sha2::{Digest, Sha256};
use zn_engine::manifest::Manifest;

use crate::error::InstallError;
use crate::shipped::{Kind, RawFile};
use crate::tenant::manifest_sha256;

/// Raised with every change to what the data half writes for the same target, so every tenant runs
/// it once more after an upgrade of the framework.
pub const SYNC_VERSION: u32 = 1;

/// The code part of the key: this crate's version and [`SYNC_VERSION`].
#[must_use]
pub fn code() -> String {
    format!("{}+{SYNC_VERSION}", env!("CARGO_PKG_VERSION"))
}

/// The key of a run's target for the data half; `code` is [`code`] outside tests.
///
/// # Errors
/// `ZN-M079` when a manifest or the sweep schedule cannot be read.
pub fn key(
    code: &str,
    target: &[Manifest],
    shipped: &[RawFile],
    demo: bool,
) -> Result<String, InstallError> {
    let mut h = Sha256::new();
    let mut part = |bytes: &[u8]| {
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    part(b"zn_tenant_sync 1");
    part(code.as_bytes());
    part(if demo { b"demo" } else { b"data" });
    let sweep = zn_jobs::sweep_schedule().map_err(|e| InstallError::Record(e.to_string()))?;
    part(sweep.name.as_bytes());
    part(sweep.cron_text.as_bytes());
    let mut modules: Vec<(&str, String)> = target
        .iter()
        .map(|m| Ok((m.module.name.as_str(), manifest_sha256(m)?)))
        .collect::<Result<_, InstallError>>()?;
    modules.sort_unstable();
    part(&(modules.len() as u64).to_le_bytes());
    for (name, sha) in &modules {
        part(name.as_bytes());
        part(sha.as_bytes());
    }
    let mut files: Vec<(String, &str)> = shipped
        .iter()
        .filter(|f| demo || f.kind == Kind::Data)
        .map(|f| (f.path(), f.text.as_str()))
        .collect();
    files.sort_unstable();
    part(&(files.len() as u64).to_le_bytes());
    for (path, text) in &files {
        part(path.as_bytes());
        part(text.as_bytes());
    }
    Ok(h.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
            out
        }))
}

#[cfg(test)]
mod tests;
