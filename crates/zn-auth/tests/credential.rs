//! The credential kept in step with principal records inside the record write's transaction
//! (docs/decisions.md 7.1): a login change renames it, a clash is `ZN-A517`, a delete removes it with
//! its sessions. Against Postgres 18, as `zn_app`.

mod common;

use common::{ADDRESS, PASSWORD, Result, T1, T2, auth, config, credential_value, database};
use zn_auth::AuthError;
use zn_auth::credential::{remove, rename};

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
