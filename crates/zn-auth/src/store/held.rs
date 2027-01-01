//! What a credential write holds and checks around its statements (docs/decisions.md 7.1 "Sign-in
//! and the credential link"): the user's record, locked and compared with what the caller read
//! before the hash, and the closing checks. One wave, so the lock lasts one round trip.
//!
//! The lock order of every write that touches both is the record, then its credential, then a token
//! of the user (invitations and resets, once they exist), then the tenant's audit head, as a login
//! change and a delete of the record take them (decisions 2.2 "Removing users"), so two of them wait
//! for each other and never deadlock.

use zn_sql::audit;
use zn_sql::principal::UserShape;
use zn_sql::query::{Check, Cond, Guard, Lock, Probe, TableRef, TenantId, Value, Verdict};
use zn_sql::{Db, DbError, End, Fixed, Ident, Item, Opening, Wave};

use super::{credentials, eq, write_error};
use crate::error::AuthError;
use crate::schema::Names;

/// A user's record as the caller read it, before the breached list and the hash took their time.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AsRead<'a> {
    /// Where the record lives ([`crate::PrincipalSource::shape`]).
    pub shape: &'a UserShape,
    /// Its login as stored, before [`crate::normalize_login`].
    pub login: &'a str,
}

impl AsRead<'_> {
    /// The condition on the record (on alias [`Names::u`]): it still holds the login that was read.
    pub(crate) fn unchanged(&self, n: &Names) -> Cond {
        eq(&n.u, &self.shape.login, Value::Text(self.login.to_owned()))
    }

    /// [`hold_user`] of `user`'s record, unchanged since the read.
    pub(crate) fn hold(&self, n: &Names, tenant: TenantId, user: i64) -> [Item; 2] {
        hold_user(n, tenant, &self.shape.table, user, self.unchanged(n))
    }
}

/// The two statements that open a wave writing `user`'s credential: the lock of the user's record in
/// `table`, held until the wave's `COMMIT`, then the guard that the record exists and meets `ok` (on
/// alias [`Names::u`]). They are two statements because one that waits for the lock reads the record
/// as it was before the wait; the guard after it sees what the other transaction committed.
pub(crate) fn hold_user(
    n: &Names,
    tenant: TenantId,
    table: &Ident,
    user: i64,
    ok: Cond,
) -> [Item; 2] {
    let from = TableRef {
        table: table.clone(),
        alias: n.u.clone(),
    };
    [
        Item::Lock(Lock {
            tenant,
            from: from.clone(),
            rows: eq(&n.u, &n.id, Value::Int(user)),
            cap: 1,
        }),
        Item::Guard(Guard {
            tenant,
            checks: vec![Check {
                verdict: Verdict::Missing,
                op: 0,
                rows: Probe::Absent {
                    from,
                    ids: vec![user],
                    ok,
                },
            }],
        }),
    ]
}

/// The closing check that credential `id` is there and holds `value` in `column`.
pub(crate) fn credential_holds(n: &Names, id: i64, column: &Ident, value: Value) -> Check {
    Check {
        verdict: Verdict::Missing,
        op: 0,
        rows: Probe::Absent {
            from: credentials(n),
            ids: vec![id],
            ok: eq(&n.c, column, value),
        },
    }
}

/// One wave that writes a credential, in the order it is sent.
pub(crate) struct CredentialWrite {
    /// [`hold_user`]; `None` when the principal source does not say where users live.
    pub held: Option<[Item; 2]>,
    pub writes: Vec<Item>,
    /// What must hold after the writes, in one guard statement; no check sends none. A caller that
    /// must tell them apart gives each its own [`Check::op`] ([`Landed::Missed`]).
    pub checks: Vec<Check>,
    /// The append of the change's audit record (docs/decisions.md 7.7).
    pub record: Fixed,
}

/// How a [`CredentialWrite`] ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Landed {
    /// Committed, with its audit record.
    Yes,
    /// Rolled back: the user's record is gone or no longer as the caller read it.
    UserMoved,
    /// Rolled back: a closing check failed, the first one with this [`Check::op`].
    Missed { op: u32 },
}

/// Sends `write` and its `COMMIT` in one round trip. A failed guard rolls everything back, the audit
/// record included, and is told apart by its position in the wave.
pub(crate) async fn commit(
    db: &Db,
    tenant: TenantId,
    write: CredentialWrite,
) -> Result<Landed, AuthError> {
    let CredentialWrite {
        held,
        writes,
        checks,
        record,
    } = write;
    let mut wave = Wave::new();
    let user = held.map(|[lock, guard]| {
        wave.push(lock);
        wave.push(guard)
    });
    for item in writes {
        wave.push(item);
    }
    let closing = if checks.is_empty() {
        None
    } else {
        Some(wave.push(Item::Guard(Guard { tenant, checks })))
    };
    let at = wave.push(Item::Fixed(record));
    match db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
    {
        Ok(answers) => {
            audit::appended(answers.get(at)).map_err(AuthError::Audit)?;
            Ok(Landed::Yes)
        }
        Err(e) => match e.error {
            DbError::Verdict { .. } if e.at.is_some() && e.at == user => Ok(Landed::UserMoved),
            DbError::Verdict { op, .. } if e.at.is_some() && e.at == closing => {
                Ok(Landed::Missed { op })
            }
            _ => Err(write_error(e)),
        },
    }
}
