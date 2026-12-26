//! `zn tenant create <name> --host <host> --admin <login>`: a tenant with its first administrator,
//! `zn tenant token <host> --admin <login>`: a new sign-in token for an administrator whose token was
//! lost (`docs/decisions.md` section 7.1, "First user of a tenant"), and `zn tenant release <host>
//! --reason <text>`: an operator's audited release of the tenant's install hold ([`release`];
//! decisions 5 "Releasing a hold").
//!
//! 1. Everything that can be checked before writing is: the host is a host, a module declares the
//!    principal, the role exists and may create companies and users, the company gets every
//!    required value, and the installed release is the one on `ZN_MODULE_PATH` (`zn migrate` first).
//! 2. The tenant and its host are created together on the control connection, then the modules are
//!    synced for it (the install executor, this tenant only: role records, shipped data, `zn_module`).
//! 3. Through the record API in-process ([`zn_server::local`]), acting as the administrator being
//!    created (the role given, no user yet: user 0): the company, then the user with the login, the
//!    role record, the company and the companies.
//! 4. Its credential gets a random password nobody sees, then one sign-in makes a full administrator
//!    session whose token is printed once, on stdout only, never logged. Setting the password through
//!    `POST .../records/{id}/password` ends it. There is no default password and no HTTP bootstrap
//!    endpoint.
//!
//! A run that stopped part way is resumed by running it again: a host whose tenant has no user yet
//! is reused (its company found by name), and `zn tenant token` replaces a lost token.
//! [`bootstrap`] does the database work; this file holds the arguments, the checks and the report.

pub mod bootstrap;
pub mod release;

use std::fmt;
use std::io::Write;
use std::time::Duration;

use serde_json::{Map, Value};
use zn_engine::registry::{Model, Operation, Registry};
use zn_sql::control::normal_host;
use zn_sql::query::TenantId;

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io};

const CREATE_OPTS: &[Opt] = &[
    Opt::value("host"),
    Opt::value("admin"),
    Opt::value("admin-name"),
    Opt::value("company"),
    Opt::value("company-values"),
    Opt::value("role"),
];
const TOKEN_OPTS: &[Opt] = &[
    Opt::value("admin"),
    Opt::value("role"),
    Opt::switch("reset-password"),
];
const RELEASE_OPTS: &[Opt] = &[Opt::value("reason")];

/// How long the printed token stays valid when unused. Once used it lasts like any session.
pub const TOKEN_LIFETIME: Duration = Duration::from_hours(1);

/// What the bootstrap is asked to create.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub name: String,
    pub host: String,
    pub admin: String,
    pub admin_name: Option<String>,
    pub company: Option<String>,
    pub company_values: Map<String, Value>,
    pub role: Option<String>,
}

/// Whom `zn tenant token` signs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRequest {
    pub host: String,
    /// `--admin` in the sign-in form.
    pub admin: String,
    /// `--admin` as given: a user record without a credential is found by its stored login, which
    /// may predate the sign-in form (SDK-12).
    pub typed: String,
    pub role: Option<String>,
    /// `--reset-password`: the explicit consent to replace the user's password.
    pub reset_password: bool,
}

/// What the bootstrap created, or whom a token was issued for.
#[derive(Clone, PartialEq, Eq)]
pub struct Created {
    pub tenant: TenantId,
    pub company: i64,
    pub user: i64,
    pub user_model: String,
    pub role: String,
    /// The sign-in token: printed once, never logged.
    pub token: String,
}

impl fmt::Debug for Created {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Created")
            .field("tenant", &self.tenant)
            .field("company", &self.company)
            .field("user", &self.user)
            .field("user_model", &self.user_model)
            .field("role", &self.role)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// `zn tenant <subcommand>`.
///
/// # Errors
/// `ZN-C701` and the errors of [`bootstrap::create`] and [`bootstrap::token`].
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    match rest.split_first() {
        Some((c, rest)) if c == "create" => {
            let request = parse(rest)?;
            let created = bootstrap::create(env, &request).await?;
            writeln!(
                io.out,
                "tenant {} ({}) created for host {}",
                created.tenant.0, request.name, request.host
            )?;
            write_created(io.out, &request.host, &request.admin, &created)?;
            Ok(0)
        }
        Some((c, rest)) if c == "token" => {
            let request = parse_token(rest)?;
            let created = bootstrap::token(env, &request).await?;
            write_created(io.out, &request.host, &request.admin, &created)?;
            Ok(0)
        }
        Some((c, rest)) if c == "release" => {
            let request = parse_release(rest)?;
            let released = release::release(env, &request).await?;
            release::write_released(io.out, &request.host, &released)?;
            Ok(0)
        }
        Some((other, _)) => Err(CliError::Usage(format!(
            "zn tenant {other:?}: expected create, token or release"
        ))),
        None => Err(CliError::Usage(
            "zn tenant needs a subcommand: create, token or release; see zn tenant --help"
                .to_owned(),
        )),
    }
}

/// `given` as a stored host name.
///
/// # Errors
/// `ZN-C707` for a host that is not one.
pub(crate) fn host(given: &str) -> Result<String, CliError> {
    normal_host(given)
        .filter(|h| !h.contains(':'))
        .ok_or_else(|| {
            CliError::Tenant(format!(
                "{given:?} is not a host name: ASCII letters, digits, '-' and '.', no port \
                 (an internationalised name in its xn-- form)"
            ))
        })
}

/// The arguments of `zn tenant create`; `--admin` in the form sign-in looks it up
/// ([`zn_auth::normalize_login`]), the form the principal module stores.
///
/// # Errors
/// `ZN-C701`; `ZN-C707` for a host that is not one; `ZN-A510` for a login sign-in refuses.
pub fn parse(rest: &[String]) -> Result<Request, CliError> {
    let a = args::parse(rest, CREATE_OPTS, "tenant create")?;
    a.at_most(1, "tenant create")?;
    let name = a
        .positional
        .first()
        .filter(|n| !n.trim().is_empty())
        .ok_or_else(|| CliError::Usage("zn tenant create needs the tenant's name".to_owned()))?;
    let host = host(a.required("host", "tenant create")?)?;
    let company_values = match a.value("company-values") {
        None => Map::new(),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => map,
            _ => {
                return Err(CliError::Usage(format!(
                    "--company-values must be a JSON object, e.g. \
                     '{{\"currency\": {{\"$key\": \"base.eur\"}}}}'; got {text}"
                )));
            }
        },
    };
    Ok(Request {
        name: name.trim().to_owned(),
        host,
        admin: zn_auth::normalize_login(a.required("admin", "tenant create")?)?,
        admin_name: a.value("admin-name").map(str::to_owned),
        company: a.value("company").map(str::to_owned),
        company_values,
        role: a.value("role").map(str::to_owned),
    })
}

/// The arguments of `zn tenant token`; `--admin` in the form sign-in looks it up, so any case
/// finds the stored login.
///
/// # Errors
/// `ZN-C701`; `ZN-C707` for a host that is not one; `ZN-A510` for a login sign-in refuses.
pub fn parse_token(rest: &[String]) -> Result<TokenRequest, CliError> {
    let a = args::parse(rest, TOKEN_OPTS, "tenant token")?;
    a.at_most(1, "tenant token")?;
    let given = a
        .positional
        .first()
        .ok_or_else(|| CliError::Usage("zn tenant token needs the tenant's host".to_owned()))?;
    let typed = a.required("admin", "tenant token")?;
    Ok(TokenRequest {
        host: host(given)?,
        admin: zn_auth::normalize_login(typed)?,
        typed: typed.to_owned(),
        role: a.value("role").map(str::to_owned),
        reset_password: a.switch("reset-password"),
    })
}

/// The principal declaration resolved for the bootstrap: model ids and field names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    pub user_model: String,
    pub login: String,
    /// The user's display field when it is not the login.
    pub user_display: Option<String>,
    pub roles: String,
    pub role_model: String,
    pub role_key: String,
    pub role: String,
    pub company: String,
    pub companies: String,
    pub company_model: String,
    pub company_display: Option<String>,
}

/// Checks what can be checked before anything is written, against `registry`.
///
/// # Errors
/// `ZN-C708` naming what is missing.
pub fn shape(registry: &Registry, request: &Request) -> Result<Shape, CliError> {
    let fail = |m: String| Err(CliError::Bootstrap(m));
    let s = principal(registry, request.role.as_deref())?;
    let (Some(users), Some(company_model)) = (
        registry.model(&s.user_model),
        registry.model(&s.company_model),
    ) else {
        return fail("the principal declaration does not resolve".to_owned());
    };
    let mut given: Vec<&str> = request.company_values.keys().map(String::as_str).collect();
    given.extend(s.company_display.as_deref());
    let missing = missing_required(company_model, &given);
    if !missing.is_empty() {
        return fail(format!(
            "the company ({}) needs a value for {}; pass them with --company-values, e.g. \
             '{{\"{}\": ...}}' (a reference takes the target record's id, or {{\"$key\": \
             \"<module>.<key>\"}} for a shipped record)",
            company_model.id,
            missing.join(", "),
            missing
                .first()
                .map_or("", |m| m.split(' ').next().unwrap_or(""))
        ));
    }
    let mut user_given = vec![
        s.login.as_str(),
        s.roles.as_str(),
        s.company.as_str(),
        s.companies.as_str(),
    ];
    user_given.extend(s.user_display.as_deref());
    let missing = missing_required(users, &user_given);
    if !missing.is_empty() {
        return fail(format!(
            "the user model {} requires {}, which zn tenant create cannot fill",
            users.id,
            missing.join(", ")
        ));
    }
    Ok(s)
}

/// The principal declaration of `registry` with `role` (default `<principal module>:admin`), which
/// must exist and may create companies and users.
///
/// # Errors
/// `ZN-C708` naming what is missing.
pub fn principal(registry: &Registry, role: Option<&str>) -> Result<Shape, CliError> {
    let fail = |m: String| Err(CliError::Bootstrap(m));
    let Some(p) = registry.principal() else {
        return fail(
            "no module on ZN_MODULE_PATH declares the principal (the user model), so nobody could \
             sign in; add the module that does (base)"
                .to_owned(),
        );
    };
    let (Some(users), Some(roles)) = (registry.get(p.model), registry.get(p.role_model)) else {
        return fail("the principal declaration does not resolve".to_owned());
    };
    let role = role.map_or_else(|| format!("{}:admin", p.module), str::to_owned);
    if registry.role(&role).is_none() {
        let known: Vec<&str> = registry.roles().iter().map(|r| r.id.as_str()).collect();
        return fail(format!(
            "no installed module declares the role {role}; pass --role, one of: {}",
            known.join(", ")
        ));
    }
    let Some(company_model) = users
        .field(&p.company)
        .and_then(|f| f.target)
        .and_then(|t| registry.get(t))
    else {
        return fail(format!("{}.{} has no target model", users.id, p.company));
    };
    let set = registry.role_set([role.as_str()]);
    for model in [company_model, users] {
        if !model.allows(&set, Operation::Create) {
            return fail(format!(
                "the role {role} may not create {} records; pass --role with an administrator role",
                model.id
            ));
        }
    }
    Ok(Shape {
        user_model: users.id.clone(),
        login: p.login.clone(),
        user_display: users.display.clone().filter(|d| d != &p.login),
        roles: p.roles.clone(),
        role_model: roles.id.clone(),
        role_key: p.role_key.clone(),
        role,
        company: p.company.clone(),
        companies: p.companies.clone(),
        company_model: company_model.id.clone(),
        company_display: company_model.display.clone(),
    })
}

/// Required fields of `model` that nothing fills when a record is created with `given`: no default,
/// no default function, not computed. Each as `name` or `name (ref to <model>)`.
fn missing_required(model: &Model, given: &[&str]) -> Vec<String> {
    model
        .fields()
        .iter()
        .filter(|f| {
            f.required
                && f.default.is_none()
                && f.default_function.is_none()
                && f.compute.is_none()
                && !given.contains(&f.name.as_str())
        })
        .map(|f| match f.target {
            Some(_) => format!("{} (a reference)", f.name),
            None => f.name.clone(),
        })
        .collect()
}

/// What `zn tenant create` and `zn tenant token` print after the tenant line: the ids, the token and
/// what it is, and how to set the password with it. The token goes to this stream only.
///
/// # Errors
/// `ZN-C710`.
pub fn write_created(
    out: &mut dyn Write,
    host: &str,
    admin: &str,
    created: &Created,
) -> Result<(), CliError> {
    writeln!(
        out,
        "company {}, user {} ({admin}) with role {}",
        created.company, created.user, created.role
    )?;
    writeln!(
        out,
        "sign-in token, shown once: a full administrator session that ends when the password is \
         set; {} minutes if unused, but once used it lasts like any session (8 h idle, 7 days at \
         most), so set the password first:",
        TOKEN_LIFETIME.as_secs() / 60
    )?;
    writeln!(out, "{}", created.token)?;
    writeln!(
        out,
        "set the password with it (curl reads the body from stdin, so the password is never on a \
         command line):"
    )?;
    writeln!(
        out,
        "  curl https://{host}/api/v1/models/{}/records/{}/password \\",
        created.user_model, created.user
    )?;
    writeln!(
        out,
        "    -H 'Cookie: {}=<token>' -H 'Content-Type: application/json' \
         -H 'Sec-Fetch-Site: same-origin' --data-binary @-",
        zn_auth::token::COOKIE
    )?;
    writeln!(
        out,
        "  then type {{\"password\": <the new password, quoted>}} and Ctrl-D"
    )?;
    Ok(())
}

/// What `zn tenant release` is asked to release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRequest {
    pub host: String,
    /// `--reason`: why the operator releases the hold, kept in the audit record.
    pub reason: String,
}

/// The arguments of `zn tenant release`.
///
/// # Errors
/// `ZN-C701` without the host or `--reason`; `ZN-C707` for a host that is not one.
pub fn parse_release(rest: &[String]) -> Result<ReleaseRequest, CliError> {
    let a = args::parse(rest, RELEASE_OPTS, "tenant release")?;
    a.at_most(1, "tenant release")?;
    let given = a
        .positional
        .first()
        .ok_or_else(|| CliError::Usage("zn tenant release needs the tenant's host".to_owned()))?;
    Ok(ReleaseRequest {
        host: host(given)?,
        reason: a.required("reason", "tenant release")?.to_owned(),
    })
}

#[cfg(test)]
mod tests;
