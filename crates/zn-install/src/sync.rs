//! Tenants already up to date (`docs/decisions.md` section 5 "Tenants already up to date"): the key of
//! everything a tenant's data half reads besides the tenant's own rows, so a run moves only the tenants
//! whose last finished target had another key.
//!
//! The key is the SHA-256 of, each part length-prefixed so no two inputs run together:
//!
//! - the code ([`code`]): this crate's version, the SHA-256 of the data half's own sources
//!   ([`SOURCES`], compiled in, and the statement texts it sends through `zn_sql::queue`), so any
//!   change to the code that writes role records, schedule states, shipped data, recomputes, holds or
//!   `zn_module` records moves every tenant once more without anyone remembering to, and
//!   [`SYNC_VERSION`], raised by hand only for a change elsewhere (another crate) that changes what
//!   the data half writes for the same target;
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

/// Raised by hand with a change outside [`SOURCES`] (another crate's code the data half calls) that
/// changes what it writes for the same target, so every tenant runs it once more after an upgrade of
/// the framework. A change inside [`SOURCES`] needs nothing: it changes the key by itself.
pub const SYNC_VERSION: u32 = 3;

/// The data half's own sources, by path under `src/`, compiled in: every file whose code decides what
/// a tenant's data half writes. A test fails on a file of this crate that is neither here nor in
/// `tests::OUTSIDE` (with the reason it writes nothing a tenant keeps), so a new file is never
/// forgotten.
pub const SOURCES: [(&str, &str); 13] = [
    ("cascade.rs", include_str!("cascade.rs")),
    ("hold.rs", include_str!("hold.rs")),
    ("lib.rs", include_str!("lib.rs")),
    ("recompute.rs", include_str!("recompute.rs")),
    ("record.rs", include_str!("record.rs")),
    ("roles.rs", include_str!("roles.rs")),
    ("shipped.rs", include_str!("shipped.rs")),
    ("shipped/check.rs", include_str!("shipped/check.rs")),
    ("shipped/load.rs", include_str!("shipped/load.rs")),
    ("shipped/store.rs", include_str!("shipped/store.rs")),
    ("shipped/value.rs", include_str!("shipped/value.rs")),
    ("tenant.rs", include_str!("tenant.rs")),
    ("money.rs", include_str!("money.rs")),
];

/// The code part of the key: this crate's version, [`SYNC_VERSION`] and the SHA-256 of [`SOURCES`]
/// and of the statements the data half sends through `zn_sql::queue`.
#[must_use]
pub fn code() -> String {
    let mut h = Sha256::new();
    let statements = zn_sql::queue::install_statements();
    for (path, text) in SOURCES
        .iter()
        .copied()
        .chain(statements.iter().map(|s| ("zn_sql::queue", *s)))
    {
        length_prefixed(&mut h, path.as_bytes());
        length_prefixed(&mut h, text.as_bytes());
    }
    format!(
        "{}+{SYNC_VERSION}+{}",
        env!("CARGO_PKG_VERSION"),
        hex(&h.finalize())
    )
}

/// Feeds `bytes` to `h` after their length, so no two inputs run together.
fn length_prefixed(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

/// `bytes` in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(2 * bytes.len()), |mut out, b| {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
            out
        })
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
    let mut part = |bytes: &[u8]| length_prefixed(&mut h, bytes);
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
    Ok(hex(&h.finalize()))
}

#[cfg(test)]
mod tests;
