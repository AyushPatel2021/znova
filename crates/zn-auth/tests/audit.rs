//! A password change commits with its audit record (docs/decisions.md 7.7 "What writes it"):
//!
//! - a user setting their own password writes `password.set`, anyone else (another user, an
//!   operator's command) `password.reset`, about `<model>/<user>`, with whether the credential was
//!   created; the chain verifies, and no body holds the password, the login or the hash (rule 19);
//! - creating a credential and replacing one are each the credential read and one write round trip
//!   with the record (a replacement's guard fails the wave before the record when the update missed);
//!   an own set past the setup one stops at the read and writes no record (rule 17);
//! - a refused record leaves the password as it was: a tenant without its audit head (`ZN-A561`)
//!   gets no credential and keeps its old password, and a record refused before anything is sent
//!   (`ZN-A562`) changes nothing;
//! - ending a user's sessions commits its `session.revoke` record in the same wave (the read and one
//!   round trip), a user with no credential gets none, a refused record leaves the sessions live,
//!   and each committed record counts once in `zn_audit_writes_total{kind}` (#618).

mod common;

use common::audit_log::TENANTS;
use common::{ADDRESS, PASSWORD, T1, auth, config, credential_value, database};
use zn_auth::{AuthError, SetBy};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::audit::{self, Kind, Via};
use zn_sql::query::{Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Value};
use zn_testkit::{Budget, measure};

type Result<T = ()> = common::Result<T>;

/// Another passphrase that passes the single-factor rules.
const OTHER: &str = "copper meadow violin eleven";

fn by(actor: Option<i64>, via: Via) -> SetBy<'static> {
    SetBy {
        actor,
        via,
        model: "people:user",
        host: None,
    }
}

/// `tenant`'s audit records as the application role reads them, in `seq` order: `kind`, `actor`,
/// `via` and `subject`.
async fn records(db: &zn_sql::Db, tenant: TenantId) -> Result<Vec<Vec<Option<Value>>>> {
    let a = Ident::new("a")?;
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: a.clone(),
            column: Ident::new(c)?,
        })
    };
    Ok(db
        .select(&Select {
            tenant,
            from: TableRef {
                table: Ident::new(audit::LOG_TABLE)?,
                alias: a.clone(),
            },
            columns: ["kind", "actor", "via", "subject"]
                .iter()
                .map(|c| col(c))
                .collect::<Result<_>>()?,
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("seq")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(100),
            offset: None,
        })
        .await?)
}

fn record(kind: &str, actor: Option<i64>, via: &str, subject: &str) -> Vec<Option<Value>> {
    vec![
        Some(Value::Text(kind.to_owned())),
        actor.map(Value::Int),
        Some(Value::Text(via.to_owned())),
        Some(Value::Text(subject.to_owned())),
    ]
}

/// Fails unless no audit body of the database holds `text` (read by the owner, whom row-level
/// security does not filter).
async fn no_body_holds(owner: &Admin, text: &str) -> Result {
    let quoted = text.replace('\'', "''");
    owner
        .script(&format!(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM zn_audit WHERE position(convert_to('{quoted}', \
             'UTF8') IN body) > 0) THEN RAISE EXCEPTION 'an audit body holds it'; END IF; END $$"
        ))
        .await?;
    Ok(())
}

#[tokio::test]
async fn each_password_change_commits_with_its_record() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    let db = t.db();
    let login = "ada@example.org";

    // The operator's setup creates the credential, marked setup.
    let operator = by(None, Via::cli("ops on desk")?);
    let (set, created) = measure(Box::pin(
        a.set_setup_password(T1, 7, login, PASSWORD, &operator),
    ))
    .await;
    set?;
    Budget {
        statements: 6,
        round_trips: 2,
    }
    .check("creating a credential", created)?;
    // The user replaces it once: the update, its guard, the record and COMMIT in one round trip.
    let own = by(Some(7), Via::named("api")?);
    let (set, replaced) = measure(Box::pin(a.set_own_password(T1, 7, login, OTHER, &own))).await;
    assert_eq!(set, Ok(true));
    Budget {
        statements: 7,
        round_trips: 2,
    }
    .check("replacing a credential", replaced)?;
    let other = by(Some(2), Via::named("api")?);
    a.set_password(T1, 7, login, PASSWORD, false, &other)
        .await?;
    // An own set past the setup one stops at the credential read, before the hash: no record.
    let (set, refused) = measure(Box::pin(a.set_own_password(T1, 7, login, OTHER, &own))).await;
    assert_eq!(set, Ok(false));
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a refused own set", refused)?;

    assert_eq!(
        records(db, T1).await?,
        [
            record("password.reset", None, "cli:ops on desk", "people:user/7"),
            record("password.set", Some(7), "api", "people:user/7"),
            record("password.reset", Some(2), "api", "people:user/7"),
        ]
    );
    assert_eq!(
        records(db, TenantId(2)).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    let v = audit::verify(
        db,
        T1,
        audit::VerifyPage::DEFAULT,
        audit::VerifyStatement::DEFAULT,
        audit::KEEP.from_vars(|_| None)?,
        None,
    )
    .await?;
    assert_eq!((v.records, v.broken), (3, None));

    // The last password signs in; no body holds it, the other one, the login or the hash.
    a.login(T1, login, PASSWORD, ADDRESS).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let hash = match credential_value(db, T1, login, "password_hash").await? {
        Some(Value::Text(hash)) => hash,
        other => return Err(format!("password_hash: {other:?}").into()),
    };
    for text in [PASSWORD, OTHER, login, hash.as_str()] {
        no_body_holds(&owner, text).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_record_leaves_the_password_as_it_was() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    let db = t.db();
    let operator = by(None, Via::cli("ops")?);

    // A tenant without its audit head gets no credential.
    let headless = TenantId(TENANTS + 1);
    let refused = a
        .set_password(headless, 7, "ada@example.org", PASSWORD, false, &operator)
        .await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-A561"));
    assert_eq!(
        credential_value(db, headless, "ada@example.org", "user").await?,
        None
    );

    // A replaced credential keeps its old password when the record fails.
    a.set_password(T1, 7, "ada@example.org", PASSWORD, false, &operator)
        .await?;
    Admin::connect(t.owner_url())
        .await?
        .script("DELETE FROM zn_audit_head WHERE tenant_id = 1")
        .await?;
    let refused = a
        .set_password(T1, 7, "ada@example.org", OTHER, false, &operator)
        .await;
    // The refusal's text and Debug, what a log line carries, hold neither the password nor the
    // login (rule 19).
    let shown = refused
        .as_ref()
        .err()
        .map(|e| format!("{e} {e:?} {}", e.public_message()));
    assert!(
        shown
            .as_ref()
            .is_some_and(|s| !s.contains(OTHER) && !s.contains("ada@")),
        "{shown:?}"
    );
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-A561"));
    a.login(T1, "ada@example.org", PASSWORD, ADDRESS).await?;

    // A record refused before anything is sent: a model no record names.
    let bad = SetBy {
        model: "People",
        ..by(None, Via::cli("ops")?)
    };
    let refused = a
        .set_password(TenantId(2), 7, "bob@example.org", PASSWORD, false, &bad)
        .await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-A562"));
    assert_eq!(
        credential_value(db, TenantId(2), "bob@example.org", "user").await?,
        None
    );
    assert_eq!(
        records(db, TenantId(2)).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    Ok(())
}

// ── the setter matches the actor | hardening ──

/// Each kind of set names its actor: an administrator's set of their own password, an own set by
/// someone else and a setup by a user are refused with `ZN-A562` before anything is sent, so the
/// setup gate is never skipped and no record names the wrong kind.
#[tokio::test]
async fn a_set_whose_kind_does_not_match_its_actor_is_refused() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    let db = t.db();
    let login = "ada@example.org";
    let api = |actor| -> Result<SetBy<'static>> { Ok(by(actor, Via::named("api")?)) };

    let (admin_own, sent) = measure(Box::pin(a.set_password(
        T1,
        7,
        login,
        PASSWORD,
        false,
        &api(Some(7))?,
    )))
    .await;
    assert_eq!(admin_own.map_err(|e| e.code()), Err("ZN-A562"));
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("an administrator's set of their own", sent)?;
    assert_eq!(credential_value(db, T1, login, "user").await?, None);

    a.set_setup_password(T1, 7, login, PASSWORD, &by(None, Via::cli("ops")?))
        .await?;
    let other = a
        .set_own_password(T1, 7, login, OTHER, &api(Some(2))?)
        .await;
    assert_eq!(other.map_err(|e| e.code()), Err("ZN-A562"));
    let operator = a.set_own_password(T1, 7, login, OTHER, &api(None)?).await;
    assert_eq!(operator.map_err(|e| e.code()), Err("ZN-A562"));
    let by_user = a
        .set_setup_password(T1, 7, login, OTHER, &api(Some(2))?)
        .await;
    assert_eq!(by_user.map_err(|e| e.code()), Err("ZN-A562"));
    // The setup's password and its mark stay, and only the setup's record was written.
    a.login(T1, login, PASSWORD, ADDRESS).await?;
    assert_eq!(
        credential_value(db, T1, login, "setup").await?,
        Some(Value::Bool(true))
    );
    assert_eq!(records(db, T1).await?.len(), 1);
    Ok(())
}

// ── Sessions ended with their record | #618 ──

/// Ending a user's sessions commits its `session.revoke` record in the same wave: the credential
/// read and one round trip, the epoch update, its guard, the record and `COMMIT` (before, the read,
/// `BEGIN`, the update and `COMMIT` went in four round trips, five statements, with no record). A
/// user with no credential stops at the read with no record; a record the log refuses leaves every
/// session live; each committed record counts once in `zn_audit_writes_total{kind}`, a refused one
/// never.
#[tokio::test]
async fn ending_sessions_commits_with_its_record() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    let db = t.db();
    let login = "ada@example.org";
    let admin = by(Some(2), Via::named("api")?);
    a.set_password(T1, 7, login, PASSWORD, false, &by(None, Via::cli("ops")?))
        .await?;
    let first = a.login(T1, login, PASSWORD, ADDRESS).await?;

    let (revoked, sent) = measure(a.revoke_sessions(T1, 7, &admin)).await;
    assert_eq!(revoked, Ok(true));
    Budget {
        statements: 7,
        round_trips: 2,
    }
    .check("ending a user's sessions", sent)?;
    assert_eq!(
        a.authenticate(T1, &first.token).await.err(),
        Some(AuthError::NotSignedIn)
    );
    let (none, sent) = measure(a.revoke_sessions(T1, 8, &admin)).await;
    assert_eq!(none, Ok(false));
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a user with no credential", sent)?;
    assert_eq!(
        records(db, T1).await?,
        [
            record("password.reset", None, "cli:ops", "people:user/7"),
            record("session.revoke", Some(2), "api", "people:user/7"),
        ]
    );
    let counted = db.audit_writes();
    assert_eq!(
        counted.iter().filter(|(_, n)| *n > 0).collect::<Vec<_>>(),
        [(Kind::PasswordReset, 1), (Kind::SessionRevoke, 1)]
    );

    // A record refused before anything is sent: a model no record names.
    let bad = SetBy {
        model: "People",
        ..by(Some(2), Via::named("api")?)
    };
    let (refused, sent) = measure(a.revoke_sessions(T1, 7, &bad)).await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-A562"));
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("a refused body", sent)?;

    // The log refuses the record (no audit head): the epoch stays, so the session stays live.
    let live = a.login(T1, login, PASSWORD, ADDRESS).await?;
    Admin::connect(t.owner_url())
        .await?
        .script("DELETE FROM zn_audit_head WHERE tenant_id = 1")
        .await?;
    let refused = a.revoke_sessions(T1, 7, &admin).await;
    assert_eq!(refused.map_err(|e| e.code()), Err("ZN-A561"));
    a.authenticate(T1, &live.token).await?;
    assert_eq!(db.audit_writes(), counted);
    Ok(())
}
