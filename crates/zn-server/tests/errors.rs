//! Every request error carries its code, and a pointer into the body when one part of it is at fault;
//! hardening headers are on every answer; framework migrations run once; the server refuses to start
//! when the application role can reach a control table.
mod common;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use common::{ACME, BETA, MANAGER, Result, Server, USER, err};
use serde_json::{Value as Json, json};

/// `[verb, body, status, code, pointer]` cases, each a bad `POST /api/v1/models/demo:item/<verb>`.
const BAD_REQUESTS: &str = include_str!("fixtures/bad_requests.json");

#[test]
fn bodies_values_and_filters_point_at_the_fault() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let cases: Vec<(String, Json, u16, String, String)> = serde_json::from_str(BAD_REQUESTS)?;
        for (verb, body, status, code, pointer) in &cases {
            let answer = s.post(ACME, USER, "demo:item", verb, body).await?;
            let expected = (
                StatusCode::from_u16(*status)?,
                code.as_str(),
                Some(pointer.as_str()),
            );
            assert_eq!(err(&answer), expected, "{verb} {body}: {}", answer.1);
        }
        let ids: Vec<i64> = (1..=1001).collect();
        let answer = s
            .post(ACME, USER, "demo:item", "read", &json!({ "ids": ids }))
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::BAD_REQUEST, "ZN-H412", Some("/ids"))
        );
        Ok(())
    })?
}

/// `PATCH demo:item/<id>` on acme as the plain user.
async fn edit(s: &Server, id: i64, body: Json) -> Result<(StatusCode, Json)> {
    s.patch(ACME, USER, "demo:item", id, &body).await
}

#[test]
fn versions_and_unique_values_conflict() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let mail = json!({"title": "One", "email": "a@b.example"});
        let id = s.create(ACME, USER, "demo:item", &mail).await?;
        let answer = s
            .post(
                ACME,
                USER,
                "demo:item",
                "records",
                &json!({ "values": mail }),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H416", Some("/values/email"))
        );
        assert_eq!(answer.1["message"], "Email already used");
        // Each tenant has its own unique space.
        s.create(BETA, USER, "demo:item", &mail).await?;
        let stale = edit(&s, id, json!({"version": 3, "values": {"title": "x"}})).await?;
        assert_eq!(err(&stale), (StatusCode::CONFLICT, "ZN-H415", None));
        let ok = edit(&s, id, json!({"version": 1, "values": {"title": "Uno"}})).await?;
        assert_eq!(ok.0, StatusCode::OK, "{}", ok.1);
        let again = edit(&s, id, json!({"version": 1, "values": {"title": "x"}})).await?;
        assert_eq!(err(&again), (StatusCode::CONFLICT, "ZN-H415", None));
        let other = s
            .create(ACME, USER, "demo:item", &json!({"title": "Other"}))
            .await?;
        let taken = edit(
            &s,
            other,
            json!({"version": 1, "values": {"email": "a@b.example"}}),
        )
        .await?;
        assert_eq!(
            err(&taken),
            (StatusCode::CONFLICT, "ZN-H416", Some("/values/email"))
        );
        let empty = edit(&s, other, json!({"version": 1, "values": {}})).await?;
        assert_eq!(
            err(&empty),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/values"))
        );
        let unversioned = edit(&s, other, json!({"values": {"title": "y"}})).await?;
        assert_eq!(
            err(&unversioned),
            (StatusCode::BAD_REQUEST, "ZN-H402", Some("/version"))
        );
        Ok(())
    })?
}

#[test]
fn a_referenced_record_cannot_be_deleted() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let unit = s
            .create(ACME, USER, "demo:unit", &json!({"code": "kg"}))
            .await?;
        s.create(
            ACME,
            USER,
            "demo:item",
            &json!({"title": "Weighed", "unit": unit}),
        )
        .await?;
        let answer = s.delete(ACME, USER, "demo:unit", unit).await?;
        assert_eq!(err(&answer), (StatusCode::CONFLICT, "ZN-H417", None));
        let answer = s
            .post(
                ACME,
                MANAGER,
                "demo:unit",
                "records",
                &json!({"values": {"code": "kg"}}),
            )
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::CONFLICT, "ZN-H416", Some("/values/code"))
        );
        // Deleting the group an item points to clears the reference (set null).
        let group = s
            .create(ACME, USER, "demo:group", &json!({"name": "G"}))
            .await?;
        let item = s
            .create(
                ACME,
                USER,
                "demo:item",
                &json!({"title": "Grouped", "group": group}),
            )
            .await?;
        assert_eq!(
            s.delete(ACME, USER, "demo:group", group).await?.0,
            StatusCode::NO_CONTENT
        );
        let (_, body) = s.get(ACME, USER, "demo:item", item).await?;
        assert_eq!(body["record"]["group"], Json::Null);
        Ok(())
    })?
}

#[test]
fn transport_errors_and_hardening_headers() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let search = "/api/v1/models/demo:item/search";
        let raw = |content_type: Option<&'static str>, body: Vec<u8>| -> Result<Request<Body>> {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(search)
                .header(header::HOST, ACME)
                .header("x-test-user", USER);
            if let Some(t) = content_type {
                req = req.header(header::CONTENT_TYPE, t);
            }
            Ok(req.body(Body::from(body))?)
        };
        let code = |a: &(StatusCode, axum::http::HeaderMap, Json)| {
            (a.0, a.2["code"].as_str().map(str::to_owned))
        };
        let answer = s.send(raw(Some("text/plain"), b"{}".to_vec())?).await?;
        assert_eq!(
            code(&answer),
            (StatusCode::UNSUPPORTED_MEDIA_TYPE, Some("ZN-H414".into()))
        );
        let answer = s
            .send(raw(Some("application/json"), b"{\"a\":".to_vec())?)
            .await?;
        assert_eq!(
            code(&answer),
            (StatusCode::BAD_REQUEST, Some("ZN-H400".into()))
        );
        let answer = s
            .send(raw(Some("application/json"), vec![b' '; 70 * 1024])?)
            .await?;
        assert_eq!(
            code(&answer),
            (StatusCode::PAYLOAD_TOO_LARGE, Some("ZN-H413".into()))
        );
        let (status, headers, body) = s
            .send(raw(Some("application/json"), b"{}".to_vec())?)
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        for (name, value) in [
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "DENY"),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("content-type", "application/json"),
        ] {
            assert_eq!(
                headers.get(name).and_then(|v| v.to_str().ok()),
                Some(value),
                "{name}"
            );
        }
        assert!(headers.contains_key("content-security-policy"));
        let answer = s
            .call(Method::GET, ACME, "/nowhere", Some(USER), None)
            .await?;
        assert_eq!(err(&answer), (StatusCode::NOT_FOUND, "ZN-H418", None));
        let answer = s
            .call(Method::PUT, ACME, search, Some(USER), Some(&json!({})))
            .await?;
        assert_eq!(
            err(&answer),
            (StatusCode::METHOD_NOT_ALLOWED, "ZN-H418", None)
        );
        let answer = s
            .call(
                Method::GET,
                ACME,
                "/api/v1/models/demo:item/records/abc",
                Some(USER),
                None,
            )
            .await?;
        assert_eq!(err(&answer), (StatusCode::NOT_FOUND, "ZN-H406", None));
        Ok(())
    })?
}

#[test]
fn framework_migrations_run_once_and_share_the_planner_lock_timeout() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = vec![zn_server::migrate::control(&common::control_role()?)?];
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new()
        );
        assert_eq!(
            zn_server::migrate::LOCK_TIMEOUT_MS,
            zn_schema::LOCK_TIMEOUT_MS
        );
        let doubled = vec![
            zn_server::migrate::control(&common::control_role()?)?,
            zn_server::migrate::control(&common::control_role()?)?,
        ];
        let e = zn_server::migrate::run(s.db.owner_url(), &doubled)
            .await
            .err();
        assert!(e.is_some_and(|e| e.to_string().starts_with("ZN-H431")));
        Ok(())
    })?
}

#[test]
fn an_application_role_that_reaches_a_control_table_stops_the_start() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let control = zn_sql::control::Control::connect(&common::control_url(&s.db)?).await?;
        let app = common::app_role()?;
        // The install executor's control table as well (`zn_tenant_sync`).
        let install = vec![zn_install::schema::framework_migrations(&app)?];
        zn_server::migrate::run(s.db.owner_url(), &install).await?;
        zn_server::check_isolation(&control, &app, false).await?;
        // Each grant alone, revoked before the next, so each one is what stops the start.
        for (privilege, table) in [
            ("SELECT", "zn_tenant_host"),
            ("SELECT (name)", "zn_tenant"),
            // Writing it would mark a tenant up to date and skip its upgrades.
            ("INSERT", "zn_tenant_sync"),
        ] {
            let role = app.ident().as_str();
            s.owner(&format!("GRANT {privilege} ON {table} TO \"{role}\""))
                .await?;
            let e = zn_server::check_isolation(&control, &app, false)
                .await
                .err();
            s.owner(&format!("REVOKE {privilege} ON {table} FROM \"{role}\""))
                .await?;
            assert!(
                e.as_ref()
                    .is_some_and(|e| e.to_string().starts_with("ZN-H434")),
                "{privilege} ON {table}: {e:?}"
            );
            zn_server::check_isolation(&control, &app, false).await?;
        }
        Ok(())
    })?
}

#[test]
fn a_role_the_application_role_may_switch_to_counts_as_its_own() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let control = zn_sql::control::Control::connect(&common::control_url(&s.db)?).await?;
        // Memberships are cluster-wide, so the shared application role never gets one here: a test
        // running beside this one would see it (#138 refuses any membership). A fresh role of this
        // test's database stands in for it, and only its membership is granted.
        let app = format!("{}_mem", s.db.name());
        let side = format!("{}_side", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{app}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{side}\" NOLOGIN; GRANT SELECT ON zn_tenant TO \"{side}\""
        ))
        .await?;
        let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new(&app)?)?;
        let checks = async {
            zn_server::check_isolation(&control, &role, false).await?;
            s.owner(&format!("GRANT \"{side}\" TO \"{app}\"")).await?;
            let found = zn_server::check_isolation(&control, &role, false).await;
            s.owner(&format!("REVOKE \"{side}\" FROM \"{app}\""))
                .await?;
            let e = found.err();
            assert!(
                e.as_ref()
                    .is_some_and(|e| e.to_string().starts_with("ZN-H434")),
                "{e:?}"
            );
            zn_server::check_isolation(&control, &role, false).await?;
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "REVOKE SELECT ON zn_tenant FROM \"{side}\"; DROP ROLE \"{app}\"; DROP ROLE \"{side}\""
        ))
        .await?;
        checks?;
        Ok(())
    })?
}

#[test]
fn a_pool_that_row_level_security_would_not_filter_stops_the_start() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let app = common::app_role()?;
        zn_server::startup::check_pool(s.db.db(), &app).await?;
        let owner = zn_sql::Db::connect(&zn_sql::DbConfig::new(s.db.owner_url())).await?;
        let control = common::control_role()?;
        // Logging in as the owner and switching to the application role must not pass either.
        let switched = zn_sql::Db::connect(&zn_sql::DbConfig::new(format!(
            "{} options='-c role={}'",
            s.db.owner_url(),
            app.ident().as_str()
        )))
        .await?;
        for (db, role) in [(&owner, &app), (s.db.db(), &control)] {
            let e = zn_server::startup::check_pool(db, role).await.err();
            assert!(
                e.as_ref()
                    .is_some_and(|e| e.to_string().starts_with("ZN-H435")),
                "{e:?}"
            );
        }
        // The switch must be caught by its own check, not by the role-name check: the role option
        // really applied, so only the login role differs.
        let e = zn_server::startup::check_pool(&switched, &app).await.err();
        assert!(
            e.as_ref().is_some_and(|e| {
                let text = e.to_string();
                text.starts_with("ZN-H435") && text.contains("switches to")
            }),
            "{e:?}"
        );
        Ok(())
    })?
}

#[test]
fn readiness_is_cheap_and_ends_once_the_pool_is_found_unsafe() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let ready = || s.call(Method::GET, ACME, "/health/ready", None, None);
        assert_eq!(ready().await?.0, StatusCode::OK);
        // A clean pool stays in service.
        zn_server::startup::probe_sessions(&s.state).await;
        assert_eq!(ready().await?.0, StatusCode::OK);
        s.state.mark_unsafe();
        let answer = ready().await?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H420", None)
        );
        Ok(())
    })?
}

#[test]
fn a_migration_waits_out_busy_tables_in_short_tries() -> Result {
    use zn_server::migrate::{Retry, run_with};
    use zn_sql::admin::Admin;
    use zn_sql::ddl::{CommentOn, DdlOp, FrameworkMigration, SqlText};
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let note = |id| -> Result<Vec<FrameworkMigration>> {
            Ok(vec![FrameworkMigration {
                id,
                ops: vec![DdlOp::Comment {
                    on: CommentOn::Table(zn_sql::Ident::new("zn_tenant")?),
                    text: SqlText::new("tenants").ok_or("comment text")?,
                }],
            }])
        };
        let holder = Admin::connect(s.db.owner_url()).await?;
        holder
            .script("BEGIN; LOCK TABLE zn_tenant IN ACCESS EXCLUSIVE MODE")
            .await?;
        let once = Retry {
            attempts: 1,
            first_delay: std::time::Duration::from_millis(10),
            max_delay: std::time::Duration::from_millis(10),
        };
        let e = run_with(
            s.db.owner_url(),
            &[note("test-0001-busy")?],
            50,
            once,
            zn_sql::control::LockWait::DEFAULT,
            zn_sql::control::ConcurrentLock::DEFAULT,
        )
        .await
        .err();
        assert!(
            e.as_ref().is_some_and(|e| e.to_string().contains("55P03")),
            "{e:?}"
        );
        let patient = Retry {
            attempts: 20,
            first_delay: std::time::Duration::from_millis(20),
            max_delay: std::time::Duration::from_millis(100),
        };
        let release = async {
            Admin::connect(s.db.owner_url())
                .await?
                .script("SELECT pg_sleep(0.3)")
                .await?;
            holder.script("COMMIT").await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let lists = [note("test-0001-busy")?];
        let (applied, released) = tokio::join!(
            run_with(
                s.db.owner_url(),
                &lists,
                50,
                patient,
                zn_sql::control::LockWait::DEFAULT,
                zn_sql::control::ConcurrentLock::DEFAULT,
            ),
            release
        );
        released?;
        assert_eq!(applied?, ["test-0001-busy"]);
        Ok(())
    })?
}

#[test]
fn a_control_connection_that_is_not_the_control_role_alone_stops_the_start() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let control_role = common::control_role()?;
        let control = zn_sql::control::Control::connect(&common::control_url(&s.db)?).await?;
        let app_role = common::app_role()?;
        zn_server::startup::check_control(&control, &control_role, &app_role, false).await?;
        // The owner URL (review 2026-12-19: it used to start and serve host lookups as the owner), the
        // application role, and the owner switched to the control role are each refused.
        let owner = zn_sql::control::Control::connect(s.db.owner_url()).await?;
        let app = zn_sql::control::Control::connect(s.db.app_url()).await?;
        let switched = zn_sql::control::Control::connect(&format!(
            "{} options='-c role={}'",
            s.db.owner_url(),
            control_role.ident().as_str()
        ))
        .await?;
        for (wrong, why) in [
            (&owner, "connects as"),
            (&app, "connects as"),
            (&switched, "switches to"),
        ] {
            let e = zn_server::startup::check_control(wrong, &control_role, &app_role, false)
                .await
                .err()
                .map(|e| e.to_string());
            assert!(
                e.as_deref()
                    .is_some_and(|t| t.starts_with("ZN-H520") && t.contains(why)),
                "{why}: {e:?}"
            );
        }
        Ok(())
    })?
}

// ── The control role reaches no tenant rows | review 2026-12-19b ──

/// A control role that is a member of the application role, or holds a privilege on a table under
/// the tenant policy (the first one the installed modules made: on the table, on a column, through
/// a role it is a member of, or through `PUBLIC`), outside its own set, is refused with `ZN-H520`
/// (docs/decisions.md 7.1 "Own sets, not lists of what is refused"): the tenant policy keys
/// on a session setting any role may set, so either would put every tenant's rows in reach of the
/// unauthenticated host lookups. The same role without them passes, and so does the real control
/// role. The verdicts are asserted after the roles are dropped, so a failure leaves none behind.
#[test]
fn a_control_role_reaching_tenant_rows_stops_the_start() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let app_role = common::app_role()?;
        let app = app_role.ident().as_str().to_owned();
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        let name = format!("{}_ctl", s.db.name());
        let via = format!("{name}_via");
        let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new(&name)?)?;
        s.owner(&format!(
            "CREATE ROLE \"{name}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{via}\" NOLOGIN"
        ))
        .await?;
        let mut wrong = Vec::new();
        let checks = async {
            let url = common::control_url(&s.db)?.replacen(
                &format!("user={}", common::control_role()?.ident().as_str()),
                &format!("user={name}"),
                1,
            );
            let control = zn_sql::control::Control::connect(&url).await?;
            let check = || zn_server::startup::check_control(&control, &role, &app_role, false);
            check().await?;
            for (grant, revoke, why) in [
                (
                    format!("GRANT \"{app}\" TO \"{name}\" WITH INHERIT FALSE, SET FALSE"),
                    format!("REVOKE \"{app}\" FROM \"{name}\""),
                    "is a member of ZN_APP_ROLE",
                ),
                (
                    on_tenant_table("GRANT SELECT ON %s TO %I", &name),
                    on_tenant_table("REVOKE SELECT ON %s FROM %I", &name),
                    "outside the control relations",
                ),
                (
                    on_tenant_table("GRANT SELECT (tenant_id) ON %s TO %I", &name),
                    on_tenant_table("REVOKE SELECT (tenant_id) ON %s FROM %I", &name),
                    "outside the control relations",
                ),
                // Through a role it is a member of, with neither INHERIT nor SET.
                (
                    format!(
                        "{}; GRANT \"{via}\" TO \"{name}\" WITH INHERIT FALSE, SET FALSE",
                        on_tenant_table("GRANT SELECT ON %s TO %I", &via)
                    ),
                    format!(
                        "REVOKE \"{via}\" FROM \"{name}\"; {}",
                        on_tenant_table("REVOKE SELECT ON %s FROM %I", &via)
                    ),
                    "outside the control relations",
                ),
                // CREATE in a schema (the shared role read, review 2026-12-19b).
                (
                    format!(
                        "DO $$BEGIN EXECUTE format('GRANT CREATE ON SCHEMA %I TO %I', \
                         current_schema(), '{name}'); END$$"
                    ),
                    format!(
                        "DO $$BEGIN EXECUTE format('REVOKE CREATE ON SCHEMA %I FROM %I', \
                         current_schema(), '{name}'); END$$"
                    ),
                    "may CREATE in a schema or the database",
                ),
                // REPLICATION on the control role itself (the shared role read).
                (
                    format!("ALTER ROLE \"{name}\" REPLICATION"),
                    format!("ALTER ROLE \"{name}\" NOREPLICATION"),
                    "has REPLICATION",
                ),
                // Through PUBLIC (the role argument is unused there).
                (
                    on_tenant_table("GRANT SELECT ON %s TO PUBLIC", &name),
                    on_tenant_table("REVOKE SELECT ON %s FROM PUBLIC", &name),
                    "outside the control relations",
                ),
            ] {
                s.owner(&grant).await?;
                let e = check().await.err().map(|e| e.to_string());
                s.owner(&revoke).await?;
                if !e
                    .as_deref()
                    .is_some_and(|t| t.starts_with("ZN-H520") && t.contains(why))
                {
                    wrong.push(format!("{grant}: {e:?}"));
                }
                check().await?;
            }
            let real = zn_sql::control::Control::connect(&common::control_url(&s.db)?).await?;
            zn_server::startup::check_control(&real, &common::control_role()?, &app_role, false)
                .await?;
            Result::Ok(())
        }
        .await;
        // Any grant a failed step left is revoked with the roles (this database only).
        s.owner(&format!(
            "DROP OWNED BY \"{name}\", \"{via}\"; DROP ROLE \"{name}\"; DROP ROLE \"{via}\""
        ))
        .await?;
        checks?;
        assert!(wrong.is_empty(), "not refused: {wrong:#?}");
        Ok(())
    })?
}

/// `template` (`%s` the table, `%I` the role) run on the first table the installed modules put under
/// the tenant policy (one must exist), for `role`.
fn on_tenant_table(template: &str, role: &str) -> String {
    format!(
        "DO $$DECLARE t text := (SELECT min(p.polrelid::regclass::text) FROM pg_policy AS p \
         WHERE p.polname = '{}'); BEGIN IF t IS NULL THEN RAISE 'no tenant table'; END IF; \
         EXECUTE format('{template}', t, '{role}'); END$$",
        zn_sql::ddl::TENANT_POLICY
    )
}

// ── a write lost to a deadlock | #762 ──

/// A line's change locks the line, then waits for its order's total behind another session; that
/// session then asks for the line, and Postgres ends the deadlock by rolling the change back (the
/// session waits out a minute before it looks, so the change, at the default second, is always the
/// one chosen; the write lane's lock bound, 2 s, is longer). The change answers `409 ZN-H454` with
/// `Retry-After: 1`, the write lane counts one lost deadlock, and nothing was written; repeated, it
/// is saved.
#[test]
fn a_write_lost_to_a_deadlock_answers_a_conflict_to_retry() -> Result {
    zn_sql::block_on(async {
        let (s, _) = common::shop::shop(false).await?;
        let a = s.acme.0;
        s.owner(&format!(
            "INSERT INTO sales_order (tenant_id, number, customer, currency, salesperson, state)
               VALUES ({a}, 'D1', 1, 1, 1, 'draft');
             INSERT INTO sales_order_line (tenant_id, \"order\", description, quantity, price, amount)
               VALUES ({a}, 1, 'A', 1, 5, 5);
             UPDATE sales_order SET total = 5 WHERE tenant_id = {a} AND id = 1"
        ))
        .await?;
        let holder = zn_sql::admin::Admin::connect(s.db.owner_url()).await?;
        holder
            .script(&format!(
                "BEGIN; SET LOCAL deadlock_timeout = '60s';
                 SELECT 1 FROM sales_order WHERE tenant_id = {a} AND id = 1 FOR UPDATE"
            ))
            .await?;
        let (_, read) = s
            .get(ACME, common::shop::MIA, "sales:order_line", 1)
            .await?;
        let version = read["record"]["version"].clone();
        let change = || -> Result<Request<Body>> {
            Ok(Request::builder()
                .method(Method::PATCH)
                .uri("/api/v1/models/sales:order_line/records/1")
                .header(header::HOST, ACME)
                .header("x-test-user", common::shop::MIA)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"version": version, "values": {"quantity": "3"}}).to_string(),
                ))?)
        };
        let (changed, crossed) = tokio::join!(s.send(change()?), async {
            // One check a round trip, at most 100,000.
            let mut checks = 0;
            while !common::someone_waits_for_a_row(&s).await {
                checks += 1;
                if checks == 100_000 {
                    return Err("the change never waited for its order".into());
                }
                tokio::task::yield_now().await;
            }
            holder
                .script(&format!(
                    "UPDATE sales_order_line SET description = 'B' WHERE tenant_id = {a} AND id = 1"
                ))
                .await?;
            holder.script("ROLLBACK").await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        crossed?;
        let (status, headers, body) = changed?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "ZN-H454", "{body}");
        assert_eq!(
            headers
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        // A lost deadlock, not a lock wait past its bound (also `409 ZN-H454`): the server's own
        // counter says so, which no other test's server can move.
        let text = zn_server::metrics::Metrics::new(
            zn_server::metrics::sources(&s.state, None),
            None,
            zn_server::metrics::Limits {
                per_window: 1,
                window: std::time::Duration::from_secs(60),
                timeout: std::time::Duration::from_secs(1),
            },
        )
        .render();
        let lost = "zn_db_deadlocks_total{pool=\"requests\",lane=\"write\"} 1";
        assert!(text.contains(lost), "{lost}: {text}");
        // Nothing was written; nothing in the answer names the statement, a table or a pid.
        for hidden in ["sales_", "deadlock", "process", "SELECT", "UPDATE"] {
            assert!(!body.to_string().contains(hidden), "{hidden}: {body}");
        }
        let (_, line) = s
            .get(ACME, common::shop::MIA, "sales:order_line", 1)
            .await?;
        assert_eq!(line["record"]["description"], json!("A"), "{line}");
        assert_eq!(
            line["record"]["quantity"]
                .as_str()
                .map(|q| q.starts_with('1')),
            Some(true),
            "{line}"
        );
        // Repeated, it is saved.
        let (status, _, body) = s.send(change()?).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, order) = s.get(ACME, common::shop::MIA, "sales:order", 1).await?;
        assert_eq!(
            order["record"]["total"]
                .as_str()
                .map(|t| t.starts_with("15")),
            Some(true),
            "{order}"
        );
        Ok(())
    })?
}
