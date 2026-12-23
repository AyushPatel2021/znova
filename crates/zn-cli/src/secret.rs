//! `zn secret keygen|set|list|delete`: a deployment's master key file and a tenant's stored secrets
//! (`docs/decisions.md` section 7.6), through `zn-secret`. No SQL is built here.
//!
//! - `keygen <path>` writes a new key file (32 random bytes, mode 0600, never over a file).
//! - `set <host> <name> --origins O,.. --uses U,..` reads the value from standard input, never from
//!   the arguments (they show in the process list and the shell history), without one trailing
//!   newline; nothing of it is ever printed.
//! - `list <host> [--after NAME] [--limit N] [--json]` prints one page by name: names, origins,
//!   uses, when and by whom, never a value.
//! - `delete <host> <name>`.
//!
//! The database commands run as the server would serve the tenant: `ZN_KEY_FILE` loaded and checked
//! against its version's check value (`ZN-G840` without it, `ZN-G846` with a wrong one), which they
//! only read: only the server's start stores it, so with none stored yet they refuse (`ZN-G864`)
//! and the first command run with some other key file never fixes that key as the deployment's; the
//! application role isolated from the control tables, the host's tenant active (a suspended one is
//! no tenant, `ZN-C707`) and not held (`ZN-H426`). They write as the application role, so FORCE
//! row-level security applies. Who manages secrets: whoever holds the deployment's database and key
//! file credentials, the operator (`$USER` on this machine is recorded as `set_by`); the dedicated
//! right and the audit record come with the admin endpoints (decisions 7.6, a later slice).

use std::io::{Read, Write};

use serde_json::json;
use zn_secret::store::{self, Keys};
use zn_secret::{Name, NewSecret, Plain};
use zn_server::admission::Holds;
use zn_server::suspended::Suspended;
use zn_sql::Db;
use zn_sql::query::TenantId;

use crate::args::{self, Opt};
use crate::database::{config, control, pool};
use crate::error::CliError;
use crate::{Env, Io};

const SET_OPTS: &[Opt] = &[Opt::value("origins"), Opt::value("uses")];
const LIST_OPTS: &[Opt] = &[
    Opt::value("after"),
    Opt::value("limit"),
    Opt::switch("json"),
];

/// Names per page of `zn secret list` unless `--limit` says otherwise.
pub const LIST_PAGE: u32 = 100;
/// The most names `--limit` may ask for in one page (the list pages on; nothing is capped).
pub const LIST_PAGE_MAX: u32 = zn_sql::secret::MAX_SECRETS_LIMIT;

/// What `zn secret set` stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetRequest {
    pub host: String,
    pub name: String,
    pub origins: Vec<String>,
    pub uses: Vec<String>,
}

/// What `zn secret list` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRequest {
    pub host: String,
    pub after: String,
    pub limit: u32,
    pub json: bool,
}

/// `zn secret <subcommand>`; `input` is standard input (the value of `set`).
///
/// # Errors
/// `ZN-C701`, the `ZN-G` codes of `zn-secret` and the errors of configuration and the database.
pub async fn run(
    rest: &[String],
    env: &Env,
    io: &mut Io<'_>,
    input: &mut dyn Read,
) -> Result<u8, CliError> {
    match rest.split_first() {
        Some((c, rest)) if c == "keygen" => {
            let a = args::parse(rest, &[], "secret keygen")?;
            a.at_most(1, "secret keygen")?;
            let path = a.positional.first().ok_or_else(|| {
                CliError::Usage("zn secret keygen needs the key file's path".to_owned())
            })?;
            let path = env.path(path);
            zn_secret::keygen(&path)?;
            writeln!(
                io.out,
                "key file written: {} (32 bytes, mode 0600); set ZN_KEY_FILE to it and back it up \
                 apart from the database: losing it loses every stored secret",
                path.display()
            )?;
            Ok(0)
        }
        Some((c, rest)) if c == "set" => {
            let request = parse_set(rest)?;
            set(env, &request, input).await?;
            writeln!(
                io.out,
                "secret {} set for {} (origins {}; uses {})",
                request.name,
                request.host,
                request.origins.join(", "),
                request.uses.join(", ")
            )?;
            Ok(0)
        }
        Some((c, rest)) if c == "list" => {
            let request = parse_list(rest)?;
            let page = list(env, &request).await?;
            write_page(io.out, &request, &page)?;
            Ok(0)
        }
        Some((c, rest)) if c == "delete" => {
            let a = args::parse(rest, &[], "secret delete")?;
            a.at_most(2, "secret delete")?;
            let (Some(host), Some(name)) = (a.positional.first(), a.positional.get(1)) else {
                return Err(CliError::Usage(
                    "zn secret delete needs the tenant's host and the secret's name".to_owned(),
                ));
            };
            let host = tenant_host(host)?;
            delete(env, &host, name).await?;
            writeln!(io.out, "secret {name} deleted for {host}")?;
            Ok(0)
        }
        Some((other, _)) => Err(CliError::Usage(format!(
            "zn secret {other:?}: expected keygen, set, list or delete"
        ))),
        None => Err(CliError::Usage(
            "zn secret needs a subcommand: keygen, set, list or delete; see zn secret --help"
                .to_owned(),
        )),
    }
}

/// `given` as a stored host name (as `zn tenant` reads it).
fn tenant_host(given: &str) -> Result<String, CliError> {
    zn_sql::control::normal_host(given)
        .filter(|h| !h.contains(':'))
        .ok_or_else(|| {
            CliError::Tenant(format!(
                "{given:?} is not a host name: ASCII letters, digits, '-' and '.', no port"
            ))
        })
}

/// A comma-separated list, each entry trimmed, empty entries dropped.
fn list_of(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The arguments of `zn secret set`.
///
/// # Errors
/// `ZN-C701`; `ZN-C707` for a host that is not one.
pub fn parse_set(rest: &[String]) -> Result<SetRequest, CliError> {
    let a = args::parse(rest, SET_OPTS, "secret set")?;
    a.at_most(2, "secret set")?;
    let (Some(host), Some(name)) = (a.positional.first(), a.positional.get(1)) else {
        return Err(CliError::Usage(
            "zn secret set needs the tenant's host and the secret's name; the value comes on \
             standard input"
                .to_owned(),
        ));
    };
    Ok(SetRequest {
        host: tenant_host(host)?,
        name: name.clone(),
        origins: list_of(a.required("origins", "secret set")?),
        uses: list_of(a.required("uses", "secret set")?),
    })
}

/// The arguments of `zn secret list`.
///
/// # Errors
/// `ZN-C701` (a `--limit` outside 1 to 10,000); `ZN-C707` for a host that is not one.
pub fn parse_list(rest: &[String]) -> Result<ListRequest, CliError> {
    let a = args::parse(rest, LIST_OPTS, "secret list")?;
    a.at_most(1, "secret list")?;
    let host = a
        .positional
        .first()
        .ok_or_else(|| CliError::Usage("zn secret list needs the tenant's host".to_owned()))?;
    let limit = match a.value("limit") {
        None => LIST_PAGE,
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=LIST_PAGE_MAX).contains(n))
            .ok_or_else(|| {
                CliError::Usage(format!(
                    "--limit is a whole number from 1 to {LIST_PAGE_MAX} (names per page); got \
                     {text:?}"
                ))
            })?,
    };
    Ok(ListRequest {
        host: tenant_host(host)?,
        after: a.value("after").unwrap_or_default().to_owned(),
        limit,
        json: a.switch("json"),
    })
}

/// The value on `input`: at most `max` bytes after one trailing newline (`\n` or `\r\n`) is
/// dropped; more is refused without reading on (`ZN-G855`).
///
/// # Errors
/// `ZN-G855`; `ZN-C710` when standard input cannot be read.
pub fn read_value(input: &mut dyn Read, max: usize) -> Result<Plain, CliError> {
    // Two bytes more than the value may hold, for its newline, and one to see a value too long.
    let cap = max.saturating_add(3);
    let mut bytes = Vec::with_capacity(cap.min(1 << 16));
    let read = input
        .take(u64::try_from(cap).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes);
    // Owned by `Plain` from here on, so every path below wipes it.
    let mut value = Plain::new(bytes);
    read.map_err(|e| CliError::Io(format!("standard input: {e}")))?;
    let mut keep = value.len();
    if value.expose().ends_with(b"\r\n") {
        keep -= 2;
    } else if value.expose().ends_with(b"\n") {
        keep -= 1;
    }
    if keep != value.len() {
        value = Plain::new(value.expose().get(..keep).unwrap_or_default().to_vec());
    }
    if value.is_empty() || value.len() > max {
        return Err(zn_secret::SecretError::ValueSize {
            bytes: value.len(),
            max,
        }
        .into());
    }
    Ok(value)
}

/// The operator as recorded in `set_by`: `$USER on <host name>`, plain text only.
///
/// # Errors
/// `ZN-C711` for an unset, empty or non-plain `$USER`; `ZN-G880` when the record is too long.
fn operator(env: &Env) -> Result<String, CliError> {
    let Some(user) = env.var("USER").filter(|u| !u.trim().is_empty()) else {
        return Err(CliError::Control(
            "the operator ($USER) is unset or empty; a secret change records who made it"
                .to_owned(),
        ));
    };
    crate::tenant::release::plain("operator ($USER)", &user)?;
    set_by(user.trim(), &crate::tenant::bootstrap::hostname())
}

/// The tenant of `host`, admitted as every channel admits it, with the checked request pool and
/// the master key: the shared start of `set`, `list` and `delete`.
async fn open(env: &Env, host: &str) -> Result<(Keys, Db, TenantId), CliError> {
    let config = config(env)?;
    let control = control(&config).await?;
    // Verified, never stored: an operator's key file must not become the deployment's.
    let keys = Keys::start_verified(&config.secrets, &control).await?;
    keys.master()?;
    let Some(tenant) = control.tenant_for_host(host).await? else {
        return Err(CliError::Tenant(format!(
            "no active tenant has the host {host}"
        )));
    };
    let db = pool(&config).await?;
    zn_server::startup::check_pool(&db, &config.app_role).await?;
    let holds = Holds::new(zn_install::held(&db, &[tenant]).await?, 1);
    // The host lookup answers active tenants only: this one is not suspended. A suspension that
    // lands between that lookup and here is not seen, the same window a server's suspended view
    // has until its next refresh (`ZN_SUSPENDED_REFRESH_MS`); the operator's command then finishes
    // its one write, as a request admitted a moment earlier would.
    zn_server::admission::admit(&Suspended::none(), &holds, tenant)?;
    Ok((keys, db, tenant))
}

/// Stores the secret `request` names with the value on `input`.
///
/// # Errors
/// `ZN-G850` to `ZN-G855` before anything connects; then as [`open`] and [`store::set`].
pub async fn set(env: &Env, request: &SetRequest, input: &mut dyn Read) -> Result<(), CliError> {
    let settings = config(env)?;
    let limits = settings.secrets.limits;
    let value = read_value(input, limits.value_bytes)?;
    let secret = NewSecret::new(
        &limits,
        &request.name,
        &request.origins,
        &request.uses,
        value,
    )?;
    let by = operator(env)?;
    let (keys, db, tenant) = open(env, &request.host).await?;
    store::set(
        &db,
        keys.master()?,
        tenant,
        &secret,
        &by,
        settings.audit.body,
    )
    .await?;
    Ok(())
}

/// One page of the secrets of `request.host`.
///
/// # Errors
/// As [`open`] and [`store::list`].
pub async fn list(env: &Env, request: &ListRequest) -> Result<zn_sql::secret::Page, CliError> {
    let (_, db, tenant) = open(env, &request.host).await?;
    Ok(store::list(&db, tenant, &request.after, request.limit).await?)
}

/// Deletes the secret `name` of `host`, with its audit record naming the operator.
///
/// # Errors
/// `ZN-G850` for an invalid name, `ZN-G859` when there is none; as [`open`] and [`store::delete`].
pub async fn delete(env: &Env, host: &str, name: &str) -> Result<(), CliError> {
    let settings = config(env)?;
    let name = Name::new(name, &settings.secrets.limits)?;
    let by = operator(env)?;
    let (_, db, tenant) = open(env, host).await?;
    store::delete(&db, tenant, &name, &by, settings.audit.body).await?;
    Ok(())
}

/// What `zn secret list` prints: a line per secret (or one JSON object with `--json`), then how
/// to read the next page when there is one.
///
/// # Errors
/// `ZN-C710`.
pub fn write_page(
    out: &mut dyn Write,
    request: &ListRequest,
    page: &zn_sql::secret::Page,
) -> Result<(), CliError> {
    let next = page
        .items
        .last()
        .filter(|_| page.more)
        .map(|l| l.name.clone());
    if request.json {
        let items: Vec<_> = page
            .items
            .iter()
            .map(|l| {
                json!({
                    "name": l.name,
                    "origins": l.origins,
                    "uses": l.uses,
                    "set_at": l.set_at,
                    "set_by": l.set_by,
                })
            })
            .collect();
        writeln!(
            out,
            "{}",
            json!({ "secrets": items, "more": page.more, "next": next })
        )?;
        return Ok(());
    }
    if page.items.is_empty() {
        writeln!(out, "no secrets for {}", request.host)?;
    }
    for l in &page.items {
        writeln!(
            out,
            "{}  origins {}  uses {}  set {} by {}",
            l.name,
            l.origins.join(","),
            l.uses.join(","),
            l.set_at,
            crate::tenant::release::printable(&l.set_by)
        )?;
    }
    if let Some(next) = next {
        writeln!(out, "more: zn secret list {} --after {next}", request.host)?;
    }
    Ok(())
}

/// [`run`] on standard input, which is a terminal when `terminal`: `set` is then refused before it
/// reads or connects (`ZN-G863`), so a value is never typed where the screen, a recording or the
/// shell's history could keep it. The other subcommands read nothing and run as usual.
///
/// # Errors
/// `ZN-G863`; as [`run`].
pub async fn run_on(
    rest: &[String],
    env: &Env,
    io: &mut Io<'_>,
    input: &mut dyn Read,
    terminal: bool,
) -> Result<u8, CliError> {
    if terminal && rest.first().is_some_and(|c| c == "set") {
        return Err(zn_secret::SecretError::Terminal.into());
    }
    run(rest, env, io, input).await
}

/// `set_by` for `user` on `host`: `<user> on <host>`, refused when it is longer than the column
/// holds ([`zn_sql::secret::SET_BY_BYTES_MAX`] bytes) rather than cut (rule 18), before anything
/// connects.
///
/// # Errors
/// `ZN-G880` above the limit.
pub(crate) fn set_by(user: &str, host: &str) -> Result<String, CliError> {
    let by = format!("{user} on {host}");
    let max = usize::try_from(zn_sql::secret::SET_BY_BYTES_MAX).unwrap_or(usize::MAX);
    if by.len() > max {
        return Err(CliError::Operator(format!(
            "the operator record \"$USER on <host name>\" is {} bytes, above the {max} a stored \
             secret keeps; set USER to a shorter name",
            by.len()
        )));
    }
    Ok(by)
}

#[cfg(test)]
mod tests;
