//! The credential kept in step with principal records inside the record write's transaction
//! (docs/decisions.md 7.1): a login change renames it, a clash is `ZN-A517`, a delete removes it with
//! its sessions; the setup mark upgrades a credential of the previous release. Against Postgres 18, as
//! `zn_app`.

mod common;

use std::time::Duration;

use common::{
    ADDRESS, PASSWORD, Result, T1, T2, auth, config, credential_value, database, empty_database,
    expect,
};
use zn_auth::credential::{remove, rename};
use zn_auth::password::{HashParams, Hasher};
use zn_auth::{AuthError, SetBy, framework_migrations};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::audit::Via;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{Insert, Value};

/// The user's own password after the setup one.
const OWN: &str = "copper meadow violin thirty";

#[tokio::test]
async fn a_login_change_renames_the_credential() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "ada@example.org", PASSWORD, false, &common::by())
        .await?;
    let tx = t.db().begin(T1).await?;
    assert!(rename(&tx, 7, "  Ada.New@Example.org ").await?);
    assert!(!rename(&tx, 7, "ada.new@example.org").await?, "same login");
    assert!(!rename(&tx, 8, "b@example.org").await?, "no credential");
    tx.commit().await?;
    assert_eq!(
        a.login(T1, "ada@example.org", PASSWORD, ADDRESS)
            .await
            .map(|s| s.user),
        Err(AuthError::InvalidCredentials)
    );
    assert_eq!(
        a.login(T1, "ada.new@example.org", PASSWORD, ADDRESS)
            .await
            .map(|s| s.user),
        Ok(7)
    );
    Ok(())
}

#[tokio::test]
async fn a_clash_is_login_taken_and_a_rollback_keeps_both() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "ada@example.org", PASSWORD, false, &common::by())
        .await?;
    a.set_password(T1, 8, "bob@example.org", PASSWORD, false, &common::by())
        .await?;
    // Another tenant's login never clashes.
    a.set_password(T2, 9, "cy@example.org", PASSWORD, false, &common::by())
        .await?;
    let tx = t.db().begin(T1).await?;
    assert_eq!(
        rename(&tx, 7, "BOB@example.org").await,
        Err(AuthError::LoginTaken)
    );
    tx.rollback().await?;
    let tx = t.db().begin(T1).await?;
    assert!(rename(&tx, 7, "cy@example.org").await?);
    assert_eq!(
        rename(&tx, 8, "a\u{7}b").await.map_err(|e| e.code()),
        Err("ZN-A510")
    );
    tx.rollback().await?;
    assert!(
        credential_value(t.db(), T1, "ada@example.org", "user")
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn a_delete_removes_the_credential_and_its_sessions() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "ada@example.org", PASSWORD, false, &common::by())
        .await?;
    let signed = a.login(T1, "ada@example.org", PASSWORD, ADDRESS).await?;
    let tx = t.db().begin(T1).await?;
    assert!(remove(&tx, 7).await?);
    assert!(!remove(&tx, 7).await?, "already gone");
    tx.commit().await?;
    assert_eq!(
        a.authenticate(T1, &signed.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert_eq!(
        credential_value(t.db(), T1, "ada@example.org", "user").await?,
        None
    );
    Ok(())
}

/// `user_of_login` finds the user whose credential holds the login in the sign-in form, given in any
/// case, in its own tenant only; no credential is `None`, an invalid login `ZN-A510` (SDK-12).
#[tokio::test]
async fn the_user_of_a_login_is_found_through_its_credential_in_any_case() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "Ada@Example.org", PASSWORD, false, &common::by())
        .await?;
    for typed in ["ada@example.org", " ADA@example.ORG "] {
        assert_eq!(a.user_of_login(T1, typed).await?, Some(7), "{typed:?}");
    }
    assert_eq!(a.user_of_login(T2, "ada@example.org").await?, None);
    assert_eq!(a.user_of_login(T1, "bob@example.org").await?, None);
    assert_eq!(
        a.user_of_login(T1, "a\u{7}b").await.map_err(|e| e.code()),
        Err("ZN-A510")
    );
    Ok(())
}

/// The setup mark (`auth-0008-credential-setup`) over the previous release with data: a credential
/// written before it keeps its password and reads as no setup password, so the record route's own
/// set is refused; the ledger then holds every id and a second run finds nothing to apply.
#[tokio::test]
async fn the_setup_mark_upgrades_a_credential_of_the_previous_release() -> Result {
    let t = empty_database().await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    let list = framework_migrations(&role)?;
    let (newest, previous) = list.split_last().ok_or("no migrations")?;
    assert_eq!(newest.id, "auth-0008-credential-setup");
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in previous {
        m.apply(migration).await?;
    }

    // A credential as the previous release wrote it.
    let hash = Hasher::new(HashParams::FLOOR, 1, 1, Duration::from_secs(10))?
        .hash(T1, PASSWORD)
        .await?;
    let column = |name: &str| Ident::new(name);
    let tx = t.db().begin(T1).await?;
    tx.insert(&Insert {
        tenant: T1,
        table: column("zn_credential")?,
        alias: column("zn_credential")?,
        columns: vec![
            column("user")?,
            column("login")?,
            column("password_hash")?,
            column("auth_epoch")?,
        ],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Int(7)),
            Some(Value::Text("ada@example.org".into())),
            Some(Value::Text(hash)),
            Some(Value::Int(1)),
        ]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;

    let pending = |applied: Vec<String>| {
        list.iter()
            .filter(|x| !applied.iter().any(|a| a == x.id))
            .collect::<Vec<_>>()
    };
    let now = pending(m.applied().await?);
    assert_eq!(
        now.iter().map(|x| x.id).collect::<Vec<_>>(),
        [newest.id],
        "only the new step is pending"
    );
    for migration in now {
        m.apply(migration).await?;
    }
    assert!(
        pending(m.applied().await?).is_empty(),
        "a second run finds nothing to apply"
    );
    m.unlock().await?;

    assert_eq!(
        credential_value(t.db(), T1, "ada@example.org", "setup").await?,
        Some(Value::Bool(false))
    );
    let a = auth(&t, config())?;
    assert_eq!(
        a.login(T1, "ada@example.org", PASSWORD, ADDRESS)
            .await
            .map(|s| s.user),
        Ok(7),
        "the old password still signs in"
    );
    let own = SetBy {
        actor: Some(7),
        via: Via::named("api")?,
        ..common::by()
    };
    assert_eq!(
        a.set_own_password(T1, 7, "ada@example.org", OWN, &own)
            .await,
        Ok(false),
        "a password of the previous release is not a setup one"
    );
    assert_eq!(
        a.login(T1, "ada@example.org", PASSWORD, ADDRESS)
            .await
            .map(|s| s.user),
        Ok(7),
        "the refusal kept the password"
    );
    // With the audit log present: the refusal wrote no record; the operator's setup over the
    // upgraded credential and the own set it opens each write theirs.
    let owner = Admin::connect(t.owner_url()).await?;
    let kinds = "SELECT coalesce(string_agg(kind, ',' ORDER BY seq), '') FROM zn_audit";
    expect(&owner, "no record yet", kinds, "").await?;
    a.set_setup_password(T1, 7, "ada@example.org", PASSWORD, &common::by())
        .await?;
    assert_eq!(
        a.set_own_password(T1, 7, "ada@example.org", OWN, &own)
            .await,
        Ok(true)
    );
    a.login(T1, "ada@example.org", OWN, ADDRESS).await?;
    expect(&owner, "the records", kinds, "password.reset,password.set").await?;
    Ok(())
}
