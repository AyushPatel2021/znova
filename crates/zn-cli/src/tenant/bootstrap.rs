//! The database work of `zn tenant create` and `zn tenant token` (see the parent module for the
//! steps): the release check, the tenant and its host, the per-tenant install, the company and the
//! user through the record API in-process, and the sign-in that makes the token.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use zn_auth::{Auth, AuthConfig, AuthError, BreachedFile, Principal, PrincipalSource, SetBy};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_install::{Executor, InstallError, Module, Newer, NewerCause, State};
use zn_server::admission::{Holds, tenant_admission};
use zn_server::config::Config;
use zn_server::local::Local;
use zn_server::migrate::Standing;
use zn_server::principal::Principals;
use zn_server::state::AppState;
use zn_sql::Db;
use zn_sql::audit::{BodyLimit, Via};
use zn_sql::control::Control;
use zn_sql::query::TenantId;

use super::{Created, Request, Shape, TOKEN_LIFETIME, TokenRequest, principal, shape};
use crate::Env;
use crate::database::{config, lists, pool};
use crate::error::CliError;

/// SQLSTATE `unique_violation`: the host was taken between the lookup and the insert.
const UNIQUE_VIOLATION: &str = "23505";

/// Creates the tenant, installs its modules and creates its administrator; resumes a run that
/// stopped before the user was created. Everything that would refuse the database is judged before
/// the tenant's row is written, and no framework migration is applied: a create never changes the
/// schema the others run on (docs/decisions.md 7.1).
///
/// # Errors
/// `ZN-C707`, `ZN-C708`, `ZN-M114` on a database a newer zn migrated, and the errors of
/// configuration, migrations, the executor, the database and sign-in.
pub async fn create(env: &Env, request: &Request) -> Result<Created, CliError> {
    // Before anything connects: the operator the password's audit record names.
    let operator = crate::operator::operator(env)?;
    let config = config(env)?;
    let modules = zn_install::load_path(&config.module_path)?;
    let manifests: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
    // Names only: the physical catalog does not change what is declared.
    let declared = Registry::load(&manifests, &Catalog::default())
        .map_err(zn_install::InstallError::Manifests)?;
    shape(&declared, request)?;
    migrated(&config).await?;
    let open = Open::new(&config, modules).await?;
    release_matches(&open.state.target, &manifests)?;
    finished(open.unfinished)?;
    let (tenant, resumed) = match open.control.tenant_for_host(&request.host).await? {
        Some(tenant) => (tenant, true),
        None => match open
            .control
            .create_tenant_with_host(&request.name, &request.host)
            .await
        {
            Ok(tenant) => (tenant, false),
            Err(e) if e.sqlstate() == Some(UNIQUE_VIOLATION) => return Err(taken(&request.host)),
            Err(e) => return Err(e.into()),
        },
    };
    let outcome = open
        .executor
        .run(&open.modules, &[tenant], &config.install_options())
        .await?;
    moved(outcome.older, outcome.one_behind, &outcome.newer)?;
    let shape = shape(&outcome.registry, request)?;
    // The run's own holds: the executor read this tenant's already.
    let holds = Holds::new(outcome.holds, 1);
    let state = open.serving(outcome.registry, holds, &config).await?;
    tenant_admission(&state, tenant)?;
    let host = request.host.as_str();
    let api = Local::as_principal(state.clone(), host, caller(tenant, &shape.role, 0));
    if resumed
        && !search(
            &api,
            &shape.user_model,
            &json!({"fields": [shape.login], "limit": 1}),
        )
        .await?
        .is_empty()
    {
        return Err(CliError::Tenant(format!(
            "the host {host} already belongs to tenant {}, which has users; to sign its \
             administrator in again use zn tenant token {host} --admin <login>",
            tenant.0
        )));
    }
    let role_id = role_id(&api, &shape).await?;
    let company = company(&api, &open.db, &state, tenant, request, &shape, resumed).await?;
    // The admin's `user.create` names the operator, as its `password.reset` does (decisions 7.7).
    let via = Via::cli(&operator).map_err(AuthError::Audit)?;
    let admin = caller(tenant, &shape.role, company);
    let api = Local::as_operator(state.clone(), host, admin, via);
    let mut values = Map::new();
    values.insert(shape.login.clone(), json!(request.admin));
    if let Some(display) = &shape.user_display {
        let name = request
            .admin_name
            .clone()
            .unwrap_or_else(|| request.admin.clone());
        values.insert(display.clone(), json!(name));
    }
    values.insert(shape.roles.clone(), json!([role_id]));
    values.insert(shape.company.clone(), json!(company));
    values.insert(shape.companies.clone(), json!([company]));
    let answer = post(
        &api,
        &shape.user_model,
        "records",
        &json!({ "values": values }),
        201,
    )
    .await?;
    let user = new_id(&answer, "user")?;
    // The module may store the login in another form than it was given, and the password write
    // compares the stored one (decisions 7.1).
    let login = principals(&state)?
        .stored_login(tenant, user)
        .await?
        .ok_or_else(|| CliError::Bootstrap(format!("the new user {user} has no login")))?;
    let by = set_by(&operator, &shape.user_model)?;
    let token = sign_in(&state, tenant, (user, &login), &by, config.audit.body).await?;
    Ok(Created {
        tenant,
        company,
        user,
        user_model: shape.user_model,
        role: shape.role,
        token,
    })
}

/// A new token for the administrator `request.admin` of the tenant on `request.host`: their
/// password is replaced by a random one nobody sees (ending their sessions), then one sign-in.
///
/// # Errors
/// `ZN-C707` for a host no tenant has, `ZN-C708` for a login that is no user there or a user without
/// the role, and the errors of configuration, the database and sign-in.
pub async fn token(env: &Env, request: &TokenRequest) -> Result<Created, CliError> {
    if !request.reset_password {
        return Err(CliError::Bootstrap(format!(
            "zn tenant token replaces the password of {} with a random one nobody sees and ends \
             every session of that user; pass --reset-password to do that",
            request.admin
        )));
    }
    let operator = crate::operator::operator(env)?;
    let config = config(env)?;
    let modules = zn_install::load_path(&config.module_path)?;
    let manifests: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
    // No migrations and no release check: an administrator must get back in during a broken
    // upgrade. Only the users must be the installed ones.
    let open = Open::new(&config, modules).await?;
    principal_matches(&open.state.target, &manifests)?;
    let host = request.host.as_str();
    let Some(tenant) = open.control.tenant_for_host(host).await? else {
        return Err(CliError::Tenant(format!(
            "no active tenant has the host {host}; create one with zn tenant create"
        )));
    };
    let registry = Registry::load(&open.state.target, &open.state.catalog()?)
        .map_err(zn_install::InstallError::Manifests)?;
    let shape = principal(&registry, request.role.as_deref())?;
    // Reads only: the installed schema without the module logic.
    let state = AppState::new(
        open.db.clone(),
        open.control.clone(),
        registry,
        Duration::ZERO,
        holds(&open.db, tenant).await?,
    );
    suspended(&state, config.suspended_read).await?;
    // Sign-in below reaches the database directly, past the router's admission layer.
    tenant_admission(&state, tenant)?;
    let Some((user, login)) = admin_user(&state, tenant, host, &shape, request).await? else {
        return Err(CliError::Bootstrap(format!(
            "no {} record of tenant {} has the login {}",
            shape.user_model, tenant.0, request.admin
        )));
    };
    let source = principals(&state)?;
    let Some(company) = source
        .load(state.db(), tenant, user)
        .await?
        .filter(|p| p.roles.contains(&shape.role))
        .map(|p| p.company)
    else {
        return Err(CliError::Bootstrap(format!(
            "the user {user} ({}) is inactive or does not hold the role {}; pass --role with \
             the administrator role they hold",
            request.admin, shape.role
        )));
    };
    let by = set_by(&operator, &shape.user_model)?;
    // The login as the record stores it, which the password write compares (decisions 7.1).
    let token = sign_in(&state, tenant, (user, &login), &by, config.audit.body).await?;
    // A security event: the tenant's audit log holds its `password.reset` record, and the
    // operator's log keeps it too (never the token).
    tracing::warn!(
        "password of user {user} ({}) of tenant {} reset by zn tenant token ({operator})",
        super::release::printable(&request.admin),
        tenant.0,
    );
    Ok(Created {
        tenant,
        company,
        user,
        user_model: shape.user_model,
        role: shape.role,
        token,
    })
}

fn taken(host: &str) -> CliError {
    CliError::Tenant(format!("the host {host} already belongs to a tenant"))
}

/// The connections and the installed release, checked against the module path.
struct Open {
    control: Control,
    db: Db,
    executor: Executor,
    state: State,
    /// The release still expanding, if there is one ([`zn_install::Installed::unfinished`]).
    unfinished: Option<i64>,
    modules: Vec<Module>,
}

impl Open {
    /// Connects, checks isolation and the pool, and reads the installed release.
    async fn new(config: &Config, modules: Vec<Module>) -> Result<Self, CliError> {
        let control = crate::database::control(config).await?;
        let db = pool(config).await?;
        zn_server::startup::check_pool(&db, &config.app_role).await?;
        let owner = crate::database::owner(config, "tenant create")?;
        let executor = zn_server::startup::executor(config, owner, db.clone())?;
        let installed = executor.installed_numbered().await?;
        Ok(Self {
            control,
            db,
            executor,
            unfinished: installed.unfinished(),
            state: installed.state,
            modules,
        })
    }

    /// The server state over `registry` with the modules' logic compiled, `holds`, the suspended
    /// tenants read within `config`'s `ZN_SUSPENDED_READ_MS` (one statement) and audit bodies within
    /// its `ZN_AUDIT_BODY_BYTES`, as the server serves it.
    async fn serving(
        &self,
        registry: Registry,
        holds: Holds,
        config: &Config,
    ) -> Result<AppState, CliError> {
        let bundles: HashMap<String, String> = self
            .modules
            .iter()
            .filter_map(|m| {
                m.bundle
                    .clone()
                    .map(|b| (m.manifest.module.name.clone(), b))
            })
            .collect();
        let (registry, runtime) = tokio::task::spawn_blocking(move || {
            zn_logic::Runtime::new(zn_runtime::PoolConfig::default(), &registry, &bundles)
                .map(|r| (registry, Arc::new(r)))
        })
        .await
        .map_err(|e| {
            CliError::Bootstrap(format!(
                "the logic engine stopped: {}",
                zn_sql::task::stopped(&e)
            ))
        })?
        .map_err(|e| CliError::Bootstrap(format!("the module logic does not start: {e}")))?;
        let state = AppState::with_logic(
            self.db.clone(),
            self.control.clone(),
            registry,
            Duration::ZERO,
            runtime,
            holds,
        );
        // The user records the first administrator's creation appends (docs/decisions.md 7.7).
        state.set_audit_body(config.audit.body);
        suspended(&state, config.suspended_read).await?;
        Ok(state)
    }
}

/// A module version as numbers, `None` when it is not `a.b.c` (with an optional suffix).
fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c)), None) => Some((a, b, c)),
        _ => None,
    }
}

/// Refuses unless `installed` is `target`: a tenant is only ever added to the installed release, so
/// its creation never changes the schema of the others.
///
/// # Errors
/// `ZN-C708`: nothing installed, an older release on the module path, or another one.
pub fn release_matches(installed: &[Manifest], target: &[Manifest]) -> Result<(), CliError> {
    if installed == target {
        return Ok(());
    }
    if installed.is_empty() {
        return Err(nothing_installed());
    }
    let mut lower = Vec::new();
    let mut other = Vec::new();
    for t in target {
        let name = &t.module.name;
        match installed.iter().find(|i| &i.module.name == name) {
            Some(i) => match (semver(&i.module.version), semver(&t.module.version)) {
                (Some(a), Some(b)) if b < a => lower.push(format!(
                    "{name} {} (installed {})",
                    t.module.version, i.module.version
                )),
                _ if i != t => other.push(format!("{name} {}", t.module.version)),
                _ => {}
            },
            None => other.push(format!("{name} {} (not installed)", t.module.version)),
        }
    }
    for i in installed {
        if !target.iter().any(|t| t.module.name == i.module.name) {
            other.push(format!(
                "{} (installed, not on ZN_MODULE_PATH)",
                i.module.name
            ));
        }
    }
    if !lower.is_empty() && other.is_empty() {
        return Err(CliError::Bootstrap(format!(
            "ZN_MODULE_PATH holds an older release than the installed one ({}); point \
             ZN_MODULE_PATH at the installed release, or downgrade with zn migrate --downgrade",
            lower.join(", ")
        )));
    }
    lower.extend(other);
    Err(CliError::Bootstrap(format!(
        "the installed release is not the one on ZN_MODULE_PATH ({}); run zn migrate first",
        lower.join(", ")
    )))
}

/// The bootstrap caller: the administrator being created, before the user exists (user 0).
fn caller(tenant: TenantId, role: &str, company: i64) -> Principal {
    Principal {
        tenant,
        user: 0,
        roles: vec![role.to_owned()],
        company,
        companies: vec![company],
        tz: zn_auth::UTC.to_owned(),
    }
}

/// The id in a create's answer.
///
/// # Errors
/// `ZN-C708` when there is none.
pub fn new_id(answer: &Value, what: &str) -> Result<i64, CliError> {
    answer["record"]["id"]
        .as_i64()
        .ok_or_else(|| CliError::Bootstrap(format!("the new {what} has no id: {answer}")))
}

/// The id of the role record holding `shape.role`, which the install created.
async fn role_id(api: &Local, shape: &Shape) -> Result<i64, CliError> {
    let found = search(
        api,
        &shape.role_model,
        &json!({"filter": [shape.role_key, "=", shape.role], "fields": [shape.role_key]}),
    )
    .await?;
    found.first().and_then(|r| r["id"].as_i64()).ok_or_else(|| {
        CliError::Bootstrap(format!(
            "no {} record holds the role {} after the install",
            shape.role_model, shape.role
        ))
    })
}

/// The company: on a resumed run the one already named like it, else a new one with the values
/// given, `{"$key": "<module>.<key>"}` references resolved to the shipped records.
async fn company(
    api: &Local,
    db: &Db,
    state: &AppState,
    tenant: TenantId,
    request: &Request,
    shape: &Shape,
    resumed: bool,
) -> Result<i64, CliError> {
    let name = request
        .company
        .clone()
        .unwrap_or_else(|| request.name.clone());
    if resumed && let Some(display) = &shape.company_display {
        let found = search(
            api,
            &shape.company_model,
            &json!({"filter": [display, "=", name], "fields": [display], "limit": 1}),
        )
        .await?;
        if let Some(id) = found.first().and_then(|r| r["id"].as_i64()) {
            return Ok(id);
        }
    }
    let mut values = Map::new();
    for (field, value) in &request.company_values {
        let resolved = shipped_refs(
            db,
            state.registry(),
            tenant,
            &shape.company_model,
            field,
            value,
        )
        .await?;
        values.insert(field.clone(), resolved);
    }
    if let Some(display) = &shape.company_display {
        values.insert(display.clone(), Value::String(name));
    }
    let answer = post(
        api,
        &shape.company_model,
        "records",
        &json!({ "values": values }),
        201,
    )
    .await?;
    new_id(&answer, "company")
}

/// `value` of `model.field` with every `{"$key": ...}` (alone, or in a list) replaced by the id of
/// the record shipped with that key in the field's target model.
async fn shipped_refs(
    db: &Db,
    registry: &Registry,
    tenant: TenantId,
    model: &str,
    field: &str,
    value: &Value,
) -> Result<Value, CliError> {
    let is_ref = |v: &Value| v.as_object().is_some_and(|m| m.contains_key("$key"));
    let refs = match value {
        Value::Array(items) if items.iter().any(is_ref) => items.clone(),
        v if is_ref(v) => vec![v.clone()],
        v => return Ok(v.clone()),
    };
    let target = registry
        .model(model)
        .and_then(|m| m.field(field))
        .and_then(|f| f.target)
        .and_then(|t| registry.get(t))
        .ok_or_else(|| {
            CliError::Bootstrap(format!(
                "--company-values {field}: a {{\"$key\": ...}} reference needs a reference field"
            ))
        })?;
    let mut ids = Vec::with_capacity(refs.len());
    for item in &refs {
        let r = zn_install::shipped::value::key_ref(item)
            .map_err(|e| CliError::Bootstrap(format!("--company-values {field}: {e}")))?;
        let id = zn_install::shipped::record_id(db, registry, tenant, &target.id, &r.key)
            .await?
            .filter(|_| r.module == target.key.module)
            .ok_or_else(|| {
                CliError::Bootstrap(format!(
                    "--company-values {field}: no {} record is shipped as {}.{}",
                    target.id, r.module, r.key
                ))
            })?;
        ids.push(json!(id));
    }
    Ok(if value.is_array() {
        Value::Array(ids)
    } else {
        ids.into_iter().next().unwrap_or(Value::Null)
    })
}

/// `POST /api/v1/models/{model}/{verb}` with `body` through `api`; the JSON answer when its status is
/// `expect`.
///
/// # Errors
/// `ZN-C708` quoting the answer otherwise, or the in-process failure.
async fn post(
    api: &Local,
    model: &str,
    verb: &str,
    body: &Value,
    expect: u16,
) -> Result<Value, CliError> {
    let path = format!("/api/v1/models/{model}/{verb}");
    let answer = api
        .post(&path, body, None)
        .await
        .map_err(|e| CliError::Bootstrap(e.to_string()))?;
    if answer.status == expect {
        Ok(answer.json)
    } else {
        Err(CliError::Bootstrap(format!(
            "POST {path} answered {}: {}",
            answer.status, answer.text
        )))
    }
}

/// The records a search finds.
async fn search(api: &Local, model: &str, body: &Value) -> Result<Vec<Value>, CliError> {
    let answer = post(api, model, "search", body, 200).await?;
    Ok(answer["records"].as_array().cloned().unwrap_or_default())
}

fn principals(state: &AppState) -> Result<Principals, CliError> {
    Principals::new(state.clone())
        .ok_or_else(|| CliError::Bootstrap("no module declares the principal".to_owned()))
}

/// A random password nobody sees, set by the operator `by` with its audit record (`audit` is
/// `ZN_AUDIT_BODY_BYTES`), then one sign-in: the session token is the token printed.
async fn sign_in(
    state: &AppState,
    tenant: TenantId,
    (user, login): (i64, &str),
    by: &SetBy<'_>,
    audit: BodyLimit,
) -> Result<String, CliError> {
    let config = AuthConfig {
        session_idle: TOKEN_LIFETIME,
        session_absolute: TOKEN_LIFETIME,
        // The password is 256 random bits nobody sees: no breached list holds it, so the check is
        // off on purpose and the command needs no list file (decisions 7.9 "As built").
        breached: BreachedFile::Off,
        audit_body: audit,
        ..AuthConfig::default()
    };
    let auth = Auth::new(state.db().clone(), principals(state)?, config)?;
    // The random token encoding doubles as a password: 43 characters, never shown or kept. The
    // credential is marked setup, so the token's session may set the user's own first password
    // through the record route (docs/decisions.md 7.9).
    let secret = zn_auth::token::Token::generate()?.value;
    auth.set_setup_password(tenant, user, login, &secret, by)
        .await?;
    let signed = auth
        .login(tenant, login, &secret, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await?;
    Ok(signed.token)
}

/// Refuses unless the users on `ZN_MODULE_PATH` are the installed ones: the same module declares
/// the same principal on the same user model. The rest of the release may differ.
///
/// # Errors
/// `ZN-C708`.
pub fn principal_matches(installed: &[Manifest], target: &[Manifest]) -> Result<(), CliError> {
    match (declared(installed), declared(target)) {
        (None, _) => Err(CliError::Bootstrap(
            "no installed module declares the principal, so nobody signs in; run zn migrate"
                .to_owned(),
        )),
        (Some((im, ip, iu)), Some((tm, tp, tu)))
            if im.module.name == tm.module.name && ip == tp && iu == tu =>
        {
            Ok(())
        }
        (Some((im, ip, _)), _) => Err(CliError::Bootstrap(format!(
            "the users on ZN_MODULE_PATH are not the installed ones ({} of {}); point \
             ZN_MODULE_PATH at the installed release",
            ip.model, im.module.name
        ))),
    }
}

/// The module declaring the principal in `ms`, its declaration and its user model.
fn declared(
    ms: &[Manifest],
) -> Option<(
    &Manifest,
    &zn_engine::manifest::Principal,
    Option<&zn_engine::manifest::Model>,
)> {
    ms.iter().find_map(|m| {
        m.principal
            .as_ref()
            .map(|p| (m, p, m.models.iter().find(|x| x.id == p.model)))
    })
}

/// This machine's name, for the security log line and the hold release's audit record.
pub(crate) fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The hold of `tenant`, read from the database as server startup reads every tenant's
/// ([`zn_server::startup::install`]), so the command refuses a held tenant as every channel does.
///
/// # Errors
/// The `ZN-M` error reading the hold.
async fn holds(db: &Db, tenant: TenantId) -> Result<Holds, CliError> {
    Ok(Holds::new(zn_install::held(db, &[tenant]).await?, 1))
}

// ── The administrator of zn tenant token (SDK-12) ──

/// The user whose record has the login `request.admin`: the record decides, and the credential is the
/// quick way to it. The credential holds the login in the sign-in form, so any case finds every user
/// who can sign in, also one whose record still holds a login stored before the principal module kept
/// the sign-in form (an older `zn tenant create`, or a write before base 0.2.0). It counts only while
/// its user's record has that login too. Otherwise, and for a user without a credential (never given
/// a password), the record is looked up by the stored login, as typed or in the sign-in form. A
/// record filter on both forms alone would miss a stored `Admin@Example.TEST` typed in any third
/// case, which the credential finds. Answers the user's id and the login as its record stores it.
async fn admin_user(
    state: &AppState,
    tenant: TenantId,
    host: &str,
    shape: &Shape,
    request: &TokenRequest,
) -> Result<Option<(i64, String)>, CliError> {
    // Reads a credential only: no password is set here.
    let auth = Auth::new(
        state.db().clone(),
        principals(state)?,
        AuthConfig {
            breached: BreachedFile::Off,
            ..AuthConfig::default()
        },
    )?;
    // The record is read as the principal reader reads, not as the role: a rule narrowing the role's
    // read of users must not hide the one who signs in.
    if let Some(user) = auth.user_of_login(tenant, &request.admin).await?
        && let Some(login) = principals(state)?.stored_login(tenant, user).await?
        && zn_auth::normalize_login(&login).is_ok_and(|form| form == request.admin)
    {
        return Ok(Some((user, login)));
    }
    let mut logins = vec![request.admin.clone()];
    if request.typed != request.admin {
        logins.push(request.typed.clone());
    }
    let api = Local::as_principal(state.clone(), host, caller(tenant, &shape.role, 0));
    let found = search(
        &api,
        &shape.user_model,
        &json!({"filter": [shape.login, "in", logins], "fields": [shape.login], "limit": 1}),
    )
    .await?;
    Ok(found.first().and_then(|r| {
        let login = r[shape.login.as_str()].as_str()?;
        Some((r["id"].as_i64()?, login.to_owned()))
    }))
}

/// Reads the suspended tenants into `state` within `read`, as a server start does, so the admission
/// check of a CLI command refuses a suspended tenant like the server (one statement; decisions 7.1
/// "Suspended tenants listed while serving").
///
/// # Errors
/// `ZN-H512` when the read fails or does not answer within `read`.
async fn suspended(state: &AppState, read: Duration) -> Result<(), CliError> {
    zn_server::suspended::start(state, read)
        .await
        .map(drop)
        .map_err(|e| zn_server::StartError::Suspended(e).into())
}

// ── Who sets a password | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// The `operator` ([`crate::operator::operator`]) setting the administrator's password of a
/// `model` record, for its audit record (`via` `cli:<operator>`).
///
/// # Errors
/// `ZN-A562` for an operator over the record's limit.
fn set_by<'a>(operator: &str, model: &'a str) -> Result<SetBy<'a>, CliError> {
    let via = Via::cli(operator).map_err(AuthError::Audit)?;
    Ok(SetBy {
        actor: None,
        via,
        model,
        host: None,
    })
}

// ── the ledger is judged, never changed (docs/decisions.md 7.1, #986) ──

/// Refuses a database whose framework migrations are not exactly this zn's, read under the migration
/// lock, so a run beside it has ended ([`zn_server::migrate::standing`]); nothing is applied.
///
/// # Errors
/// `ZN-C708` for one never migrated or with migrations still to apply, `ZN-M114` for one a newer zn
/// migrated, `ZN-H431`.
async fn migrated(config: &Config) -> Result<(), CliError> {
    let owner = crate::database::owner(config, "tenant create")?;
    let wait = config.install.lock_wait;
    match zn_server::migrate::standing(owner, &lists(config)?, wait).await? {
        Standing::Current => Ok(()),
        Standing::Never => Err(nothing_installed()),
        Standing::Pending(ids) => Err(CliError::Bootstrap(format!(
            "{} framework migration(s) of this zn are not applied ({}): run zn migrate first; a \
             tenant is only added to a database that is up to date",
            ids.len(),
            ids.join(", ")
        ))),
        Standing::Newer(ids) => Err(newer(&ids)),
    }
}

fn nothing_installed() -> CliError {
    CliError::Bootstrap(
        "no modules are installed yet: run zn migrate first (it installs ZN_MODULE_PATH)"
            .to_owned(),
    )
}

/// `ZN-M114`: a newer release is installed (`ids`: the framework migrations this zn does not know).
fn newer(ids: &[String]) -> CliError {
    CliError::Install(InstallError::NewerFramework(Newer {
        ids: ids.to_vec(),
        cause: NewerCause::Tenant,
    }))
}

/// Refuses while `release` is still expanding, before the tenant's row is written: a run beside it
/// moves no tenant, or would finish that release and so change the schema the others run on.
///
/// # Errors
/// `ZN-C708`.
fn finished(release: Option<i64>) -> Result<(), CliError> {
    match release {
        None => Ok(()),
        Some(release) => Err(CliError::Bootstrap(format!(
            "release {release} is not finished: a zn migrate is still at it, or it stopped part way; \
             finish it with zn migrate on the modules it was going to, then create the tenant with \
             the modules installed then"
        ))),
    }
}

/// Refuses after a run that moved no tenant (`older`, [`zn_install::Outcome::older`]): another
/// release came in since the checks, so the new tenant has no data yet. The same host resumes it.
///
/// # Errors
/// `ZN-M114` when a newer release is installed (`one_behind`, or `unknown` framework migrations),
/// `ZN-C708` when one started and is not finished.
fn moved(older: bool, one_behind: bool, unknown: &[String]) -> Result<(), CliError> {
    if !older {
        return Ok(());
    }
    if one_behind || !unknown.is_empty() {
        return Err(newer(unknown));
    }
    Err(CliError::Bootstrap(
        "another release started while the tenant was made, so the tenant has no data yet; finish \
         that release with zn migrate, then run zn tenant create again with the modules installed \
         then (the same host resumes the tenant)"
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: &str, version: &str) -> Manifest {
        let json = json!({"format": 1, "module": {"name": name, "version": version,
            "framework": "^0.1", "label": "Fixture", "summary": "A fixture module"}});
        match serde_json::from_value(json) {
            Ok(m) => m,
            Err(e) => panic!("{e}"),
        }
    }

    fn refused(installed: &[Manifest], target: &[Manifest]) -> String {
        match release_matches(installed, target) {
            Ok(()) => panic!("accepted"),
            Err(e) => {
                assert_eq!(e.code(), "ZN-C708");
                e.to_string()
            }
        }
    }

    #[test]
    fn only_the_installed_release_takes_a_new_tenant() {
        let a1 = manifest("a", "1.0.0");
        let a2 = manifest("a", "1.1.0");
        let b1 = manifest("b", "1.0.0");
        assert!(release_matches(std::slice::from_ref(&a1), std::slice::from_ref(&a1)).is_ok());
        assert!(refused(&[], std::slice::from_ref(&a1)).contains("run zn migrate first"));
        let older = refused(std::slice::from_ref(&a2), std::slice::from_ref(&a1));
        assert!(older.contains("older release"), "{older}");
        assert!(older.contains("a 1.0.0 (installed 1.1.0)"), "{older}");
        let newer = refused(std::slice::from_ref(&a1), std::slice::from_ref(&a2));
        assert!(newer.contains("run zn migrate first"), "{newer}");
        let added = refused(std::slice::from_ref(&a1), &[a1.clone(), b1.clone()]);
        assert!(added.contains("b 1.0.0 (not installed)"), "{added}");
        let removed = refused(&[a1.clone(), b1], std::slice::from_ref(&a1));
        assert!(
            removed.contains("b (installed, not on ZN_MODULE_PATH)"),
            "{removed}"
        );
        // Same version, rebuilt differently.
        let mut changed = a1.clone();
        changed.module.label = "Changed".to_owned();
        assert!(refused(std::slice::from_ref(&a1), &[changed]).contains("run zn migrate first"));
        // An older version next to another change is not only older.
        let mixed = refused(&[a2, manifest("c", "1.0.0")], &[a1]);
        assert!(mixed.contains("run zn migrate first"), "{mixed}");
    }

    #[test]
    fn versions_are_read_as_numbers() {
        assert_eq!(semver("1.2.3"), Some((1, 2, 3)));
        assert_eq!(semver("1.10.0-dev+x"), Some((1, 10, 0)));
        assert_eq!(semver("1.2"), None);
        assert_eq!(semver("1.2.3.4"), None);
        assert_eq!(semver("a.b.c"), None);
    }

    #[test]
    fn the_bootstrap_caller_is_user_zero_in_the_company() {
        let p = caller(TenantId(3), "base:admin", 5);
        assert_eq!(p.user, 0);
        assert_eq!(p.roles, ["base:admin"]);
        assert_eq!((p.company, p.companies), (5, vec![5]));
    }

    #[test]
    fn new_ids_are_read_from_the_answer() {
        assert_eq!(
            new_id(&json!({"record": {"id": 7}}), "company").ok(),
            Some(7)
        );
        let err = new_id(&json!({"record": {}}), "user").err();
        assert!(err.is_some_and(|e| e.code() == "ZN-C708" && e.to_string().contains("new user")));
    }

    #[test]
    fn a_token_needs_only_the_installed_users() {
        let mut users = manifest("people", "1.0.0");
        users.principal = serde_json::from_value(json!({"model": "people:user", "login": "login",
            "active": "active", "roles": "roles.key", "company": "company",
            "companies": "companies"}))
        .ok();
        let other = manifest("shop", "1.0.0");
        let newer_shop = manifest("shop", "2.0.0");
        let both = [users.clone(), other];
        assert!(principal_matches(&both, &[users.clone(), newer_shop]).is_ok());
        let none = principal_matches(&[manifest("shop", "1.0.0")], &both).err();
        assert!(none.is_some_and(|e| e.to_string().contains("no installed module declares")));
        let mut moved = users.clone();
        if let Some(p) = moved.principal.as_mut() {
            p.login = "email".to_owned();
        }
        let changed = principal_matches(&both, &[moved]).err();
        assert!(changed.is_some_and(|e| {
            e.code() == "ZN-C708"
                && e.to_string()
                    .contains("not the installed ones (people:user of people)")
        }));
        assert!(principal_matches(&both, &[]).is_err());
    }

    #[test]
    fn the_host_name_is_never_empty() {
        assert_ne!(hostname(), "");
    }

    // ── a release not finished, or one that came in during the create | #986 ──

    #[test]
    fn a_tenant_waits_for_the_release_under_way_and_says_which_one_came_in() {
        assert!(finished(None).is_ok());
        let waiting = finished(Some(4)).err().map(|e| (e.code(), e.to_string()));
        assert!(
            waiting.as_ref().is_some_and(
                |(code, text)| *code == "ZN-C708" && text.contains("release 4 is not finished")
            ),
            "{waiting:?}"
        );
        let later = ["later-0001-x".to_owned()];
        let none: &[String] = &[];
        assert!(moved(false, false, none).is_ok());
        let cases = [
            (true, none, "ZN-M114", "a newer release is installed"),
            (false, &later[..], "ZN-M114", "later-0001-x"),
            (false, none, "ZN-C708", "another release started"),
        ];
        for (one_behind, unknown, code, named) in cases {
            let refused = moved(true, one_behind, unknown).err();
            let refused = refused.map(|e| (e.code(), e.to_string()));
            assert!(
                refused.as_ref().is_some_and(|(c, text)| *c == code
                    && text.contains(named)
                    && text.contains("the same host resumes")),
                "{refused:?}"
            );
        }
    }
}
