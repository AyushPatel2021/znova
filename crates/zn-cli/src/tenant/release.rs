//! `zn tenant release <host> --reason <text>`: an operator releases the install hold of a tenant
//! (`docs/decisions.md` section 5 "Releasing a hold"), when only a new release fixes what holds it
//! and that release would otherwise be refused (`ZN-M091`).
//!
//! The reason and the operator (`$USER` on this machine) are checked before anything connects;
//! then the host's tenant is looked up on the control connection and the install executor
//! releases the hold ([`zn_install::Executor::release_hold`]): only between install runs (the
//! migration lock is tried once, `ZN-M134`), and as the application role in one transaction of
//! that tenant, which marks the hold released and writes the audit record. The tenant stays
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
/// `ZN-M133` for an empty or too long reason, `ZN-C707` for a host without an active tenant,
/// `ZN-M132` for a tenant not held or already released, `ZN-M134` during an install run, and the
/// errors of configuration and the database.
pub async fn release(env: &Env, request: &ReleaseRequest) -> Result<Released, CliError> {
    let by = format!(
        "{} on {}",
        env.var("USER").unwrap_or_else(|| "unknown".to_owned()),
        hostname()
    );
    let release = Release::new(&by, &request.reason)?;
    let config = config(env)?;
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
    let executor = Executor::new(
        config.admin_database_url.clone(),
        config.app_role.clone(),
        db,
    );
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
        "tenant {} ({host}): hold released at {}, audit record {}",
        released.hold.tenant.0, released.released_at, released.record
    )?;
    writeln!(
        out,
        "it was held since {}: {}",
        released.held_at, released.hold.message
    )?;
    writeln!(
        out,
        "the tenant stays refused until the next install run moves it: deploy the fix with zn \
         migrate (a new target is no longer refused with ZN-M091 for this tenant), or restart the \
         server"
    )?;
    Ok(())
}
