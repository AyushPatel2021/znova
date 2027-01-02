//! `zn tenant create` and `zn tenant token` against the dev Postgres with the real `modules/base`
//! (its company needs a currency, given as the shipped record `{"$key": "base.eur"}`):
//!
//! - before `zn migrate` nothing is installed, so a tenant is refused;
//! - a run that fails after the tenant and its host exist (an unknown shipped key) is resumed by the
//!   next run on the same tenant;
//! - the printed token is an administrator session: it reads the administrator, sets their password
//!   once through the record API and ends there, after which the password signs in and a second
//!   own set is refused (`ZN-A617`) until `zn tenant token --reset-password` re-opens it;
//! - a host whose tenant has users is refused, and `zn tenant token` signs its administrator in
//!   again, ending their other sessions; it takes the user whose record has the login, and both
//!   commands pass the password write the login as the record stores it;
//! - a held tenant (its shipped data failed) is refused in-process and by `zn tenant token`, before
//!   and after `zn tenant release` (audited, `$USER` and the reason recorded), until `zn migrate`
//!   moves it; then a second release finds nothing held;
//! - each password change is in the tenant's audit log: `zn tenant create` and `zn tenant token`
//!   reset it as the operator, the administrator's own change through the record API sets it.

mod common;

use common::{Result, control, database, env, modules, server, zn};
use serde_json::json;
use std::net::Ipv4Addr;
use zn_cli::Env;
use zn_server::admission::Holds;
use zn_server::local::Local;
use zn_server::principal::Principals;
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::query::{Insert, TableRef, TenantId, Update, Value};

const HOST: &str = "example.test";
const ADMIN: &str = "admin@example.test";
/// `ADMIN` as an operator might type it: `zn tenant create` stores it as `ADMIN` (SDK-12).
const TYPED: &str = " Admin@Example.TEST ";
const EUR: &str = r#"{"currency": {"$key": "base.eur"}}"#;

/// The ids and the token printed after the tenant line (`create`) or first (`token`).
fn printed(out: &str) -> Result<(Option<i64>, i64, String)> {
    let lines: Vec<&str> = out.lines().collect();
    let tenant = lines
        .first()
        .and_then(|l| l.strip_prefix("tenant "))
        .and_then(|l| l.split(' ').next())
        .map(str::parse)
        .transpose()?;
    let user = lines
        .iter()
        .find_map(|l| l.split(", user ").nth(1))
        .and_then(|l| l.split(' ').next())
        .ok_or("no user line")?
        .parse()?;
    let token = lines
        .iter()
        .position(|l| l.starts_with("sign-in token, shown once"))
        .and_then(|i| lines.get(i + 1))
        .ok_or("no token")?;
    Ok((tenant, user, (*token).to_owned()))
}

fn create(values: &str) -> [&str; 11] {
    [
        "tenant",
        "create",
        "Example",
        "--host",
        HOST,
        "--admin",
        TYPED,
        "--admin-name",
        "Example Admin",
        "--company-values",
        values,
    ]
}

#[test]
fn create_resume_sign_in_and_reissue() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;

        // Nothing is installed yet.
        let (status, out, err) = zn(&create(EUR), &env).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(
            err.starts_with("ZN-C708: no modules are installed yet: run zn migrate first"),
            "{err}"
        );
        let (status, _, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""));
        let control = control(&env).await?;
        assert_eq!(
            control.tenant_ids().await?,
            [],
            "the refusal created nothing"
        );

        // A run that fails after the tenant and host exist...
        let (status, out, err) =
            zn(&create(r#"{"currency": {"$key": "base.nowhere"}}"#), &env).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(
            err.starts_with("ZN-C708: --company-values currency: no base:currency record is shipped as base.nowhere"),
            "{err}"
        );
        let tenants = control.tenant_ids().await?;
        assert_eq!(tenants.len(), 1);
        // ...is resumed on the same tenant.
        let (status, out, err) = zn(&create(EUR), &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let (tenant, user, token) = printed(&out)?;
        assert_eq!(tenant.map(TenantId), tenants.first().copied());
        assert_eq!(control.tenant_ids().await?, tenants);
        assert!(out.contains("with role base:admin"), "{out}");

        let tenant = TenantId(tenant.ok_or("no tenant line")?);
        let secret = signs_in_once(&env, tenant, user, &token).await?;

        // The tenant has the installed release: zn migrate skips it (decisions 5 "Tenants already
        // up to date").
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(
            out.contains("1 tenant(s) already up to date: skipped"),
            "{out}"
        );
        // --all-tenants moves it all the same, and the next run skips it again.
        let (status, out, err) = zn(&["migrate", "--all-tenants"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(out.contains(&format!("tenant {}: ", tenant.0)), "{out}");
        assert!(!out.contains("already up to date: skipped"), "{out}");
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert!(
            out.contains("1 tenant(s) already up to date: skipped"),
            "{out}"
        );

        // The tenant has a user now: create refuses and points at zn tenant token.
        let (status, out, err) = zn(&create(EUR), &env).await;
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(
            err.starts_with("ZN-C707: the host example.test already belongs to tenant"),
            "{err}"
        );
        assert!(
            err.contains("zn tenant token example.test --admin <login>"),
            "{err}"
        );

        reissues(&env, tenant, user, &secret).await?;
        finds_a_login_stored_before_the_sign_in_form(&env, tenant, user).await?;
        names_the_user_whose_record_has_the_login(&env, tenant, user).await?;
        refuses_a_held_tenant(&env, tenant).await?;
        releases_a_held_tenant(&env, tenant).await
    })?
}

/// The token reads the administrator and sets their password (204); then it is dead and the
/// password signs in.
async fn signs_in_once(env: &Env, tenant: TenantId, user: i64, token: &str) -> Result<String> {
    let (state, auth) = server(env).await?;
    let app = Local::with_auth(state, HOST, &auth);
    let principal = auth.authenticate(tenant, token).await?;
    assert_eq!(principal.user, user);
    assert_eq!(principal.roles, ["base:admin"]);
    assert_eq!(principal.companies, [principal.company]);

    let me = app
        .post(
            "/api/v1/models/base:user/search",
            &json!({"fields": ["login", "name", "company"]}),
            Some(token),
        )
        .await?;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json["records"][0]["login"], ADMIN, "{}", me.text);
    assert_eq!(
        me.json["records"][0]["name"], "Example Admin",
        "{}",
        me.text
    );
    let company = app
        .post(
            "/api/v1/models/base:company/search",
            &json!({"fields": ["name", "currency"]}),
            Some(token),
        )
        .await?;
    assert_eq!(company.status, 200, "{}", company.text);
    let records = company.json["records"].as_array().map_or(0, Vec::len);
    assert_eq!(
        records, 1,
        "one company, also after the resumed run: {}",
        company.text
    );
    assert_eq!(
        company.json["records"][0]["name"], "Example",
        "{}",
        company.text
    );
    assert!(
        company.json["records"][0]["currency"].is_i64(),
        "{}",
        company.text
    );

    let secret = zn_auth::token::Token::generate()?.value;
    let set = app
        .post(
            &format!("/api/v1/models/base:user/records/{user}/password"),
            &json!({ "password": secret }),
            Some(token),
        )
        .await?;
    assert_eq!(set.status, 204, "{}", set.text);
    assert!(
        auth.authenticate(tenant, token).await.is_err(),
        "the token outlived the password change"
    );
    let again = app
        .post(
            &format!("/api/v1/models/base:user/records/{user}/password"),
            &json!({ "password": secret }),
            Some(token),
        )
        .await?;
    assert_eq!(again.status, 401, "{}", again.text);
    let login = app
        .post(
            "/api/v1/auth/login",
            &json!({ "login": ADMIN, "password": secret }),
            None,
        )
        .await?;
    assert_eq!(login.status, 200, "{}", login.text);
    assert_eq!(login.json["user"], user);
    // The token's set was the setup password's one: a second own set, from a real session, is
    // refused (ZN-A617) and the password stays.
    let session = auth
        .login(tenant, ADMIN, &secret, Ipv4Addr::LOCALHOST.into())
        .await?;
    let own = app
        .post(
            &format!("/api/v1/models/base:user/records/{user}/password"),
            &json!({ "password": zn_auth::token::Token::generate()?.value }),
            Some(&session.token),
        )
        .await?;
    assert_eq!(
        (own.status, &own.json["code"]),
        (403, &json!("ZN-A617")),
        "{}",
        own.text
    );
    assert!(
        signs_in(env, &secret).await?,
        "the refusal kept the password"
    );
    Ok(secret)
}

/// Whether `secret` signs the administrator in.
async fn signs_in(env: &Env, secret: &str) -> Result<bool> {
    let (state, auth) = server(env).await?;
    let login = Local::with_auth(state, HOST, &auth)
        .post(
            "/api/v1/auth/login",
            &json!({ "login": ADMIN, "password": secret }),
            None,
        )
        .await?;
    Ok(login.status == 200)
}

/// `zn tenant token` replaces the password only with `--reset-password`, then signs the
/// administrator in again; wrong hosts and logins are refused.
async fn reissues(env: &Env, tenant: TenantId, user: i64, secret: &str) -> Result {
    let (status, out, err) = zn(&["tenant", "token", HOST, "--admin", ADMIN], env).await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with(&format!(
            "ZN-C708: zn tenant token replaces the password of {ADMIN} with a random one nobody \
             sees and ends every session of that user; pass --reset-password"
        )),
        "{err}"
    );
    assert!(
        signs_in(env, secret).await?,
        "the refusal kept the password"
    );

    let (status, out, err) = zn(
        &[
            "tenant",
            "token",
            HOST,
            "--admin",
            // Any case finds the stored login.
            "ADMIN@example.test",
            "--reset-password",
        ],
        env,
    )
    .await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert!(
        !signs_in(env, secret).await?,
        "the old password still signs in"
    );
    let (none, again, token) = printed(&out)?;
    assert_eq!((none, again), (None, user));
    let (state, auth) = server(env).await?;
    assert_eq!(auth.authenticate(tenant, &token).await?.user, user);
    // --reset-password set a setup password again: the new token sets its own once more.
    let reopened = zn_auth::token::Token::generate()?.value;
    let set = Local::with_auth(state.clone(), HOST, &auth)
        .post(
            &format!("/api/v1/models/base:user/records/{user}/password"),
            &json!({ "password": reopened }),
            Some(&token),
        )
        .await?;
    assert_eq!(set.status, 204, "{}", set.text);
    assert!(
        signs_in(env, &reopened).await?,
        "the re-opened set signs in"
    );
    account_records(state.db(), tenant, user).await?;
    let refused = Local::with_auth(state.clone(), "nowhere.test", &auth)
        .post("/api/v1/auth/login", &json!({}), None)
        .await?;
    assert_eq!(refused.status, 404, "{}", refused.text);
    let bad = Local::with_auth(state, "bad\nhost", &auth)
        .post("/api/v1/auth/login", &json!({}), None)
        .await
        .err()
        .map(|e| e.to_string());
    assert!(
        bad.as_deref()
            .is_some_and(|e| e.starts_with("ZN-H438: POST /api/v1/auth/login")),
        "{bad:?}"
    );

    refuses_wrong_targets(env).await
}

/// A host without a tenant, a login without a user, and a role that may not create are refused.
async fn refuses_wrong_targets(env: &Env) -> Result {
    let (status, _, err) = zn(
        &[
            "tenant",
            "token",
            "other.test",
            "--admin",
            ADMIN,
            "--reset-password",
        ],
        env,
    )
    .await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C707: no active tenant has the host other.test"),
        "{err}"
    );
    let (status, _, err) = zn(
        &[
            "tenant",
            "token",
            HOST,
            "--admin",
            "nobody@example.test",
            "--reset-password",
        ],
        env,
    )
    .await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C708: no base:user record of tenant"),
        "{err}"
    );
    let (status, _, err) = zn(
        &[
            "tenant",
            "token",
            HOST,
            "--admin",
            ADMIN,
            "--role",
            "base:user",
            "--reset-password",
        ],
        env,
    )
    .await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C708: the role base:user may not create"),
        "{err}"
    );
    Ok(())
}

/// A held tenant is refused on the in-process router and by `zn tenant token`, which reads the hold
/// from the database; the password stays.
async fn refuses_a_held_tenant(env: &Env, tenant: TenantId) -> Result {
    let (state, auth) = server(env).await?;
    let tx = state.db().begin(tenant).await?;
    tx.insert(&Insert {
        tenant,
        table: Ident::new("zn_tenant_hold")?,
        alias: Ident::new("zn_tenant_hold")?,
        columns: vec![Ident::new("code")?, Ident::new("message")?],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Text("ZN-M090".into())),
            Some(Value::Text("refused".into())),
        ]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    state.replace_holds(Holds::new(
        zn_install::held(state.db(), &[tenant]).await?,
        1,
    ));
    let login = Local::with_auth(state, HOST, &auth)
        .post("/api/v1/auth/login", &json!({}), None)
        .await?;
    assert_eq!(login.status, 503, "{}", login.text);
    assert_eq!(login.json["code"], "ZN-H426", "{}", login.text);

    let (status, out, err) = zn(
        &[
            "tenant",
            "token",
            HOST,
            "--admin",
            ADMIN,
            "--reset-password",
        ],
        env,
    )
    .await;
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with(&format!(
            "ZN-H426: tenant {} is held: the last install run could not move its data to the \
             target (ZN-M090: refused)",
            tenant.0
        )),
        "{err}"
    );
    Ok(())
}

/// `zn tenant release` on the tenant held above: it needs `--reason`; it writes the audit record
/// with `$USER` and the reason; the tenant is still refused in-process and by `zn tenant token`
/// until `zn migrate` moves it (here `--all-tenants`: the hold was written by hand, so the tenant
/// was still marked up to date); then the hold is gone and a second release finds nothing held.
async fn releases_a_held_tenant(env: &Env, tenant: TenantId) -> Result {
    let (status, out, err) = zn(&["tenant", "release", HOST], env).await;
    assert_eq!((status, out.as_str()), (2, ""));
    assert!(
        err.starts_with("ZN-C701: tenant release needs --reason"),
        "{err}"
    );

    let mut vars: std::collections::BTreeMap<String, String> =
        env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
    vars.insert("USER".to_owned(), "ops".to_owned());
    let ops = Env::new(env.cwd().to_path_buf(), vars);
    let release = [
        "tenant",
        "release",
        HOST,
        "--reason",
        "the next release fixes the currency",
    ];
    refuses_a_forged_operator(env, &release).await;
    let (status, out, err) = zn(&release, &ops).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert!(out.contains(" as database role "), "{out}");
    assert!(
        out.starts_with(&format!("tenant {} ({HOST}): hold released at ", tenant.0)),
        "{out}"
    );
    assert!(out.contains("it was held since "), "{out}");
    assert!(out.contains(": refused\n"), "{out}");
    assert!(
        out.contains("the tenant stays refused until the next install run moves it"),
        "{out}"
    );
    let (state, auth) = server(env).await?;
    let audit = audit(state.db(), tenant).await?;
    let [row] = audit.as_slice() else {
        panic!("one audit row: {audit:?}");
    };
    assert_eq!(row[0], Some(Value::Text("ZN-M090".into())));
    assert_eq!(
        row[1],
        Some(Value::Text("the next release fixes the currency".into()))
    );
    assert!(
        matches!(&row[2], Some(Value::Text(by)) if by.starts_with("ops on ")),
        "{row:?}"
    );

    // Still held: refused in-process (the holds read as the server's start reads them) and by
    // zn tenant token.
    let db = state.db().clone();
    state.replace_holds(Holds::new(zn_install::held(&db, &[tenant]).await?, 1));
    let login = Local::with_auth(state, HOST, &auth)
        .post("/api/v1/auth/login", &json!({}), None)
        .await?;
    assert_eq!(login.status, 503, "{}", login.text);
    assert_eq!(login.json["code"], "ZN-H426", "{}", login.text);
    let token = [
        "tenant",
        "token",
        HOST,
        "--admin",
        ADMIN,
        "--reset-password",
    ];
    let (status, _, err) = zn(&token, env).await;
    assert_eq!(status, 1);
    assert!(err.starts_with("ZN-H426: "), "{err}");

    // A second release names the first.
    let (status, _, err) = zn(&release, &ops).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with(&format!(
            "ZN-M132: the hold of tenant {} was already released by ops on ",
            tenant.0
        )),
        "{err}"
    );

    // The run moves it and deletes the hold; nothing is left to release.
    let (status, out, err) = zn(&["migrate", "--all-tenants"], env).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        zn_install::held(&db, &[tenant]).await?,
        Vec::<zn_install::Hold>::new()
    );
    let (status, _, err) = zn(&release, &ops).await;
    assert_eq!(status, 1);
    assert_eq!(
        err.trim_end(),
        format!(
            "ZN-M132: tenant {} is not held: there is no hold to release",
            tenant.0
        )
    );
    Ok(())
}

/// The code, reason and operator of every hold release audit row of `tenant`, as `zn_app`.
async fn audit(db: &zn_sql::Db, tenant: TenantId) -> Result<Vec<Vec<Option<Value>>>> {
    let col = |c: &str| -> Result<zn_sql::query::Col> {
        Ok(zn_sql::query::Col {
            alias: Ident::new("r")?,
            column: Ident::new(c)?,
        })
    };
    Ok(db
        .select(&zn_sql::query::Select {
            tenant,
            from: zn_sql::query::TableRef {
                table: Ident::new("zn_tenant_hold_release")?,
                alias: Ident::new("r")?,
            },
            columns: vec![col("code")?, col("reason")?, col("released_by")?],
            filter: zn_sql::query::Cond::True,
            order: vec![],
            limit: Some(10),
            offset: None,
        })
        .await?)
}

/// A control character in `$USER` could forge a line of the audit record: refused before anything
/// connects (`ZN-C711`).
async fn refuses_a_forged_operator(env: &Env, release: &[&str]) {
    let mut vars: std::collections::BTreeMap<String, String> =
        env.vars().map(|(k, v)| (k.clone(), v.clone())).collect();
    vars.insert("USER".to_owned(), "ops\nreleased by nobody".to_owned());
    let (status, _, err) = zn(release, &Env::new(env.cwd().to_path_buf(), vars)).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with(
            "ZN-C711: the operator ($USER) holds the control or invisible character U+000A"
        ),
        "{err}"
    );
}

/// `zn tenant token` finds an administrator whose record still holds a login stored before the
/// principal module kept the sign-in form (an older `zn tenant create` stored it as typed): through
/// the credential in any case while there is one, and by the stored login as typed when the user has
/// no credential (SDK-12). Each run sets a password, so the credential is back afterwards; the write
/// compares the login as the record stores it, so each run is red when the command passes the typed
/// or the sign-in form (`ZN-A515`; decisions 7.1 "Sign-in and the credential link").
async fn finds_a_login_stored_before_the_sign_in_form(
    env: &Env,
    tenant: TenantId,
    user: i64,
) -> Result {
    const STORED: &str = "Admin@Example.TEST";
    let (state, _) = server(env).await?;
    store_login(state.db(), tenant, user, STORED).await?;
    // The credential holds the sign-in form: any case finds the user.
    for typed in ["admin@example.test", "ADMIN@EXAMPLE.TEST"] {
        let (status, out, err) = zn(&reset(typed), env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{typed}: {out}");
        assert_eq!(printed(&out)?.1, user, "{typed}");
    }
    // Without a credential only the stored login finds it, as typed.
    let tx = state.db().begin(tenant).await?;
    assert_eq!(
        zn_auth::credential::remove_users(&tx, &[user]).await?,
        [user]
    );
    tx.commit().await?;
    let (status, _, err) = zn(&reset("admin@example.test"), env).await;
    assert_eq!(status, 1);
    assert!(
        err.starts_with("ZN-C708: no base:user record of tenant"),
        "{err}"
    );
    let (status, out, err) = zn(&reset(STORED), env).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert_eq!(printed(&out)?.1, user);
    // The run gave the user a credential again, in the sign-in form.
    let (status, out, err) = zn(&reset("admin@example.test"), env).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    Ok(())
}

/// The user and password records of `tenant`'s audit log, read as the application role: the
/// administrator's creation by the operator (`cli:<operator>`, no actor) and the operator's reset at
/// `zn tenant create`, the administrator's own set through the record API, the operator's
/// reset at `zn tenant token --reset-password` and the own set it opens again, each about the
/// administrator's record; the refused own set between them wrote none.
async fn account_records(db: &zn_sql::Db, tenant: TenantId, user: i64) -> Result {
    let alias = Ident::new("a")?;
    let col = |name: &str| -> Result<zn_sql::query::Col> {
        Ok(zn_sql::query::Col {
            alias: alias.clone(),
            column: Ident::new(name)?,
        })
    };
    let rows = db
        .select(&zn_sql::query::Select {
            tenant,
            from: TableRef {
                table: Ident::new(zn_sql::audit::LOG_TABLE)?,
                alias: alias.clone(),
            },
            columns: vec![col("kind")?, col("actor")?, col("via")?, col("subject")?],
            filter: zn_sql::query::Cond::In {
                col: col("kind")?,
                values: vec![
                    Value::Text("user.create".to_owned()),
                    Value::Text("password.set".to_owned()),
                    Value::Text("password.reset".to_owned()),
                ],
                negated: false,
            },
            order: vec![zn_sql::query::OrderBy {
                col: col("seq")?,
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(100),
            offset: None,
        })
        .await?;
    let seen: Vec<(String, Option<i64>, String, String)> = rows
        .into_iter()
        .map(|row| match row.as_slice() {
            [
                Some(Value::Text(kind)),
                actor,
                Some(Value::Text(via)),
                Some(Value::Text(subject)),
            ] => Ok((
                kind.clone(),
                match actor {
                    Some(Value::Int(id)) => Some(*id),
                    _ => None,
                },
                via.clone(),
                subject.clone(),
            )),
            other => Err(format!("an audit record: {other:?}")),
        })
        .collect::<std::result::Result<_, _>>()?;
    let kinds: Vec<(&str, Option<i64>)> =
        seen.iter().map(|seen| (seen.0.as_str(), seen.1)).collect();
    assert_eq!(
        kinds,
        [
            ("user.create", None),
            ("password.reset", None),
            ("password.set", Some(user)),
            ("password.reset", None),
            ("password.set", Some(user)),
        ],
        "{seen:?}"
    );
    for (_, _, via, subject) in &seen {
        assert!(via == "api" || via.starts_with("cli:"), "{via}");
        assert!(subject.ends_with(&format!(":user/{user}")), "{subject}");
    }
    assert_eq!((seen[2].2.as_str(), seen[4].2.as_str()), ("api", "api"));
    // The operator who made the administrator is the one who reset their password.
    assert!(seen[0].2.starts_with("cli:"), "{seen:?}");
    assert_eq!(seen[0].2, seen[1].2, "{seen:?}");
    Ok(())
}

// ── a create applies no framework migration | #986 ──

/// With one framework migration out of the ledger the create is refused (`ZN-C708`) and applies
/// nothing; on a database a newer `zn` migrated it is refused too (`ZN-M114`). Neither leaves a
/// tenant, and once the ledger is this `zn`'s again the same create passes.
#[test]
fn a_create_applies_no_framework_migration() -> Result {
    const LAST: &str = "install-0013-steps";
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let control = control(&env).await?;
        let owner = zn_sql::admin::Admin::connect(db.owner_url()).await?;
        let refused = async |code: &str, named: &str| -> Result {
            let (status, out, err) = zn(&create(EUR), &env).await;
            assert_eq!((status, out.as_str()), (1, ""), "{err}");
            assert!(err.starts_with(code), "{err}");
            assert!(err.contains(named), "{err}");
            assert_eq!(control.tenant_ids().await?, [], "no tenant row is left");
            Ok(())
        };

        owner
            .script(&format!("DELETE FROM zn_migration WHERE id = '{LAST}'"))
            .await?;
        refused("ZN-C708: ", LAST).await?;
        let still = format!(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM zn_migration WHERE id = '{LAST}') \
             THEN RAISE EXCEPTION 'applied'; END IF; END $$"
        );
        owner.script(&still).await?;

        owner
            .script(&format!(
                "INSERT INTO zn_migration (id) VALUES ('{LAST}'), ('later-0001-x')"
            ))
            .await?;
        refused("ZN-M114: ", "later-0001-x").await?;

        owner
            .script("DELETE FROM zn_migration WHERE id = 'later-0001-x'")
            .await?;
        let (status, out, err) = zn(&create(EUR), &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(control.tenant_ids().await?.len(), 1);
        Ok(())
    })?
}

/// While a release is expanding, toward other modules or the installed ones, a create is refused
/// (`ZN-C708`, which names the release) before any tenant row is written; once it is gone the same
/// create passes.
#[test]
fn a_create_waits_for_a_release_that_is_not_finished() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, out, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        let control = control(&env).await?;
        let owner = zn_sql::admin::Admin::connect(db.owner_url()).await?;
        for state in [
            "jsonb_set(state, '{target,0,module,version}', '\"9.9.9\"')",
            "state",
        ] {
            owner
                .script(&format!(
                    "INSERT INTO zn_schema_release \
                     (phase, plan_sha256, state, numbered_indexes, ids_always) \
                     SELECT 'expanding', repeat('0', 64), {state}, numbered_indexes, ids_always \
                     FROM zn_schema_release WHERE id = 1"
                ))
                .await?;
            let (status, out, err) = zn(&create(EUR), &env).await;
            assert_eq!((status, out.as_str()), (1, ""), "{err}");
            assert!(err.starts_with("ZN-C708: release "), "{err}");
            assert!(err.contains("is not finished"), "{err}");
            assert_eq!(control.tenant_ids().await?, [], "no tenant row is left");
            owner
                .script("DELETE FROM zn_schema_release WHERE id > 1")
                .await?;
        }
        let (status, out, err) = zn(&create(EUR), &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(control.tenant_ids().await?.len(), 1);
        Ok(())
    })?
}

// ── The record decides whom a login names | #1006 ──

/// The arguments that give the administrator `login` of [`HOST`] a new token.
fn reset(login: &str) -> [&str; 6] {
    [
        "tenant",
        "token",
        HOST,
        "--admin",
        login,
        "--reset-password",
    ]
}

/// Gives the record of `user` another login and leaves their credential as it is.
async fn store_login(db: &zn_sql::Db, tenant: TenantId, user: i64, login: &str) -> Result {
    let tx = db.begin(tenant).await?;
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: Ident::new("base_user")?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new("login")?],
        computed: Vec::new(),
        rows: vec![(user, vec![Some(Value::Text(login.to_owned()))])],
        filter: zn_sql::query::Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Adds a credential holding `login` for `user`, who need not have a record.
async fn add_credential(db: &zn_sql::Db, tenant: TenantId, user: i64, login: &str) -> Result {
    let tx = db.begin(tenant).await?;
    tx.insert(&Insert {
        tenant,
        table: Ident::new("zn_credential")?,
        alias: Ident::new("zn_credential")?,
        columns: ["user", "login", "password_hash", "auth_epoch"]
            .into_iter()
            .map(Ident::new)
            .collect::<std::result::Result<_, _>>()?,
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Int(user)),
            Some(Value::Text(login.to_owned())),
            Some(Value::Text("no hash".to_owned())),
            Some(Value::Int(1)),
        ]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The id of the record of `model` whose `field` is `value`, read with `session`.
async fn id_of(
    app: &Local,
    session: &str,
    model: &str,
    (field, value): (&str, &str),
) -> Result<i64> {
    let path = format!("/api/v1/models/{model}/search");
    let found = app
        .post(
            &path,
            &json!({ "filter": [field, "=", value], "fields": [field], "limit": 1 }),
            Some(session),
        )
        .await?;
    assert_eq!(found.status, 200, "{}", found.text);
    Ok(found.json["records"][0]["id"]
        .as_i64()
        .ok_or_else(|| format!("no {model}: {}", found.text))?)
}

/// `zn tenant token` acts on the user whose record has the login. A credential whose user's record
/// has another login, or which has no record, names nobody: without a user of that login the command
/// says so, and with one it is `ZN-A517` while the credential is there. Neither changes the
/// credential or the new user. Each user is reached by the login of their record.
async fn names_the_user_whose_record_has_the_login(
    env: &Env,
    tenant: TenantId,
    user: i64,
) -> Result {
    const MOVED: &str = "moved@example.test";
    const GONE: &str = "gone@example.test";
    let (state, auth) = server(env).await?;
    let db = state.db();
    let (status, out, err) = zn(&reset(ADMIN), env).await;
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    let session = printed(&out)?.2;

    let gone = user + 1_000;
    store_login(db, tenant, user, MOVED).await?;
    add_credential(db, tenant, gone, GONE).await?;
    for login in [ADMIN, GONE] {
        let (status, out, err) = zn(&reset(login), env).await;
        assert_eq!((status, out.as_str()), (1, ""), "{login}");
        assert!(
            err.starts_with("ZN-C708: no base:user record of tenant"),
            "{login}: {err}"
        );
    }

    // New administrators with these logins, never given a password.
    let app = Local::with_auth(state.clone(), HOST, &auth);
    let role = id_of(&app, &session, "base:role", ("key", "base:admin")).await?;
    let company = id_of(&app, &session, "base:company", ("name", "Example")).await?;
    let mut added = Vec::new();
    for login in [ADMIN, GONE] {
        let values = json!({ "name": "Second Admin", "login": login, "roles": [role],
            "company": company, "companies": [company] });
        let made = app
            .post(
                "/api/v1/models/base:user/records",
                &json!({ "values": values }),
                Some(&session),
            )
            .await?;
        assert_eq!(made.status, 201, "{}", made.text);
        added.push(made.json["record"]["id"].as_i64().ok_or("no user id")?);
        let (status, out, err) = zn(&reset(login), env).await;
        assert_eq!((status, out.as_str()), (1, ""), "{login}");
        assert!(err.starts_with("ZN-A517: "), "{login}: {err}");
    }
    // The first administrator's password was not replaced: their session goes on, read by a service
    // that remembers nothing. The new users got no credential.
    let (_, fresh) = server(env).await?;
    assert_eq!(fresh.authenticate(tenant, &session).await?.user, user);
    let tx = db.begin(tenant).await?;
    assert_eq!(
        zn_auth::credential::remove_users(&tx, &added).await?,
        Vec::<i64>::new()
    );
    // The credential without a record goes, and with it what kept its login taken.
    assert_eq!(
        zn_auth::credential::remove_users(&tx, &[gone]).await?,
        [gone]
    );
    tx.commit().await?;

    // The first administrator is found by the login of their record, and the reset gives the
    // credential that login, so the other one is free.
    for (login, named) in [(MOVED, user), (ADMIN, added[0]), (GONE, added[1])] {
        let (status, out, err) = zn(&reset(login), env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{login}: {out}");
        assert_eq!(printed(&out)?.1, named, "{login}");
    }
    Ok(())
}

/// Waits until a statement waits for the lock on `base_user` that another session holds, at most
/// 100,000 checks.
async fn waits_for_users(watch: &Admin) -> Result {
    for _ in 0..100_000 {
        let waits = watch
            .script(
                "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted \
                   AND relation = 'base_user'::regclass \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())) \
                 THEN RAISE EXCEPTION 'nothing waits'; END IF; END $zn$",
            )
            .await;
        if waits.is_ok() {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err("nothing ever waited for base_user".into())
}

/// A principal module may store a login in another form than it was given; `base` refuses one, so a
/// trigger that changes it at the commit stands in for such a module. `zn tenant create` still signs
/// the administrator in, and `zn tenant token` finds them by the sign-in form.
///
/// Every command refuses a trigger on a tenant table (`ZN-H434`), so this one is there for the
/// insert of the user alone: made in a transaction whose lock the insert waits for, committed then,
/// and dropped before the next command.
#[test]
fn create_signs_in_a_login_stored_in_another_form() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let env = env(&db, &modules())?;
        let (status, _, err) = zn(&["migrate"], &env).await;
        assert_eq!((status, err.as_str()), (0, ""));
        let owner = Admin::connect(db.owner_url()).await?;
        let watch = Admin::connect(db.owner_url()).await?;
        // Deferred: the record API checks the stored values before it commits.
        owner
            .script(
                "BEGIN; \
                 CREATE FUNCTION t_other_form() RETURNS trigger LANGUAGE plpgsql AS $zn$ BEGIN \
                 UPDATE base_user SET login = upper(login) \
                   WHERE tenant_id = NEW.tenant_id AND id = NEW.id; RETURN NULL; END $zn$; \
                 CREATE CONSTRAINT TRIGGER t_other_form AFTER INSERT ON base_user \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION t_other_form()",
            )
            .await?;
        let args = create(EUR);
        let mut creating = Box::pin(zn(&args, &env));
        tokio::select! {
            ended = &mut creating => return Err(format!("ended before the insert: {ended:?}").into()),
            waits = waits_for_users(&watch) => waits?,
        }
        owner.script("COMMIT").await?;
        let (status, out, err) = creating.await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        owner
            .script("DROP TRIGGER t_other_form ON base_user; DROP FUNCTION t_other_form()")
            .await?;
        let (tenant, user, token) = printed(&out)?;
        let tenant = TenantId(tenant.ok_or("no tenant line")?);
        let (state, auth) = server(&env).await?;
        assert_eq!(auth.authenticate(tenant, &token).await?.user, user);
        let stored = Principals::new(state)
            .ok_or("no module declares the principal")?
            .stored_login(tenant, user)
            .await?;
        assert_eq!(stored.as_deref(), Some("ADMIN@EXAMPLE.TEST"));

        let (status, out, err) = zn(&reset(ADMIN), &env).await;
        assert_eq!((status, err.as_str()), (0, ""), "{out}");
        assert_eq!(printed(&out)?.1, user);
        Ok(())
    })?
}
