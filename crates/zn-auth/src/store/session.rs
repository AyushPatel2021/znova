//! Session rows: start, look up, touch and end.

use zn_sql::query::{
    CmpOp, Col, Cond, Delete, Exists, Insert, Select, TableRef, TenantId, Update, Value,
};
use zn_sql::{Answer, Db, End, Ident, Item, Opening, Row, Wave};

use super::{Credential, NetworkFailures, cmp, col, credentials, eq, finish, instant, int, ts};
use crate::error::AuthError;
use crate::schema::Names;
use crate::time::Micros;

/// A live session as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Session {
    pub id: i64,
    pub user: i64,
    pub created_at: Micros,
    pub last_seen: Micros,
    pub expires_at: Micros,
    /// Signed in with a password that is in the breached list (docs/decisions.md 7.9).
    pub breached: bool,
}

fn sessions(n: &Names) -> TableRef {
    TableRef {
        table: n.session.clone(),
        alias: n.s.clone(),
    }
}

/// The fields of a new session.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NewSession<'a> {
    pub token_sha256: &'a str,
    /// The client prefix of the sign-in, and its failure row if any (deleted on success).
    pub network: Option<&'a NetworkFailures>,
    pub prefix: &'a str,
    pub now: Micros,
    pub expires_at: Micros,
    /// A fresh hash to store because the old one used weaker parameters.
    pub rehash: Option<String>,
    /// The password is in the breached list: the session is marked.
    pub breached: bool,
}

/// Never prints `rehash`, a password hash (rules 11 and 19).
impl std::fmt::Debug for NewSession<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSession")
            .field("token_sha256", &self.token_sha256)
            .field("network", &self.network)
            .field("prefix", &self.prefix)
            .field("now", &self.now)
            .field("expires_at", &self.expires_at)
            .field("breached", &self.breached)
            .finish_non_exhaustive()
    }
}

/// After a successful sign-in, in one transaction: clears the backstop (and stores `rehash`) when
/// needed, deletes the network's failure row, and inserts the session.
///
/// The credential update only applies while its `auth_epoch` and `password_hash` are still the ones
/// verified, so a sign-in racing a password change can never write the old password's rehash over the
/// new hash: it answers `ZN-A501` instead. (Without an update, a session carrying the old epoch is
/// dead on arrival anyway.)
pub(crate) async fn start_session(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    cred: &Credential,
    new: NewSession<'_>,
) -> Result<(), AuthError> {
    let mut columns: Vec<(Ident, Option<Value>)> = Vec::new();
    if cred.failed_count != 0 || cred.failed_since.is_some() || cred.locked_until.is_some() {
        columns.push((n.failed_count.clone(), Some(Value::Int(0))));
        columns.push((n.failed_since.clone(), None));
        columns.push((n.locked_until.clone(), None));
    }
    if let Some(hash) = new.rehash {
        columns.push((n.password_hash.clone(), Some(Value::Text(hash))));
    }
    let tx = db.begin(tenant).await?;
    if !columns.is_empty() {
        columns.push((n.updated_at.clone(), Some(ts(new.now))));
        let (names, values): (Vec<Ident>, Vec<Option<Value>>) = columns.into_iter().unzip();
        let changed = tx
            .update(&Update {
                tenant,
                from: credentials(n),
                columns: names,
                computed: Vec::new(),
                rows: vec![(cred.id, values)],
                filter: Cond::And(vec![
                    eq(&n.c, &n.login, Value::Text(cred.login.clone())),
                    eq(&n.c, &n.auth_epoch, Value::Int(cred.auth_epoch)),
                    eq(
                        &n.c,
                        &n.password_hash,
                        Value::Text(cred.password_hash.clone()),
                    ),
                ]),
                old: Vec::new(),
                money: Vec::new(),
            })
            .await;
        match changed {
            Ok(1) => {}
            Ok(_) => {
                tx.rollback().await?;
                return Err(AuthError::InvalidCredentials);
            }
            Err(e) => return finish(tx, Err(e)).await,
        }
    }
    if let Some(network) = new.network {
        let deleted = tx
            .delete(&Delete {
                tenant,
                from: TableRef {
                    table: n.login_failure.clone(),
                    alias: n.f.clone(),
                },
                ids: vec![network.id],
                filter: Cond::And(vec![
                    eq(&n.f, &n.user, Value::Int(cred.user)),
                    eq(&n.f, &n.prefix, Value::Text(new.prefix.to_owned())),
                ]),
            })
            .await;
        if let Err(e) = deleted {
            return finish(tx, Err(e)).await;
        }
    }
    let inserted = tx
        .insert(&Insert {
            tenant,
            table: n.session.clone(),
            alias: n.session.clone(),
            columns: vec![
                n.token_sha256.clone(),
                n.user.clone(),
                n.created_at.clone(),
                n.last_seen.clone(),
                n.expires_at.clone(),
                n.auth_epoch.clone(),
                n.breached.clone(),
            ],
            computed: Vec::new(),
            rows: vec![vec![
                Some(Value::Text(new.token_sha256.to_owned())),
                Some(Value::Int(cred.user)),
                Some(ts(new.now)),
                Some(ts(new.now)),
                Some(ts(new.expires_at)),
                Some(Value::Int(cred.auth_epoch)),
                Some(Value::Bool(new.breached)),
            ]],
            returning: vec![],
            money: Vec::new(),
        })
        .await;
    finish(tx, inserted).await.map(drop)
}

/// The live session with this token hash: not expired, and its epoch still the credential's in the
/// same tenant.
pub(crate) async fn session_by_token(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    token_sha256: &str,
    now: Micros,
) -> Result<Option<Session>, AuthError> {
    let rows = db
        .select(&session_select(n, tenant, token_sha256, now))
        .await?;
    rows.first().map(session_row).transpose()
}

/// Records activity on a session and moves its expiry, in one round trip (`BEGIN`, the update and
/// `COMMIT` in one wave); `false` when the session is no longer live (ended, expired, or its epoch
/// no longer the credential's), so a touch never revives one.
pub(crate) async fn touch_session(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    session: &Session,
    token_sha256: &str,
    now: Micros,
    expires_at: Micros,
) -> Result<bool, AuthError> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Update(Update {
        tenant,
        from: sessions(n),
        columns: vec![n.last_seen.clone(), n.expires_at.clone()],
        computed: Vec::new(),
        rows: vec![(session.id, vec![Some(ts(now)), Some(ts(expires_at))])],
        filter: live(n, token_sha256, now),
        old: Vec::new(),
        money: Vec::new(),
    }));
    let answers = db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
        .map_err(|e| AuthError::Database(e.error))?;
    match answers.get(at) {
        Some(Answer::Count(changed)) => Ok(*changed == 1),
        _ => Err(AuthError::Corrupt("the answer of a session touch")),
    }
}

/// Deletes a session; `true` when it existed.
pub(crate) async fn end_session(
    db: &Db,
    n: &Names,
    tenant: TenantId,
    id: i64,
    token_sha256: &str,
) -> Result<bool, AuthError> {
    let tx = db.begin(tenant).await?;
    let deleted = tx
        .delete(&Delete {
            tenant,
            from: sessions(n),
            ids: vec![id],
            filter: eq(&n.s, &n.token_sha256, Value::Text(token_sha256.to_owned())),
        })
        .await;
    Ok(finish(tx, deleted).await? == 1)
}

// ── The session read joined with its principal (SV-2) ──

/// The conditions of a live session with this token hash: not expired at `now`, and its epoch
/// still the credential's in the same tenant.
fn live(n: &Names, token_sha256: &str, now: Micros) -> Cond {
    let (s, c) = (&n.s, &n.c);
    let current_epoch = Cond::Exists(Box::new(Exists {
        from: credentials(n),
        join: vec![
            (col(c, &n.user), col(s, &n.user)),
            (col(c, &n.auth_epoch), col(s, &n.auth_epoch)),
        ],
        filter: Cond::True,
    }));
    Cond::And(vec![
        eq(s, &n.token_sha256, Value::Text(token_sha256.to_owned())),
        cmp(s, &n.expires_at, CmpOp::Gt, ts(now)),
        current_epoch,
    ])
}

/// The select of the live session with this token hash ([`live`]): its id, user, creation, last
/// activity, expiry and breached mark, as [`session_row`] reads them.
pub(crate) fn session_select(
    n: &Names,
    tenant: TenantId,
    token_sha256: &str,
    now: Micros,
) -> Select {
    let s = &n.s;
    Select {
        tenant,
        from: sessions(n),
        columns: [
            &n.id,
            &n.user,
            &n.created_at,
            &n.last_seen,
            &n.expires_at,
            &n.breached,
        ]
        .into_iter()
        .map(|column| col(s, column))
        .collect(),
        filter: live(n, token_sha256, now),
        order: vec![],
        limit: Some(1),
        offset: None,
    }
}

/// The session column naming its user, for the joined read.
pub(crate) fn session_user(n: &Names) -> Col {
    col(&n.s, &n.user)
}

/// A session from the first columns of a row of [`session_select`].
pub(crate) fn session_row(row: &Row) -> Result<Session, AuthError> {
    let required = |i, what| instant(row, i, what)?.ok_or(AuthError::Corrupt(what));
    Ok(Session {
        id: int(row, 0, "zn_session.id")?,
        user: int(row, 1, "zn_session.user")?,
        created_at: required(2, "zn_session.created_at")?,
        last_seen: required(3, "zn_session.last_seen")?,
        expires_at: required(4, "zn_session.expires_at")?,
        breached: match row.get(5) {
            Some(Some(Value::Bool(b))) => *b,
            _ => return Err(AuthError::Corrupt("zn_session.breached")),
        },
    })
}
