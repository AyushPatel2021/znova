//! `zn jobs requeue <host> (--id N | --kind K [--after N]) [--dry-run] [--json]`: an operator makes
//! dead jobs of a tenant `ready` again in place (docs/decisions.md 2.3 "Requeue of a dead job").
//!
//! Before anything connects: the arguments, the operator every audit record names, the page setting
//! (`ZN_JOBS_REQUEUE_PAGE`) and whether a page's largest record fits `ZN_AUDIT_BODY_BYTES`
//! (`ZN-J844`). Then, once per command: the installed release, read as `zn serve` reads it without
//! migrating (`zn_server::schema::check`: one statement on the control role, never the owner;
//! `ZN_MODULE_PATH` must be that release), the host's tenant on the control connection, its holds
//! and the suspended tenants, and the tenant's admission as on every channel.
//! The kinds are those of the `Handlers` the server's worker builds over the installed registry
//! (`zn_server::jobs::handlers`). The pages themselves run as the application role, one transaction
//! of the tenant each with its `job.requeue` record ([`zn_jobs::requeue`]), on the request writers'
//! statement and lock bounds whatever the pool's lane; each page is printed as soon as it ends, so a
//! stopped run resumes with `--after <last id>`.

use std::fmt::Write as _;
use std::io::Write;
use std::ops::ControlFlow;
use std::time::Duration;

use serde_json::{Value, json};
use zn_auth::{AuthConfig, BreachedFile};
use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_install::State;
use zn_jobs::{Requeue, RequeuePage, Requeued};
use zn_server::admission::{Holds, tenant_admission};
use zn_server::config::Config;
use zn_server::schema::Check;
use zn_server::state::AppState;
use zn_sql::Opening;
use zn_sql::audit::Via;
use zn_sql::control::Control;
use zn_sql::queue::RequeueScope;

use crate::args::{self, Opt};
use crate::database::{config, control, pool};
use crate::error::CliError;
use crate::tenant::release::{plain, printable};
use crate::{Env, Io};

const REQUEUE_OPTS: &[Opt] = &[
    Opt::value("id"),
    Opt::value("kind"),
    Opt::value("after"),
    Opt::switch("dry-run"),
    Opt::switch("json"),
];

/// What `zn jobs requeue` is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequeueRequest {
    pub host: String,
    pub scope: RequeueScope,
    /// `--after`: by kind, the page starts after this id.
    pub after: i64,
    pub dry_run: bool,
    pub json: bool,
}

/// `zn jobs <subcommand>`.
///
/// # Errors
/// `ZN-C701` and the errors of [`requeue`].
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    match rest.split_first() {
        Some((c, rest)) if c == "requeue" => {
            let request = parse_requeue(rest)?;
            requeue(env, &request, io).await?;
            Ok(0)
        }
        Some((other, _)) => Err(CliError::Usage(format!(
            "zn jobs {other:?}: expected requeue"
        ))),
        None => Err(CliError::Usage(
            "zn jobs needs a subcommand: requeue; see zn jobs --help".to_owned(),
        )),
    }
}

/// The arguments of `zn jobs requeue`.
///
/// # Errors
/// `ZN-C701` without the host, with neither or both of `--id` and `--kind`, `--after` without
/// `--kind`, or an id that is no positive whole number; `ZN-C707` for a host that is not one;
/// `ZN-C711` for a kind holding a control or invisible character.
pub fn parse_requeue(rest: &[String]) -> Result<RequeueRequest, CliError> {
    let a = args::parse(rest, REQUEUE_OPTS, "jobs requeue")?;
    a.at_most(1, "jobs requeue")?;
    let given = a
        .positional
        .first()
        .ok_or_else(|| CliError::Usage("zn jobs requeue needs the tenant's host".to_owned()))?;
    let host = crate::tenant::host(given)?;
    let scope = match (a.value("id"), a.value("kind")) {
        (Some(id), None) => {
            if a.value("after").is_some() {
                return Err(CliError::Usage(
                    "--after goes with --kind: a requeue by --id is one job".to_owned(),
                ));
            }
            RequeueScope::Id(number("--id", id, 1)?)
        }
        (None, Some(kind)) => {
            if kind.trim().is_empty() {
                return Err(CliError::Usage("--kind needs a job kind".to_owned()));
            }
            plain("kind (--kind)", kind)?;
            RequeueScope::Kind(kind.to_owned())
        }
        _ => {
            return Err(CliError::Usage(
                "zn jobs requeue takes exactly one of --id <job id> and --kind <kind>".to_owned(),
            ));
        }
    };
    let after = match a.value("after") {
        Some(after) => number("--after", after, 0)?,
        None => 0,
    };
    Ok(RequeueRequest {
        host,
        scope,
        after,
        dry_run: a.switch("dry-run"),
        json: a.switch("json"),
    })
}

/// `text` as a whole number of at least `least`.
fn number(option: &str, text: &str, least: i64) -> Result<i64, CliError> {
    match text.trim().parse::<i64>() {
        Ok(n) if n >= least => Ok(n),
        _ => Err(CliError::Usage(format!(
            "{option} takes a whole number of at least {least}, not {:?}",
            text.chars().take(32).collect::<String>()
        ))),
    }
}

/// Requeues the dead jobs `request` names, page after page, printing each page as it ends.
///
/// # Errors
/// `ZN-J844` before connecting; `ZN-C708` for a `ZN_MODULE_PATH` that is not the installed release;
/// `ZN-C707` for a host without an active tenant; the admission's code for a held or suspended
/// tenant; `ZN-J840` to `ZN-J845` from a page (the pages before it stay done and printed); and the
/// errors of configuration and the database.
pub async fn requeue(env: &Env, request: &RequeueRequest, io: &mut Io<'_>) -> Result<(), CliError> {
    // Before anything connects: the operator, the page setting and the largest record of a page.
    let operator = crate::operator::operator(env)?;
    let via = Via::cli(&operator)?;
    let config = config(env)?;
    let page = RequeuePage::from_vars(|k| env.var(k))?;
    zn_jobs::requeue_body(&via, &request.scope, page, config.audit.body)?;
    let modules = zn_install::load_path(&config.module_path)?;
    let manifests: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
    let control = control(&config).await?;
    let db = pool(&config).await?;
    zn_server::startup::check_pool(&db, &config.app_role).await?;
    let installed = installed(&config, &control, &manifests).await?;
    let host = request.host.as_str();
    let Some(tenant) = control.tenant_for_host(host).await? else {
        return Err(CliError::Tenant(format!(
            "no active tenant has the host {host}"
        )));
    };
    let registry = Registry::load(&installed.target, &installed.catalog()?)
        .map_err(zn_install::InstallError::Manifests)?;
    let state = AppState::new(
        db.clone(),
        control,
        registry,
        Duration::ZERO,
        Holds::new(zn_install::held(&db, &[tenant]).await?, 1),
    );
    zn_server::suspended::start(&state, config.suspended_read)
        .await
        .map(drop)
        .map_err(zn_server::StartError::Suspended)?;
    tenant_admission(&state, tenant)?;
    // The worker's own kinds; the sweep's sign-in settings are never used here.
    let auth = AuthConfig {
        breached: BreachedFile::Off,
        ..AuthConfig::default()
    };
    let handlers = zn_server::jobs::handlers(&state, auth, config.jobs_sweep);
    let ask = Requeue {
        tenant,
        scope: &request.scope,
        after: request.after,
        page,
        keep: config.jobs_sweep.keep_dead,
        bounds: Opening {
            statement: Some(config.write_statement),
            lock: Some(config.write_lock),
            ..Opening::default()
        },
        actor: None,
        via: &via,
        body_limit: config.audit.body,
        dry_run: request.dry_run,
    };
    // Each page printed as it ends; output that fails stops the run before the next page.
    let (mut n, mut failed) = (0_u64, None);
    let totals = zn_jobs::requeue_run(&db, &handlers, &ask, &mut |done| {
        n += 1;
        let written = if request.json {
            writeln!(io.out, "{}", answer(done)).map_err(CliError::from)
        } else {
            write_page(io.out, n, done, request.dry_run)
        };
        match written {
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => {
                failed = Some(e);
                ControlFlow::Break(())
            }
        }
    })
    .await?;
    if let Some(e) = failed {
        return Err(e);
    }
    let (pages, taken, left) = (totals.pages, totals.taken, totals.left);
    if request.json {
        writeln!(
            io.out,
            "{}",
            json!({"pages": pages, "taken": taken, "left": left, "dry_run": request.dry_run})
        )?;
    } else {
        let verb = if request.dry_run {
            "would requeue"
        } else {
            "requeued"
        };
        writeln!(
            io.out,
            "tenant {} ({host}): {verb} {taken} dead job(s) in {pages} page(s), left {left}",
            tenant.0
        )?;
    }
    Ok(())
}

/// One page as the admin route answers it: the taken ids, the left ids with their codes, the next
/// cursor, whether more may follow, the record's `seq`, the kind and the retries. Never a payload.
#[must_use]
pub fn answer(done: &Requeued) -> Value {
    let left: Vec<Value> = done
        .left
        .iter()
        .map(|l| json!({"id": l.id, "code": l.code, "why": l.why}))
        .collect();
    json!({
        "taken": done.taken,
        "left": left,
        "next": done.last,
        "more": done.more,
        "record": done.record,
        "kind": done.kind,
        "retries": done.retries,
    })
}

/// One page's line: `page N: requeued C (ids A..B), left L, next --after B, audit record S`, then
/// each left job with its code and why.
///
/// # Errors
/// `ZN-C710`.
pub fn write_page(
    out: &mut dyn Write,
    n: u64,
    done: &Requeued,
    dry_run: bool,
) -> Result<(), CliError> {
    let verb = if dry_run { "would requeue" } else { "requeued" };
    let mut line = format!("page {n}: {verb} {}", done.taken.len());
    if let (Some(first), Some(last)) = (done.taken.iter().min(), done.taken.iter().max()) {
        let _ = write!(line, " (ids {first}..{last})");
    }
    let _ = write!(line, ", left {}", done.left.len());
    match (done.more, done.last) {
        (true, Some(last)) => {
            let _ = write!(line, ", next --after {last}");
        }
        _ => line.push_str(", last page"),
    }
    match (dry_run, done.record) {
        (true, _) => line.push_str(", dry run: nothing changed"),
        (false, Some(seq)) => {
            let _ = write!(line, ", audit record {seq}");
        }
        (false, None) => line.push_str(", no audit record"),
    }
    if done.retries > 0 {
        let _ = write!(line, ", after {} retries", done.retries);
    }
    writeln!(out, "{line}")?;
    for l in &done.left {
        writeln!(
            out,
            "  job {} left dead: {}: {}",
            l.id,
            l.code,
            printable(&l.why)
        )?;
    }
    Ok(())
}

/// The installed release, read as `zn serve` reads it without migrating: one statement on the
/// control role, never the owner (rule 19). Only that release's kinds are requeued, so
/// `ZN_MODULE_PATH` must be exactly that release.
///
/// # Errors
/// `ZN-C708` when the release cannot be read as the one on `ZN_MODULE_PATH` or differs from it.
async fn installed(
    config: &Config,
    control: &Control,
    manifests: &[Manifest],
) -> Result<State, CliError> {
    let ids = zn_server::migrate::ids(&crate::database::lists(config)?);
    let installed = match zn_server::schema::check(control, &ids, manifests).await {
        Check::Ready(served) => served.state,
        Check::Behind(why) | Check::Failed(why) => {
            return Err(CliError::Bootstrap(format!(
                "the installed release cannot be read as the one on ZN_MODULE_PATH: {why}"
            )));
        }
    };
    crate::tenant::bootstrap::release_matches(&installed.target, manifests)?;
    Ok(installed)
}

#[cfg(test)]
mod tests;
