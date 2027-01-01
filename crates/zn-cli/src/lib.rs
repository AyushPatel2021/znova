//! `zn`, the znova command line (`docs/structure.md` section 7).
//!
//! Every command is a library call, so tests run them in-process: [`run`] takes the arguments, an
//! [`Env`] (working folder and environment) and the two output streams, and returns the exit status.
//! Commands only orchestrate: checks come from `zn-engine`, installs from `zn-install`, plans from
//! `zn-schema`, the server from `zn-server`, logic from `zn-runtime`; module builds and test bundles
//! from the SDK (Node.js). No SQL is built here.
//!
//! - [`scaffold`]: `zn new module|model`.
//! - [`build`]: `zn build`, the SDK's zn-build on the pinned Node.js ([`node`]).
//! - [`check`]: `zn check`, the engine's checks plus the bundle loaded in `QuickJS`.
//! - [`logic_test`]: `zn test`, the module's logic tests in `QuickJS` against its bundle.
//! - [`database`]: `zn plan`, `zn migrate`, `zn serve`.
//! - [`tenant`]: `zn tenant create`, a tenant with its first administrator.
//! - [`maintain`]: `zn maintain`, time partitions made ahead and dropped past their retention.
//! - [`secret`]: `zn secret keygen|set|list|delete`, the master key file and a tenant's secrets.
//! - [`audit`]: `zn audit verify`, the hash-chained audit log checked, optionally against an anchor.
//! - [`passwords`]: `zn passwords build|check`, the offline breached-password list.
//! - [`jobs`]: `zn jobs requeue`, dead jobs made `ready` again in place, audited per page.
#![forbid(unsafe_code)]

pub mod args;
pub mod build;
pub mod check;
pub mod database;
pub mod error;
pub mod help;
pub mod logic_test;
pub mod modules;
pub mod node;
pub mod scaffold;
pub mod tenant;

// Appended: `zn maintain` (docs/decisions.md 7.7).
pub mod maintain;
// Appended: stored secrets.
pub mod secret;
// Appended: `zn audit verify` (docs/decisions.md 7.7).
pub mod audit;
// Appended: the breached-password list (docs/decisions.md 7.9).
pub mod passwords;
// Appended: the operator every audit record names (docs/decisions.md 7.7).
mod operator;
// Appended: `zn jobs requeue` (docs/decisions.md 2.3 "Requeue of a dead job").
pub mod jobs;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use zn_server::stop::Ended;

pub use error::CliError;

/// The working folder and environment a command sees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    cwd: PathBuf,
    vars: BTreeMap<String, String>,
}

impl Env {
    /// `cwd` with exactly `vars` (tests).
    #[must_use]
    pub fn new(cwd: PathBuf, vars: BTreeMap<String, String>) -> Self {
        Self { cwd, vars }
    }

    /// The process's working folder and environment (variables that are not UTF-8 are left out).
    ///
    /// # Errors
    /// `ZN-C710` when the working folder cannot be read.
    pub fn from_process() -> Result<Self, CliError> {
        Ok(Self {
            cwd: std::env::current_dir()?,
            vars: std::env::vars().collect(),
        })
    }

    #[must_use]
    pub fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }

    /// Every variable, for a child process.
    pub fn vars(&self) -> impl Iterator<Item = (&String, &String)> {
        self.vars.iter()
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// `path` resolved against the working folder.
    #[must_use]
    pub fn path(&self, path: &str) -> PathBuf {
        self.cwd.join(path)
    }

    /// The folders of `ZN_MODULE_PATH` (`:`-separated, empty entries skipped), resolved against the
    /// working folder.
    #[must_use]
    pub fn module_path(&self) -> Vec<PathBuf> {
        self.var("ZN_MODULE_PATH")
            .unwrap_or_default()
            .split(':')
            .filter(|p| !p.is_empty())
            .map(|p| self.path(p))
            .collect()
    }
}

/// Where a command writes: its result on `out`, diagnostics on `err`.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// Runs `zn` with `args` (without the program name); returns the exit status: 0 success, 1 failure
/// (an error, an error finding, a failed test), 2 a usage error. Errors are written to `io.err`.
pub async fn run(args: &[String], env: &Env, io: &mut Io<'_>) -> u8 {
    run_to_end(args, env, io).await.0
}

/// [`run`], with how the server ended when the command ran one (`zn serve`): the binary ends the
/// async runtime with it, as the server binary does (`zn_server::stop::Ended::close`).
pub async fn run_to_end(args: &[String], env: &Env, io: &mut Io<'_>) -> (u8, Option<Ended>) {
    let mut ended = None;
    let status = match dispatch(args, env, io, &mut ended).await {
        Ok(status) => status,
        Err(e) => {
            // Nothing else can be done when the error stream is closed too.
            let _ = writeln!(io.err, "{e}");
            e.status()
        }
    };
    (status, ended)
}

async fn dispatch(
    args: &[String],
    env: &Env,
    io: &mut Io<'_>,
    ended: &mut Option<Ended>,
) -> Result<u8, CliError> {
    let (command, rest) = match args.split_first() {
        Some((c, rest)) => (c.as_str(), rest),
        None => ("help", &[][..]),
    };
    let help = |text: &str, io: &mut Io<'_>| -> Result<u8, CliError> {
        io.out.write_all(text.as_bytes())?;
        Ok(0)
    };
    if args::wants_help(rest) && command != "build" {
        return help(topic(command)?, io);
    }
    match command {
        "help" | "--help" | "-h" => match rest.first() {
            Some(c) => help(topic(c)?, io),
            None => help(help::MAIN, io),
        },
        "new" => scaffold::run(rest, env, io),
        "build" => {
            if args::wants_help(rest.get(..1).unwrap_or_default()) {
                return help(help::BUILD, io);
            }
            build::run(rest, env, io)
        }
        "check" => check::run(rest, env, io),
        "test" => logic_test::run(rest, env, io),
        "plan" => database::plan(rest, env, io).await,
        "migrate" => database::migrate(rest, env, io).await,
        "serve" => {
            // What a refused start leaves; replaced once the server ended.
            *ended = Some(Ended::Starting);
            *ended = Some(database::serve(rest, env).await?);
            Ok(0)
        }
        "tenant" => tenant::run(rest, env, io).await,
        "maintain" => maintain::run(rest, env, io).await,
        "secret" => {
            let stdin = std::io::stdin();
            let terminal = std::io::IsTerminal::is_terminal(&stdin);
            secret::run_on(rest, env, io, &mut stdin.lock(), terminal).await
        }
        "audit" => audit::run(rest, env, io).await,
        "passwords" => passwords::run(rest, env, io).await,
        "jobs" => jobs::run(rest, env, io).await,
        other => Err(CliError::Usage(format!(
            "unknown command {other:?}; run zn help for the list"
        ))),
    }
}

/// The help text of `command`.
fn topic(command: &str) -> Result<&'static str, CliError> {
    Ok(match command {
        "help" | "--help" | "-h" => help::MAIN,
        "new" => help::NEW,
        "build" => help::BUILD,
        "check" => help::CHECK,
        "test" => help::TEST,
        "plan" => help::PLAN,
        "migrate" => help::MIGRATE,
        "serve" => help::SERVE,
        "tenant" => help::TENANT,
        "maintain" => help::MAINTAIN,
        "secret" => help::SECRET,
        "audit" => help::AUDIT,
        "passwords" => help::PASSWORDS,
        "jobs" => help::JOBS,
        other => {
            return Err(CliError::Usage(format!(
                "unknown command {other:?}; run zn help for the list"
            )));
        }
    })
}

// ── How zn logs | review 2026-12-19 ──

/// The settings `zn serve` logs with, so it logs the way the server binary does: through the
/// bounded log queue in `ZN_LOG_FORMAT` at `ZN_LOG` (`zn_server::logging::start`), flushed before
/// the process exits. `None` for every other command, which writes plain text lines to stderr.
///
/// # Errors
/// `ZN-H430` naming the first bad variable of `zn serve`'s settings. `main` does not report it:
/// it logs plain lines and `zn serve` reports the same error with its code.
pub fn serve_logs(
    args: &[String],
    env: &Env,
) -> Result<Option<zn_server::config::Config>, CliError> {
    if args.first().is_none_or(|c| c != "serve") {
        return Ok(None);
    }
    database::config(env).map(Some)
}

#[cfg(test)]
mod tests;
