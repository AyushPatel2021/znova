//! Removing test databases left behind by earlier runs. Runs under the build lock, once per process.

use std::sync::atomic::{AtomicBool, Ordering};

use zn_sql::Ident;
use zn_sql::admin::Admin;

use crate::TestkitError;

/// Templates unused for this long are dropped.
const TEMPLATE_TTL_SECS: u64 = 3 * 24 * 3600;

static DONE: AtomicBool = AtomicBool::new(false);

/// What a database name says about its owner.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `zn_t_<prefix>_<pid>_<n>`: a clone made by process `pid`.
    Clone {
        pid: u32,
    },
    /// `zn_t_<prefix>_tpl_<16 hex>`.
    Template,
    Other,
}

pub(crate) fn classify(name: &str) -> Kind {
    let Some(rest) = name.strip_prefix("zn_t_") else {
        return Kind::Other;
    };
    let mut parts = rest.rsplitn(3, '_');
    let (Some(last), Some(middle), Some(head)) = (parts.next(), parts.next(), parts.next()) else {
        return Kind::Other;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if middle == "tpl" && last.len() == 16 && last.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Kind::Template;
    }
    if digits(last)
        && digits(middle)
        && !head.is_empty()
        && let Ok(pid) = middle.parse()
    {
        return Kind::Clone { pid };
    }
    Kind::Other
}

/// Whether process `pid` still runs on this machine. Where that cannot be told, assume it does, so
/// nothing in use is ever dropped.
pub(crate) fn alive(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    } else {
        true
    }
}

/// The sweep decision for one database.
pub(crate) fn stale(kind: &Kind, stamp: Option<u64>, now: u64, me: u32) -> bool {
    match kind {
        Kind::Clone { pid } => *pid != me && !alive(*pid),
        // Under the build lock, an unstamped template is a build that never finished.
        Kind::Template => stamp.is_none_or(|t| now.saturating_sub(t) > TEMPLATE_TTL_SECS),
        Kind::Other => false,
    }
}

pub(crate) async fn once(admin: &Admin, current: &Ident, now: u64) -> Result<(), TestkitError> {
    if DONE.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let me = std::process::id();
    for name in admin.databases("zn_t_").await? {
        if name == current.as_str() {
            continue;
        }
        // Not a name this kit makes.
        let Ok(id) = Ident::new(&name) else {
            continue;
        };
        let kind = classify(&name);
        let stamp = match kind {
            Kind::Template => admin.stamped(&id).await?,
            _ => None,
        };
        if stale(&kind, stamp, now, me) {
            // Never forced: a database someone is still connected to is skipped (SQLSTATE 55006).
            admin.drop_database_if_unused(&id).await?;
        }
    }
    Ok(())
}
