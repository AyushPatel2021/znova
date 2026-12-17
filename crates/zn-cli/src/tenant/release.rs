//! `zn tenant release <host> --reason <text>`: an operator releases the install hold of a tenant
//! (`docs/decisions.md` section 5 "Releasing a hold"), when only a new release fixes what holds it
//! and that release would otherwise be refused (`ZN-M091`).
//!
//! The reason and the operator (`$USER` on this machine; unset or empty is refused) are checked
//! before anything connects; then the host's tenant is looked up on the control connection and the
//! install executor releases the hold ([`zn_install::Executor::release_hold`]): only between
//! install runs and once the framework migration that records releases is applied (the migration
//! lock is tried once and the ledger read, `ZN-M134`), and as the application role in one
//! transaction of that tenant, which writes the audit record and marks the hold released. The tenant stays
//! refused on every channel until the next install run moves it (`zn migrate`, or a server's
//! start).

use std::io::Write;

use zn_install::{Executor, Release, Released};

use super::ReleaseRequest;
use super::bootstrap::hostname;
use crate::Env;
use crate::database::{config, control, pool};
use crate::error::CliError;

/// Releases the hold of `request.host`'s tenant.
///
/// # Errors
/// `ZN-M133` for an empty or too long reason or an unset `USER`, `ZN-C711` for a control character in
/// either, `ZN-C707` for a host without an active tenant,
/// `ZN-M132` for a tenant not held or already released, `ZN-M134` during an install run or before `zn migrate`, and the
/// errors of configuration and the database.
pub async fn release(env: &Env, request: &ReleaseRequest) -> Result<Released, CliError> {
    // The operator is `$USER`, required: an audit record names a person.
    let Some(user) = env.var("USER").filter(|u| !u.trim().is_empty()) else {
        return Err(zn_install::InstallError::ReleaseText {
            what: "operator ($USER)",
            chars: 0,
        }
        .into());
    };
    plain("operator ($USER)", &user)?;
    plain("reason (--reason)", &request.reason)?;
    let release = Release::new(
        &format!("{} on {}", user.trim(), hostname()),
        &request.reason,
    )?;
    let config = config(env)?;
    let owner = crate::database::owner(&config, "tenant release")?;
    let control = control(&config).await?;
    zn_server::check_isolation(&control, &config.app_role).await?;
    let host = request.host.as_str();
    let Some(tenant) = control.tenant_for_host(host).await? else {
        return Err(CliError::Tenant(format!(
            "no active tenant has the host {host}"
        )));
    };
    let db = pool(&config).await?;
    zn_server::startup::check_pool(&db, &config.app_role).await?;
    let executor = Executor::new(owner, config.app_role.clone(), db);
    Ok(executor.release_hold(tenant, &release).await?)
}

/// What `zn tenant release` prints: the hold released, its audit record, and what happens next.
///
/// # Errors
/// `ZN-C710`.
pub fn write_released(
    out: &mut dyn Write,
    host: &str,
    released: &Released,
) -> Result<(), CliError> {
    writeln!(
        out,
        "tenant {} ({host}): hold released at {} as database role {}, audit record {}",
        released.hold.tenant.0, released.released_at, released.released_as, released.record
    )?;
    writeln!(
        out,
        "it was held since {}: {}",
        released.held_at,
        printable(&released.hold.message)
    )?;
    writeln!(
        out,
        "the tenant stays refused until the next install run moves it: deploy the fix with zn \
         migrate (a new target is no longer refused with ZN-M091 for this tenant), or restart the \
         server"
    )?;
    Ok(())
}

/// Refuses a control or invisible character in `text`, which goes into the audit record and the
/// operator's output, so no line of either can be forged, hidden or reordered (rule 19): a control
/// character (a newline, a carriage return, an escape), the line and paragraph separators (U+2028,
/// U+2029) and the format characters (`zn_runtime::is_format`: bidi controls, zero-width characters,
/// the byte-order mark). The text itself is never echoed, only the character's code point.
///
/// # Errors
/// `ZN-C711`.
pub(super) fn plain(what: &str, text: &str) -> Result<(), CliError> {
    match text.chars().find(|c| hidden(*c)) {
        Some(c) => Err(CliError::Control(format!(
            "the {what} holds the control or invisible character U+{:04X}; give it as plain text on one line",
            u32::from(c)
        ))),
        None => Ok(()),
    }
}

/// A control or invisible character: a control character, the line and paragraph separators
/// (U+2028, U+2029) or a format character (`zn_runtime::is_format`). Such a character can forge, hide or
/// reorder a line of an audit record, a log or the terminal.
fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || zn_runtime::is_format(c)
}

/// `text` with every control or invisible character (`hidden`) written as `\u{..}`, so text `zn`
/// did not write itself (a hold's message, which can quote a module, `$USER` in a log line) stays
/// on its one line and shows what it holds. Everything else, quotes included, is kept as is.
pub(crate) fn printable(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(hidden) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if hidden(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}
