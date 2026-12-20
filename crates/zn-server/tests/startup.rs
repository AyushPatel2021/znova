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
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP TABLE zn_t_owned; DROP ROLE \"{login}\"; DROP ROLE \"{owner}\""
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
        zn_server::startup::check_across_role(s.db.db(), &across, false)
            .await
            .err()
            .map(|e| e.to_string()),
    )
}

/// `refusal` is a `ZN-H497` naming `role` and saying `why`.
fn refused_for(refusal: Option<&str>, role: &str, why: &str) -> bool {
    refusal.is_some_and(|m| m.starts_with("ZN-H497") && m.contains(role) && m.contains(why))
}

/// The install and queue tables and the cross-tenant functions, owned by `zn_across`, as the start
/// applies them.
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
        let role = format!("{}_across", s.db.name());
        let other = format!("{}_other", s.db.name());
        let missing = across_refusal(&s, &role).await?;
        assert!(
            refused_for(missing.as_deref(), &role, "does not exist"),
            "{missing:?}"
        );
        s.owner(&format!(
            "CREATE ROLE \"{role}\" NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{other}\" NOLOGIN"
        ))
        .await?;
        let checks = async {
            // A role fit in itself still owns none of the functions: refused for that, last.
            let owns_none = across_refusal(&s, &role).await?;
            assert!(
                refused_for(
                    owns_none.as_deref(),
                    &role,
                    "function \"zn_due_tenants(int8, int8, int8, int4, int4)\""
                ),
                "{owns_none:?}"
            );
            let cases = role_cases(&role, &other, &app, s.db.name());
            for (grant, why, revoke) in cases {
                s.owner(&grant).await?;
                let refusal = across_refusal(&s, &role).await?;
                assert!(
                    refused_for(refusal.as_deref(), &role, &why),
                    "{grant}: {refusal:?}"
                );
                s.owner(&revoke).await?;
            }
            // The real owner, security and search path of each reviewed function, and no other
            // definer function, are checked too (always restored, so the next case starts fit).
            let functions = function_cases(fit, &other);
            for (change, why, restore) in functions {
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
             DROP OWNED BY \"{other}\"; DROP ROLE \"{role}\"; DROP ROLE \"{other}\"",
            s.db.name()
        ))
        .await?;
        checks
    })?
}

/// Each change that makes the across role `role` unfit, the refusal it gives and its undo.
fn role_cases(role: &str, other: &str, app: &str, db: &str) -> [(String, String, String); 11] {
    [
        (
            format!("GRANT \"{role}\" TO \"{app}\""),
            "could SET ROLE".to_owned(),
            format!("REVOKE \"{role}\" FROM \"{app}\""),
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
fn function_cases(fit: &str, other: &str) -> [(String, String, String); 7] {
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
        let check = |newer: bool| {
            let (db, across) = (s.db.db().clone(), across.clone());
            async move {
                zn_server::startup::check_across_role(&db, &across, newer)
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
        assert!(!known.newer, "only migrations this binary knows");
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
        assert!(control.schema_version(&ids).await?.newer);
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
                "INSERT INTO zn_tenant (id, name) SELECT g, 'unsynced ' || g \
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
/// SCHEMA`): the pool's start is refused with `ZN-H521`, naming the role and the table, and passes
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
        let all = |verb: &str, rights: &str, to: &str| {
            format!(
                "DO $$BEGIN EXECUTE format('{verb} {rights} ON ALL TABLES IN SCHEMA %I {to}', \
                 current_schema()); END$$"
            )
        };
        let cases = [
            (
                format!("GRANT UPDATE ON zn_tenant_key TO \"{login}\""),
                format!("REVOKE UPDATE ON zn_tenant_key FROM \"{login}\""),
                "zn_tenant_key",
            ),
            (
                format!("GRANT DELETE ON zn_tenant_hold_release TO \"{login}\""),
                format!("REVOKE DELETE ON zn_tenant_hold_release FROM \"{login}\""),
                "zn_tenant_hold_release",
            ),
            (
                format!("GRANT TRUNCATE ON zn_tenant_key TO \"{login}\""),
                format!("REVOKE TRUNCATE ON zn_tenant_key FROM \"{login}\""),
                "zn_tenant_key",
            ),
            (
                format!("GRANT UPDATE (tenant_id) ON zn_tenant_key TO \"{login}\""),
                format!("REVOKE UPDATE (tenant_id) ON zn_tenant_key FROM \"{login}\""),
                "zn_tenant_key",
            ),
            (
                format!(
                    "GRANT DELETE ON zn_tenant_key TO \"{via}\"; \
                     GRANT \"{via}\" TO \"{login}\" WITH INHERIT FALSE, SET FALSE"
                ),
                format!(
                    "REVOKE \"{via}\" FROM \"{login}\"; REVOKE DELETE ON zn_tenant_key FROM \"{via}\""
                ),
                "zn_tenant_key",
            ),
            (
                "GRANT UPDATE ON zn_tenant_hold_release TO PUBLIC".to_owned(),
                "REVOKE UPDATE ON zn_tenant_hold_release FROM PUBLIC".to_owned(),
                "zn_tenant_hold_release",
            ),
            // The first listed table by name is the one named.
            (
                all(
                    "GRANT",
                    "SELECT, INSERT, UPDATE, DELETE",
                    &format!("TO \"{login}\""),
                ),
                all("REVOKE", "ALL", &format!("FROM \"{login}\"")),
                "zn_tenant_hold_release",
            ),
        ];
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

/// The same for the control connection: the stored key check, append-only for the control role, made
/// writable again by `UPDATE`, `DELETE`, `TRUNCATE`, a column `UPDATE`, a member role or `PUBLIC`,
/// refuses the start with `ZN-H521` naming the control role and the table, and passes once revoked.
/// The real control role passes over every migration.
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
            let check = || zn_server::startup::check_control(&control, &role, &app_role);
            check().await?;
            for (grant, revoke) in &cases {
                s.owner(grant).await?;
                let e = check().await.err().map(|e| e.to_string());
                s.owner(revoke).await?;
                let named = format!("ZN_CONTROL_ROLE \"{name}\"");
                if !e.as_deref().is_some_and(|m| {
                    m.starts_with("ZN-H521")
                        && m.contains(&named)
                        && m.contains(&format!("TRUNCATE {t}, a table append-only"))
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
