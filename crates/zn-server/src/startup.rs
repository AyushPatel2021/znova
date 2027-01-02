//! Checks that refuse to serve with an unsafe database setup, and the background watch on the pool.
//!
//! - [`check_isolation`]: the application role must hold no right outside its own set, a control
//!   relation, a view or a function the migrations do not grant it, in any way (`ZN-H434`), and the
//!   control connection must read the host table.
//! - [`check_pool`]: the request pool connects as the configured application role, which is neither
//!   a superuser nor `BYPASSRLS`, owns no table, schema or the database, and is no member of a role
//!   that is or does (it could `SET ROLE` to it at run time), so row-level security applies
//!   (`ZN-H435`).
//! - [`watch_sessions`]: every [`SESSION_PROBE_EVERY`], idle pooled connections are probed for a
//!   session-level tenant setting (`ZN-S325`); one found marks the process unsafe, and readiness
//!   answers `503` from then on so it is taken out of service.
//! - [`check_across_role`]: the owner of the cross-tenant listing functions cannot be used to read
//!   across tenants (`ZN-H497`).
//! - [`check_pool`] and [`check_control`] also refuse a role that may change or remove rows of a
//!   table append-only for it (`ZN-H521`), and [`check_pool`] one that may `TRUNCATE` or `MAINTAIN`
//!   a table under the tenant policy (`ZN-H522`), read in the same statement as the role; and both
//!   a role that may attach a trigger to any table outside the system schemas (`ZN-H523`).
//! - [`install`] (`ZN_MIGRATE_ON_START=on`): the modules on `ZN_MODULE_PATH` are installed or
//!   upgraded through the install executor for every tenant, and the registry is built from what is
//!   installed.
//! - [`attach`] (`ZN_MIGRATE_ON_START=off`): the registry is built from the module path and the
//!   installed release a schema check found to fit ([`crate::schema`]), with nothing applied.

use std::collections::HashMap;
use std::time::Duration;

use tokio::task::JoinHandle;
use zn_engine::registry::Registry;
use zn_install::Executor;
use zn_sql::across::AcrossRole;
use zn_sql::control::Control;
use zn_sql::ddl::AppRole;
use zn_sql::{Db, DbError};

use crate::StartError;
use crate::admission::Holds;
use crate::config::{Config, OwnerUrl};
use crate::schema::Served;
use crate::state::AppState;

/// How often [`watch_sessions`] probes the pool.
pub const SESSION_PROBE_EVERY: Duration = Duration::from_secs(60);

/// Refuses to go on when `app_role`, a role it is a member of in any way, or `PUBLIC` holds any right
/// outside its own set ([`Control::role_outside_app_set`]): on a control relation a request could
/// list other tenants, and a view or definer function over any table reads past row-level security.
/// Also proves the control connection reads the host table. Checked at every start, after the
/// framework migrations; one statement besides the host read. With `newer` (a newer release
/// migrated, [`Control::newer_release`]), the catalog's marks extend the set (docs/decisions.md 7.1
/// "Own sets read from the catalog").
///
/// # Errors
/// `ZN-H434`, or the database error of the check (`42501` when the control role cannot read hosts).
pub async fn check_isolation(
    control: &Control,
    app_role: &AppRole,
    newer: bool,
) -> Result<(), StartError> {
    control
        .check_hosts_readable()
        .await
        .map_err(StartError::Db)?;
    match control
        .role_outside_app_set(app_role.ident(), newer)
        .await
        .map_err(StartError::Db)?
    {
        Some(object) => Err(StartError::Exposed {
            role: app_role.ident().as_str().to_owned(),
            object,
        }),
        None => Ok(()),
    }
}

/// Refuses a request pool that row-level security would not filter: another role than `app_role`, a
/// superuser, a `BYPASSRLS` role, a connection that logged in as another role and switched to it (a
/// superuser login could switch back), or a role that owns the database, a table or a schema, or is
/// a member of a superuser, `BYPASSRLS` or owning role (a `SET ROLE` at run time would escape
/// row-level security, and an owner may turn it off). Also a `REPLICATION` role or member, a member
/// of the predefined roles that read raw server files or run programs, and a role that may `CREATE`
/// in the tables' schema (review 2026-12-19b). Then a role that, itself, through a role it is a
/// member of or through `PUBLIC`, may `UPDATE`, `DELETE`, `TRUNCATE` or `MAINTAIN` a table
/// append-only for the application role, or `INSERT` into a read-only one ([`zn_sql::append_only`]),
/// and one that may `TRUNCATE` or `MAINTAIN` any table under the tenant policy (row-level security
/// filters neither), and one that holds `TRIGGER` on any table outside the system schemas, read in
/// the same statement.
///
/// # Errors
/// `ZN-H435`, `ZN-H521`, `ZN-H522`, `ZN-H523`, `ZN-H524`, or the database error of the check.
pub async fn check_pool(db: &Db, app_role: &AppRole) -> Result<(), StartError> {
    let role = db.role().await.map_err(StartError::Db)?;
    match role_problem(&role, app_role.ident().as_str(), "ZN_APP_ROLE") {
        Some(p) => Err(StartError::PoolRole(p)),
        None => append_only_problem(&role, "ZN_APP_ROLE")
            .or_else(|| truncate_problem(&role))
            .or_else(|| trigger_problem(&role, "ZN_APP_ROLE"))
            .or_else(|| default_grant_problem(&role, "ZN_APP_ROLE"))
            .map_or(Ok(()), Err),
    }
}

/// One probe of the pool: marks `state` unsafe when a connection carries a session tenant.
pub async fn probe_sessions(state: &AppState) {
    match state.db().check_no_session_tenant().await {
        Ok(()) => {}
        Err(e @ DbError::SessionTenant(_)) => {
            tracing::error!(error = %e, "a pooled connection carries a session tenant; not ready from now on");
            state.mark_unsafe();
        }
        Err(e) => tracing::warn!(error = %e, "the session probe failed"),
    }
}

/// Probes the pool every `every` until aborted.
#[must_use]
pub fn watch_sessions(state: AppState, every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            probe_sessions(&state).await;
        }
    })
}

/// What startup installed (or, without migrating, found installed): the registry it serves, the checked logic bundle text of each module with
/// logic (module name to `dist/logic.js`), and the schema release this start recorded, if any.
#[derive(Debug)]
pub struct Installed {
    pub registry: Registry,
    pub bundles: HashMap<String, String>,
    pub release: Option<i64>,
    /// The tenants held after their data could not be moved ([`crate::admission`]).
    pub holds: Holds,
    /// The references the database holds for bridges that wait, which a delete follows
    /// ([`AppState::set_held_keys`]).
    pub held_keys: Vec<zn_schema::HeldKey>,
}

/// Installs or upgrades the modules on the module path for every tenant through the install executor
/// (expand only: the contract of a release runs when the next one is applied, since an older release
/// may still be serving), then loads the registry of what is installed. The release before the
/// installed one (a rolling deploy) plans nothing and serves against the newer schema, and so do the
/// installed modules on a database a newer zn migrated; any other target there is refused
/// (`ZN-M114`).
///
/// A tenant whose data could not be moved (its shipped data failed, or a row alone ran a compute past
/// the logic deadline) is held (its requests refused, [`crate::admission`]) and the others serve; when there is at least one tenant and every one is held the start is refused
/// (`ZN-H439`), since nothing could be served: a bad release in a rolling deploy stops there.
///
/// # Errors
/// The executor's `ZN-M` error, `ZN-H432`, `ZN-H436`, `ZN-H439`, or the database error listing
/// tenants or reading the holds.
pub async fn install(
    config: &Config,
    owner: &OwnerUrl,
    control: &Control,
    db: &Db,
) -> Result<Installed, StartError> {
    let modules = zn_install::load_path(&config.module_path).map_err(StartError::Install)?;
    let tenants = control.tenant_ids().await.map_err(StartError::Db)?;
    let outcome = executor(config, owner.as_str(), db.clone())?
        .run(&modules, &tenants, &config.install_options())
        .await
        .map_err(StartError::Install)?;
    if outcome.one_behind {
        tracing::warn!("a newer release of the modules is installed; serving without installing");
    } else if outcome.older && outcome.newer.is_empty() {
        tracing::warn!("a newer release stopped part way; serving without installing");
    }
    warn_newer(&outcome.newer);
    // The run's own holds: read once for the tenants it had to move (one already up to date is never
    // held), so a start with nothing to do reads none.
    let held = outcome.holds.clone();
    tracing::info!(
        modules = modules.len(),
        tenants = tenants.len(),
        skipped = outcome.skipped,
        held = held.len(),
        release = ?outcome.release,
        ran = outcome.ran,
        "modules installed"
    );
    for h in &held {
        tracing::error!(
            tenant = h.tenant.0,
            code = %h.code,
            message = %h.message,
            "tenant held: refused on every channel until an install run moves it"
        );
    }
    let holds = Holds::new(held, tenants.len());
    if holds.every_tenant() {
        let mut codes: Vec<String> = tenants
            .iter()
            .filter_map(|&t| holds.get(t).map(|h| h.code.clone()))
            .collect();
        codes.dedup();
        return Err(StartError::AllHeld {
            tenants: tenants.len(),
            codes,
        });
    }
    let catalog = outcome.state.catalog().map_err(StartError::Install)?;
    let mut manifests = Vec::with_capacity(modules.len());
    let mut bundles = HashMap::new();
    for module in modules {
        if let Some(text) = module.bundle {
            bundles.insert(module.manifest.module.name.clone(), text);
        }
        manifests.push(module.manifest);
    }
    let registry = crate::load_registry(&manifests, &catalog, outcome.dev)?;
    Ok(Installed {
        registry,
        bundles,
        release: outcome.release,
        holds,
        held_keys: held_keys(&outcome.waiting, &catalog)?,
    })
}

/// Refuses to go on unless `across_role`, the owner of the cross-tenant listing functions
/// (docs/decisions.md 7.1), exists and cannot be used to read across tenants: not the application
/// role, which must not be a member of it either (it could `SET ROLE` to it), `NOLOGIN`, no
/// superuser, `BYPASSRLS`, `CREATEROLE`, `CREATEDB` or `REPLICATION`, a member of no role, no direct
/// member but the database owner or a superuser, `CREATE` in no schema nor the database; and unless
/// it really owns each reviewed function as `SECURITY DEFINER` with the fixed search path and no
/// other `SECURITY DEFINER` function exists. Runs after the framework migrations, which create the
/// functions. One statement on the request pool, sent together with [`check_pool`]'s.
///
/// With `newer` (the ledger holds framework migrations this binary does not know: a newer release
/// migrated, in a rolling deploy or before a rollback), a definer the role owns in the current schema
/// with the fixed search path outside this binary's list is that release's reviewed addition: the
/// start goes on and logs each one, with their count (docs/decisions.md 5 "Release N works against schema N-1 and N").
/// The writers of `audit_role` are no other definers here: [`check_audit_role`] judges them
/// (docs/decisions.md 7.7 "Writer definers").
///
/// The same statement reads the connection's current schema, where the planner creates module
/// tables: a delete job's edge gate names it, never the search path (#833 step 5b).
///
/// # Errors
/// `ZN-H497` naming the role and the first problem, or the database error of the check.
pub async fn check_across_role(
    db: &Db,
    across_role: &AppRole,
    audit_role: &AppRole,
    newer: bool,
) -> Result<String, StartError> {
    let check = db
        .across_check(across_role.ident(), audit_role.ident(), newer)
        .await
        .map_err(StartError::Db)?;
    let why = match check.role {
        AcrossRole::Fit => return Ok(check.schema),
        AcrossRole::Newer(functions) => {
            let count = functions.len();
            for function in &functions {
                tracing::warn!(
                    function = %function,
                    count,
                    "a newer release migrated: serving beside a cross-tenant function this release \
                     does not know"
                );
            }
            return Ok(check.schema);
        }
        AcrossRole::Missing => {
            "it does not exist; create it NOLOGIN as dev/initdb/01-roles.sql does".to_owned()
        }
        AcrossRole::Unfit(unfit) => unfit.to_string(),
    };
    Err(StartError::Across {
        role: across_role.ident().as_str().to_owned(),
        why,
    })
}

/// The registry a start that does not migrate serves: `modules` (the module path's, their bundles
/// checked) resolved through the installed catalog `served` found, with the held tenants read in
/// one statement across tenants ([`crate::holds::read`], `zn_held_tenants`: tenant ids only,
/// docs/decisions.md 7.1), whatever the number of tenants without a finished install run. Nothing
/// is applied. As [`install`], a start with every tenant (at least one) held is refused
/// (`ZN-H439`).
///
/// # Errors
/// `ZN-H432`, `ZN-H436`, `ZN-H439`, the executor's `ZN-M` error reading the catalog, or the
/// database error listing tenants or the holds.
pub async fn attach(
    control: &Control,
    db: &Db,
    modules: Vec<zn_install::Module>,
    served: Served,
) -> Result<Installed, StartError> {
    let tenants = control.tenant_ids().await.map_err(StartError::Db)?;
    let known: std::collections::HashSet<_> = tenants.iter().copied().collect();
    // A hold row of a tenant no longer listed serves nobody: left out, as before.
    let held: Vec<zn_install::Hold> = crate::holds::read(db)
        .await
        .map_err(StartError::Db)?
        .into_iter()
        .filter(|t| known.contains(t))
        .map(crate::holds::listed)
        .collect();
    if served.older {
        tracing::warn!("a newer release of the modules is installed; serving against it");
    }
    warn_newer(&served.newer);
    // A held tenant never has a finished run; the others without one serve on what they finished.
    // The count stops at UNSYNCED_CAP; zn migrate moves every one and names each.
    let unsynced = served.unsynced;
    let unfinished = usize::try_from(unsynced.n)
        .unwrap_or(0)
        .saturating_sub(held.len());
    if unsynced.capped {
        tracing::warn!(
            at_least = unsynced.n,
            held = held.len(),
            "at least this many tenants, held ones included, have no finished install run and \
             serve on the data steps they last finished; zn migrate moves and names each one"
        );
    } else if unfinished > 0 {
        tracing::warn!(
            tenants = unfinished,
            "tenants without a finished install run serve on the data steps they last finished; \
             run zn migrate"
        );
    }
    for h in &held {
        // The listing carries the tenant id only; zn tenant token shows the install error.
        tracing::error!(
            tenant = h.tenant.0,
            "tenant held: refused on every channel until an install run moves it"
        );
    }
    let holds = Holds::new(held, tenants.len());
    if holds.every_tenant() {
        // The listing reads no code: zn tenant token names each tenant's.
        return Err(StartError::AllHeld {
            tenants: tenants.len(),
            codes: Vec::new(),
        });
    }
    let catalog = served.state.catalog().map_err(StartError::Install)?;
    let mut manifests = Vec::with_capacity(modules.len());
    let mut bundles = HashMap::new();
    for module in modules {
        if let Some(text) = module.bundle {
            bundles.insert(module.manifest.module.name.clone(), text);
        }
        manifests.push(module.manifest);
    }
    let registry = crate::load_registry(&manifests, &catalog, served.dev)?;
    tracing::info!(
        modules = manifests.len(),
        tenants = tenants.len(),
        held = holds.len(),
        "serving the installed modules"
    );
    Ok(Installed {
        registry,
        bundles,
        release: None,
        holds,
        held_keys: held_keys(&served.waiting, &catalog)?,
    })
}

// ── The control connection's role | review 2026-12-19 ──

/// Refuses a control connection (`ZN_CONTROL_DATABASE_URL`) that is not the control role alone: one
/// that runs as another role, a superuser, a `BYPASSRLS` role, one that logged in as another role
/// and switched, or one that owns the database, a table or a schema or is a member of such a role
/// ([`check_pool`]'s judgement, against `control_role`); and one that is a member of `app_role` or
/// holds any right outside the control relations (a tenant table, a view over one, a sequence or a
/// function), itself, through a role it is a member of or through `PUBLIC` ([`control_problem`]). Host lookups for unauthenticated traffic run on it, and the tenant
/// policy keys on a session setting any role may set, so such a URL would serve them with every
/// tenant's rows in reach (rule 19). Then one that may `UPDATE`, `DELETE`, `TRUNCATE` or `MAINTAIN`
/// a table append-only for the control role (`ZN-H521`), and one that holds `TRIGGER` on any table
/// outside the system schemas (`ZN-H523`). One statement, a catalog read at start and once per CLI
/// command. With `newer` (a newer release migrated, [`Control::newer_release`]), a control table
/// carrying the catalog's mark counts as a control relation (docs/decisions.md 7.1 "Own sets read
/// from the catalog").
///
/// # Errors
/// `ZN-H520`, `ZN-H521`, `ZN-H523`, `ZN-H524`, or the database error of the check.
pub async fn check_control(
    control: &Control,
    control_role: &AppRole,
    app_role: &AppRole,
    newer: bool,
) -> Result<(), StartError> {
    let role = control
        .role(app_role, newer)
        .await
        .map_err(StartError::Db)?;
    match role_problem(&role.role, control_role.ident().as_str(), "ZN_CONTROL_ROLE")
        .or_else(|| control_problem(&role))
    {
        Some(p) => Err(StartError::ControlRole(p)),
        None => append_only_problem(&role.role, "ZN_CONTROL_ROLE")
            .or_else(|| trigger_problem(&role.role, "ZN_CONTROL_ROLE"))
            .or_else(|| default_grant_problem(&role.role, "ZN_CONTROL_ROLE"))
            .map_or(Ok(()), Err),
    }
}

/// The refusal of a role (named by `setting`) that may change or remove rows of a table append-only
/// for it, when its role read found one.
fn append_only_problem(role: &zn_sql::PoolRole, setting: &'static str) -> Option<StartError> {
    role.append_only
        .as_ref()
        .map(|table| StartError::AppendOnly {
            setting,
            role: role.name.clone(),
            table: table.clone(),
        })
}

/// Why `role` is not `expected` (named by `setting`) alone, a role row-level security applies to.
fn role_problem(role: &zn_sql::PoolRole, expected: &str, setting: &str) -> Option<String> {
    if role.session != role.name {
        Some(format!(
            "it logs in as {:?} and switches to {:?}; connect as {setting} itself",
            role.session, role.name
        ))
    } else if role.name != expected {
        Some(format!(
            "it connects as {:?}, not {setting} {expected:?}",
            role.name
        ))
    } else if role.superuser {
        Some(format!("{:?} is a superuser", role.name))
    } else if role.bypass_rls {
        Some(format!("{:?} has BYPASSRLS", role.name))
    } else if role.replication {
        Some(format!(
            "{:?} has REPLICATION, and the logical decoding functions read every row",
            role.name
        ))
    } else if let Some(other) = &role.escalation {
        Some(if *other == role.name {
            format!("{other:?} owns the database, a table or a schema; let another role own them")
        } else {
            format!(
                "{:?} is a member of {other:?}, a superuser, BYPASSRLS, REPLICATION, owning or \
                 server file or program role it could SET ROLE to; revoke that membership",
                role.name
            )
        })
    } else {
        role.schema_create.as_ref().map(|other| {
            format!(
                "{other:?} may CREATE in a schema or the database (itself, a role {:?} is a member \
                 of, or PUBLIC), where a function or operator it made could shadow one the \
                 statements call; revoke CREATE on every schema and the database",
                role.name
            )
        })
    }
}

/// Why the control role, already the control role alone ([`role_problem`]), still reaches the
/// tenants' rows: a membership of the application role (`ZN_APP_ROLE`), or a right on an object
/// outside its own set, the control relations (docs/decisions.md 7.1 "Own sets, not lists of what
/// is refused").
fn control_problem(role: &zn_sql::control::ControlRole) -> Option<String> {
    let name = &role.role.name;
    if let Some(app) = &role.app_member {
        Some(format!(
            "{name:?} is a member of ZN_APP_ROLE {app:?}, whose privileges reach every tenant's rows; \
             revoke that membership"
        ))
    } else {
        role.outside.as_ref().map(|object| {
            format!(
                "{name:?}, a role it is a member of, or PUBLIC holds {}, outside the control \
                 relations ({} and, while a newer release migrated, any table carrying the mark \
                 {:?}, with the sequences they own; no function but such a one carrying the mark \
                 {:?}; never an object it owns, a parameter right, a foreign server or wrapper, or \
                 a membership); revoke it from \
                 each of them (the control role reads control tables only, and a view or function \
                 over a tenant table reads every tenant's rows)",
                crate::held(object),
                zn_sql::control::CONTROL_RELATIONS.join(", "),
                zn_sql::control::CONTROL_MARK,
                zn_sql::control::FUNCTION_MARK,
            )
        })
    }
}

/// The refusal of a request pool role that may `TRUNCATE` or `MAINTAIN` a table under the tenant
/// policy, when its role read found one. The control role needs no such check: any privilege on a
/// tenant table already refuses it (`ZN-H520`).
fn truncate_problem(role: &zn_sql::PoolRole) -> Option<StartError> {
    role.tenant_truncate
        .as_ref()
        .map(|table| StartError::TenantTruncate {
            role: role.name.clone(),
            table: table.clone(),
        })
}

// ── No trigger right on any table | R-rights2 ──

/// The refusal of a role (named by `setting`) that may attach a trigger to a table, when its role
/// read found one: the trigger would run in every later statement on the table, the owner's too,
/// with that statement's rights (docs/decisions.md 7.1 "No trigger right on any table").
fn trigger_problem(role: &zn_sql::PoolRole, setting: &'static str) -> Option<StartError> {
    role.trigger.as_ref().map(|table| StartError::Trigger {
        setting,
        role: role.name.clone(),
        table: table.clone(),
    })
}

/// The refusal of a role (named by `setting`) that a default privilege would give a right it must
/// not hold on an object made later, when its role read found one (`ZN-H524`).
fn default_grant_problem(role: &zn_sql::PoolRole, setting: &'static str) -> Option<StartError> {
    role.default_grant
        .as_ref()
        .map(|revoke| StartError::DefaultGrant {
            setting,
            role: role.name.clone(),
            revoke: revoke.clone(),
        })
}

// ── The audit role and its writers (docs/decisions.md 7.7 "Writer definers") ──

/// Refuses to go on unless `audit_role`, the owner of the writer definers, is fit to own them
/// (`ZN-H665`) and its writers are in place with nothing else owned (`ZN-H666`;
/// `zn_sql::audit_role`): `control_role` the control role, `due` the writer migrations the ledger
/// holds, `newer` whether a newer release migrated (its added definers and replaced writers are
/// tolerated and logged by name, with their count). While no writer is due a missing role passes.
/// One statement on the request pool, sent together with [`check_pool`]'s and
/// [`check_across_role`]'s.
///
/// # Errors
/// `ZN-H665`, `ZN-H666`, or the database error of the check.
pub async fn check_audit_role(
    db: &Db,
    audit_role: &AppRole,
    control_role: &AppRole,
    due: &[String],
    newer: bool,
) -> Result<(), StartError> {
    let answer = db
        // The operator role is named with its writers (docs/decisions.md 7.10, L1): until then no
        // role but the owner may execute them.
        .audit_role(audit_role.ident(), control_role.ident(), None, due, newer)
        .await
        .map_err(StartError::Db)?;
    let tolerated = audit_verdict(audit_role.ident().as_str(), answer, !due.is_empty())?;
    let count = tolerated.len();
    for function in &tolerated {
        tracing::warn!(
            function = %function,
            count,
            "a newer release migrated: serving beside a writer definer this release does not know"
        );
    }
    Ok(())
}

/// The start's decision on the audit role's check: the names to log (tolerated for a newer
/// release), or the refusal. `due`: the ledger holds a migration that creates a writer.
fn audit_verdict(
    role: &str,
    answer: zn_sql::audit_role::AuditRole,
    due: bool,
) -> Result<Vec<String>, StartError> {
    use zn_sql::audit_role::AuditRole;
    let audit = |why: String| StartError::Audit {
        role: role.to_owned(),
        why,
    };
    match answer {
        AuditRole::Fit => Ok(Vec::new()),
        AuditRole::Missing if !due => Ok(Vec::new()),
        AuditRole::Newer(names) => Ok(names),
        AuditRole::Missing => Err(audit(
            "it does not exist, and the ledger holds a migration that creates a writer; create it \
             NOLOGIN, a member of no role"
                .to_owned(),
        )),
        AuditRole::Unfit(unfit) => Err(audit(unfit.to_string())),
        AuditRole::Writers(problem) => Err(StartError::Writers {
            role: role.to_owned(),
            why: problem.to_string(),
        }),
    }
}

// ── the executor every run uses, and a newer database (docs/decisions.md 5, #986) ──

/// The install executor as the owner at `owner_url` over `db`, with the audit body limit of `config`
/// and the framework migrations this binary knows ([`crate::migrate::lists`]), so every run sees a
/// database a newer zn migrated. The one place a run's executor is built: the server's start, `zn
/// migrate` and `zn tenant create`.
///
/// # Errors
/// `ZN-H431` when a list cannot be built (a framework bug).
pub fn executor(config: &Config, owner_url: &str, db: Db) -> Result<Executor, StartError> {
    let lists = crate::migrate::lists(config).map_err(StartError::Migrate)?;
    Ok(Executor::new(owner_url, config.app_role.clone(), db)
        .with_audit_body(config.audit.body)
        .with_framework(&crate::migrate::ids(&lists)))
}

/// Logs that a newer zn migrated the database this binary serves: the ids it does not know (the
/// first five and a count).
fn warn_newer(ids: &[String]) {
    if !ids.is_empty() {
        tracing::warn!(
            count = ids.len(),
            ids = %zn_install::newer::named(ids),
            "a newer zn migrated this database: serving beside framework migrations this release \
             does not know; this release plans nothing here"
        );
    }
}

// ── the references of the bridges that wait | docs/decisions.md 5 "A held bridge" (#1083) ──

/// The references the database holds for the bridges of `waiting`, by the names of `catalog`.
///
/// # Errors
/// `ZN-M079` when a recorded name is no identifier.
fn held_keys(
    waiting: &[zn_schema::Held],
    catalog: &zn_engine::physical::Catalog,
) -> Result<Vec<zn_schema::HeldKey>, StartError> {
    zn_schema::held_keys(waiting, catalog).map_err(|e| {
        StartError::Install(zn_install::InstallError::Record(format!(
            "a waiting bridge's reference: {e}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::{
        audit_verdict, control_problem, default_grant_problem, role_problem, trigger_problem,
    };
    use zn_sql::PoolRole;

    fn role(name: &str, session: &str) -> PoolRole {
        PoolRole {
            name: name.to_owned(),
            superuser: false,
            bypass_rls: false,
            session: session.to_owned(),
            escalation: None,
            replication: false,
            schema_create: None,
            append_only: None,
            tenant_truncate: None,
            trigger: None,
            default_grant: None,
        }
    }

    /// Every way a connection's role can fail to be the expected role alone names the setting or
    /// the role, and the expected role alone passes.
    #[test]
    fn every_role_problem_is_named() {
        let s = "ZN_CONTROL_ROLE";
        assert_eq!(
            role_problem(&role("zn_control", "zn_control"), "zn_control", s),
            None
        );
        let switched = role_problem(&role("zn_control", "owner"), "zn_control", s);
        assert!(switched.is_some_and(|m| m.contains("switches to") && m.contains(s)));
        let other = role_problem(&role("zn_app", "zn_app"), "zn_control", s);
        assert!(other.is_some_and(|m| m.contains("not ZN_CONTROL_ROLE \"zn_control\"")));
        let mut superuser = role("zn_control", "zn_control");
        superuser.superuser = true;
        let m = role_problem(&superuser, "zn_control", s);
        assert!(m.is_some_and(|m| m.ends_with("is a superuser")));
        let mut bypass = role("zn_control", "zn_control");
        bypass.bypass_rls = true;
        let m = role_problem(&bypass, "zn_control", s);
        assert!(m.is_some_and(|m| m.ends_with("has BYPASSRLS")));
        let mut owns = role("zn_control", "zn_control");
        owns.escalation = Some("zn_control".to_owned());
        let m = role_problem(&owns, "zn_control", s);
        assert!(m.is_some_and(|m| m.contains("owns the database, a table or a schema")));
        let mut member = role("zn_control", "zn_control");
        member.escalation = Some("owner".to_owned());
        let m = role_problem(&member, "zn_control", s);
        assert!(m.is_some_and(|m| m.contains("is a member of \"owner\"")));
    }

    /// The ways around row-level security outside SQL (review 2026-12-19b): a `REPLICATION` role, a
    /// member of a server file or program role (named through the escalation), and `CREATE` in a
    /// schema or the database, each named; the role alone passes.
    #[test]
    fn replication_server_roles_and_schema_create_are_named() {
        let s = "ZN_APP_ROLE";
        let mut replication = role("zn_app", "zn_app");
        replication.replication = true;
        let m = role_problem(&replication, "zn_app", s);
        assert!(m.is_some_and(|m| m.contains("has REPLICATION")));
        let mut files = role("zn_app", "zn_app");
        files.escalation = Some("pg_read_server_files".to_owned());
        let m = role_problem(&files, "zn_app", s);
        assert!(
            m.is_some_and(|m| m.contains("is a member of \"pg_read_server_files\"")
                && m.contains("server file or program role"))
        );
        let mut create = role("zn_app", "zn_app");
        create.schema_create = Some("zn_app".to_owned());
        let m = role_problem(&create, "zn_app", s);
        assert!(m.is_some_and(|m| m.contains("may CREATE in a schema or the database")));
        // The escalation is named before the schema privilege.
        let mut both = files.clone();
        both.schema_create = Some("zn_app".to_owned());
        let m = role_problem(&both, "zn_app", s);
        assert!(m.is_some_and(|m| m.contains("pg_read_server_files")));
        assert_eq!(role_problem(&role("zn_app", "zn_app"), "zn_app", s), None);
    }

    /// A control role that is the control role alone still fails when it is a member of the
    /// application role or reaches an object outside the control relations, the membership named
    /// first; neither passes.
    #[test]
    fn a_control_role_reaching_tenant_rows_is_named() {
        let reach = |app: Option<&str>, object: Option<&str>| zn_sql::control::ControlRole {
            role: role("zn_control", "zn_control"),
            app_member: app.map(str::to_owned),
            outside: object.map(str::to_owned),
        };
        assert_eq!(control_problem(&reach(None, None)), None);
        let m = control_problem(&reach(Some("zn_app"), Some("table orders")));
        assert!(
            m.as_deref()
                .is_some_and(|m| m.contains("member of ZN_APP_ROLE \"zn_app\"")),
            "{m:?}"
        );
        let m = control_problem(&reach(None, Some("view orders_all")));
        assert!(
            m.as_deref().is_some_and(|m| m.starts_with(
                "\"zn_control\", a role it is a member of, or PUBLIC holds a right on view \
                 orders_all, outside the control relations (zn_flag, "
            ) && m.contains("revoke it from each of them")
                && m.contains(zn_sql::control::CONTROL_MARK)),
            "{m:?}"
        );
        let m = control_problem(&reach(None, Some("membership of pg_signal_backend")));
        assert!(
            m.as_deref()
                .is_some_and(|m| m.contains("holds a membership of pg_signal_backend, outside")),
            "{m:?}"
        );
    }

    /// A role holding `TRIGGER` somewhere is refused with `ZN-H523`, naming the setting, the role
    /// and the table; one holding none passes.
    #[test]
    fn a_trigger_right_is_named() {
        assert!(trigger_problem(&role("zn_app", "zn_app"), "ZN_APP_ROLE").is_none());
        let mut holding = role("zn_control", "zn_control");
        holding.trigger = Some("zn_secret_check".to_owned());
        let m = trigger_problem(&holding, "ZN_CONTROL_ROLE").map(|e| e.to_string());
        assert!(
            m.as_deref().is_some_and(|m| m.starts_with(
                "ZN-H523: ZN_CONTROL_ROLE \"zn_control\", a role it is a member of, or PUBLIC holds \
                 TRIGGER on zn_secret_check:"
            )),
            "{m:?}"
        );
    }

    #[test]
    fn a_default_grant_is_named_with_its_revoke() {
        assert!(default_grant_problem(&role("zn_app", "zn_app"), "ZN_APP_ROLE").is_none());
        let mut given = role("zn_app", "zn_app");
        let revoke = "ALTER DEFAULT PRIVILEGES FOR ROLE znova REVOKE TRIGGER ON TABLES FROM zn_app";
        given.default_grant = Some(revoke.to_owned());
        let m = default_grant_problem(&given, "ZN_APP_ROLE").map(|e| e.to_string());
        assert!(
            m.as_deref().is_some_and(|m| m.starts_with(
                "ZN-H524: ZN_APP_ROLE \"zn_app\", a role it is a member of, or PUBLIC"
            ) && m.ends_with(&format!("undo it with: {revoke}"))),
            "{m:?}"
        );
    }

    // ── the audit role's verdict (docs/decisions.md 7.7 "Writer definers") ──

    #[test]
    fn the_audit_verdict_passes_a_fit_role_and_a_missing_one_before_any_writer() {
        use zn_sql::audit_role::{AuditRole, AuditUnfit, WriterProblem};
        assert!(audit_verdict("zn_audit", AuditRole::Fit, true).is_ok_and(|n| n.is_empty()));
        assert!(audit_verdict("zn_audit", AuditRole::Missing, false).is_ok_and(|n| n.is_empty()));
        let names = vec!["public.zn_x(bytea)".to_owned()];
        assert_eq!(
            audit_verdict("zn_audit", AuditRole::Newer(names.clone()), true).ok(),
            Some(names)
        );
        let missing = audit_verdict("zn_audit", AuditRole::Missing, true)
            .map_err(|e| e.to_string())
            .expect_err("refused once a writer is due");
        assert!(
            missing.starts_with("ZN-H665: ZN_AUDIT_ROLE \"zn_audit\" cannot own the writer definers: it does not exist"),
            "{missing}"
        );
        let unfit = audit_verdict("zn_audit", AuditRole::Unfit(AuditUnfit::Login), false)
            .map_err(|e| e.to_string())
            .expect_err("refused");
        assert!(
            unfit.starts_with("ZN-H665:") && unfit.contains("NOLOGIN"),
            "{unfit}"
        );
        let writers = audit_verdict(
            "zn_audit",
            AuditRole::Writers(WriterProblem::Owns("function public.f()".to_owned())),
            false,
        )
        .map_err(|e| e.to_string())
        .expect_err("refused");
        assert_eq!(
            writers,
            "ZN-H666: the writer definers of ZN_AUDIT_ROLE \"zn_audit\" are not in place: it owns \
             function public.f(), which is not one of the reviewed writers"
        );
    }
}
