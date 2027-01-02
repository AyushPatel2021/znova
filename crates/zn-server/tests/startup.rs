//! Startup refusals and the background watch, against roles and database settings arranged as the
//! owner: an application role that could `SET ROLE` to an owner, or owns a table itself, never serves;
//! a session tenant set on new connections is found by the probe and takes the process out of
//! service.
mod common;

use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use common::{ACME, Result, Server, err};
use serde_json::Value as Json;
use tower::ServiceExt;
use zn_server::state::AppState;
use zn_sql::control::Control;
use zn_sql::ddl::AppRole;
use zn_sql::{Db, DbConfig, Ident};

/// The connection string of `role` for the test database: its application one with the user swapped.
fn url_as(s: &Server, role: &str) -> Result<String> {
    let app = format!("user={}", common::app_role()?.ident().as_str());
    if !s.db.app_url().contains(&app) {
        return Err(format!("no {app} in the application connection string").into());
    }
    Ok(s.db.app_url().replacen(&app, &format!("user={role}"), 1))
}

/// Why `check_pool` refuses `role` connected as itself, or `None` when it passes.
async fn refusal(s: &Server, role: &str) -> Result<Option<String>> {
    let db = Db::connect(&DbConfig::new(url_as(s, role)?)).await?;
    let app = AppRole::new(Ident::new(role)?)?;
    Ok(zn_server::startup::check_pool(&db, &app)
        .await
        .err()
        .map(|e| e.to_string()))
}

#[test]
fn an_app_role_that_could_switch_to_an_owner_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        let login = format!("{}_login", s.db.name());
        let owner = format!("{}_owner", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{owner}\" NOLOGIN; \
             CREATE TABLE zn_t_owned (x int); ALTER TABLE zn_t_owned OWNER TO \"{owner}\""
        ))
        .await?;
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            s.owner(&format!(
                "GRANT \"{owner}\" TO \"{login}\" WITH INHERIT FALSE, SET TRUE"
            ))
            .await?;
            let member = refusal(&s, &login).await?;
            assert!(
                member.as_deref().is_some_and(|m| m.starts_with("ZN-H435")
                    && m.contains("is a member of")
                    && m.contains(&owner)),
                "{member:?}"
            );
            s.owner(&format!(
                "REVOKE \"{owner}\" FROM \"{login}\"; ALTER TABLE zn_t_owned OWNER TO \"{login}\""
            ))
            .await?;
            let owns = refusal(&s, &login).await?;
            assert!(
                owns.as_deref()
                    .is_some_and(|m| m.starts_with("ZN-H435") && m.contains("owns")),
                "{owns:?}"
            );
            // A schema's owner may drop any table in it and, granting itself CREATE again, make one
            // of its own under the same name, even with its own CREATE revoked (review of #130).
            s.owner(&format!(
                "ALTER TABLE zn_t_owned OWNER TO CURRENT_USER; \
                 CREATE SCHEMA zn_t_owned_schema AUTHORIZATION \"{login}\"; \
                 REVOKE CREATE ON SCHEMA zn_t_owned_schema FROM \"{login}\""
            ))
            .await?;
            let schema = refusal(&s, &login).await?;
            assert!(
                schema.as_deref().is_some_and(|m| m.starts_with("ZN-H435")
                    && m.contains("owns the database, a table or a schema")),
                "{schema:?}"
            );
            s.owner(&format!(
                "ALTER SCHEMA zn_t_owned_schema OWNER TO \"{owner}\"; \
                 REVOKE CREATE ON SCHEMA zn_t_owned_schema FROM \"{owner}\"; \
                 GRANT \"{owner}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
            ))
            .await?;
            let member = refusal(&s, &login).await?;
            assert!(
                member.as_deref().is_some_and(|m| m.starts_with("ZN-H435")
                    && m.contains("is a member of")
                    && m.contains(&owner)),
                "{member:?}"
            );
            s.owner(&format!(
                "REVOKE \"{owner}\" FROM \"{login}\"; DROP SCHEMA zn_t_owned_schema"
            ))
            .await?;
            assert_eq!(
                refusal(&s, &login).await?,
                None,
                "passes once the schema is gone"
            );
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP SCHEMA IF EXISTS zn_t_owned_schema; DROP TABLE zn_t_owned; \
             DROP ROLE \"{login}\"; DROP ROLE \"{owner}\""
        ))
        .await?;
        checks
    })?
}

#[test]
fn a_session_tenant_on_new_connections_takes_the_process_out_of_service() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.owner(&format!(
            "ALTER DATABASE \"{}\" SET zn.tenant_id = '1'",
            s.db.name()
        ))
        .await?;
        // Connections opened from now on start with the tenant set at session level.
        let db = Db::connect(&DbConfig::new(s.db.app_url().to_owned())).await?;
        let control = Control::connect(&common::control_url(&s.db)?).await?;
        let state = AppState::new(
            db,
            control,
            s.state.registry().clone(),
            Duration::from_secs(30),
            zn_server::admission::Holds::none(),
        );
        let app = zn_server::app(state.clone(), Duration::from_secs(10), 64 * 1024, |r| r);
        let ready = |app: axum::Router| async move {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/health/ready")
                .header(header::HOST, ACME)
                .body(Body::empty())?;
            let response = app.oneshot(req).await?;
            let status = response.status();
            let body: Json =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
            Result::Ok((status, body))
        };
        assert_eq!(
            ready(app.clone()).await?.0,
            StatusCode::OK,
            "before the probe"
        );
        zn_server::startup::probe_sessions(&state).await;
        let answer = ready(app).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H420", None)
        );
        assert!(state.is_unsafe());
        Ok(())
    })?
}

/// Why `check_across_role` refuses `role` on the application pool, or `None` when it passes.
async fn across_refusal(s: &Server, role: &str) -> Result<Option<String>> {
    let across = AppRole::new(Ident::new(role)?)?;
    Ok(
        zn_server::startup::check_across_role(s.db.db(), &across, &audit_role()?, false)
            .await
            .err()
            .map(|e| e.to_string()),
    )
}

/// `refusal` is a `ZN-H497` naming `role` and saying `why`.
fn refused_for(refusal: Option<&str>, role: &str, why: &str) -> bool {
    refusal.is_some_and(|m| m.starts_with("ZN-H497") && m.contains(role) && m.contains(why))
}

/// The install, queue and delete job tables and the cross-tenant functions (all six), owned by
/// `zn_across`, as the start applies them.
async fn with_listings(s: &Server) -> Result {
    let app = common::app_role()?;
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    zn_server::migrate::run(
        s.db.owner_url(),
        &[
            zn_install::framework_migrations(&app)?,
            zn_jobs::framework_migrations(&app)?,
            zn_sql::across::framework_migrations(&app, &across)?,
            zn_sql::across::held_migrations(&app, &across)?,
            zn_sql::cascade::tenant_migrations(&app, &across)?,
            zn_sql::across::parked_migrations(&app, &across)?,
            zn_sql::across::behind_migrations(&app, &across)?,
        ],
    )
    .await?;
    Ok(())
}

#[test]
fn an_across_role_that_could_read_across_tenants_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        with_listings(&s).await?;
        let fit = zn_sql::across::DEFAULT_ACROSS_ROLE;
        assert_eq!(across_refusal(&s, fit).await?, None, "dev/initdb's role");
        let app = common::app_role()?.ident().as_str().to_owned();
        let is_app = across_refusal(&s, &app).await?;
        assert!(
            refused_for(is_app.as_deref(), &app, "it is the application role"),
            "{is_app:?}"
        );
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        // The shared application role never gets a membership here (a test beside this one would
        // see it: #138 refuses any): a fresh login role stands in for it, and the role cases are
        // checked on a connection as that role, since the check reads `current_user`.
        let role = format!("{}_across", s.db.name());
        let other = format!("{}_other", s.db.name());
        let login = format!("{}_mem", s.db.name());
        let missing = across_refusal(&s, &role).await?;
        assert!(
            refused_for(missing.as_deref(), &role, "does not exist"),
            "{missing:?}"
        );
        s.owner(&format!(
            "CREATE ROLE \"{role}\" NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{other}\" NOLOGIN; \
             CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT"
        ))
        .await?;
        let checks = async {
            // A role fit in itself still owns none of the functions: refused for that, last (the
            // first reviewed signature by name, #849).
            let owns_none = across_refusal(&s, &role).await?;
            assert!(
                refused_for(
                    owns_none.as_deref(),
                    &role,
                    "function \"zn_behind_tenants(int8, int8, int4)\""
                ),
                "{owns_none:?}"
            );
            let as_login = Db::connect(&DbConfig::new(url_as(&s, &login)?)).await?;
            let cases = role_cases(&role, &other, &login, s.db.name());
            for (grant, why, revoke) in cases {
                s.owner(&grant).await?;
                let refusal = across_refusal_on(&as_login, &role).await?;
                assert!(
                    refused_for(refusal.as_deref(), &role, &why),
                    "{grant}: {refusal:?}"
                );
                s.owner(&revoke).await?;
            }
            // The real owner, security and search path of each reviewed function, and no other
            // definer function, are checked too (always restored, so the next case starts fit).
            let functions = function_cases(fit, &other);
            let listed = parked_cases(fit, &other)
                .into_iter()
                .chain(behind_cases(fit, &other));
            for (change, why, restore) in functions.into_iter().chain(listed) {
                s.owner(&change).await?;
                let refusal = across_refusal(&s, fit).await?;
                assert!(
                    refused_for(refusal.as_deref(), fit, &why),
                    "{change}: {refusal:?}"
                );
                s.owner(&restore).await?;
            }
            assert_eq!(across_refusal(&s, fit).await?, None, "fit again");
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "REVOKE CREATE ON SCHEMA public FROM \"{role}\"; \
             REVOKE CREATE ON DATABASE \"{}\" FROM \"{role}\"; \
             DROP OWNED BY \"{other}\"; DROP ROLE \"{role}\"; DROP ROLE \"{other}\"; \
             DROP ROLE \"{login}\"",
            s.db.name()
        ))
        .await?;
        checks
    })?
}

/// Each change that makes the across role `role` unfit, the refusal it gives and its undo; `login`
/// is the role the check connects as, standing in for the application role.
fn role_cases(role: &str, other: &str, login: &str, db: &str) -> [(String, String, String); 11] {
    [
        (
            format!("GRANT \"{role}\" TO \"{login}\""),
            "could SET ROLE".to_owned(),
            format!("REVOKE \"{role}\" FROM \"{login}\""),
        ),
        (
            format!("ALTER ROLE \"{role}\" LOGIN"),
            "it can log in".to_owned(),
            format!("ALTER ROLE \"{role}\" NOLOGIN"),
        ),
        (
            format!("ALTER ROLE \"{role}\" SUPERUSER"),
            "it is a superuser".to_owned(),
            format!("ALTER ROLE \"{role}\" NOSUPERUSER"),
        ),
        (
            format!("ALTER ROLE \"{role}\" BYPASSRLS"),
            "it has BYPASSRLS".to_owned(),
            format!("ALTER ROLE \"{role}\" NOBYPASSRLS"),
        ),
        (
            format!("ALTER ROLE \"{role}\" CREATEROLE"),
            "it has CREATEROLE".to_owned(),
            format!("ALTER ROLE \"{role}\" NOCREATEROLE"),
        ),
        (
            format!("ALTER ROLE \"{role}\" CREATEDB"),
            "it has CREATEDB".to_owned(),
            format!("ALTER ROLE \"{role}\" NOCREATEDB"),
        ),
        (
            format!("ALTER ROLE \"{role}\" REPLICATION"),
            "it has REPLICATION".to_owned(),
            format!("ALTER ROLE \"{role}\" NOREPLICATION"),
        ),
        (
            format!("GRANT \"{other}\" TO \"{role}\""),
            format!("it is a member of {other:?}"),
            format!("REVOKE \"{other}\" FROM \"{role}\""),
        ),
        (
            format!("GRANT \"{role}\" TO \"{other}\""),
            format!("{other:?} is its member"),
            format!("REVOKE \"{role}\" FROM \"{other}\""),
        ),
        (
            format!("GRANT CREATE ON DATABASE \"{db}\" TO \"{role}\""),
            "it may create schemas in the database".to_owned(),
            format!("REVOKE CREATE ON DATABASE \"{db}\" FROM \"{role}\""),
        ),
        (
            format!("GRANT CREATE ON SCHEMA public TO \"{role}\""),
            "it may create objects in schema \"public\"".to_owned(),
            format!("REVOKE CREATE ON SCHEMA public FROM \"{role}\""),
        ),
    ]
}

/// Each change to the reviewed functions that the start check refuses, the refusal and its undo.
fn function_cases(fit: &str, other: &str) -> [(String, String, String); 11] {
    [
        (
            format!("ALTER FUNCTION zn_queue_depth(int4) OWNER TO \"{other}\""),
            "function \"zn_queue_depth(int4)\"".to_owned(),
            format!("ALTER FUNCTION zn_queue_depth(int4) OWNER TO \"{fit}\""),
        ),
        (
            "ALTER FUNCTION zn_queue_depth(int4) SECURITY INVOKER".to_owned(),
            "function \"zn_queue_depth(int4)\"".to_owned(),
            "ALTER FUNCTION zn_queue_depth(int4) SECURITY DEFINER".to_owned(),
        ),
        (
            "ALTER FUNCTION zn_due_tenants(int8, int8, int8, int4, int4) SET search_path = public"
                .to_owned(),
            "function \"zn_due_tenants(int8, int8, int8, int4, int4)\"".to_owned(),
            "ALTER FUNCTION zn_due_tenants(int8, int8, int8, int4, int4) \
             SET search_path = pg_catalog, pg_temp"
                .to_owned(),
        ),
        (
            "CREATE FUNCTION zn_t_peek() RETURNS int4 LANGUAGE sql SECURITY DEFINER \
             AS 'SELECT 1'"
                .to_owned(),
            "\"public.zn_t_peek()\" is a SECURITY DEFINER function outside".to_owned(),
            "DROP FUNCTION zn_t_peek()".to_owned(),
        ),
        // An old signature of a reviewed name, as `CREATE OR REPLACE` with other argument types
        // leaves it: an overload is another function, whether it runs as its owner or not.
        (
            owned(
                fit,
                "CREATE FUNCTION zn_due_tenants(a int8, b int4, c int4) RETURNS int8 \
                 LANGUAGE sql SECURITY DEFINER AS 'SELECT 1::int8'",
                "FUNCTION zn_due_tenants(int8, int4, int4)",
            ),
            "\"public.zn_due_tenants(bigint, integer, integer)\" is a SECURITY DEFINER function \
             outside"
                .to_owned(),
            "DROP FUNCTION zn_due_tenants(int8, int4, int4)".to_owned(),
        ),
        (
            owned(
                fit,
                "CREATE FUNCTION zn_due_tenants(a int8, b int4, c int4) RETURNS int8 \
                 LANGUAGE sql AS 'SELECT 1::int8'",
                "FUNCTION zn_due_tenants(int8, int4, int4)",
            ),
            "it owns \"public.zn_due_tenants(bigint, integer, integer)\"".to_owned(),
            "DROP FUNCTION zn_due_tenants(int8, int4, int4)".to_owned(),
        ),
        (
            owned(
                fit,
                "CREATE VIEW zn_t_view AS SELECT 1 AS x",
                "VIEW zn_t_view",
            ),
            "it owns \"public.zn_t_view\"".to_owned(),
            "DROP VIEW zn_t_view".to_owned(),
        ),
        // The delete jobs' listing (docs/decisions.md 7.1 "Delete jobs listed across tenants"),
        // whose `text[]` argument is the one array type of the reviewed signatures.
        (
            format!("ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) OWNER TO \"{other}\""),
            "function \"zn_cascade_tenants(text[], int8, int4)\"".to_owned(),
            format!("ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) OWNER TO \"{fit}\""),
        ),
        (
            "ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) SECURITY INVOKER".to_owned(),
            "function \"zn_cascade_tenants(text[], int8, int4)\"".to_owned(),
            "ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) SECURITY DEFINER".to_owned(),
        ),
        (
            "ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) SET search_path = public"
                .to_owned(),
            "function \"zn_cascade_tenants(text[], int8, int4)\"".to_owned(),
            "ALTER FUNCTION zn_cascade_tenants(text[], int8, int4) \
             SET search_path = pg_catalog, pg_temp"
                .to_owned(),
        ),
        (
            owned(
                fit,
                "CREATE FUNCTION zn_cascade_tenants(a int8, b int4) RETURNS int8 \
                 LANGUAGE sql SECURITY DEFINER AS 'SELECT 1::int8'",
                "FUNCTION zn_cascade_tenants(int8, int4)",
            ),
            "\"public.zn_cascade_tenants(bigint, integer)\" is a SECURITY DEFINER function outside"
                .to_owned(),
            "DROP FUNCTION zn_cascade_tenants(int8, int4)".to_owned(),
        ),
    ]
}

/// `create`, then the object handed to `role` (`CREATE` on the schema held only around the change,
/// as the function op does, so the role still may create nowhere when the check runs).
fn owned(role: &str, create: &str, object: &str) -> String {
    format!(
        "{create}; GRANT CREATE ON SCHEMA public TO \"{role}\"; \
         ALTER {object} OWNER TO \"{role}\"; REVOKE CREATE ON SCHEMA public FROM \"{role}\""
    )
}

/// A newer release's reviewed cross-tenant function, as `sql-0004-held-tenants` added one for a
/// binary that did not know it (rev60 of #60): a definer the across role owns in the current schema
/// with the fixed search path, outside this binary's list. Refused while the ledger holds only this
/// binary's migrations; tolerated once it holds one this binary does not know, which the control
/// role's schema check reports (docs/decisions.md 5 "Release N works against schema N-1 and N").
#[test]
fn an_older_binary_serves_beside_a_newer_releases_definer() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Every list this binary knows, from the one place they are built, applied as a start would.
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let fit = zn_sql::across::DEFAULT_ACROSS_ROLE;
        let across = AppRole::new(Ident::new(fit)?)?;
        let audit = audit_role()?;
        let check = |newer: bool| {
            let (db, across, audit) = (s.db.db().clone(), across.clone(), audit.clone());
            async move {
                zn_server::startup::check_across_role(&db, &across, &audit, newer)
                    .await
                    .err()
                    .map(|e| e.to_string())
            }
        };
        let newer_function = owned(
            fit,
            "CREATE FUNCTION zn_t_next(a int8) RETURNS TABLE (tenant_id int8) LANGUAGE sql STABLE \
             SECURITY DEFINER SET search_path = pg_catalog, pg_temp \
             BEGIN ATOMIC SELECT a; END",
            "FUNCTION zn_t_next(int8)",
        );
        s.owner(&newer_function).await?;
        let ids = zn_server::migrate::ids(&lists);
        let control = Control::connect(&common::control_url(&s.db)?).await?;
        let known = control.schema_version(&ids).await?;
        assert!(known.newer.is_empty(), "only migrations this binary knows");
        let refused = check(false).await;
        assert!(
            refused_for(
                refused.as_deref(),
                fit,
                "\"public.zn_t_next(bigint)\" is a SECURITY DEFINER function outside"
            ),
            "{refused:?}"
        );
        // A newer release migrated: the ledger holds an id this binary does not know.
        s.owner("INSERT INTO zn_migration (id) VALUES ('sql-9999-next')")
            .await?;
        let version = control.schema_version(&ids).await?;
        assert_eq!(version.newer, ["sql-9999-next"]);
        assert_eq!(check(true).await, None, "tolerated beside a newer release");
        // Tolerated only as the newer release would make it: another search path is refused.
        s.owner("ALTER FUNCTION zn_t_next(int8) SET search_path = public")
            .await?;
        let other_path = check(true).await;
        assert!(
            refused_for(
                other_path.as_deref(),
                fit,
                "\"public.zn_t_next(bigint)\" is a SECURITY DEFINER function outside"
            ),
            "{other_path:?}"
        );
        s.owner("DROP FUNCTION zn_t_next(int8)").await?;
        Ok(())
    })?
}

/// The schema check counts the tenants without a finished install run up to `UNSYNCED_CAP` and says
/// `capped` past it, instead of listing every id (review 2026-12-19: 81 ms and 689 KB at 100,000
/// tenants, on every check).
#[test]
fn the_schema_check_counts_unsynced_tenants_up_to_its_cap() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let ids = zn_server::migrate::ids(&lists);
        let control = Control::connect(&common::control_url(&s.db)?).await?;
        let cap = zn_sql::control::UNSYNCED_CAP;
        let before = control.schema_version(&ids).await?.unsynced;
        assert!(!before.capped && before.n < cap, "{before:?}");
        // Fill up to exactly the cap with tenants that never finished a run.
        let add = |from: i64, to: i64| {
            format!(
                "INSERT INTO zn_tenant (id, name) OVERRIDING SYSTEM VALUE SELECT g, 'unsynced ' || g \
                 FROM generate_series({from}, {to}) AS g"
            )
        };
        let first = 1_000_000;
        s.owner(&add(first, first + cap - before.n - 1)).await?;
        let at = control.schema_version(&ids).await?.unsynced;
        assert_eq!((at.n, at.capped), (cap, false), "exactly at the cap");
        s.owner(&add(first + cap, first + cap)).await?;
        let past = control.schema_version(&ids).await?.unsynced;
        assert_eq!((past.n, past.capped), (cap, true), "one past the cap");
        Ok(())
    })?
}

// ── Ways around row-level security outside SQL | review 2026-12-19b ──

/// The request pool's role is refused (`ZN-H435`) with `REPLICATION`, through a member that has
/// it, as a member of each predefined role that reads raw server files or runs programs, and when
/// it may `CREATE` in the tables' schema (itself, through a member role, or through `PUBLIC`), in
/// another schema, or in the database (a schema named after the owner would come first on its path).
/// The role passes before and after each, and the verdicts are asserted after the roles are dropped.
#[test]
fn a_pool_role_with_a_way_around_row_level_security_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        let login = format!("{}_rls", s.db.name());
        let (repl, create) = (format!("{login}_repl"), format!("{login}_create"));
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{repl}\" NOLOGIN REPLICATION; CREATE ROLE \"{create}\" NOLOGIN"
        ))
        .await?;
        let schema = |verb: &str, to: &str| {
            format!(
                "DO $$BEGIN EXECUTE format('{verb} CREATE ON SCHEMA %I {to}', current_schema()); END$$"
            )
        };
        let member = |of: &str| {
            (
                format!("GRANT \"{of}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"),
                format!("REVOKE \"{of}\" FROM \"{login}\""),
            )
        };
        let mut cases = vec![(
            format!("ALTER ROLE \"{login}\" REPLICATION"),
            format!("ALTER ROLE \"{login}\" NOREPLICATION"),
            "has REPLICATION".to_owned(),
        )];
        for of in [
            repl.as_str(),
            "pg_read_server_files",
            "pg_write_server_files",
            "pg_execute_server_program",
        ] {
            let (grant, revoke) = member(of);
            cases.push((grant, revoke, format!("is a member of \"{of}\"")));
        }
        cases.push((
            schema("GRANT", &format!("TO \"{login}\"")),
            schema("REVOKE", &format!("FROM \"{login}\"")),
            format!("\"{login}\" may CREATE in a schema or the database"),
        ));
        let (grant, revoke) = member(&create);
        cases.push((
            format!("{}; {grant}", schema("GRANT", &format!("TO \"{create}\""))),
            format!(
                "{revoke}; {}",
                schema("REVOKE", &format!("FROM \"{create}\""))
            ),
            format!("\"{create}\" may CREATE in a schema or the database"),
        ));
        cases.push((
            schema("GRANT", "TO PUBLIC"),
            schema("REVOKE", "FROM PUBLIC"),
            "may CREATE in a schema or the database".to_owned(),
        ));
        // Another schema than the tables' one, and the database itself (rev115c).
        cases.push((
            format!(
                "CREATE SCHEMA IF NOT EXISTS zn_t_other; GRANT CREATE ON SCHEMA zn_t_other TO \"{login}\""
            ),
            format!("REVOKE CREATE ON SCHEMA zn_t_other FROM \"{login}\""),
            format!("\"{login}\" may CREATE in a schema or the database"),
        ));
        let db = s.db.name();
        cases.push((
            format!("GRANT CREATE ON DATABASE \"{db}\" TO \"{login}\""),
            format!("REVOKE CREATE ON DATABASE \"{db}\" FROM \"{login}\""),
            format!("\"{login}\" may CREATE in a schema or the database"),
        ));
        let mut wrong = Vec::new();
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            for (grant, revoke, why) in &cases {
                s.owner(grant).await?;
                let e = refusal(&s, &login).await?;
                s.owner(revoke).await?;
                if !e
                    .as_deref()
                    .is_some_and(|m| m.starts_with("ZN-H435") && m.contains(why.as_str()))
                {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                if let Some(e) = refusal(&s, &login).await? {
                    wrong.push(format!("after {revoke}: {e}"));
                }
            }
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP OWNED BY \"{login}\", \"{repl}\", \"{create}\"; \
             DROP ROLE \"{login}\"; DROP ROLE \"{repl}\"; DROP ROLE \"{create}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

// ── Append-only tables stay append-only | rights1 ──

/// A table append-only for the application role becomes writable again by a later grant (each way:
/// `UPDATE`, `DELETE`, `TRUNCATE`, `UPDATE` on a column, through a role it is a member of with
/// neither `INHERIT` nor `SET`, through `PUBLIC`, and the operator's broad `GRANT ... ON ALL TABLES IN
/// SCHEMA`), or a partition of one, or a read-only one (the audit log and its heads), gets `INSERT`
/// (on the table or a column): the pool's start is refused with `ZN-H521`, naming the role and the
/// table, and passes
/// again once the right is revoked. The real application role passes over every migration. The
/// verdicts are asserted after the roles are dropped, so a failure leaves none behind.
#[test]
fn a_pool_role_that_may_change_an_append_only_table_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        let login = format!("{}_ao", s.db.name());
        let via = format!("{login}_via");
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN"
        ))
        .await?;
        let cases = append_only_cases(&login, &via);
        let mut wrong = Vec::new();
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            for (grant, revoke, table) in &cases {
                s.owner(grant).await?;
                let e = refusal(&s, &login).await?;
                s.owner(revoke).await?;
                let named = format!("ZN_APP_ROLE \"{login}\"");
                if !e.as_deref().is_some_and(|m| {
                    m.starts_with("ZN-H521")
                        && m.contains(&named)
                        && m.contains(&format!("TRUNCATE {table}, a table append-only"))
                }) {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                if let Some(e) = refusal(&s, &login).await? {
                    wrong.push(format!("after {revoke}: {e}"));
                }
            }
            // The real application role, over every migration, passes, and the check is still the
            // pool's one role statement (rule 17: the start sends nothing more).
            let app = Db::connect(&DbConfig::new(s.db.app_url())).await?;
            let (passed, sent) =
                zn_testkit::measure(zn_server::startup::check_pool(&app, &common::app_role()?))
                    .await;
            passed?;
            assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP OWNED BY \"{login}\", \"{via}\"; DROP ROLE \"{login}\"; DROP ROLE \"{via}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

/// The grants of [`a_pool_role_that_may_change_an_append_only_table_never_serves`], each with its
/// revoke and the table the refusal names.
fn append_only_cases(login: &str, via: &str) -> Vec<(String, String, String)> {
    let all = |verb: &str, rights: &str, to: &str| {
        format!(
            "DO $$BEGIN EXECUTE format('{verb} {rights} ON ALL TABLES IN SCHEMA %I {to}', \
             current_schema()); END$$"
        )
    };
    let audit_partition = format!(
        "{}{}",
        zn_sql::audit::LOG_TABLE,
        zn_sql::partition::Month::now().suffix()
    );
    vec![
        (
            format!("GRANT UPDATE ON zn_tenant_key TO \"{login}\""),
            format!("REVOKE UPDATE ON zn_tenant_key FROM \"{login}\""),
            "zn_tenant_key".to_owned(),
        ),
        (
            format!("GRANT DELETE ON zn_tenant_hold_release TO \"{login}\""),
            format!("REVOKE DELETE ON zn_tenant_hold_release FROM \"{login}\""),
            "zn_tenant_hold_release".to_owned(),
        ),
        (
            format!("GRANT TRUNCATE ON zn_tenant_key TO \"{login}\""),
            format!("REVOKE TRUNCATE ON zn_tenant_key FROM \"{login}\""),
            "zn_tenant_key".to_owned(),
        ),
        (
            format!("GRANT UPDATE (tenant_id) ON zn_tenant_key TO \"{login}\""),
            format!("REVOKE UPDATE (tenant_id) ON zn_tenant_key FROM \"{login}\""),
            "zn_tenant_key".to_owned(),
        ),
        (
            format!(
                "GRANT DELETE ON zn_tenant_key TO \"{via}\"; \
                 GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
            ),
            format!(
                "REVOKE \"{via}\" FROM \"{login}\"; REVOKE DELETE ON zn_tenant_key FROM \"{via}\""
            ),
            "zn_tenant_key".to_owned(),
        ),
        (
            "GRANT UPDATE ON zn_tenant_hold_release TO PUBLIC".to_owned(),
            "REVOKE UPDATE ON zn_tenant_hold_release FROM PUBLIC".to_owned(),
            "zn_tenant_hold_release".to_owned(),
        ),
        // The first listed table by name is the one named.
        (
            all(
                "GRANT",
                "SELECT, INSERT, UPDATE, DELETE",
                &format!("TO \"{login}\""),
            ),
            all("REVOKE", "ALL", &format!("FROM \"{login}\"")),
            "zn_audit".to_owned(),
        ),
        // A partition of a listed table is read too, INSERT included: its rights are its own.
        (
            format!("GRANT INSERT ON {audit_partition} TO \"{login}\""),
            format!("REVOKE INSERT ON {audit_partition} FROM \"{login}\""),
            audit_partition.clone(),
        ),
        // A read-only table refuses INSERT too, on the table or a column, also through PUBLIC.
        (
            format!("GRANT INSERT ON zn_audit_head TO \"{login}\""),
            format!("REVOKE INSERT ON zn_audit_head FROM \"{login}\""),
            "zn_audit_head".to_owned(),
        ),
        (
            format!("GRANT INSERT (tenant_id) ON zn_audit TO \"{login}\""),
            format!("REVOKE INSERT (tenant_id) ON zn_audit FROM \"{login}\""),
            "zn_audit".to_owned(),
        ),
        (
            "GRANT INSERT ON zn_audit_head TO PUBLIC".to_owned(),
            "REVOKE INSERT ON zn_audit_head FROM PUBLIC".to_owned(),
            "zn_audit_head".to_owned(),
        ),
    ]
}

/// The same for the control connection: the stored key check, append-only for the control role, made
/// writable again by `UPDATE`, `DELETE`, `TRUNCATE`, a column `UPDATE`, a member role or `PUBLIC`,
/// refuses the start with `ZN-H521` naming the control role and the table, and passes once revoked;
/// the member role is refused first for the membership itself (`ZN-H520`: the control role is a
/// member of no role, R-rights3). The real control role passes over every migration.
#[test]
fn a_control_role_that_may_change_the_key_check_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let app_role = common::app_role()?;
        let name = format!("{}_aoc", s.db.name());
        let via = format!("{name}_via");
        let role = AppRole::new(Ident::new(&name)?)?;
        s.owner(&format!(
            "CREATE ROLE \"{name}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN"
        ))
        .await?;
        let t = zn_sql::secret::CHECK_TABLE;
        let cases = [
            (
                format!("GRANT UPDATE ON {t} TO \"{name}\""),
                format!("REVOKE UPDATE ON {t} FROM \"{name}\""),
            ),
            (
                format!("GRANT DELETE ON {t} TO \"{name}\""),
                format!("REVOKE DELETE ON {t} FROM \"{name}\""),
            ),
            (
                format!("GRANT TRUNCATE ON {t} TO \"{name}\""),
                format!("REVOKE TRUNCATE ON {t} FROM \"{name}\""),
            ),
            (
                format!("GRANT UPDATE (master_version) ON {t} TO \"{name}\""),
                format!("REVOKE UPDATE (master_version) ON {t} FROM \"{name}\""),
            ),
            (
                format!(
                    "GRANT UPDATE ON {t} TO \"{via}\"; \
                     GRANT \"{via}\" TO \"{name}\" WITH INHERIT FALSE, SET FALSE"
                ),
                format!("REVOKE \"{via}\" FROM \"{name}\"; REVOKE UPDATE ON {t} FROM \"{via}\""),
            ),
            (
                format!("GRANT DELETE ON {t} TO PUBLIC"),
                format!("REVOKE DELETE ON {t} FROM PUBLIC"),
            ),
        ];
        let mut wrong = Vec::new();
        let checks = async {
            let url = common::control_url(&s.db)?.replacen(
                &format!("user={}", common::control_role()?.ident().as_str()),
                &format!("user={name}"),
                1,
            );
            let control = Control::connect(&url).await?;
            let check = || zn_server::startup::check_control(&control, &role, &app_role, false);
            check().await?;
            for (grant, revoke) in &cases {
                s.owner(grant).await?;
                let e = check().await.err().map(|e| e.to_string());
                s.owner(revoke).await?;
                let named = format!("ZN_CONTROL_ROLE \"{name}\"");
                let member = format!("holds a membership of {via}, outside the control relations");
                if !e.as_deref().is_some_and(|m| {
                    if grant.contains(&format!("GRANT \"{via}\" TO")) {
                        m.starts_with("ZN-H520") && m.contains(&member)
                    } else {
                        m.starts_with("ZN-H521")
                            && m.contains(&named)
                            && m.contains(&format!("TRUNCATE {t}, a table append-only"))
                    }
                }) {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                if let Err(e) = check().await {
                    wrong.push(format!("after {revoke}: {e}"));
                }
            }
            // The real control role passes, in the control connection's one role statement.
            let real = Control::connect(&common::control_url(&s.db)?).await?;
            let control_role = common::control_role()?;
            let (passed, sent) = zn_testkit::measure(zn_server::startup::check_control(
                &real,
                &control_role,
                &app_role,
                false,
            ))
            .await;
            passed?;
            assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP OWNED BY \"{name}\", \"{via}\"; DROP ROLE \"{name}\"; DROP ROLE \"{via}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

/// `TRUNCATE` is not filtered by row-level security, so a pool role holding it on any table under the
/// tenant policy (itself, through a role it is a member of with neither `INHERIT` nor `SET`, or
/// through `PUBLIC`) is refused with `ZN-H522`, naming the role and the table, and passes once it is
/// revoked. The table is the first tenant table (by name) the installed modules made outside the
/// append-only list, whose own check (`ZN-H521`) would answer first. The real application role
/// passes, in its one role statement.
#[test]
fn a_pool_role_that_may_truncate_a_tenant_table_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let login = format!("{}_tr", s.db.name());
        let via = format!("{login}_via");
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN"
        ))
        .await?;
        let skip: Vec<String> = zn_sql::append_only::APPEND_ONLY
            .iter()
            .map(|t| format!("'{}'", t.table))
            .collect();
        let on_tenant_table = |template: &str, role: &str| {
            format!(
                "DO $$DECLARE t text := (SELECT min(p.polrelid::regclass::text) FROM pg_policy AS p \
                 WHERE p.polname = '{}' AND p.polrelid::regclass::text NOT IN ({})); \
                 BEGIN IF t IS NULL THEN RAISE 'no tenant table'; END IF; \
                 EXECUTE format('{template}', t, '{role}'); END$$",
                zn_sql::ddl::TENANT_POLICY,
                skip.join(", ")
            )
        };
        let cases = [
            (
                on_tenant_table("GRANT TRUNCATE ON %s TO %I", &login),
                on_tenant_table("REVOKE TRUNCATE ON %s FROM %I", &login),
            ),
            (
                format!(
                    "{}; GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE",
                    on_tenant_table("GRANT TRUNCATE ON %s TO %I", &via)
                ),
                format!(
                    "REVOKE \"{via}\" FROM \"{login}\"; {}",
                    on_tenant_table("REVOKE TRUNCATE ON %s FROM %I", &via)
                ),
            ),
            (
                on_tenant_table("GRANT TRUNCATE ON %s TO PUBLIC", &login),
                on_tenant_table("REVOKE TRUNCATE ON %s FROM PUBLIC", &login),
            ),
        ];
        let mut wrong = Vec::new();
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            for (grant, revoke) in &cases {
                s.owner(grant).await?;
                let e = refusal(&s, &login).await?;
                s.owner(revoke).await?;
                let named = format!("ZN_APP_ROLE \"{login}\"");
                if !e.as_deref().is_some_and(|m| {
                    m.starts_with("ZN-H522")
                        && m.contains(&named)
                        && m.contains("a table under the tenant policy")
                }) {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                if let Some(e) = refusal(&s, &login).await? {
                    wrong.push(format!("after {revoke}: {e}"));
                }
            }
            let app = Db::connect(&DbConfig::new(s.db.app_url())).await?;
            let (passed, sent) =
                zn_testkit::measure(zn_server::startup::check_pool(&app, &common::app_role()?))
                    .await;
            passed?;
            assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP OWNED BY \"{login}\", \"{via}\"; DROP ROLE \"{login}\"; DROP ROLE \"{via}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

// ── No trigger right on any table | R-rights2 ──

/// A partitioned tenant table of this file's own, made by the real partition renderer: its
/// partitions carry the tenant policy and grant nothing to anyone but the owner.
const LOG: zn_sql::partition::Table = zn_sql::partition::Table {
    name: "zn_t_rights_log",
    key: "at",
    primary_key: "zn_t_rights_log__pk",
    key_columns: &["tenant_id", "at", "seq"],
    indexes: &[],
    keep: None,
};

/// Creates [`LOG`] and its partition of this month as the owner; the partition's name.
async fn partitioned(s: &Server) -> Result<String> {
    use zn_sql::ddl::{Column, ColumnType, FrameworkMigration, TableColumn};
    let plain = |name: &str, ty: ColumnType| -> Result<TableColumn> {
        Ok(TableColumn::Plain(Column {
            name: Ident::new(name)?,
            ty,
            not_null: true,
            default: None,
        }))
    };
    let app = common::app_role()?;
    let month = zn_sql::partition::Month::now();
    let parent = LOG.create(
        vec![
            plain("tenant_id", ColumnType::Bigint)?,
            plain("at", ColumnType::Timestamptz)?,
            plain("seq", ColumnType::Bigint)?,
        ],
        vec![],
        &app,
    )?;
    let m = zn_sql::control::Migrator::connect(s.db.owner_url(), 2000).await?;
    m.lock().await?;
    let applied = m
        .apply(&FrameworkMigration {
            id: "test-0001-rights-log",
            ops: vec![parent, LOG.partition(month, &app)?],
        })
        .await;
    m.unlock().await?;
    applied?;
    Ok(LOG.partition_name(month))
}

/// A role holding `TRIGGER` on a table can attach a trigger whose function it creates in its own
/// `pg_temp` (shown live first: the trigger is made and the owner sees it), and that trigger runs
/// in every later statement on the table, the owner's too, with that statement's rights. So the
/// pool's start is refused with `ZN-H523`, naming the role and the table, when the role holds
/// `TRIGGER` on an append-only table, a tenant table, a control table through a member role with
/// neither `INHERIT` nor `SET`, any table through `PUBLIC`, a partition of a tenant table alone, or
/// a table of `information_schema`; and `TRUNCATE` on that partition alone is refused with
/// `ZN-H522`, and membership of `pg_write_all_data` (`UPDATE` and `DELETE` on every table) with
/// `ZN-H521`; `MAINTAIN` (a `LOCK` in `ACCESS EXCLUSIVE` mode) on an append-only table or through
/// `pg_maintain` with `ZN-H521`, on a tenant table with `ZN-H522`. Each passes once revoked. The
/// control connection is refused the same way for `TRIGGER` on the key check, which its append-only
/// check does not read (`ZN-H523`), and `MAINTAIN` on it (`ZN-H521`). The real roles pass in their
/// one role statement each.
#[test]
fn a_role_that_may_attach_a_trigger_or_lock_a_shared_table_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let partition = partitioned(&s).await?;
        let login = format!("{}_tg", s.db.name());
        let via = format!("{login}_via");
        let control = format!("{}_tgc", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN; \
             CREATE ROLE \"{control}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT"
        ))
        .await?;
        let mut wrong = Vec::new();
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            attaches_a_temporary_trigger(&s, &login).await?;
            for (grant, revoke, code, table) in rights_cases(&login, &via, &partition) {
                s.owner(&grant).await?;
                let e = refusal(&s, &login).await?;
                s.owner(&revoke).await?;
                let on = match (code, &table) {
                    ("ZN-H523", Some(t)) => format!("holds TRIGGER on {t}:"),
                    ("ZN-H523", None) => "holds TRIGGER on ".to_owned(),
                    ("ZN-H521", t) => format!(
                        "TRUNCATE {}, a table append-only",
                        t.as_deref().unwrap_or("")
                    ),
                    (_, Some(t)) => format!("TRUNCATE {t}, a table under the tenant policy"),
                    (_, None) => "a table under the tenant policy".to_owned(),
                };
                let named = format!("{code}: ZN_APP_ROLE \"{login}\"");
                if !e
                    .as_deref()
                    .is_some_and(|m| m.starts_with(&named) && m.contains(&on))
                {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                if let Some(e) = refusal(&s, &login).await? {
                    wrong.push(format!("after {revoke}: {e}"));
                }
            }
            wrong.extend(control_rights_refusal(&s, &control).await?);
            real_roles_pass(&s).await
        }
        .await;
        s.owner(&format!(
            "DROP OWNED BY \"{login}\", \"{via}\", \"{control}\"; DROP ROLE \"{login}\"; \
             DROP ROLE \"{via}\"; DROP ROLE \"{control}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

/// The way in, shown live: with `TRIGGER` on an append-only table and no `CREATE` anywhere, `login`
/// makes a trigger whose function lives in its own `pg_temp` (Postgres grants `PUBLIC` `TEMP` on
/// every new database), and the owner sees it while the session lasts. The right is revoked after.
async fn attaches_a_temporary_trigger(s: &Server, login: &str) -> Result {
    s.owner(&format!("GRANT TRIGGER ON zn_tenant_key TO \"{login}\""))
        .await?;
    let attacker = zn_sql::admin::Admin::connect(&url_as(s, login)?).await?;
    let made = async {
        attacker
            .script(
                "CREATE FUNCTION pg_temp.zn_t_keep() RETURNS trigger LANGUAGE plpgsql \
                 AS $f$BEGIN RETURN NULL; END$f$; \
                 CREATE TRIGGER zn_t_drop BEFORE INSERT ON zn_tenant_key \
                 FOR EACH ROW EXECUTE FUNCTION pg_temp.zn_t_keep()",
            )
            .await?;
        s.owner(
            "DO $$BEGIN IF NOT EXISTS (SELECT 1 FROM pg_trigger \
             WHERE tgname = 'zn_t_drop' AND tgrelid = 'zn_tenant_key'::regclass) \
             THEN RAISE 'no trigger'; END IF; END$$",
        )
        .await
    }
    .await;
    drop(attacker);
    s.owner(&format!("REVOKE TRIGGER ON zn_tenant_key FROM \"{login}\""))
        .await?;
    made
}

/// The grants of [`a_role_that_may_attach_a_trigger_or_lock_a_shared_table_never_serves`]: (grant,
/// revoke, the code, the table named, or `None` for the first tenant table outside the append-only
/// list and [`LOG`]).
fn rights_cases(
    login: &str,
    via: &str,
    partition: &str,
) -> [(String, String, &'static str, Option<String>); 11] {
    let skip: Vec<String> = zn_sql::append_only::APPEND_ONLY
        .iter()
        .map(|t| format!("'{}'", t.table))
        .collect();
    let on_tenant_table = |template: &str| {
        format!(
            "DO $$DECLARE t text := (SELECT min(p.polrelid::regclass::text) FROM pg_policy AS p \
             WHERE p.polname = '{}' AND p.polrelid::regclass::text NOT IN ({}) \
             AND p.polrelid::regclass::text NOT LIKE 'zn\\_t\\_rights\\_log%'); \
             BEGIN IF t IS NULL THEN RAISE 'no tenant table'; END IF; \
             EXECUTE format('{template}', t, '{login}'); END$$",
            zn_sql::ddl::TENANT_POLICY,
            skip.join(", ")
        )
    };
    let tenant = zn_sql::control::TENANT_TABLE;
    [
        (
            format!("GRANT TRIGGER ON zn_tenant_key TO \"{login}\""),
            format!("REVOKE TRIGGER ON zn_tenant_key FROM \"{login}\""),
            "ZN-H523",
            Some("zn_tenant_key".to_owned()),
        ),
        (
            on_tenant_table("GRANT TRIGGER ON %s TO %I"),
            on_tenant_table("REVOKE TRIGGER ON %s FROM %I"),
            "ZN-H523",
            None,
        ),
        (
            format!(
                "GRANT TRIGGER ON {tenant} TO \"{via}\"; \
                 GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
            ),
            format!("REVOKE \"{via}\" FROM \"{login}\"; REVOKE TRIGGER ON {tenant} FROM \"{via}\""),
            "ZN-H523",
            Some(tenant.to_owned()),
        ),
        (
            "GRANT TRIGGER ON zn_tenant_hold_release TO PUBLIC".to_owned(),
            "REVOKE TRIGGER ON zn_tenant_hold_release FROM PUBLIC".to_owned(),
            "ZN-H523",
            Some("zn_tenant_hold_release".to_owned()),
        ),
        (
            format!("GRANT TRIGGER ON {partition} TO \"{login}\""),
            format!("REVOKE TRIGGER ON {partition} FROM \"{login}\""),
            "ZN-H523",
            Some(partition.to_owned()),
        ),
        (
            format!("GRANT TRUNCATE ON {partition} TO \"{login}\""),
            format!("REVOKE TRUNCATE ON {partition} FROM \"{login}\""),
            "ZN-H522",
            Some(partition.to_owned()),
        ),
        // The predefined role that may write every table: UPDATE and DELETE, never TRIGGER.
        (
            format!("GRANT pg_write_all_data TO \"{login}\" WITH INHERIT FALSE, SET FALSE"),
            format!("REVOKE pg_write_all_data FROM \"{login}\""),
            "ZN-H521",
            Some("zn_audit".to_owned()),
        ),
        // MAINTAIN may LOCK a table in ACCESS EXCLUSIVE mode, which INSERT never may: on an
        // append-only table, and through pg_maintain on every table (review 2026-12-20, mr4-sec).
        (
            format!("GRANT MAINTAIN ON zn_tenant_key TO \"{login}\""),
            format!("REVOKE MAINTAIN ON zn_tenant_key FROM \"{login}\""),
            "ZN-H521",
            Some("zn_tenant_key".to_owned()),
        ),
        (
            format!("GRANT pg_maintain TO \"{login}\" WITH INHERIT FALSE, SET FALSE"),
            format!("REVOKE pg_maintain FROM \"{login}\""),
            "ZN-H521",
            Some("zn_audit".to_owned()),
        ),
        (
            on_tenant_table("GRANT MAINTAIN ON %s TO %I"),
            on_tenant_table("REVOKE MAINTAIN ON %s FROM %I"),
            "ZN-H522",
            None,
        ),
        // information_schema's tables take a trigger like any other (review of #130).
        (
            format!("GRANT TRIGGER ON information_schema.sql_features TO \"{login}\""),
            format!("REVOKE TRIGGER ON information_schema.sql_features FROM \"{login}\""),
            "ZN-H523",
            Some("information_schema.sql_features".to_owned()),
        ),
    ]
}

/// The control connection as the fresh role `name`: `TRIGGER` on the key check, which its
/// append-only check does not read, refuses it with `ZN-H523`, and `MAINTAIN` on it (a `LOCK` that
/// stops every start's key check) with `ZN-H521`; it passes before each grant and after each
/// revoke. What went wrong, if anything.
async fn control_rights_refusal(s: &Server, name: &str) -> Result<Vec<String>> {
    let app_role = common::app_role()?;
    let role = AppRole::new(Ident::new(name)?)?;
    let url = common::control_url(&s.db)?.replacen(
        &format!("user={}", common::control_role()?.ident().as_str()),
        &format!("user={name}"),
        1,
    );
    let control = Control::connect(&url).await?;
    let check = || zn_server::startup::check_control(&control, &role, &app_role, false);
    check().await?;
    let t = zn_sql::secret::CHECK_TABLE;
    let mut wrong = Vec::new();
    for (right, code, on) in [
        ("TRIGGER", "ZN-H523", format!("holds TRIGGER on {t}:")),
        (
            "MAINTAIN",
            "ZN-H521",
            format!("TRUNCATE {t}, a table append-only"),
        ),
    ] {
        s.owner(&format!("GRANT {right} ON {t} TO \"{name}\""))
            .await?;
        let e = check().await.err().map(|e| e.to_string());
        s.owner(&format!("REVOKE {right} ON {t} FROM \"{name}\""))
            .await?;
        if !e.as_deref().is_some_and(|m| {
            m.starts_with(&format!("{code}: ZN_CONTROL_ROLE \"{name}\"")) && m.contains(&on)
        }) {
            wrong.push(format!("control {right} on {t}: {e:?}"));
        }
        if let Err(e) = check().await {
            wrong.push(format!("control after revoking {right}: {e}"));
        }
    }
    Ok(wrong)
}

/// The real application and control roles pass, in one role statement each (rule 17).
async fn real_roles_pass(s: &Server) -> Result {
    let app_role = common::app_role()?;
    let app = Db::connect(&DbConfig::new(s.db.app_url())).await?;
    let (passed, sent) = zn_testkit::measure(zn_server::startup::check_pool(&app, &app_role)).await;
    passed?;
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    let real = Control::connect(&common::control_url(&s.db)?).await?;
    let control_role = common::control_role()?;
    let (passed, sent) = zn_testkit::measure(zn_server::startup::check_control(
        &real,
        &control_role,
        &app_role,
        false,
    ))
    .await;
    passed?;
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    Ok(())
}

/// Every append-only table is one plain table without a child, or a partitioned table whose
/// partitions are plain tables without a child of their own and give no right to any role but their
/// owner: rights on a partition are its own, so the append-only check (`ZN-H521`) reads a listed
/// table's partitions as well, one level down (docs/decisions.md 7.1 "No trigger right on any
/// table"; the audit log, 7.7, is the one partitioned today).
#[test]
fn every_append_only_table_is_plain_or_partitioned_one_level() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        for t in zn_sql::append_only::APPEND_ONLY {
            s.owner(&format!(
                "DO $$DECLARE k \"char\" := (SELECT c.relkind FROM pg_class AS c \
                 WHERE c.oid = to_regclass('{0}')); BEGIN \
                 IF k = 'r' AND EXISTS (SELECT 1 FROM pg_inherits WHERE inhparent = to_regclass('{0}')) \
                 OR k IS DISTINCT FROM 'r' AND k IS DISTINCT FROM 'p' \
                 OR k = 'p' AND NOT EXISTS (SELECT 1 FROM pg_inherits WHERE inhparent = to_regclass('{0}')) \
                 OR EXISTS (SELECT 1 FROM pg_inherits AS i JOIN pg_class AS c ON c.oid = i.inhrelid \
                 WHERE i.inhparent = to_regclass('{0}') AND (c.relkind <> 'r' \
                 OR EXISTS (SELECT 1 FROM pg_inherits AS j WHERE j.inhparent = c.oid) \
                 OR EXISTS (SELECT 1 FROM aclexplode(c.relacl) AS a WHERE a.grantee <> c.relowner))) \
                 THEN RAISE '{0} is neither one plain table nor partitioned one level'; END IF; END$$",
                t.table
            ))
            .await
            .map_err(|e| format!("{}: {e}", t.table))?;
        }
        Ok(())
    })?
}

/// A default privilege is read too (`ZN-H524`): the checks run before `zn migrate` or the install
/// creates the module tables, so a right a default privilege hands out on them would be in place
/// before any table check sees it (review of #130). Refused: `TRIGGER` to the role in every schema
/// (shown live to reach a table made later), `TRUNCATE` to `PUBLIC` in one schema, `MAINTAIN` and
/// `DELETE` to a member role without `INHERIT` or `SET`, and `TRIGGER` to the control role. Each
/// refusal names the statement that undoes it, which is run, and the role passes again. `UPDATE`
/// and `DELETE` to the role itself, as zn-testkit grants them, pass.
#[test]
fn a_default_privilege_that_would_give_a_right_on_a_later_table_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let login = format!("{}_df", s.db.name());
        let via = format!("{login}_via");
        let control = format!("{}_dfc", s.db.name());
        let fresh = format!("{}_dff", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN; \
             GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE; \
             CREATE ROLE \"{control}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{fresh}\" NOLOGIN"
        ))
        .await?;
        let mut wrong = Vec::new();
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            s.owner(&format!(
                "ALTER DEFAULT PRIVILEGES GRANT TRIGGER ON TABLES TO \"{login}\"; \
                 CREATE TABLE zn_t_later (x int); REVOKE ALL ON zn_t_later FROM PUBLIC; \
                 DO $$BEGIN IF NOT has_table_privilege('{login}', 'zn_t_later', 'TRIGGER') \
                 THEN RAISE 'no right on the later table'; END IF; END$$; DROP TABLE zn_t_later; \
                 ALTER DEFAULT PRIVILEGES REVOKE TRIGGER ON TABLES FROM \"{login}\""
            ))
            .await?;
            wrong.extend(app_default_refusal(&s, &login, &via, &fresh).await?);
            s.owner(&format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT UPDATE, DELETE ON TABLES TO \"{login}\""
            ))
            .await?;
            if let Some(e) = refusal(&s, &login).await? {
                wrong.push(format!("UPDATE and DELETE to the role itself: {e}"));
            }
            // The role's own entry as a creator holds every right on its own later tables, which
            // owning one already refuses: a grant it makes to another role passes.
            s.owner(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{login}\" GRANT SELECT ON TABLES TO \"{fresh}\""
            ))
            .await?;
            if let Some(e) = refusal(&s, &login).await? {
                wrong.push(format!("the role's own creator entry: {e}"));
            }
            s.owner(&format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{login}\" REVOKE SELECT ON TABLES FROM \"{fresh}\""
            ))
            .await?;
            wrong.extend(control_default_refusal(&s, &control).await?);
            real_roles_pass(&s).await
        }
        .await;
        s.owner(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE TRUNCATE ON TABLES FROM PUBLIC; \
             DROP OWNED BY \"{login}\", \"{via}\", \"{control}\", \"{fresh}\"; \
             DROP ROLE \"{login}\"; DROP ROLE \"{via}\"; DROP ROLE \"{control}\"; \
             DROP ROLE \"{fresh}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

/// The control connection as the fresh role `name`, which only ever gets explicit grants: a default
/// privilege giving it any right on later tables (`TRIGGER`, `SELECT` in one schema, `DELETE`) or
/// sequences, or `EXECUTE` on later functions, refuses it with `ZN-H524`, and the statement the
/// refusal names undoes it (rev130b on #130). A later function's `REVOKE ALL ... FROM PUBLIC`
/// leaves such an `EXECUTE` in place, shown live. `PUBLIC`'s `EXECUTE`, which every global entry
/// for functions carries, passes. What went wrong, if anything.
async fn control_default_refusal(s: &Server, name: &str) -> Result<Vec<String>> {
    let app_role = common::app_role()?;
    let role = AppRole::new(Ident::new(name)?)?;
    let url = common::control_url(&s.db)?.replacen(
        &format!("user={}", common::control_role()?.ident().as_str()),
        &format!("user={name}"),
        1,
    );
    let control = Control::connect(&url).await?;
    let check = || zn_server::startup::check_control(&control, &role, &app_role, false);
    check().await?;
    s.owner(&format!(
        "ALTER DEFAULT PRIVILEGES GRANT EXECUTE ON FUNCTIONS TO \"{name}\"; \
         CREATE FUNCTION zn_t_later() RETURNS int LANGUAGE sql AS 'SELECT 1'; \
         REVOKE ALL ON FUNCTION zn_t_later() FROM PUBLIC; \
         DO $$BEGIN IF NOT has_function_privilege('{name}', 'zn_t_later()', 'EXECUTE') \
         THEN RAISE 'no right on the later function'; END IF; END$$; DROP FUNCTION zn_t_later(); \
         ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM \"{name}\""
    ))
    .await?;
    let mut wrong = Vec::new();
    for (grant, undo) in [
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT TRIGGER ON TABLES TO \"{name}\""),
            format!(" REVOKE TRIGGER ON TABLES FROM {name}"),
        ),
        (
            format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO \"{name}\""
            ),
            format!(" IN SCHEMA public REVOKE SELECT ON TABLES FROM {name}"),
        ),
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT DELETE ON TABLES TO \"{name}\""),
            format!(" REVOKE DELETE ON TABLES FROM {name}"),
        ),
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT USAGE ON SEQUENCES TO \"{name}\""),
            format!(" REVOKE USAGE ON SEQUENCES FROM {name}"),
        ),
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT EXECUTE ON FUNCTIONS TO \"{name}\""),
            format!(" REVOKE EXECUTE ON FUNCTIONS FROM {name}"),
        ),
    ] {
        s.owner(&grant).await?;
        let e = check()
            .await
            .err()
            .map_or_else(String::new, |e| e.to_string());
        let revoke = e
            .split("undo it with: ")
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if !(e.starts_with(&format!("ZN-H524: ZN_CONTROL_ROLE \"{name}\""))
            && revoke.starts_with("ALTER DEFAULT PRIVILEGES FOR ROLE ")
            && revoke.ends_with(&undo))
        {
            wrong.push(format!("control {grant}: {e}"));
        }
        s.owner(&revoke).await?;
        if let Err(e) = check().await {
            wrong.push(format!("control after {revoke}: {e}"));
        }
    }
    // A global entry for functions also carries PUBLIC's EXECUTE, every function's default.
    let public = format!("{name}_pub");
    s.owner(&format!(
        "CREATE ROLE \"{public}\" NOLOGIN; \
         ALTER DEFAULT PRIVILEGES GRANT EXECUTE ON FUNCTIONS TO \"{public}\""
    ))
    .await?;
    let passed = check().await;
    s.owner(&format!(
        "ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM \"{public}\"; \
         DROP OWNED BY \"{public}\"; DROP ROLE \"{public}\""
    ))
    .await?;
    if let Err(e) = passed {
        wrong.push(format!("control beside PUBLIC's EXECUTE on functions: {e}"));
    }
    Ok(wrong)
}

/// The application role `login` (a member of `via` with neither `INHERIT` nor `SET`) against the
/// default privileges of [`a_default_privilege_that_would_give_a_right_on_a_later_table_never_serves`]:
/// each is refused with `ZN-H524`, and the statement the refusal names undoes it. What went wrong,
/// if anything.
async fn app_default_refusal(
    s: &Server,
    login: &str,
    via: &str,
    fresh: &str,
) -> Result<Vec<String>> {
    let mut wrong = Vec::new();
    for (grant, undo) in [
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT TRIGGER ON TABLES TO \"{login}\""),
            format!(" REVOKE TRIGGER ON TABLES FROM {login}"),
        ),
        (
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT TRUNCATE ON TABLES TO PUBLIC"
                .to_owned(),
            " IN SCHEMA public REVOKE TRUNCATE ON TABLES FROM PUBLIC".to_owned(),
        ),
        (
            format!("ALTER DEFAULT PRIVILEGES GRANT MAINTAIN ON TABLES TO \"{via}\""),
            format!(" REVOKE MAINTAIN ON TABLES FROM {via}"),
        ),
        (
            format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT DELETE ON TABLES TO \"{via}\""
            ),
            format!(" IN SCHEMA public REVOKE DELETE ON TABLES FROM {via}"),
        ),
        // Any creating role counts, and the revoke names it (rev130b, NIT 3).
        (
            format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE \"{fresh}\" GRANT TRIGGER ON TABLES TO \"{login}\""
            ),
            format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE {fresh} REVOKE TRIGGER ON TABLES FROM {login}"
            ),
        ),
    ] {
        s.owner(&grant).await?;
        let e = refusal(s, login).await?.unwrap_or_default();
        let revoke = e
            .split("undo it with: ")
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if !(e.starts_with(&format!("ZN-H524: ZN_APP_ROLE \"{login}\""))
            && revoke.starts_with("ALTER DEFAULT PRIVILEGES FOR ROLE ")
            && revoke.ends_with(&undo))
        {
            wrong.push(format!("{grant}: {e}"));
        }
        // The statement the refusal names undoes the grant.
        s.owner(&revoke).await?;
        if let Some(e) = refusal(s, login).await? {
            wrong.push(format!("after {revoke}: {e}"));
        }
    }
    Ok(wrong)
}

// ── Own sets, not lists of what is refused | R-rights3 ──

/// The objects of [`a_role_holding_a_right_outside_its_own_set_never_serves`], made by the owner,
/// as (the grant's object clause, the object as the refusal names it): a view over the sessions
/// (the measured case of review 2026-12-20: granted to the control role, it read both tenants and
/// passed the start), a materialized view over the tenants, a free sequence and a definer function
/// over the sessions; and, as the review of #138 measured, a view over the hosts put in
/// `information_schema` and a definer over them put in `pg_catalog` (the system schemas are left
/// out by oid, never by name), and an aggregate over a definer transition function (it runs that
/// function as its owner, and `PUBLIC` may execute an aggregate by default).
const OUTSIDE: [(&str, &str); 7] = [
    ("SELECT ON zn_t_sessions", "view zn_t_sessions"),
    ("SELECT ON zn_t_tenants", "materialized view zn_t_tenants"),
    ("USAGE ON SEQUENCE zn_t_free", "sequence zn_t_free"),
    ("EXECUTE ON FUNCTION zn_t_peek()", "function zn_t_peek()"),
    (
        "SELECT ON information_schema.zn_t_hosts",
        "view information_schema.zn_t_hosts",
    ),
    (
        "EXECUTE ON FUNCTION pg_catalog.zn_t_hostpeek()",
        "function zn_t_hostpeek()",
    ),
    (
        "EXECUTE ON FUNCTION zn_t_sum(bigint)",
        "function zn_t_sum(bigint)",
    ),
];

/// A grant of `on` to `login` directly, through `via` (a membership with neither `INHERIT` nor
/// `SET`) and through `PUBLIC`, each as (grant, revoke).
fn three_ways(on: &str, login: &str, via: &str) -> [(String, String); 3] {
    [
        (
            format!("GRANT {on} TO \"{login}\""),
            format!("REVOKE {on} FROM \"{login}\""),
        ),
        (
            format!(
                "GRANT {on} TO \"{via}\"; GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
            ),
            format!("REVOKE \"{via}\" FROM \"{login}\"; REVOKE {on} FROM \"{via}\""),
        ),
        (
            format!("GRANT {on} TO PUBLIC"),
            format!("REVOKE {on} FROM PUBLIC"),
        ),
    ]
}

/// The start's role checks are allowlists (docs/decisions.md 7.1 "Own sets, not lists of what is
/// refused"): a fresh application role (`ZN-H434`, `check_isolation`) and a fresh control role
/// (`ZN-H520`, `check_control`) are each refused for a right on a view, a materialized view, a
/// sequence or a definer function outside their own sets, granted directly, through a membership
/// with neither `INHERIT` nor `SET`, or through `PUBLIC`, naming the object; each passes again once
/// revoked. The real roles pass over every migration, the application role's check in its two
/// statements (the host read and the own set) and each role read in one.
#[test]
fn a_role_holding_a_right_outside_its_own_set_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let app = format!("{}_os", s.db.name());
        let control = format!("{app}_ctl");
        let via = format!("{app}_via");
        s.owner(&outside_fixture(&app, &control, &via)).await?;
        let mut wrong = Vec::new();
        let checks = async {
            let real = Control::connect(&common::control_url(&s.db)?).await?;
            let app_role = AppRole::new(Ident::new(&app)?)?;
            let isolation = || zn_server::startup::check_isolation(&real, &app_role, false);
            let url = common::control_url(&s.db)?.replacen(
                &format!("user={}", common::control_role()?.ident().as_str()),
                &format!("user={control}"),
                1,
            );
            let fresh = Control::connect(&url).await?;
            let (control_role, real_app) =
                (AppRole::new(Ident::new(&control)?)?, common::app_role()?);
            let control_check =
                || zn_server::startup::check_control(&fresh, &control_role, &real_app, false);
            isolation().await?;
            control_check().await?;
            for (on, object) in OUTSIDE {
                for (grant, revoke) in three_ways(on, &app, &via) {
                    s.owner(&grant).await?;
                    let e = isolation().await.err().map(|e| e.to_string());
                    s.owner(&revoke).await?;
                    if !e.as_deref().is_some_and(|m| {
                        m.starts_with(&format!(
                            "ZN-H434: the application role \"{app}\", a role it is a member of, \
                             or PUBLIC holds a right on {object}, outside its own set"
                        ))
                    }) {
                        wrong.push(format!("application role, {grant}: {e:?}"));
                    }
                    if let Err(e) = isolation().await {
                        wrong.push(format!("application role, after {revoke}: {e}"));
                    }
                }
                for (grant, revoke) in three_ways(on, &control, &via) {
                    s.owner(&grant).await?;
                    let e = control_check().await.err().map(|e| e.to_string());
                    s.owner(&revoke).await?;
                    if !e.as_deref().is_some_and(|m| {
                        m.starts_with(&format!(
                            "ZN-H520: the control connection must run as the control role alone: \
                             \"{control}\", a role it is a member of, or PUBLIC holds a right on \
                             {object}, outside the control relations"
                        ))
                    }) {
                        wrong.push(format!("control role, {grant}: {e:?}"));
                    }
                    if let Err(e) = control_check().await {
                        wrong.push(format!("control role, after {revoke}: {e}"));
                    }
                }
            }
            let (passed, sent) = zn_testkit::measure(zn_server::startup::check_isolation(
                &real,
                &common::app_role()?,
                false,
            ))
            .await;
            passed?;
            assert_eq!((sent.statements, sent.round_trips), (2, 2), "{sent}");
            real_roles_pass(&s).await
        }
        .await;
        s.owner(&format!(
            "DROP AGGREGATE zn_t_sum(bigint); DROP FUNCTION zn_t_step(bigint, bigint); \
             DROP FUNCTION pg_catalog.zn_t_hostpeek(); DROP VIEW information_schema.zn_t_hosts; \
             DROP FUNCTION zn_t_peek(); DROP SEQUENCE zn_t_free; \
             DROP MATERIALIZED VIEW zn_t_tenants; DROP VIEW zn_t_sessions; \
             DROP OWNED BY \"{app}\", \"{control}\", \"{via}\"; DROP ROLE \"{app}\"; \
             DROP ROLE \"{control}\"; DROP ROLE \"{via}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    })?
}

/// An older binary serves a newer release's schema (docs/decisions.md 7.1 "Own sets read from the
/// catalog"; the rolling deploy of the review of #138): a control table this binary does not name,
/// granted to the control role with an identity sequence, and a framework function granted to the
/// application role, both rendered as a newer release renders them (the renderer marks each), pass
/// the application role's check and the control role's, on a schema whose own objects carry no mark
/// (made before the marks: they pass by this binary's names), and so does a sequence a named control
/// table owns, granted to the control role. Without the marks the same objects are outside both sets: the
/// marks, not the names, carry them. The marks count only while the ledger holds a migration this
/// binary does not know (`Control::newer_release`, review rev138b): on a steady schema the same
/// marked objects are refused, so a mark written later widens nothing.
#[test]
fn an_older_binary_serves_a_newer_releases_control_table_and_function() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = zn_server::migrate::lists(&common::config(&s)?)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let (app_role, control_role) = (common::app_role()?, common::control_role()?);
        s.owner(&newer_schema(&app_role, &control_role)?).await?;
        let checks = async {
            let real = Control::connect(&common::control_url(&s.db)?).await?;
            let ids = zn_server::migrate::ids(&lists);
            let (r, app, ctl) = (&real, &app_role, &control_role);
            let both = |newer| async move {
                (
                    zn_server::startup::check_isolation(r, app, newer)
                        .await
                        .err()
                        .map(|e| e.to_string()),
                    zn_server::startup::check_control(r, ctl, app, newer)
                        .await
                        .err()
                        .map(|e| e.to_string()),
                )
            };
            let steady = (real.newer_release(&ids).await?, both(false).await);
            s.owner("INSERT INTO zn_migration (id) VALUES ('zn-t-newer-release')")
                .await?;
            let newer = real.newer_release(&ids).await?;
            let marked = both(newer).await;
            s.owner(
                "COMMENT ON TABLE zn_t_newer IS NULL; \
                 COMMENT ON FUNCTION zn_t_newer_held(int8, int4) IS NULL",
            )
            .await?;
            let unmarked = both(true).await;
            Ok::<_, Box<dyn std::error::Error>>((steady, newer, marked, unmarked))
        }
        .await;
        s.owner(
            "DROP TABLE zn_t_newer; DROP FUNCTION zn_t_newer_held(int8, int4); \
             DROP SEQUENCE zn_t_hostseq; DELETE FROM zn_migration WHERE id = 'zn-t-newer-release'",
        )
        .await?;
        let ((known, steady), newer, marked, unmarked) = checks?;
        assert!(
            !known && newer,
            "only the extra ledger row is a newer release"
        );
        assert!(
            steady
                .0
                .as_deref()
                .is_some_and(|m| m.starts_with("ZN-H434"))
                && steady
                    .1
                    .as_deref()
                    .is_some_and(|m| m.starts_with("ZN-H520")),
            "marks on a steady schema count for nothing: {steady:?}"
        );
        assert_eq!(
            marked,
            (None, None),
            "the marks carry a newer release's objects"
        );
        assert!(
            unmarked
                .0
                .as_deref()
                .is_some_and(|m| m.starts_with("ZN-H434")
                    && m.contains("holds a right on function zn_t_newer_held(bigint,integer)")),
            "{unmarked:?}"
        );
        assert!(
            unmarked
                .1
                .as_deref()
                .is_some_and(|m| m.starts_with("ZN-H520")
                    && m.contains("holds a right on sequence zn_t_newer__n__seq")),
            "{unmarked:?}"
        );
        Ok(())
    })?
}

/// The objects of [`a_role_holding_a_right_outside_its_own_set_never_serves`]: the roles `app`,
/// `control` and `via`, and each object of [`OUTSIDE`], none granted yet.
fn outside_fixture(app: &str, control: &str, via: &str) -> String {
    format!(
        "CREATE ROLE \"{app}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
         CREATE ROLE \"{control}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
         CREATE ROLE \"{via}\" NOLOGIN; \
         CREATE VIEW zn_t_sessions AS SELECT * FROM zn_session; \
         CREATE MATERIALIZED VIEW zn_t_tenants AS SELECT id FROM zn_tenant; \
         CREATE SEQUENCE zn_t_free; \
         CREATE FUNCTION zn_t_peek() RETURNS bigint LANGUAGE sql SECURITY DEFINER \
         AS 'SELECT count(*) FROM zn_session'; \
         REVOKE ALL ON FUNCTION zn_t_peek() FROM PUBLIC; \
         CREATE VIEW information_schema.zn_t_hosts AS SELECT * FROM public.zn_tenant_host; \
         CREATE FUNCTION pg_catalog.zn_t_hostpeek() RETURNS bigint LANGUAGE sql \
         SECURITY DEFINER AS 'SELECT count(*) FROM public.zn_tenant_host'; \
         REVOKE ALL ON FUNCTION pg_catalog.zn_t_hostpeek() FROM PUBLIC; \
         CREATE FUNCTION zn_t_step(bigint, bigint) RETURNS bigint LANGUAGE sql \
         SECURITY DEFINER AS 'SELECT count(*) FROM zn_session'; \
         REVOKE ALL ON FUNCTION zn_t_step(bigint, bigint) FROM PUBLIC; \
         CREATE AGGREGATE zn_t_sum(bigint) (SFUNC = zn_t_step, STYPE = bigint); \
         REVOKE ALL ON FUNCTION zn_t_sum(bigint) FROM PUBLIC"
    )
}

/// The schema of [`an_older_binary_serves_a_newer_releases_control_table_and_function`]: every mark
/// stripped from the migrated schema, then a newer release's control table (with an identity,
/// granted to `control_role`) and definer (granted to `app_role`), rendered and so marked, and a
/// sequence a named control table owns, granted to `control_role`.
fn newer_schema(app_role: &AppRole, control_role: &AppRole) -> Result<String> {
    let zn_sql::ddl::DdlOp::CreateControlTable(mut table) = zn_sql::control::ledger()? else {
        return Err("the ledger is a control table".into());
    };
    table.table = Ident::new("zn_t_newer")?;
    table.primary_key.name = Ident::new("zn_t_newer__id__pk")?;
    table
        .columns
        .push(zn_sql::ddl::TableColumn::Identity(zn_sql::ddl::Identity {
            column: Ident::new("n")?,
            sequence: Ident::new("zn_t_newer__n__seq")?,
            start: 1,
            generated: zn_sql::ddl::Generated::Always,
        }));
    table.control_role = Some(control_role.clone());
    // A definer this binary names, rendered, then given a name it does not know.
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let held = zn_sql::across::held_function(app_role, &across)?;
    // The schema this binary migrated, as an older release left it: no object carries a mark,
    // so this binary's own objects pass by its names alone.
    let mut script = vec![format!(
        "DO $$ DECLARE o record; BEGIN FOR o IN SELECT d.objoid, d.classoid FROM pg_description \
         AS d WHERE d.description IN ('{}', '{}') LOOP IF o.classoid = 'pg_class'::regclass \
         THEN EXECUTE format('COMMENT ON TABLE %s IS NULL', o.objoid::regclass); ELSE \
         EXECUTE format('COMMENT ON FUNCTION %s IS NULL', o.objoid::regprocedure); END IF; \
         END LOOP; END $$",
        zn_sql::control::CONTROL_MARK,
        zn_sql::control::FUNCTION_MARK
    )];
    script.extend(zn_sql::ddl::DdlOp::CreateControlTable(table).statements());
    script.extend(
        held.statements()
            .into_iter()
            .map(|s| s.replace(zn_sql::across::HELD_TENANTS, "zn_t_newer_held")),
    );
    // A sequence a named control table owns is the control role's too.
    script.push(format!(
        "CREATE SEQUENCE zn_t_hostseq OWNED BY zn_tenant_host.host; \
         GRANT USAGE ON SEQUENCE zn_t_hostseq TO {}",
        control_role.ident()
    ));
    Ok(script.join(";\n"))
}

/// Why `check_across_role` refuses `role` on `db`, a pool connected as some login role, or `None`
/// when it passes.
async fn across_refusal_on(db: &Db, role: &str) -> Result<Option<String>> {
    let across = AppRole::new(Ident::new(role)?)?;
    Ok(
        zn_server::startup::check_across_role(db, &across, &audit_role()?, false)
            .await
            .err()
            .map(|e| e.to_string()),
    )
}

/// The default audit role (`ZN_AUDIT_ROLE`), whose writers the across check leaves out
/// (docs/decisions.md 7.7 "Writer definers").
fn audit_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::audit_role::DEFAULT_AUDIT_ROLE,
    )?)?)
}

/// An older binary beside a newer release's writer (docs/decisions.md 7.7 "Writer definers"): a
/// definer the audit role owns in the current schema with the fixed search path, outside this
/// binary's `WRITERS`. Both start checks refuse it while the schema is not newer (the audit role's
/// with `ZN-H666`, the across role's naming the other definer) and let the start go on while it is;
/// owned by another role it is refused again by the across check; the writer this binary knows,
/// once its migration is in the ledger, must exist.
#[test]
fn an_older_binary_serves_beside_a_newer_releases_writer() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Every list but the audit log's, whose writer this test makes and removes by hand.
        let lists: Vec<_> = zn_server::migrate::lists(&common::config(&s)?)?
            .into_iter()
            .filter(|l| l.iter().all(|m| m.id != zn_sql::ddl::AUDIT_LOG_MIGRATION))
            .collect();
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let audit = format!("{}_au", s.db.name());
        let other = format!("{}_o", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{audit}\" NOLOGIN; CREATE ROLE \"{other}\" NOLOGIN"
        ))
        .await?;
        let result = beside_a_newer_writer(&s, &audit, &other).await;
        s.owner(&format!(
            "DROP OWNED BY \"{audit}\", \"{other}\"; DROP ROLE \"{audit}\"; DROP ROLE \"{other}\""
        ))
        .await?;
        result
    })?
}

async fn beside_a_newer_writer(s: &Server, audit: &str, other: &str) -> Result {
    let audit_role = AppRole::new(Ident::new(audit)?)?;
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let control = common::control_role()?;
    let checks = |due: Vec<String>, newer: bool| {
        let (db, audit_role, across, control) = (
            s.db.db().clone(),
            audit_role.clone(),
            across.clone(),
            control.clone(),
        );
        async move {
            let own = zn_server::startup::check_audit_role(&db, &audit_role, &control, &due, newer)
                .await
                .err()
                .map(|e| e.to_string());
            let across = zn_server::startup::check_across_role(&db, &across, &audit_role, newer)
                .await
                .err()
                .map(|e| e.to_string());
            (own, across)
        }
    };
    assert_eq!(
        checks(Vec::new(), false).await,
        (None, None),
        "fit, owning nothing"
    );
    s.owner(&owned(
        audit,
        "CREATE FUNCTION zn_t_write(body bytea) RETURNS int8 LANGUAGE plpgsql SECURITY DEFINER \
         SET search_path = pg_catalog, pg_temp AS $f$BEGIN RETURN 1; END$f$; \
         REVOKE ALL ON FUNCTION zn_t_write(bytea) FROM PUBLIC",
        "FUNCTION zn_t_write(bytea)",
    ))
    .await?;
    let (own, across_refusal) = checks(Vec::new(), false).await;
    assert!(
        own.as_deref().is_some_and(
            |m| m.starts_with("ZN-H666:") && m.contains("it owns function zn_t_write(bytea)")
        ),
        "{own:?}"
    );
    assert!(
        across_refusal
            .as_deref()
            .is_some_and(|m| m.starts_with("ZN-H497:") && m.contains("public.zn_t_write(bytea)")),
        "{across_refusal:?}"
    );
    assert_eq!(
        checks(Vec::new(), true).await,
        (None, None),
        "tolerated beside a newer release"
    );
    s.owner(&format!(
        "ALTER FUNCTION zn_t_write(bytea) OWNER TO \"{other}\""
    ))
    .await?;
    let (own, across_refusal) = checks(Vec::new(), true).await;
    assert_eq!(own, None, "the audit role owns nothing now");
    assert!(
        across_refusal
            .as_deref()
            .is_some_and(|m| m.contains("public.zn_t_write(bytea)")),
        "another owner is refused again: {across_refusal:?}"
    );
    s.owner("DROP FUNCTION zn_t_write(bytea)").await?;
    let due = vec![zn_sql::ddl::AUDIT_LOG_MIGRATION.to_owned()];
    let (own, _) = checks(due.clone(), false).await;
    assert!(
        own.as_deref().is_some_and(
            |m| m.starts_with("ZN-H666:") && m.contains("zn_audit_append(bytea) is missing")
        ),
        "{own:?}"
    );
    let gone = AppRole::new(Ident::new(&format!("{audit}_none"))?)?;
    let missing = zn_server::startup::check_audit_role(s.db.db(), &gone, &control, &due, false)
        .await
        .err()
        .map(|e| e.to_string());
    assert!(
        missing
            .as_deref()
            .is_some_and(|m| m.starts_with("ZN-H665:") && m.contains("does not exist")),
        "{missing:?}"
    );
    assert!(
        zn_server::startup::check_audit_role(s.db.db(), &gone, &control, &[], false)
            .await
            .is_ok(),
        "no writer due: a missing role passes"
    );
    Ok(())
}

/// The start's role checks send a pinned count of statements (rule 17; docs/decisions.md 7.7
/// "Writer definers"): the control connection reads the ledger, the writers' migrations folded into
/// the newer-release statement, then checks its role, one after the other; the pool's checks send
/// the isolation check (the hosts read, then the own set check), then (after the pool's own session
/// statements on opening, none today) the pool, across and audit role checks together. The audit role's
/// check adds one statement on the request pool and no round trip; the ledger adds none.
#[test]
fn the_start_checks_send_a_pinned_count_of_statements() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let config = common::config(&s)?;
        let lists = zn_server::migrate::lists(&config)?;
        zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        let ids = zn_server::migrate::ids(&lists);
        let (connected, sent) =
            zn_testkit::measure(zn_server::control_connection(&config, &ids)).await;
        let (control, ledger) = connected?;
        assert_eq!((sent.statements, sent.round_trips), (2, 2), "{sent}");
        assert!(!ledger.newer, "this binary's own migrations");
        assert_eq!(
            ledger.writers,
            [zn_sql::ddl::AUDIT_LOG_MIGRATION],
            "the audit log's writer is due"
        );
        // Opening the request pool sends its own session statements, counted apart.
        let (opened, setup) = zn_testkit::measure(Db::connect(&config.request_pool())).await;
        drop(opened?);
        let (pool, sent) = zn_testkit::measure(Box::pin(zn_server::checked_pool(
            &config,
            &control,
            &ledger.writers,
            ledger.newer,
        )))
        .await;
        pool?;
        assert_eq!(
            (sent.statements, sent.round_trips),
            (setup.statements + 5, setup.round_trips + 3),
            "{sent}, opening {setup}"
        );
        Ok(())
    })?
}

/// As [`function_cases`], for the parked jobs' listing (docs/decisions.md 7.1 "Parked jobs listed
/// across tenants", #753).
fn parked_cases(fit: &str, other: &str) -> [(String, String, String); 3] {
    [
        (
            format!("ALTER FUNCTION zn_parked_tenants(int8, int4) OWNER TO \"{other}\""),
            "function \"zn_parked_tenants(int8, int4)\"".to_owned(),
            format!("ALTER FUNCTION zn_parked_tenants(int8, int4) OWNER TO \"{fit}\""),
        ),
        (
            "ALTER FUNCTION zn_parked_tenants(int8, int4) SECURITY INVOKER".to_owned(),
            "function \"zn_parked_tenants(int8, int4)\"".to_owned(),
            "ALTER FUNCTION zn_parked_tenants(int8, int4) SECURITY DEFINER".to_owned(),
        ),
        (
            "ALTER FUNCTION zn_parked_tenants(int8, int4) SET search_path = public".to_owned(),
            "function \"zn_parked_tenants(int8, int4)\"".to_owned(),
            "ALTER FUNCTION zn_parked_tenants(int8, int4) SET search_path = pg_catalog, pg_temp"
                .to_owned(),
        ),
    ]
}

/// As [`function_cases`], for the listing of the tenants behind a release (docs/decisions.md 7.1
/// "Tenants behind a release listed across tenants", #849).
fn behind_cases(fit: &str, other: &str) -> [(String, String, String); 3] {
    let f = "zn_behind_tenants(int8, int8, int4)";
    let why = format!("function \"{f}\"");
    [
        (
            format!("ALTER FUNCTION {f} OWNER TO \"{other}\""),
            why.clone(),
            format!("ALTER FUNCTION {f} OWNER TO \"{fit}\""),
        ),
        (
            format!("ALTER FUNCTION {f} SECURITY INVOKER"),
            why.clone(),
            format!("ALTER FUNCTION {f} SECURITY DEFINER"),
        ),
        (
            format!("ALTER FUNCTION {f} SET search_path = public"),
            why,
            format!("ALTER FUNCTION {f} SET search_path = pg_catalog, pg_temp"),
        ),
    ]
}
