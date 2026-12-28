//! The credential kept in step with principal records inside the record write's transaction
//! (docs/decisions.md 7.1): a login change renames it, a clash is `ZN-A517`, a delete removes it with
//! its sessions; the setup mark upgrades a credential of the previous release. Against Postgres 18, as
//! `zn_app`.

mod common;

use std::time::Duration;

use common::{
    ADDRESS, PASSWORD, Result, T1, T2, auth, config, credential_value, database, empty_database,
    expect, network_counts,
};
use zn_auth::credential::{remove_users, rename};
use zn_auth::password::{HashParams, Hasher};
use zn_auth::{AuthError, SetBy, framework_migrations};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::audit::Via;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::meter::measure;
use zn_sql::query::{Insert, Value};
use zn_sql::{DbConfig, DbError};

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

// ── Removing users | docs/decisions.md 7.1, #833 step 3 ──

/// A wrong password from [`ADDRESS`], for the failure rows a credential carries.
const WRONG: &str = "not the password at all";

/// `remove_users` deletes each user's credential with its sessions and failure rows in one
/// statement, answers the users whose credential went, sends nothing for no user, leaves another
/// tenant alone and refuses more users than the pool's lock cap before sending, never cut.
#[tokio::test]
async fn remove_users_one_and_many() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    for (tenant, user, login) in [
        (T1, 7, "ada@example.org"),
        (T1, 8, "bob@example.org"),
        (T1, 9, "cy@example.org"),
        (T2, 7, "dee@example.org"),
    ] {
        a.set_password(tenant, user, login, PASSWORD, false, &common::by())
            .await?;
    }
    let ada = a.login(T1, "ada@example.org", PASSWORD, ADDRESS).await?;
    let dee = a.login(T2, "dee@example.org", PASSWORD, ADDRESS).await?;
    assert_eq!(
        a.login(T1, "ada@example.org", WRONG, ADDRESS)
            .await
            .map(|s| s.user),
        Err(AuthError::InvalidCredentials)
    );
    assert_eq!(
        network_counts(t.db(), T1, 7).await?.len(),
        1,
        "a failure row"
    );
    // One user: the credential, its sessions and its failure rows go, in one statement.
    let tx = t.db().begin(T1).await?;
    let (gone, sent) = measure(remove_users(&tx, &[7])).await;
    assert_eq!(gone?, [7]);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    tx.commit().await?;
    assert_eq!(
        a.authenticate(T1, &ada.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert_eq!(
        credential_value(t.db(), T1, "ada@example.org", "user").await?,
        None
    );
    assert_eq!(network_counts(t.db(), T1, 7).await?, []);
    // Three users, one already without a credential, given twice and out of order: the two that had
    // one come back, in one statement.
    let tx = t.db().begin(T1).await?;
    let (gone, sent) = measure(remove_users(&tx, &[9, 7, 8, 9])).await;
    let mut gone = gone?;
    gone.sort_unstable();
    assert_eq!(gone, [8, 9]);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    // No user: nothing is sent.
    let (gone, sent) = measure(remove_users(&tx, &[])).await;
    assert_eq!(gone?, Vec::<i64>::new());
    assert_eq!((sent.statements, sent.round_trips), (0, 0), "{sent}");
    tx.commit().await?;
    for login in ["bob@example.org", "cy@example.org"] {
        assert_eq!(credential_value(t.db(), T1, login, "user").await?, None);
    }
    // The other tenant's user 7 keeps its credential and its session.
    assert_eq!(
        credential_value(t.db(), T2, "dee@example.org", "user").await?,
        Some(Value::Int(7))
    );
    assert_eq!(a.authenticate(T2, &dee.token).await.map(|p| p.user), Ok(7));
    Ok(())
}

/// More users than the pool's lock cap (`ZN_LOCK_CAP`) are refused before anything is sent
/// (`ZN-A512` carrying `ZN-S334`), never cut; the cap itself passes.
#[tokio::test]
async fn remove_users_past_the_lock_cap_is_refused_before_sending() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    for (user, login) in [(7, "ada@example.org"), (8, "bob@example.org")] {
        a.set_password(T1, user, login, PASSWORD, false, &common::by())
            .await?;
    }
    let mut capped = DbConfig::new(t.app_url());
    capped.lock_cap = 2;
    let db = zn_sql::Db::connect(&capped).await?;
    let tx = db.begin(T1).await?;
    let (refused, sent) = measure(remove_users(&tx, &[7, 8, 9])).await;
    assert_eq!(
        refused,
        Err(AuthError::Database(DbError::LockCapSetting {
            asked: 3,
            max: 2
        }))
    );
    assert_eq!(sent.statements, 0, "{sent}");
    tx.rollback().await?;
    let tx = db.begin(T1).await?;
    let mut gone = remove_users(&tx, &[7, 8]).await?;
    gone.sort_unstable();
    assert_eq!(gone, [7, 8]);
    tx.commit().await?;
    Ok(())
}
