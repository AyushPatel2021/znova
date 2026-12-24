//! `zn passwords build|check`: the offline breached-password list (`docs/decisions.md` 7.9, item 3),
//! through `zn-auth`'s builder and checker. No SQL, no network: the list is built from hashes the
//! operator already has (`zn passwords fetch`, a later step, downloads them).
//!
//! - `build --from <dir|file> --out <file> [--min-count N] [--shard-entries N] [--source TEXT]`
//!   reads `SHA1HEX:COUNT` lines (a folder: its files in name order) and writes the filter file,
//!   renamed into place only when whole.
//! - `check <file>` verifies the header and the body's SHA-256 against the limits the server holds
//!   a file to (`ZN_BREACHED_MAX_BYTES`, `ZN_BREACHED_MAX_SHARDS`) and prints the count and age.

use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use zn_auth::breached::{self, BuildOptions, Built, Checked};

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io};

const BUILD_OPTS: &[Opt] = &[
    Opt::value("from"),
    Opt::value("out"),
    Opt::value("min-count"),
    Opt::value("shard-entries"),
    Opt::value("source"),
];

/// Seconds in a day, for the age `check` prints.
const DAY: u64 = 86_400;

/// `zn passwords <subcommand>`.
///
/// # Errors
/// `ZN-C701` for a usage error, `ZN-H430` for a bad limit setting, `ZN-A624` for a bad input line,
/// `ZN-A627` for any other failed build and `ZN-A622` for a list that fails its check.
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    match rest.split_first() {
        Some((c, rest)) if c == "build" => {
            let (from, out, options) = parse_build(rest, env)?;
            let target = out.clone();
            let built = blocking(move || breached::build(&from, &out, &options)).await?;
            write_built(io.out, &target, &built)?;
            Ok(0)
        }
        Some((c, rest)) if c == "check" => {
            let a = args::parse(rest, &[], "passwords check")?;
            a.at_most(1, "passwords check")?;
            let path = a.positional.first().ok_or_else(|| {
                CliError::Usage("zn passwords check needs the list file's path".to_owned())
            })?;
            let path = env.path(path);
            let settings = zn_server::config::breached_limits(&|k: &str| env.var(k))?;
            let file = path.clone();
            let checked = blocking(move || breached::check(&file, &settings)).await?;
            write_checked(io.out, &path, &checked, now())?;
            Ok(0)
        }
        Some((other, _)) => Err(CliError::Usage(format!(
            "unknown passwords subcommand {other:?}; expected build or check"
        ))),
        None => Err(CliError::Usage(
            "zn passwords needs a subcommand: build or check".to_owned(),
        )),
    }
}

/// The input, output and options of `zn passwords build`.
///
/// # Errors
/// `ZN-C701` for a missing or malformed option.
pub fn parse_build(
    rest: &[String],
    env: &Env,
) -> Result<(std::path::PathBuf, std::path::PathBuf, BuildOptions), CliError> {
    let a = args::parse(rest, BUILD_OPTS, "passwords build")?;
    a.at_most(0, "passwords build")?;
    let from = a.required("from", "passwords build")?;
    let out = a.required("out", "passwords build")?;
    let mut options = BuildOptions {
        source: a.value("source").unwrap_or(from).to_owned(),
        ..BuildOptions::default()
    };
    if let Some(v) = a.value("min-count") {
        options.min_count = number(v, "min-count")?;
    }
    if let Some(v) = a.value("shard-entries") {
        options.shard_entries = usize::try_from(number(v, "shard-entries")?)
            .map_err(|_| CliError::Usage("--shard-entries is too large".to_owned()))?;
    }
    Ok((env.path(from), env.path(out), options))
}

/// `value` of `--name` as a whole number.
fn number(value: &str, name: &str) -> Result<u64, CliError> {
    value
        .parse()
        .map_err(|_| CliError::Usage(format!("--{name} expects a whole number, got {value:?}")))
}

/// Runs `work` on the blocking pool: a build reads and hashes gigabytes.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, zn_auth::AuthError> + Send + 'static,
) -> Result<T, CliError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(CliError::from),
        Err(e) => Err(CliError::Spawn(format!(
            "the passwords task stopped: {}",
            zn_sql::task::stopped(&e)
        ))),
    }
}

/// The line `build` prints.
///
/// # Errors
/// `ZN-C710` when the output cannot be written.
pub fn write_built(out: &mut dyn Write, path: &Path, built: &Built) -> Result<(), CliError> {
    writeln!(
        out,
        "breached list written: {}: {} entries in {} shard(s), {} bytes ({} lines read, {} kept)",
        path.display(),
        built.entries,
        built.shards,
        built.bytes,
        built.lines,
        built.kept
    )?;
    Ok(())
}

/// The line `check` prints, its age taken at `now` (Unix seconds).
///
/// # Errors
/// `ZN-C710` when the output cannot be written.
pub fn write_checked(
    out: &mut dyn Write,
    path: &Path,
    checked: &Checked,
    now: u64,
) -> Result<(), CliError> {
    let days = now.saturating_sub(checked.built_at) / DAY;
    writeln!(
        out,
        "breached list verified: {}: {} entries in {} shard(s), {} bytes, built {} day(s) ago \
         (Unix time {}), source {:?}",
        path.display(),
        checked.entries,
        checked.shards,
        checked.bytes,
        days,
        checked.built_at,
        checked.source
    )?;
    Ok(())
}

/// The current Unix time in seconds (0 before 1970: the age then reads as 0 days).
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
