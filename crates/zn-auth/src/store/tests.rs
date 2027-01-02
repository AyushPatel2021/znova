//! Row decoding, the lock arithmetic, and the races no public call can stage: these run the store
//! functions directly against Postgres as `zn_app`.

use super::failure::{next_backstop, next_network, record_backstop, record_network};
use super::*;
use zn_sql::meter::measure;
use zn_sql::principal::UserShape;

use crate::test_db::{T1, database};

const MIN: Micros = 60_000_000;

fn throttle() -> Throttle {
    Throttle {
        threshold: 3,
        window: 15 * MIN,
        backstop: 5,
        backstop_window: 60 * MIN,
        backoff_max: 15 * MIN,
    }
}

#[test]
fn row_decoding_refuses_unexpected_shapes() {
    let row: Row = vec![
        Some(Value::Int(1)),
        Some(Value::Text("x".to_owned())),
        None,
        Some(Value::Timestamp("1970-01-01T00:00:01Z".to_owned())),
        Some(Value::Timestamp("not a time".to_owned())),
    ];
    assert_eq!(int(&row, 0, "a"), Ok(1));
    assert_eq!(int(&row, 1, "a"), Err(AuthError::Corrupt("a")));
    assert_eq!(int(&row, 9, "a"), Err(AuthError::Corrupt("a")));
    assert_eq!(text(&row, 1, "b"), Ok("x".to_owned()));
    assert_eq!(text(&row, 2, "b"), Err(AuthError::Corrupt("b")));
    assert_eq!(instant(&row, 2, "c"), Ok(None));
    assert_eq!(instant(&row, 3, "c"), Ok(Some(1_000_000)));
    assert_eq!(instant(&row, 4, "c"), Err(AuthError::Corrupt("c")));
    assert_eq!(instant(&row, 0, "c"), Err(AuthError::Corrupt("c")));
    assert!(credential_row(&row).is_err());
}

#[test]
fn epochs_only_grow_and_never_repeat_a_time() {
    assert_eq!(next_epoch(5, 3), 6);
    assert_eq!(next_epoch(5, 1_000), 1_000);
    assert_eq!(next_epoch(i64::MAX, 0), i64::MAX);
}

#[test]
fn the_network_count_restarts_after_its_window_or_lock() {
    let t = throttle();
    let now = 100 * MIN;
    assert_eq!(next_network(None, now, t), (1, now, None));
    let f = |count, start, locked_until| NetworkFailures {
        id: 1,
        failed_count: count,
        window_start: start,
        locked_until,
    };
    assert_eq!(
        next_network(Some(&f(1, now - MIN, None)), now, t),
        (2, now - MIN, None)
    );
    // The third failure in the window locks for one window.
    assert_eq!(
        next_network(Some(&f(2, now - MIN, None)), now, t),
        (3, now - MIN, Some(now + 15 * MIN))
    );
    // Window over: start again at one.
    assert_eq!(
        next_network(Some(&f(2, now - 15 * MIN, None)), now, t),
        (1, now, None)
    );
    // Lock over: start again at one, however recent the window.
    assert_eq!(
        next_network(Some(&f(3, now - MIN, Some(now))), now, t),
        (1, now, None)
    );
}

fn cred(count: i64, since: Option<Micros>, locked_until: Option<Micros>) -> Credential {
    Credential {
        id: 1,
        user: 7,
        login: "ada@example.org".to_owned(),
        password_hash: "h".to_owned(),
        auth_epoch: 1,
        failed_count: count,
        failed_since: since,
        locked_until,
        setup: false,
    }
}

#[test]
fn the_backstop_backs_off_exponentially_and_never_for_ever() {
    let t = throttle();
    let now = 100 * MIN;
    assert_eq!(next_backstop(&cred(0, None, None), now, t), (1, now, None));
    assert_eq!(
        next_backstop(&cred(3, Some(now - MIN), None), now, t),
        (4, now - MIN, None)
    );
    let since = Some(now - MIN);
    assert_eq!(
        next_backstop(&cred(4, since, None), now, t).2,
        Some(now + 1_000_000)
    );
    assert_eq!(
        next_backstop(&cred(5, since, None), now, t).2,
        Some(now + 2_000_000)
    );
    assert_eq!(
        next_backstop(&cred(7, since, None), now, t).2,
        Some(now + 8_000_000)
    );
    // Capped, also for absurd counts.
    assert_eq!(
        next_backstop(&cred(500, since, None), now, t).2,
        Some(now + 15 * MIN)
    );
    // The window passed: count from one again.
    assert_eq!(
        next_backstop(&cred(500, Some(now - 60 * MIN), None), now, t),
        (1, now, None)
    );
}

fn names() -> Names {
    Names::new().expect("constant names")
}

#[tokio::test]
async fn a_rehash_never_overwrites_a_newer_password() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    set_password(
        db,
        &n,
        T1,
        new_password(7, "ada@example.org", "old-hash", 1),
    )
    .await?;
    let verified = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    // The password changes between verification and the session's start.
    set_password(
        db,
        &n,
        T1,
        new_password(7, "ada@example.org", "new-hash", 2),
    )
    .await?;
    let new = NewSession {
        token_sha256: &"a".repeat(64),
        network: None,
        prefix: "192.0.2.1/32",
        now: 3,
        expires_at: 4 * MIN,
        rehash: Some("rehash-of-old".to_owned()),
        breached: false,
    };
    let r = start_session(db, &n, T1, &verified, new).await;
    assert_eq!(r, Err(AuthError::InvalidCredentials));
    let stored = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    assert_eq!(stored.password_hash, "new-hash");
    assert_eq!(
        session_by_token(db, &n, T1, &"a".repeat(64), 3).await?,
        None,
        "rolled back"
    );
    Ok(())
}

#[tokio::test]
async fn writes_against_a_vanished_credential() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    set_password(db, &n, T1, new_password(7, "ada@example.org", "hash", 1)).await?;
    let stale = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    t.delete_credentials().await?;
    // Deleted between the read and the write.
    let r = update_password(
        db,
        &n,
        T1,
        &stale,
        new_password(stale.user, "ada@example.org", "x", 2),
    )
    .await;
    assert_eq!(r, Err(AuthError::Contention));
    // A failure counted against a deleted credential is simply dropped.
    let failure = Failure {
        tenant: T1,
        prefix: "192.0.2.1/32",
        now: 2,
        throttle: throttle(),
    };
    assert_eq!(record_backstop(db, &n, &stale, failure, 3).await, Ok(()));
    // The per-network row references the credential: its insert is refused and nothing is counted.
    assert_eq!(record_network(db, &n, stale.user, failure, 3).await, Ok(()));
    Ok(())
}

#[tokio::test]
async fn compare_and_swap_gives_up_after_its_tries() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    set_password(db, &n, T1, new_password(7, "ada@example.org", "hash", 1)).await?;
    let mut stale = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    stale.failed_count = 41; // what another writer replaced
    let failure = Failure {
        tenant: T1,
        prefix: "192.0.2.1/32",
        now: 2,
        throttle: throttle(),
    };
    assert_eq!(
        record_backstop(db, &n, &stale, failure, 1).await,
        Err(AuthError::Contention)
    );
    // With a second try it re-reads and counts.
    assert_eq!(record_backstop(db, &n, &stale, failure, 2).await, Ok(()));
    let after = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    assert_eq!(after.failed_count, 1);
    assert_eq!(
        record_network(db, &n, 7, failure, 0).await,
        Err(AuthError::Contention)
    );
    Ok(())
}

#[test]
fn debug_output_never_holds_a_password_hash() {
    let canary = "canary-hash-text";
    let credential = Credential {
        id: 1,
        user: 2,
        login: "ada".to_owned(),
        password_hash: canary.to_owned(),
        auth_epoch: 3,
        failed_count: 0,
        failed_since: None,
        locked_until: None,
        setup: false,
    };
    let session = NewSession {
        token_sha256: "digest",
        network: None,
        prefix: "10.0.0",
        now: 1,
        expires_at: 2,
        rehash: Some(canary.to_owned()),
        breached: false,
    };
    for text in [
        format!("{credential:?}"),
        format!("{credential:#?}"),
        format!("{session:?}"),
        format!("{session:#?}"),
    ] {
        assert!(!text.contains(canary), "{text}");
    }
    assert!(format!("{credential:?}").contains("ada"));
    assert!(format!("{session:?}").contains("digest"));
}

// ── A password change with its audit record | AUDIT-1 part 2 ──

/// A new password of `user` with an operator's records, `password.reset` either way.
fn new_password<'a>(user: i64, login: &'a str, hash: &str, now: Micros) -> NewPassword<'a> {
    let record = |created| {
        let body = audit::Body::password(
            None,
            audit::Via::cli("tests").expect("an operator name"),
            "people:user",
            user,
            created,
        )
        .expect("a password record");
        audit::append(T1, &body, audit::BodyLimit::DEFAULT).expect("an append")
    };
    NewPassword {
        user,
        login,
        hash: hash.to_owned(),
        now,
        setter: Setter::Admin,
        record: None,
        created: record(true),
        replaced: record(false),
    }
}

/// The `seq` of every audit record of `T1`, read as `zn_app`.
async fn audit_seqs(db: &Db) -> crate::test_db::Result<Vec<Row>> {
    let a = Ident::new("a")?;
    Ok(db
        .select(&Select {
            tenant: T1,
            from: TableRef {
                table: Ident::new(audit::LOG_TABLE)?,
                alias: a.clone(),
            },
            columns: vec![Col {
                alias: a,
                column: Ident::new("seq")?,
            }],
            filter: Cond::True,
            order: vec![],
            limit: Some(100),
            offset: None,
        })
        .await?)
}

/// A credential gone between the read and the update leaves no audit record, and a login in use
/// neither: only the first creation is recorded.
#[tokio::test]
async fn a_password_change_that_fails_writes_no_record() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    set_password(db, &n, T1, new_password(7, "ada@example.org", "hash", 1)).await?;
    assert_eq!(audit_seqs(db).await?.len(), 1);
    let taken = set_password(db, &n, T1, new_password(8, "ada@example.org", "hash", 2)).await;
    assert_eq!(taken, Err(AuthError::LoginTaken));
    let stale = credential_by_login(db, &n, T1, "ada@example.org")
        .await?
        .ok_or("no credential")?;
    t.delete_credentials().await?;
    let gone = update_password(
        db,
        &n,
        T1,
        &stale,
        new_password(7, "ada@example.org", "x", 3),
    )
    .await;
    assert_eq!(gone, Err(AuthError::Contention));
    assert_eq!(audit_seqs(db).await?.len(), 1);
    Ok(())
}

// ── who sets a password | hardening ──

/// A new password of user 7 (`ada@example.org`) set by `setter`, with an operator's records.
fn by_setter(hash: &str, now: Micros, setter: Setter) -> NewPassword<'static> {
    NewPassword {
        setter,
        ..new_password(7, "ada@example.org", hash, now)
    }
}

#[tokio::test]
async fn an_own_set_lands_only_on_the_setup_password() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    let hash = |db| async move {
        Ok::<_, AuthError>(
            credential_by_login(db, &names(), T1, "ada@example.org")
                .await?
                .map(|c| c.password_hash),
        )
    };
    // An administrator's set: not the setup one, so the user's own set changes nothing.
    assert!(set_password(db, &n, T1, by_setter("admin", 1, Setter::Admin)).await?);
    assert!(!set_password(db, &n, T1, by_setter("own", 2, Setter::Own)).await?);
    assert_eq!(hash(db).await?.as_deref(), Some("admin"));
    // The operator's setup marks it: one own set lands and clears the mark.
    assert!(set_password(db, &n, T1, by_setter("setup", 3, Setter::Setup)).await?);
    assert!(set_password(db, &n, T1, by_setter("own", 4, Setter::Own)).await?);
    assert_eq!(hash(db).await?.as_deref(), Some("own"));
    assert!(!set_password(db, &n, T1, by_setter("again", 5, Setter::Own)).await?);
    assert_eq!(hash(db).await?.as_deref(), Some("own"));
    // A setup then an administrator's set clears the mark too.
    assert!(set_password(db, &n, T1, by_setter("setup", 6, Setter::Setup)).await?);
    assert!(set_password(db, &n, T1, by_setter("admin2", 7, Setter::Admin)).await?);
    assert!(!set_password(db, &n, T1, by_setter("own", 8, Setter::Own)).await?);
    assert_eq!(hash(db).await?.as_deref(), Some("admin2"));
    // A credential the setup creates is marked; an own set creates none.
    t.delete_credentials().await?;
    assert!(set_password(db, &n, T1, by_setter("setup", 9, Setter::Setup)).await?);
    assert!(set_password(db, &n, T1, by_setter("own", 10, Setter::Own)).await?);
    t.delete_credentials().await?;
    assert!(!set_password(db, &n, T1, by_setter("own", 11, Setter::Own)).await?);
    assert_eq!(hash(db).await?, None, "an own set created a credential");
    // The mark gone between the read and the write: the update's filter refuses.
    assert!(set_password(db, &n, T1, by_setter("setup", 12, Setter::Setup)).await?);
    let stale = credential_by_user(db, &n, T1, 7).await?;
    assert!(stale.as_ref().is_some_and(|c| c.setup));
    assert!(set_password(db, &n, T1, by_setter("admin3", 13, Setter::Admin)).await?);
    assert!(!write_password(db, &n, T1, stale, by_setter("own", 14, Setter::Own)).await?);
    assert_eq!(hash(db).await?.as_deref(), Some("admin3"));
    // Each set that landed wrote one audit record, each refused own set none.
    assert_eq!(audit_seqs(db).await?.len(), 9);
    Ok(())
}

#[test]
fn only_a_setup_credential_takes_an_own_set() {
    let mut c = cred(0, None, None);
    assert!(!own_may_set(None), "no credential");
    assert!(!own_may_set(Some(&c)), "not marked");
    c.setup = true;
    assert!(own_may_set(Some(&c)));
}

/// A credential of the user created between the read and the insert: the race answers `ZN-A515`, not
/// a login in use, and leaves no record of the lost insert.
#[tokio::test]
async fn an_insert_that_loses_the_race_for_the_user_is_contention() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    let stale = credential_by_user(db, &n, T1, 7).await?;
    assert!(stale.is_none());
    set_password(db, &n, T1, new_password(7, "ada@example.org", "first", 1)).await?;
    let lost = write_password(
        db,
        &n,
        T1,
        stale,
        new_password(7, "ada.new@example.org", "x", 2),
    )
    .await;
    assert_eq!(lost, Err(AuthError::Contention));
    // A login in use by another user is still `ZN-A517`.
    let taken = set_password(db, &n, T1, new_password(8, "ada@example.org", "y", 3)).await;
    assert_eq!(taken, Err(AuthError::LoginTaken));
    assert_eq!(audit_seqs(db).await?.len(), 1);
    Ok(())
}

// ── The user's record held by the write | #1006 ──

/// Where the users of these tests live: a table of a principal module's shape. Only its name and
/// its login column matter to a password write.
fn people() -> UserShape {
    let id = |name: &str| Ident::new(name).expect("a constant name");
    UserShape {
        table: id("people_user"),
        active: id("active"),
        login: id("login"),
        company: id("company"),
        tz: None,
        companies: id("people_user__companies"),
        roles: id("people_user__roles"),
        role_table: id("people_role"),
        role_key: id("key"),
        source: id("source"),
        target: id("target"),
    }
}

/// `people_user` with user 7 of `T1`, whose login is stored as typed (`Ada@Example.org`), and a user
/// 7 of another tenant under the login `T1`'s gets later.
const PEOPLE: &str = "CREATE TABLE people_user (tenant_id int8 NOT NULL, id int8 NOT NULL, \
       login text NOT NULL, PRIMARY KEY (tenant_id, id)); \
     GRANT SELECT, UPDATE ON people_user TO zn_app; \
     INSERT INTO people_user VALUES (1, 7, 'Ada@Example.org'), (2, 7, 'ada.old@example.org')";

/// Each half of a password write lands only while the user's record is as the caller read it: with
/// another login, or gone, it is `ZN-A515` for every setter, the credential and the audit log as they
/// were; unchanged, it lands in one round trip with two statements more than without a shape.
#[tokio::test]
async fn a_credential_is_written_only_while_the_users_record_is_as_read() -> crate::test_db::Result
{
    let t = database().await?;
    t.as_owner(PEOPLE).await?;
    let (db, n, shape) = (t.db(), names(), people());
    let new = |hash: &'static str, now, setter, login| NewPassword {
        record: Some(AsRead {
            shape: &shape,
            login,
        }),
        ..by_setter(hash, now, setter)
    };
    let stored = async || credential_by_user(db, &n, T1, 7).await;

    // The insert half: a login that is not the stored one (its sign-in form neither), then the one.
    for read in ["ada.old@example.org", "ada@example.org"] {
        let moved = write_password(db, &n, T1, None, new("x", 1, Setter::Admin, read)).await;
        assert_eq!(moved, Err(AuthError::Contention), "{read}");
    }
    assert_eq!(stored().await?, None);
    assert_eq!(audit_seqs(db).await?.len(), 0);
    let first = new("first", 2, Setter::Setup, "Ada@Example.org");
    let (landed, sent) = measure(write_password(db, &n, T1, None, first)).await;
    assert_eq!(landed, Ok(true));
    // `tests/audit.rs` counts 6 and 7 in 2 without a shape, the credential read included.
    assert_eq!((sent.statements, sent.round_trips), (7, 1), "{sent}");

    // The update half, the record's login changed since the read.
    let cred = stored().await?.ok_or("no credential")?;
    assert_eq!(cred.login, "ada@example.org");
    t.as_owner("UPDATE people_user SET login = 'ada.new@example.org' WHERE tenant_id = 1")
        .await?;
    for setter in [Setter::Admin, Setter::Own, Setter::Setup] {
        let late = new("late", 3, setter, "Ada@Example.org");
        let moved = write_password(db, &n, T1, Some(cred.clone()), late).await;
        assert_eq!(moved, Err(AuthError::Contention), "{setter:?}");
    }
    assert_eq!(stored().await?.as_ref(), Some(&cred), "nothing changed");
    assert_eq!(audit_seqs(db).await?.len(), 1);

    // As read again: the closing guard still tells an own set from the others.
    let own = |hash: &'static str, now| new(hash, now, Setter::Own, "ada.new@example.org");
    let (landed, sent) = measure(write_password(
        db,
        &n,
        T1,
        Some(cred.clone()),
        own("own", 4),
    ))
    .await;
    assert_eq!(landed, Ok(true));
    assert_eq!((sent.statements, sent.round_trips), (8, 1), "{sent}");
    let again = write_password(db, &n, T1, Some(cred), own("again", 5)).await;
    assert_eq!(again, Ok(false), "the setup mark went");

    // Gone: neither half writes, whatever another tenant's user 7 is called.
    let cred = stored().await?.ok_or("no credential")?;
    t.as_owner("DELETE FROM people_user WHERE tenant_id = 1")
        .await?;
    for read in ["ada.new@example.org", "ada.old@example.org"] {
        let late = new("late", 6, Setter::Admin, read);
        let gone = write_password(db, &n, T1, Some(cred.clone()), late).await;
        assert_eq!(gone, Err(AuthError::Contention), "{read}");
    }
    t.delete_credentials().await?;
    let late = new("late", 7, Setter::Admin, "ada.new@example.org");
    let gone = write_password(db, &n, T1, None, late).await;
    assert_eq!(gone, Err(AuthError::Contention));
    assert_eq!(stored().await?, None, "a credential for nobody");
    assert_eq!(audit_seqs(db).await?.len(), 2);
    Ok(())
}

/// A wave with more than one closing check says which one failed by the op its caller gave it: the
/// first that fails, whatever holds before it, with nothing written and no record.
#[tokio::test]
async fn a_failed_closing_check_is_told_by_its_op() -> crate::test_db::Result {
    let t = database().await?;
    let (db, n) = (t.db(), names());
    set_password(db, &n, T1, new_password(7, "ada@example.org", "first", 1)).await?;
    let cred = credential_by_user(db, &n, T1, 7)
        .await?
        .ok_or("no credential")?;
    let holds = |op, hash: &str| Check {
        op,
        ..credential_holds(&n, cred.id, &n.password_hash, Value::Text(hash.to_owned()))
    };
    for (checks, landed) in [
        (
            vec![holds(3, "first"), holds(5, "other")],
            Landed::Missed { op: 5 },
        ),
        (
            vec![holds(3, "other"), holds(5, "other")],
            Landed::Missed { op: 3 },
        ),
        (vec![holds(3, "first"), holds(5, "first")], Landed::Yes),
    ] {
        let before = audit_seqs(db).await?.len();
        let write = CredentialWrite {
            held: None,
            writes: Vec::new(),
            checks,
            record: new_password(7, "ada@example.org", "first", 2).replaced,
        };
        assert_eq!(commit(db, T1, write).await, Ok(landed));
        let recorded = usize::from(landed == Landed::Yes);
        assert_eq!(audit_seqs(db).await?.len(), before + recorded, "{landed:?}");
    }
    Ok(())
}
