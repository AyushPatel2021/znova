//! `zn plan`, `zn migrate` and `zn serve`: the database commands, configured from the environment
//! like the server (`zn_server::config::Config`).
//!
//! `zn migrate` runs exactly what the server's start runs, framework migrations then the install
//! executor for every tenant, with the decisions only a human makes: approving a plan above R1
//! (`--confirm-risk`), contracting now (`--contract`), a downgrade (`--downgrade`) and flagging a dev
//! database (`--mark-dev`). `zn plan` shows the same steps without changing anything.

use std::io::Write;

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_install::schema::RELEASE_MIGRATION;
use zn_install::{
    AsIs, InstallError, Installed, Module, Options, Outcome, PendingContract, State, Tenants,
};
use zn_schema::{Held, Phase, Plan, Step};
use zn_server::config::{Config, OwnerUrl};
use zn_server::migrate;
use zn_sql::control::{Control, Migrator};
use zn_sql::ddl::FrameworkMigration;
use zn_sql::{Db, Limits};

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io};

/// SQLSTATE `undefined_table`: the migration ledger does not exist yet (a fresh database).
const UNDEFINED_TABLE: &str = "42P01";

const PLAN_OPTS: &[Opt] = &[Opt::switch("json")];
const MIGRATE_OPTS: &[Opt] = &[
    Opt::value("confirm-risk"),
    Opt::switch("contract"),
    Opt::switch("downgrade"),
    Opt::switch("mark-dev"),
    Opt::value("page-rows"),
    Opt::switch("all-tenants"),
    Opt::value("compute-ms"),
    Opt::value("page-budget-ms"),
    Opt::value("lock-wait-ms"),
    Opt::switch("json"),
    Opt::value("cascade-wait-ms"),
];

/// The server's configuration from `env`, its limits set for this process.
///
/// # Errors
/// `ZN-H430`; `ZN-H437` when other compile limits are already in force, `ZN-J731` when another
/// job payload limit is.
pub fn config(env: &Env) -> Result<Config, CliError> {
    let config = Config::from_vars(|k| env.var(k))?;
    zn_server::process_limits(&config)?;
    Ok(config)
}

/// The framework migration lists, in the order the server applies them
/// ([`zn_server::migrate::lists`]).
///
/// # Errors
/// `ZN-H431` when a list cannot be built.
pub fn lists(config: &Config) -> Result<Vec<Vec<FrameworkMigration>>, CliError> {
    Ok(migrate::lists(config)?)
}

/// The owner's connection string, which `command` needs (`ZN_ADMIN_DATABASE_URL`).
///
/// # Errors
/// `ZN-C720` when it is not set.
pub fn owner<'a>(config: &'a Config, command: &str) -> Result<&'a str, CliError> {
    config
        .admin_database_url
        .as_ref()
        .map(OwnerUrl::as_str)
        .ok_or_else(|| {
            CliError::Owner(format!(
                "zn {command} needs ZN_ADMIN_DATABASE_URL, the database owner: it runs the framework \
                 migrations and the schema changes (the server itself no longer needs it)"
            ))
        })
}

/// The install executor's pool as the application role: one reader, two writers, on the install
/// bounds (`DbConfig::install`: a recompute or backfill page may take minutes).
///
/// # Errors
/// `ZN-S320`, `ZN-S326`.
pub async fn pool(config: &Config) -> Result<Db, CliError> {
    Ok(Db::connect(&config.install_pool()).await?)
}

/// The control connection on its own bounds, refused unless it runs as the control role alone and
/// the application role holds nothing outside its own set (as a server start refuses both), the
/// catalog's marks counting only when a newer release migrated (docs/decisions.md 7.1 "Own sets
/// read from the catalog").
///
/// # Errors
/// `ZN-S320`, `ZN-S326`; `ZN-H520` for another role; `ZN-H434` for the application role.
pub async fn control(config: &Config) -> Result<Control, CliError> {
    let control = Control::connect_with(&config.control_database_url, Limits::CONTROL).await?;
    let newer = control
        .newer_release(&migrate::ids(&lists(config)?))
        .await?;
    zn_server::startup::check_control(&control, &config.control_role, &config.app_role, newer)
        .await
        .map_err(CliError::Start)?;
    zn_server::check_isolation(&control, &config.app_role, newer).await?;
    Ok(control)
}

/// The modules on `ZN_MODULE_PATH`, their bundles checked as the executor checks them.
fn target(config: &Config) -> Result<Vec<Module>, CliError> {
    let modules = zn_install::load_path(&config.module_path)?;
    for module in &modules {
        zn_install::bundle::check(module)?;
    }
    Ok(modules)
}

/// `zn plan`.
///
/// # Errors
/// `ZN-H430`, `ZN-S320`/`ZN-S321`, the executor's `ZN-M` errors (`ZN-M077`, `ZN-M078`, ...).
pub async fn plan(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, PLAN_OPTS, "plan")?;
    a.at_most(0, "plan")?;
    let config = config(env)?;
    let owner = owner(&config, "plan")?;
    let modules = target(&config)?;
    let lists = lists(&config)?;
    let m = Migrator::connect(owner, migrate::LOCK_TIMEOUT_MS).await?;
    let applied = match m.applied().await {
        Ok(ids) => ids,
        Err(e) if e.sqlstate() == Some(UNDEFINED_TABLE) => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let waiting = migrate::pending(&lists, &applied)?;
    let unknown = migrate::unknown(&lists, &applied);
    // Two histories: zn migrate stops before anything else.
    let diverged = migrate::refuse_diverged(&lists, &applied, &waiting).err();
    let pending: Vec<&'static str> = waiting.into_iter().map(|p| p.id).collect();
    let framework = Framework {
        pending: &pending,
        unknown: &unknown,
    };
    let installed = if !applied.iter().any(|id| id == RELEASE_MIGRATION) {
        // Before the release table exists nothing is installed.
        Installed::nothing()
    } else if pending.iter().any(|id| id.starts_with("install-")) {
        // The releases are there, but not every column they are read with.
        if a.switch("json") {
            writeln!(io.out, "{}", unknown_json(framework, diverged.as_ref()))?;
        } else {
            write_framework(io.out, framework)?;
            writeln!(io.out, "installed: unknown: {UNKNOWN}")?;
            write_refusal(io.out, diverged.map(|e| e.to_string()).as_deref())?;
        }
        return Ok(0);
    } else {
        let db = pool(&config).await?;
        zn_server::startup::executor(&config, owner, db)?
            .installed_numbered()
            .await?
    };
    let manifests: Vec<_> = modules.iter().map(|m| m.manifest.clone()).collect();
    let answer = Answer::of(&installed, &manifests, &unknown, diverged.as_ref());
    let catalog = installed.state.catalog()?;
    Registry::load(&manifests, &catalog).map_err(zn_install::InstallError::Manifests)?;
    let bridges = installed.waiting(&manifests, answer.serves);
    let plan = if answer.plans() {
        // On a newer database only --downgrade plans, and it keeps the indexes it does not know.
        let retired = zn_install::source::retired(&modules);
        installed.plan(&manifests, &retired, &config.app_role, !unknown.is_empty())?
    } else {
        // Whatever the flag, zn migrate plans nothing here, so there is no plan to show.
        zn_install::apply::empty_plan()
    };
    let Installed {
        state,
        dev,
        pending: contract,
        ..
    } = installed;
    let contract = contract.as_ref();
    let sha = zn_install::plan_sha256(&plan);
    if a.switch("json") {
        let installed = !state.target.is_empty();
        let out = plan_json(
            framework,
            (installed, dev),
            (contract, &answer, &bridges),
            &plan,
            &sha,
        );
        writeln!(io.out, "{out}")?;
    } else {
        write_plan(
            io.out,
            framework,
            (&state, dev),
            (contract, &answer, &bridges),
            &plan,
            &sha,
        )?;
    }
    Ok(0)
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Expand => "expand",
        Phase::Contract => "contract",
    }
}

/// `zn plan --json`.
#[must_use]
pub fn plan_json(
    framework: Framework<'_>,
    (installed, dev): (bool, bool),
    (contract, answer, bridges): (Option<&PendingContract>, &Answer, &[Held]),
    plan: &Plan,
    sha: &str,
) -> Value {
    let steps: Vec<Value> = plan.steps.iter().map(step_json).collect();
    let warnings: Vec<Value> = plan
        .warnings
        .iter()
        .map(|w| json!({"code": w.code, "module": w.module, "pointer": w.pointer, "message": w.message}))
        .collect();
    json!({
        "framework_pending": framework.pending,
        "framework_unknown": framework.unknown,
        "installed": installed,
        "dev": dev,
        "risk": format!("{:?}", plan.risk()),
        "sha256": sha,
        "steps": steps,
        "warnings": warnings,
        "disabled": plan.disabled,
        "waiting": waiting_json(bridges),
        "pending_contract": contract.map(contract_json),
        "serves": answer.serves.map(serves_name),
        "refused": answer.refused,
        "downgrade_refused": answer.downgrade_refused,
        "unknown": null,
    })
}

fn write_plan(
    out: &mut dyn Write,
    framework: Framework<'_>,
    (state, dev): (&State, bool),
    (contract, answer, bridges): (Option<&PendingContract>, &Answer, &[Held]),
    plan: &Plan,
    sha: &str,
) -> Result<(), CliError> {
    write_framework(out, framework)?;
    let installed: Vec<String> = state
        .target
        .versions()
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    writeln!(
        out,
        "installed: {}{}",
        if installed.is_empty() {
            "nothing".to_owned()
        } else {
            installed.join(", ")
        },
        if dev { " (dev database)" } else { "" }
    )?;
    write_waiting(out, bridges)?;
    if let Some(contract) = contract {
        write_contract(out, contract)?;
    }
    if let Some(as_is) = answer.serves {
        return write_as_is(out, as_is, framework.unknown);
    }
    write_refusal(out, answer.refused.as_deref())?;
    if let Some(refused) = &answer.downgrade_refused {
        writeln!(out, "zn migrate --downgrade refuses: {refused}")?;
        return Ok(());
    }
    writeln!(
        out,
        "schema plan: {} step(s), risk {:?}, sha256 {sha}",
        plan.steps.len(),
        plan.risk()
    )?;
    for step in &plan.steps {
        writeln!(out, "  {}", step.note())?;
    }
    for w in &plan.warnings {
        writeln!(
            out,
            "warning {} [{} {}] {}",
            w.code, w.module, w.pointer, w.message
        )?;
    }
    if plan.has_disabled() {
        writeln!(
            out,
            "dev build: {} (applied only to a database flagged dev: zn migrate --mark-dev)",
            plan.disabled.join(", ")
        )?;
    }
    if plan.risk() > zn_schema::Risk::R1 {
        writeln!(out, "apply with: zn migrate --confirm-risk {sha}")?;
    }
    Ok(())
}

/// `zn migrate`.
///
/// # Errors
/// `ZN-H430`, `ZN-H431`, `ZN-H434`, `ZN-M102`, `ZN-M110`, `ZN-M114`, `ZN-M131`, `ZN-M145`, database
/// errors and the executor's `ZN-M` errors.
pub async fn migrate(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, MIGRATE_OPTS, "migrate")?;
    a.at_most(0, "migrate")?;
    let config = config(env)?;
    // Refused before anything connects.
    let page_rows = page_rows(&a, &config)?;
    let compute = compute_ms(&a, &config)?;
    let page_budget = page_budget_ms(&a, &config)?;
    let lock_wait = lock_wait_ms(&a, &config)?;
    let cascade_wait = cascade_wait_ms(&a, &config)?;
    let owner = owner(&config, "migrate")?;
    let modules = zn_install::load_path(&config.module_path)?;
    let json = a.switch("json");
    // The whole run is one unit of work, so `--json` can say what it sent (decisions 5 "RO2 gate",
    // check 4); text goes out as each half finishes, as before.
    let (ran, sent) = zn_obs::scope(
        zn_obs::Begin::new(zn_obs::Channel::Install),
        Box::pin(async {
            let applied = migrate::run_waiting(
                owner,
                &lists(&config)?,
                lock_wait,
                config.install.concurrent_lock,
            )
            .await?;
            if !json {
                write_applied(io.out, &applied)?;
            }
            let control = control(&config).await?;
            let db = pool(&config).await?;
            zn_server::startup::check_pool(&db, &config.app_role).await?;
            let executor = zn_server::startup::executor(&config, owner, db)?;
            let dev = a.switch("mark-dev");
            if dev {
                executor.mark_dev().await?;
                if !json {
                    writeln!(io.out, "database flagged dev")?;
                }
            }
            let tenants = control.tenant_ids().await?;
            let options = Options {
                approved: a.value("confirm-risk").map(str::to_owned),
                contract: a.switch("contract"),
                downgrade: a.switch("downgrade"),
                page_rows,
                compute,
                page_budget,
                lock_wait,
                cascade_wait,
                tenants: if a.switch("all-tenants") {
                    Tenants::All
                } else {
                    Tenants::Stale
                },
                ..config.install_options()
            };
            if options.contract {
                // Said before it happens; stdout holds one object with --json.
                let out = if json { &mut *io.err } else { &mut *io.out };
                writeln!(out, "{CONTRACT_NOTICE}")?;
            }
            let outcome = executor.run(&modules, &tenants, &options).await?;
            Ok::<_, CliError>((applied, dev, outcome))
        }),
    )
    .await;
    let (applied, dev, outcome) = ran?;
    if json {
        let v = migrate_json(&applied, dev, &outcome, sent.stats);
        writeln!(io.out, "{v}")?;
    } else {
        write_outcome(io.out, &outcome)?;
    }
    // A failed partition step that left the current and next months in place does not fail the
    // run; it goes to stderr, and the next run or `zn maintain` tries it again (decisions 7.7).
    crate::maintain::write_failures(io.err, &outcome.partitions)?;
    Ok(0)
}

/// What a run of the executor did, one line per fact.
///
/// # Errors
/// `ZN-C710`.
pub fn write_outcome(out: &mut dyn Write, o: &Outcome) -> Result<(), CliError> {
    if o.older {
        let as_is = if o.one_behind {
            AsIs::OneBehind
        } else {
            AsIs::Settled
        };
        return write_as_is(out, as_is, &o.newer);
    }
    match o.release {
        Some(id) => writeln!(
            out,
            "schema release {id} recorded: {} step(s) planned, {} ran, risk {:?}, sha256 {}",
            o.plan.steps.len(),
            o.ran,
            o.plan.risk(),
            o.plan_sha256
        )?,
        None => writeln!(out, "schema: up to date")?,
    }
    if let Some(id) = o.contracted {
        writeln!(out, "contract steps of release {id} ran")?;
    }
    write_waiting(out, &o.waiting)?;
    for t in &o.tenants {
        writeln!(
            out,
            "tenant {}: {} module(s) recorded, {} role record(s) created, {} relabelled, {} \
             value(s) recomputed{}",
            t.tenant.0,
            t.modules.len(),
            t.roles.created.len(),
            t.roles.relabelled.len(),
            t.recomputed,
            if t.removed.is_empty() {
                String::new()
            } else {
                format!(", forgot {}", t.removed.join(", "))
            }
        )?;
        let p = t.paging;
        if p.pages > 0 {
            writeln!(
                out,
                "tenant {} recompute: {} page(s), longest {} ms (compute {} ms), {} lock retry(s), \
                 {} halving(s), {} second try(s), {} over the page budget, {} regrown, {} \
                 cancelled",
                t.tenant.0,
                p.pages,
                p.longest_page.as_millis(),
                p.longest_compute.as_millis(),
                p.lock_retries,
                p.halvings,
                p.second_tries,
                p.overruns,
                p.growths,
                p.cancels
            )?;
        }
        if t.data.halvings > 0 {
            writeln!(
                out,
                "tenant {} shipped data: {} settle page halving(s) (fewer with a smaller \
                 ZN_INSTALL_PAGE_ROWS)",
                t.tenant.0, t.data.halvings
            )?;
        }
        for (model, field, records) in t.mixed.iter() {
            let first: Vec<String> = records.first.iter().map(i64::to_string).collect();
            writeln!(
                out,
                "tenant {}: {} {model} record(s) keep {field} as stored: its rows are in two \
                 currencies (ZN-H871): first {}",
                t.tenant.0,
                records.count,
                first.join(", ")
            )?;
        }
        for (what, left) in [("field", &t.empty.computes), ("rule", &t.empty.constraints)] {
            for (model, name, records) in left.iter() {
                let first: Vec<String> = records.first.iter().map(i64::to_string).collect();
                writeln!(
                    out,
                    "tenant {}: {} {model} record(s) passed over for the {what} {name}: a required \
                     field it reads holds no value: first {}",
                    t.tenant.0,
                    records.count,
                    first.join(", ")
                )?;
            }
        }
    }
    for h in &o.holds {
        writeln!(
            out,
            "tenant {} held, refused on every channel until a run moves it: {}",
            h.tenant.0,
            crate::tenant::release::printable(&h.message)
        )?;
    }
    if o.skipped > 0 {
        writeln!(out, "{} tenant(s) already up to date: skipped", o.skipped)?;
    }
    let c = o.cascade;
    if c.waited_ms > 0 || c.refused > 0 {
        writeln!(
            out,
            "delete jobs: waited {} ms, refused {} held tenant job(s)",
            c.waited_ms, c.refused
        )?;
    }
    Ok(())
}

/// `zn serve`.
///
/// # Errors
/// `ZN-C701`, `ZN-H430` and every start error of the server.
pub async fn serve(rest: &[String], env: &Env) -> Result<u8, CliError> {
    let a = args::parse(rest, &[], "serve")?;
    a.at_most(0, "serve")?;
    let config = config(env)?;
    zn_server::serve(config).await?;
    Ok(0)
}

/// The rows per recompute page of one `zn migrate`: `--page-rows`, else `ZN_INSTALL_PAGE_ROWS`
/// (`config`, 2,000 by default). The variable is checked even when the flag overrides it: `config`
/// read it first.
///
/// # Errors
/// `ZN-M110` when `--page-rows` is not a whole number from 1 to 10,000.
fn page_rows(a: &args::Args, config: &Config) -> Result<zn_install::PageRows, CliError> {
    a.value("page-rows")
        .map_or(Ok(config.install.rows), |text| {
            Ok(zn_install::PageRows::parse(text)?)
        })
}

/// The compute deadline of each recompute page of one `zn migrate`: `--compute-ms`, else
/// `ZN_INSTALL_COMPUTE_MS` (`config`, 1,000 by default). The variable is checked even when the flag
/// overrides it: `config` read it first.
///
/// # Errors
/// `ZN-M131` when `--compute-ms` is not a whole number from 1 to 30,000.
fn compute_ms(a: &args::Args, config: &Config) -> Result<zn_install::ComputeDeadline, CliError> {
    a.value("compute-ms")
        .map_or(Ok(config.install.compute), |text| {
            Ok(zn_install::ComputeDeadline::parse(text)?)
        })
}

/// The page budget of each recompute page of one `zn migrate`: `--page-budget-ms`, else
/// `ZN_INSTALL_PAGE_BUDGET_MS` (`config`: 500, or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` if shorter).
/// The variable is checked even when the flag overrides it: `config` read it first.
///
/// # Errors
/// `ZN-M145` when `--page-budget-ms` is not a whole number from 1 to 60,000.
fn page_budget_ms(a: &args::Args, config: &Config) -> Result<zn_install::PageBudget, CliError> {
    a.value("page-budget-ms")
        .map_or(Ok(config.install.budget), |text| {
            Ok(zn_install::PageBudget::parse(text)?)
        })
}

/// The longest wait for the framework migration lock of one `zn migrate`: `--lock-wait-ms`, else
/// `ZN_MIGRATION_LOCK_WAIT_MS` (`config`, 600,000 by default). The variable is checked even when
/// the flag overrides it: `config` read it first.
///
/// # Errors
/// `ZN-S396` when `--lock-wait-ms` is not a whole number from 1,000 to 86,400,000.
fn lock_wait_ms(a: &args::Args, config: &Config) -> Result<zn_sql::control::LockWait, CliError> {
    a.value("lock-wait-ms")
        .map_or(Ok(config.install.lock_wait), |text| {
            Ok(zn_sql::control::LockWait::parse(text)?)
        })
}

// ── zn migrate --json (decisions 5 "RO2 gate") ──

/// The framework migrations line of `zn migrate`.
///
/// # Errors
/// `ZN-C710`.
fn write_applied(out: &mut dyn Write, applied: &[&str]) -> Result<(), CliError> {
    if applied.is_empty() {
        writeln!(out, "framework migrations: up to date")?;
    } else {
        writeln!(out, "framework migrations applied: {}", applied.join(", "))?;
    }
    Ok(())
}

/// `zn migrate --json`: what the run applied, moved, held and skipped, and what it sent to the
/// database (`sent`: every statement and round trip of the run, framework migrations included), so
/// the upgrade gate compares a second run with a run that has nothing to do.
#[must_use]
pub fn migrate_json(applied: &[&str], dev: bool, o: &Outcome, sent: zn_obs::Stats) -> Value {
    let tenants: Vec<Value> = o
        .tenants
        .iter()
        .map(|t| {
            let listed = |name: &str, kept: &zn_logic::mixed::KeptTotals| -> Vec<Value> {
                kept.iter()
                    .map(|(model, of, r)| {
                        json!({"model": model, name: of, "count": r.count, "first": r.first})
                    })
                    .collect()
            };
            let mut empty = listed("field", &t.empty.computes);
            empty.extend(listed("constraint", &t.empty.constraints));
            json!({
                "tenant": t.tenant.0,
                "modules": t.modules.len(),
                "recomputed": t.recomputed,
                "pages": t.paging.pages,
                "mixed_totals": listed("field", &t.mixed),
                "empty_inputs": empty,
            })
        })
        .collect();
    let holds: Vec<Value> = o
        .holds
        .iter()
        .map(|h| json!({"tenant": h.tenant.0, "code": h.code, "message": h.message}))
        .collect();
    json!({
        "framework_applied": applied,
        "dev_flagged": dev,
        "older": o.older,
        "one_behind": o.one_behind,
        "framework_unknown": o.newer,
        "release": o.release,
        "steps_planned": o.plan.steps.len(),
        "steps_ran": o.ran,
        "contracted": o.contracted,
        "tenants": tenants,
        "held": o.held.iter().map(|h| h.tenant.0).collect::<Vec<i64>>(),
        "holds": holds,
        "skipped": o.skipped,
        "waiting": waiting_json(&o.waiting),
        "cascade_waited_ms": o.cascade.waited_ms,
        "cascade_refused": o.cascade.refused,
        "statements": sent.statements,
        "round_trips": sent.round_trips,
    })
}

/// The install's wait for delete jobs of one `zn migrate`: `--cascade-wait-ms`, else
/// `ZN_INSTALL_CASCADE_WAIT_MS` (`config`, 900,000 by default). The variable is checked even when
/// the flag overrides it: `config` read it first.
///
/// # Errors
/// `ZN-M102` when `--cascade-wait-ms` is not a whole number from 0 to 86,400,000.
fn cascade_wait_ms(a: &args::Args, config: &Config) -> Result<zn_install::CascadeWait, CliError> {
    a.value("cascade-wait-ms")
        .map_or(Ok(config.install.cascade_wait), |text| {
            Ok(zn_install::CascadeWait::parse(text)?)
        })
}

// ── the pending contract | docs/decisions.md 5 "The install executor" (#985) ──

fn step_json(s: &Step) -> Value {
    json!({
        "phase": phase_name(s.phase),
        "stage": format!("{:?}", s.stage),
        "risk": format!("{:?}", s.risk),
        "subject": s.subject,
        "reason": s.reason,
    })
}

/// `pending_contract` of `zn plan --json`: the release that waits for it, its steps, why they are
/// planned again (null: they run as recorded) and why no run of this zn can run them (null: one
/// can).
fn contract_json(c: &PendingContract) -> Value {
    json!({
        "release": c.release,
        "steps": c.steps.iter().flatten().map(step_json).collect::<Vec<_>>(),
        "planned_again": c.again,
        "refused": c.steps.as_ref().err().map(ToString::to_string),
    })
}

/// The pending contract, before the plan: a new release runs it first.
fn write_contract(out: &mut dyn Write, c: &PendingContract) -> Result<(), CliError> {
    let release = c.release;
    match &c.steps {
        Err(e) => writeln!(
            out,
            "pending contract of release {release}: cannot run: {e}"
        )?,
        Ok(steps) => {
            let how = c
                .again
                .as_ref()
                .map_or_else(String::new, |why| format!(", planned again: {why}"));
            writeln!(
                out,
                "pending contract of release {release}: {} step(s){how}",
                steps.len()
            )?;
            for step in steps {
                writeln!(out, "  {}", step.note())?;
            }
        }
    }
    Ok(())
}

/// Why `zn plan` prints no plan on a database whose releases this `zn` cannot read yet.
const UNKNOWN: &str = "the installed release and the contract it may still wait for cannot be read \
                       until zn migrate has applied the framework migrations";

/// `zn plan --json` when what is installed is unknown: the keys of [`plan_json`], null but for the
/// framework migrations and the refusal of two histories (`diverged`).
fn unknown_json(framework: Framework<'_>, diverged: Option<&migrate::MigrateError>) -> Value {
    json!({
        "framework_pending": framework.pending,
        "framework_unknown": framework.unknown,
        "installed": null,
        "dev": null,
        "risk": null,
        "sha256": null,
        "steps": null,
        "warnings": null,
        "disabled": null,
        "waiting": null,
        "pending_contract": null,
        "serves": null,
        "refused": diverged.map(ToString::to_string),
        "downgrade_refused": diverged.map(ToString::to_string),
        "unknown": UNKNOWN,
    })
}

fn write_framework(out: &mut dyn Write, framework: Framework<'_>) -> Result<(), CliError> {
    let Framework { pending, unknown } = framework;
    if !unknown.is_empty() {
        writeln!(
            out,
            "framework migrations this zn does not know: {} ({}): a newer zn migrated this database",
            unknown.len(),
            unknown.join(", ")
        )?;
    }
    if pending.is_empty() {
        writeln!(out, "framework migrations: up to date")?;
    } else {
        writeln!(
            out,
            "framework migrations: {} pending ({})",
            pending.len(),
            pending.join(", ")
        )?;
    }
    Ok(())
}

// ── what zn migrate answers, and a newer database (docs/decisions.md 5, #986, #265) ──

/// Printed before `zn migrate --contract` runs: the contract ends the quick way back.
const CONTRACT_NOTICE: &str = "--contract: once it ran, servers of the release before cannot start \
                               on this database any more";

/// The framework migrations of `zn plan`, by id.
#[derive(Debug, Clone, Copy)]
pub struct Framework<'a> {
    /// This zn's that the ledger lacks, in order.
    pub pending: &'a [&'static str],
    /// The ledger's that this zn does not know, sorted: a newer zn migrated the database.
    pub unknown: &'a [String],
}

/// What `zn migrate` answers for the modules on `ZN_MODULE_PATH`; without a flag it plans when every
/// field is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// They serve as they are, with nothing planned.
    pub serves: Option<AsIs>,
    /// It refuses, with this text; the plan shown is the one `--downgrade` starts from.
    pub refused: Option<String>,
    /// `--downgrade` is refused too, with this text, so no plan is shown.
    pub downgrade_refused: Option<String>,
}

impl Answer {
    /// Of the executor toward `target` over what is `installed` ([`Installed::answer`]; `unknown`:
    /// [`Framework::unknown`]), or of the runner's refusal before it (`diverged`), which no flag
    /// changes.
    fn of(
        installed: &Installed,
        target: &[Manifest],
        unknown: &[String],
        diverged: Option<&migrate::MigrateError>,
    ) -> Self {
        if let Some(e) = diverged {
            return Self {
                serves: None,
                refused: Some(e.to_string()),
                downgrade_refused: Some(e.to_string()),
            };
        }
        match installed.answer(target, unknown, false) {
            Ok(serves) => Self {
                serves,
                ..Self::default()
            },
            Err(e) => {
                let downgrade = installed.answer(target, unknown, true);
                Self {
                    serves: None,
                    refused: Some(e.to_string()),
                    downgrade_refused: downgrade.err().map(|e| e.to_string()),
                }
            }
        }
    }

    /// Whether a run, with or without `--downgrade`, plans.
    fn plans(&self) -> bool {
        self.serves.is_none() && self.downgrade_refused.is_none()
    }
}

/// `serves` of `zn plan --json`.
fn serves_name(as_is: AsIs) -> &'static str {
    match as_is {
        AsIs::Settled => "installed",
        AsIs::OneBehind => "release_before",
    }
}

fn write_refusal(out: &mut dyn Write, refused: Option<&str>) -> Result<(), CliError> {
    if let Some(refused) = refused {
        writeln!(out, "zn migrate refuses: {refused}")?;
    }
    Ok(())
}

/// Why nothing is planned or applied for a target that serves as it is, one line, and for the
/// release before the way to a real downgrade; on a newer database it names the `unknown` ids.
fn write_as_is(out: &mut dyn Write, as_is: AsIs, unknown: &[String]) -> Result<(), CliError> {
    let newer = if unknown.is_empty() {
        String::new()
    } else {
        format!(
            " (a newer zn migrated this database; this zn does not know {})",
            zn_install::newer::named(unknown)
        )
    };
    match as_is {
        AsIs::OneBehind => writeln!(
            out,
            "schema: these modules are the release before the installed one{newer}: nothing planned \
             or applied, they serve against the newer schema. To downgrade for good, run zn migrate \
             --contract with the installed release and its zn, then zn migrate --downgrade with \
             these"
        )?,
        AsIs::Settled if unknown.is_empty() => writeln!(
            out,
            "schema: a newer release stopped part way: nothing planned or applied, the installed \
             modules serve"
        )?,
        AsIs::Settled => writeln!(
            out,
            "schema: a newer zn migrated this database (this zn does not know {}): nothing planned \
             or applied, the installed modules serve",
            zn_install::newer::named(unknown)
        )?,
    }
    Ok(())
}

// ── the bridges that wait | docs/decisions.md 5 "A held bridge" (#1083) ──

/// One line per bridge that waits, with the modules it waits for and, when the database holds
/// something of it, that this is kept.
fn write_waiting(out: &mut dyn Write, bridges: &[Held]) -> Result<(), CliError> {
    for bridge in bridges {
        let kept = if bridge.kept.is_some() {
            ": what the database holds of it is kept"
        } else {
            ""
        };
        let (name, missing) = (&bridge.name, bridge.missing.join(", "));
        writeln!(out, "{name} waits for {missing}{kept}")?;
    }
    Ok(())
}

/// `waiting` of `zn plan --json` and `zn migrate --json`.
fn waiting_json(bridges: &[Held]) -> Vec<Value> {
    bridges
        .iter()
        .map(|b| json!({"module": b.name, "missing": b.missing}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Scratch, zn};

    #[test]
    fn database_commands_need_their_configuration() {
        let s = Scratch::new("dbcfg");
        for args in [&["plan"][..], &["migrate"], &["serve"]] {
            let (status, out, err) = zn(args, s.path(), &[]);
            assert_eq!(status, 1, "{args:?}");
            assert_eq!(out, "");
            assert!(
                err.starts_with("ZN-H430: ZN_DATABASE_URL"),
                "{args:?}: {err}"
            );
        }
        for (args, expected) in [
            (&["plan", "x"][..], "ZN-C701: zn plan takes at most 0"),
            (
                &["migrate", "--confirm-risk"],
                "ZN-C701: --confirm-risk needs a value",
            ),
            (
                &["serve", "--port", "1"],
                "ZN-C701: unknown option --port for zn serve, which takes no options",
            ),
        ] {
            let (status, _, err) = zn(args, s.path(), &[]);
            assert_eq!(status, 2, "{args:?}");
            assert!(err.starts_with(expected), "{args:?}: {err}");
        }
    }

    #[test]
    fn an_empty_plan_reads_as_up_to_date() -> Result<(), CliError> {
        let plan = Plan {
            lock_timeout_ms: 2000,
            steps: vec![],
            catalog: vec![],
            warnings: vec![],
            disabled: vec!["demo".to_owned()],
            loose: vec![],
        };
        let mut out = Vec::new();
        let none = Framework {
            pending: &[],
            unknown: &[],
        };
        let plans = Answer::default();
        let installed = State::default();
        write_plan(
            &mut out,
            none,
            (&installed, true),
            (None, &plans, &[]),
            &plan,
            "abc",
        )?;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("framework migrations: up to date"), "{text}");
        assert!(text.contains("installed: nothing (dev database)"), "{text}");
        assert!(
            text.contains("schema plan: 0 step(s), risk R0, sha256 abc"),
            "{text}"
        );
        assert!(text.contains("dev build: demo"), "{text}");
        assert!(!text.contains("--confirm-risk"), "{text}");
        let unknown = ["later-0001-x".to_owned()];
        let framework = Framework {
            pending: &["x"],
            unknown: &unknown,
        };
        let v = plan_json(framework, (false, true), (None, &plans, &[]), &plan, "abc");
        assert_eq!(v["framework_pending"], json!(["x"]));
        assert_eq!(v["framework_unknown"], json!(["later-0001-x"]));
        assert_eq!(
            (&v["serves"], &v["refused"]),
            (&Value::Null, &Value::Null),
            "it plans"
        );
        assert_eq!(v["risk"], "R0");
        assert_eq!(v["disabled"], json!(["demo"]));
        Ok(())
    }

    /// The bridge `name` waiting for `missing`, holding something of its own when `kept`.
    fn bridge(name: &str, missing: &[&str], kept: bool) -> Held {
        let mut held = json!({"name": name, "version": "1.0.0", "missing": missing});
        if kept {
            let module = json!({"name": name, "version": "1.0.0", "framework": "^0.1",
                                "label": "Joined", "summary": "Joined"});
            held["kept"] = json!({"manifest": {"format": 1, "module": module}, "owners": {}});
        }
        serde_json::from_value(held).unwrap_or_else(|e| panic!("{e}"))
    }

    /// A run that moved tenant 2, with halvings and a total kept in two currencies, and holds
    /// tenant 1.
    fn moved_and_held() -> Outcome {
        use zn_sql::query::TenantId;
        let paging = zn_install::Paging {
            pages: 5,
            longest_page: std::time::Duration::from_millis(40),
            longest_compute: std::time::Duration::from_millis(30),
            lock_retries: 1,
            halvings: 2,
            second_tries: 1,
            overruns: 3,
            growths: 4,
            cancels: 5,
        };
        let report = zn_install::TenantReport {
            tenant: TenantId(2),
            roles: zn_install::roles::Roles::default(),
            data: zn_install::shipped::Loaded {
                halvings: 3,
                ..zn_install::shipped::Loaded::default()
            },
            modules: vec!["shop".to_owned()],
            removed: vec![],
            recomputed: 9,
            paging,
            mixed: zn_logic::mixed::KeptTotals::of(
                "shop:item",
                "total",
                zn_logic::mixed::Records {
                    count: 12,
                    first: vec![4, 9],
                },
            ),
            empty: zn_logic::empty::Totals {
                computes: zn_logic::mixed::KeptTotals::of(
                    "shop:item",
                    "label",
                    zn_logic::mixed::Records {
                        count: 2,
                        first: vec![5, 6],
                    },
                ),
                constraints: zn_logic::mixed::KeptTotals::of(
                    "shop:item",
                    "priced",
                    zn_logic::mixed::Records {
                        count: 1,
                        first: vec![5],
                    },
                ),
            },
        };
        let hold = zn_install::Hold {
            tenant: TenantId(1),
            code: "ZN-M130".to_owned(),
            message: "ZN-M130: recomputing shop f on shop:item row 3: slow".to_owned(),
        };
        Outcome {
            state: State::default(),
            dev: false,
            plan: Plan {
                lock_timeout_ms: 2000,
                steps: vec![],
                catalog: vec![],
                warnings: vec![],
                disabled: vec![],
                loose: vec![],
            },
            plan_sha256: "abc".to_owned(),
            release: None,
            contracted: None,
            ran: 0,
            older: false,
            one_behind: false,
            newer: vec![],
            tenants: vec![report],
            waiting: vec![bridge("joined", &["sales", "stock"], false)],
            held: vec![hold.clone()],
            holds: vec![hold],
            skipped: 0,
            registry: Registry::default(),
            partitions: zn_sql::control::migrator::Report::default(),
            cascade: zn_install::CascadeWaits {
                waited_ms: 1200,
                refused: 2,
            },
        }
    }

    #[test]
    fn a_run_prints_each_tenants_halvings_and_each_hold() -> Result<(), CliError> {
        let outcome = moved_and_held();
        let json = migrate_json(&[], false, &outcome, zn_obs::Stats::default());
        assert_eq!(
            (&json["cascade_waited_ms"], &json["cascade_refused"]),
            (&serde_json::json!(1200), &serde_json::json!(2))
        );
        let mut out = Vec::new();
        write_outcome(&mut out, &outcome)?;
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains(
                "tenant 2 recompute: 5 page(s), longest 40 ms (compute 30 ms), 1 lock retry(s), \
                 2 halving(s), 1 second try(s), 3 over the page budget, 4 regrown, 5 cancelled"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "tenant 2 shipped data: 3 settle page halving(s) (fewer with a smaller \
                 ZN_INSTALL_PAGE_ROWS)"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "tenant 1 held, refused on every channel until a run moves it: ZN-M130: \
                 recomputing shop f on shop:item row 3: slow"
            ),
            "{text}"
        );
        assert!(
            text.contains("delete jobs: waited 1200 ms, refused 2 held tenant job(s)"),
            "{text}"
        );
        Ok(())
    }

    // ── what zn migrate answers | #986, #265 ──

    #[test]
    fn a_target_that_serves_as_it_is_says_why_and_a_refused_one_shows_its_plan()
    -> Result<(), CliError> {
        let plan = zn_install::apply::empty_plan();
        let unknown = ["later-0001-x".to_owned()];
        let state = State::default();
        let shown = |unknown: &[String], answer: &Answer| -> Result<String, CliError> {
            let framework = Framework {
                pending: &[],
                unknown,
            };
            let mut out = Vec::new();
            write_plan(
                &mut out,
                framework,
                (&state, false),
                (None, answer, &[]),
                &plan,
                "abc",
            )?;
            Ok(String::from_utf8_lossy(&out).into_owned())
        };
        let serves = |as_is| Answer {
            serves: Some(as_is),
            ..Answer::default()
        };
        let before = shown(&[], &serves(AsIs::OneBehind))?;
        assert!(
            before.contains("the release before the installed one"),
            "{before}"
        );
        assert!(before.contains("then zn migrate --downgrade"), "{before}");
        assert!(!before.contains("schema plan"), "{before}");
        assert!(!before.contains("does not know"), "{before}");
        let newer = shown(&unknown, &serves(AsIs::OneBehind))?;
        assert!(
            newer.contains(
                "the release before the installed one (a newer zn migrated this database; this zn \
                 does not know later-0001-x): nothing planned"
            ),
            "{newer}"
        );
        let beside = shown(&[], &serves(AsIs::Settled))?;
        assert!(
            beside.contains("a newer release stopped part way"),
            "{beside}"
        );
        let newer = shown(&unknown, &serves(AsIs::Settled))?;
        assert!(
            newer.contains("framework migrations this zn does not know: 1 (later-0001-x)"),
            "{newer}"
        );
        assert!(newer.contains("the installed modules serve"), "{newer}");
        // Nothing installed on a newer database: refused as it is, planned with --downgrade.
        let nothing = Installed::nothing();
        let refused = Answer::of(&nothing, &[], &unknown, None);
        assert!(refused.plans(), "{refused:?}");
        let text = shown(&unknown, &refused)?;
        assert!(text.contains("zn migrate refuses: ZN-M114: "), "{text}");
        assert!(text.contains("schema plan: 0 step(s)"), "{text}");
        assert!(!text.contains("--downgrade refuses"), "{text}");
        // Two histories win over whatever the releases say, and no flag changes it.
        assert_eq!(Answer::of(&nothing, &[], &[], None), Answer::default());
        let diverged = migrate::MigrateError::Build("x".to_owned());
        let both = Answer::of(&nothing, &[], &[], Some(&diverged));
        assert!(!both.plans() && both.serves.is_none(), "{both:?}");
        let text = shown(&[], &both)?;
        assert!(text.contains("zn migrate refuses: ZN-H431"), "{text}");
        assert!(
            text.contains("zn migrate --downgrade refuses: ZN-H431"),
            "{text}"
        );
        assert!(!text.contains("schema plan"), "{text}");
        assert_eq!(serves_name(AsIs::Settled), "installed");
        assert_eq!(serves_name(AsIs::OneBehind), "release_before");
        Ok(())
    }

    #[test]
    fn a_run_prints_the_totals_kept_in_two_currencies() -> Result<(), CliError> {
        let outcome = moved_and_held();
        let json = migrate_json(&[], false, &outcome, zn_obs::Stats::default());
        assert_eq!(
            json["tenants"][0]["mixed_totals"],
            serde_json::json!([{"model": "shop:item", "field": "total", "count": 12, "first": [4, 9]}])
        );
        let mut out = Vec::new();
        write_outcome(&mut out, &outcome)?;
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains(
                "tenant 2: 12 shop:item record(s) keep total as stored: its rows are in two \
                 currencies (ZN-H871): first 4, 9"
            ),
            "{text}"
        );
        Ok(())
    }
    #[test]
    fn a_run_prints_the_records_passed_over_for_a_field_without_a_value() -> Result<(), CliError> {
        let outcome = moved_and_held();
        let json = migrate_json(&[], false, &outcome, zn_obs::Stats::default());
        assert_eq!(
            json["tenants"][0]["empty_inputs"],
            serde_json::json!([
                {"model": "shop:item", "field": "label", "count": 2, "first": [5, 6]},
                {"model": "shop:item", "constraint": "priced", "count": 1, "first": [5]}
            ])
        );
        let mut out = Vec::new();
        write_outcome(&mut out, &outcome)?;
        let text = String::from_utf8_lossy(&out);
        for line in [
            "tenant 2: 2 shop:item record(s) passed over for the field label: a required field it \
             reads holds no value: first 5, 6",
            "tenant 2: 1 shop:item record(s) passed over for the rule priced: a required field it \
             reads holds no value: first 5\n",
        ] {
            assert!(text.contains(line), "{text}");
        }
        Ok(())
    }

    // ── the bridges that wait | #1083 ──

    #[test]
    fn a_bridge_that_waits_is_named_with_what_it_waits_for() -> Result<(), CliError> {
        let bridges = [
            bridge("joined", &["sales", "stock"], false),
            bridge("linked", &["sales"], true),
        ];
        let shown = json!([
            {"module": "joined", "missing": ["sales", "stock"]},
            {"module": "linked", "missing": ["sales"]}
        ]);
        let framework = Framework {
            pending: &[],
            unknown: &[],
        };
        let (plan, answer) = (zn_install::apply::empty_plan(), Answer::default());
        let v = plan_json(
            framework,
            (true, false),
            (None, &answer, &bridges),
            &plan,
            "a",
        );
        assert_eq!(v["waiting"], shown);
        let state = State::default();
        let mut out = Vec::new();
        let given = (None, &answer, bridges.as_slice());
        write_plan(&mut out, framework, (&state, false), given, &plan, "a")?;
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains(
                "joined waits for sales, stock\nlinked waits for sales: what the database holds of \
                 it is kept\n"
            ),
            "{text}"
        );
        let run = moved_and_held();
        let v = migrate_json(&[], false, &run, zn_obs::Stats::default());
        assert_eq!(
            v["waiting"],
            json!([{"module": "joined", "missing": ["sales", "stock"]}])
        );
        let mut out = Vec::new();
        write_outcome(&mut out, &run)?;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("joined waits for sales, stock\n"), "{text}");
        Ok(())
    }
}
