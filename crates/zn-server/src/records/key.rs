//! `Idempotency-Key` on the four write routes (docs/decisions.md
//! 3 "Request keys"): a request repeated with the same key acts once.
//!
//! - The key (1 to `ZN_IDEMPOTENCY_KEY_MAX` bytes of `[A-Za-z0-9._:~+/=-]`) is the caller's: unique
//!   per tenant and user, so another user's or tenant's key never replays their answer. Malformed,
//!   repeated, or sent on another route: `400 ZN-H470`, never cut.
//! - The fingerprint is `SHA-256(salt || SHA-256(method, route, path params, raw body))` with 16
//!   random bytes of salt per row: the same key on another route, path or body is `422 ZN-H471`.
//! - The claim is the first statement of the write's transaction, sent with its `BEGIN` (no round
//!   trip of its own); the finish, storing the answer, is sent with its `COMMIT`. A failed write
//!   rolls its claim back, so only committed outcomes replay. A key held by a request still running
//!   is waited for up to `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` (the opening's `lock_timeout`, which the
//!   claim sets back to the writers' own once it holds its row), then `409 ZN-H472` with
//!   `Retry-After: 1`: a burst of repeats answers `409` quickly instead of holding writers.
//! - What is stored is a pointer, never field values: a create's or an update's model and id
//!   (a create's children are read again on a replay, so the stored answer stays small whatever
//!   the size of the write), nothing for a delete, an action's answer (ids and messages, at most
//!   `ZN_IDEMPOTENCY_ANSWER_BYTES`, else `422 ZN-H473` and nothing is written). A replay reads the
//!   record again as the caller, so an unreadable one answers exactly like a fresh request, and
//!   carries `Idempotent-Replayed: true`.
//! - A keyed request refused before its claim (body, access, links) looks its key up once (failure
//!   path only): a committed request with the same fingerprint replays even if access changed.
//! - A keyed write ends with `Tx::finish` rather than `Tx::commit`, so a caller cancelled with its
//!   `COMMIT` in flight cuts the pipeline instead of letting it run to its answer; the outcome is
//!   unknown (`503 ZN-H455`) and the retry with the same key resolves it exactly: it replays when
//!   the first attempt committed and runs fresh when it did not.
//! - Logs carry the tenant, the route and the first 8 hex digits of the key's SHA-256, never the
//!   key. [`KeyMeter`] counts keyed writes, replays, mismatches, in-flight refusals and the time
//!   spent opening keyed transactions, per route; the tenant is on the request line (rule 20).

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value as Json;
use zn_sql::query::TenantId;
use zn_sql::query::Verdict;
use zn_sql::request_key::{
    self, CLAIM_BYTES, FINGERPRINT_BYTES, KEY_BYTES_MAX, KeyRef, NewClaim, SALT_BYTES, Stored,
};
use zn_sql::sequence::{self, Drawn, Numbering};
use zn_sql::{Answer, DbError, End, Item, Opening, Outcome, Tx, Wave, WaveError};

use super::apply::auth_error;
use super::user_audit::UserAudits;
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// The request header.
pub const HEADER: &str = "idempotency-key";
/// The header a replayed answer carries.
pub const REPLAYED: &str = "idempotent-replayed";
/// `ZN_IDEMPOTENCY_TTL_S` default: a day.
pub const TTL: Duration = Duration::from_hours(24);
/// `ZN_IDEMPOTENCY_KEY_MAX` default.
pub const KEY_MAX: usize = 128;
/// `ZN_IDEMPOTENCY_ANSWER_BYTES` default: 64 KiB.
pub const ANSWER_BYTES: usize = 65_536;
/// `ZN_IDEMPOTENCY_SWEEP_BATCH` default.
pub const SWEEP_BATCH: u32 = 1000;
/// The shortest `ZN_IDEMPOTENCY_KEY_MAX` (a UUID fits).
pub const KEY_MAX_MIN: usize = 16;
/// The longest, the table's own bound.
pub const KEY_MAX_MAX: usize = KEY_BYTES_MAX as usize;
/// `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` default: how long a claim waits for a key in flight.
pub const CLAIM_WAIT: Duration = Duration::from_millis(500);
/// The shortest claim wait.
pub const CLAIM_WAIT_MIN: Duration = Duration::from_millis(10);
/// The longest claim wait.
pub const CLAIM_WAIT_MAX: Duration = Duration::from_secs(5);

/// The operator's request key settings (`zn_server::config::Config::idempotency`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Idempotency {
    /// How long a key is kept and replays.
    pub ttl: Duration,
    /// Most bytes of a key.
    pub key_max: usize,
    /// Most bytes of a stored answer.
    pub answer_bytes: usize,
    /// Expired keys the sweep deletes per statement.
    pub sweep_batch: u32,
    /// How long a claim waits for the same key held by a request still running (`409 ZN-H472`
    /// after it).
    pub claim_wait: Duration,
}

impl Default for Idempotency {
    fn default() -> Self {
        Self {
            ttl: TTL,
            key_max: KEY_MAX,
            answer_bytes: ANSWER_BYTES,
            sweep_batch: SWEEP_BATCH,
            claim_wait: CLAIM_WAIT,
        }
    }
}

/// The write routes that take a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Route {
    Create,
    Update,
    Delete,
    Action,
}

impl Route {
    /// `METHOD /path` as the router declares it (under `/api/v1`).
    fn template(self) -> &'static str {
        match self {
            Self::Create => "POST /models/{model}/records",
            Self::Update => "PATCH /models/{model}/records/{id}",
            Self::Delete => "DELETE /models/{model}/records/{id}",
            Self::Action => "POST /models/{model}/actions/{name}",
        }
    }

    /// Every route that takes a key, in the meter's order.
    const ALL: [Self; 4] = [Self::Create, Self::Update, Self::Delete, Self::Action];

    /// Its slot in the meter.
    fn slot(self) -> usize {
        match self {
            Self::Create => 0,
            Self::Update => 1,
            Self::Delete => 2,
            Self::Action => 3,
        }
    }

    /// Its name in logs and metrics.
    fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Action => "action",
        }
    }

    /// The route a matched request is, when it takes a key.
    fn of(method: &Method, path: &str) -> Option<Self> {
        let path = path.strip_prefix("/api/v1").unwrap_or(path);
        [Self::Create, Self::Update, Self::Delete, Self::Action]
            .into_iter()
            .find(|r| r.template() == format!("{method} {path}"))
    }
}

fn bad_key(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, code::BAD_KEY, message).fix(
        "send at most one Idempotency-Key, 1 or more of A-Z a-z 0-9 . _ : ~ + / = -, on a write",
    )
}

/// The key `headers` carry: `None` without one.
///
/// # Errors
/// `400 ZN-H470` the header twice, empty, longer than `max` bytes or holding another byte.
pub fn parse(headers: &HeaderMap, max: usize) -> Result<Option<String>, ApiError> {
    let mut values = headers.get_all(HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(bad_key("Idempotency-Key is given more than once"));
    }
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Err(bad_key("Idempotency-Key is empty"));
    }
    if bytes.len() > max {
        return Err(bad_key(format!(
            "Idempotency-Key is {} bytes, more than {max}",
            bytes.len()
        )));
    }
    let allowed = |b: &u8| b.is_ascii_alphanumeric() || b".-_:~+/=".contains(b);
    if let Some(at) = bytes.iter().position(|b| !allowed(b)) {
        return Err(bad_key(format!(
            "Idempotency-Key holds a byte outside the allowed set at position {at}"
        )));
    }
    // Every allowed byte is ASCII.
    Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
}

/// A keyed request: its key, whose it is and the digest of what it asks.
pub(crate) struct Keyed {
    key: String,
    principal: i64,
    tenant: TenantId,
    route: Route,
    /// `SHA-256(method, route, path params, raw body)`, before the row's salt.
    digest: [u8; 32],
}

impl std::fmt::Debug for Keyed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyed")
            .field("key", &self.hint())
            .field("tenant", &self.tenant)
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

impl Keyed {
    /// The key of a request on `route` with `params` (the path's values, in order) and `body`.
    ///
    /// # Errors
    /// `400 ZN-H470` a malformed key, or a caller with no user (a role run has no request).
    pub fn read(
        state: &AppState,
        caller: &Caller,
        headers: &HeaderMap,
        route: Route,
        params: &[&str],
        body: &[u8],
    ) -> Result<Option<Self>, ApiError> {
        let Some(key) = parse(headers, state.idempotency().key_max)? else {
            return Ok(None);
        };
        let Some(principal) = caller.user else {
            return Err(bad_key("Idempotency-Key needs a signed-in user"));
        };
        let mut parts: Vec<&[u8]> = vec![route.template().as_bytes()];
        parts.extend(params.iter().map(|p| p.as_bytes()));
        parts.push(body);
        Ok(Some(Self {
            key,
            principal,
            tenant: caller.tenant(),
            route,
            digest: zn_auth::token::sha256_parts(&parts),
        }))
    }

    fn key_ref(&self) -> KeyRef<'_> {
        KeyRef {
            tenant: self.tenant,
            principal: self.principal,
            key: &self.key,
        }
    }

    fn fingerprint(&self, salt: &[u8; SALT_BYTES]) -> [u8; FINGERPRINT_BYTES] {
        zn_auth::token::sha256_parts(&[salt, &self.digest])
    }

    /// Whether `stored` was claimed for this very request (key, route, path and body).
    fn matches(&self, stored: &Stored) -> bool {
        self.fingerprint(&stored.salt) == stored.fingerprint
    }

    /// The first 8 hex digits of the key's SHA-256, for logs.
    pub fn hint(&self) -> String {
        zn_auth::token::sha256_hex(&self.key)
            .chars()
            .take(8)
            .collect()
    }
}

/// A claim this request holds inside its transaction.
pub(crate) struct Claim<'k> {
    keyed: &'k Keyed,
    token: [u8; CLAIM_BYTES],
}

/// A write's transaction, or the committed answer a repeat replays.
pub(crate) enum Opened<'k> {
    /// The write runs; with a key, its claim is held.
    Fresh(Tx, Option<Claim<'k>>),
    /// The same request committed before: the transaction (which changed nothing) is still to be
    /// rolled back ([`replay`]).
    Replay(Tx, Stored),
}

/// Opens the write's transaction: `BEGIN`, and with a key its claim in the same round trip.
///
/// # Errors
/// `409 ZN-H472` the key held by a request still running, `422 ZN-H471` the key used for another
/// request, the database answers of [`ApiError::db`].
pub(crate) async fn begin<'k>(
    state: &AppState,
    caller: &Caller,
    keyed: Option<&'k Keyed>,
) -> Result<Opened<'k>, ApiError> {
    let Some(keyed) = keyed else {
        return Ok(Opened::Fresh(
            state.db().begin(caller.tenant()).await?,
            None,
        ));
    };
    let random = || zn_auth::token::random_bytes().map_err(|e| auth_error(&e));
    let salt: [u8; SALT_BYTES] = random()?;
    let token: [u8; CLAIM_BYTES] = random()?;
    let new = NewClaim {
        salt,
        fingerprint: keyed.fingerprint(&salt),
        claim: token,
        ttl: state.idempotency().ttl,
    };
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::claim(&keyed.key_ref(), &new)));
    // The claim's wait is the opening's `lock_timeout`; the claim sets the writers' own back.
    let opening = Opening {
        lock: Some(state.idempotency().claim_wait),
        ..Opening::default()
    };
    let meter = state.key_meter();
    let started = Instant::now();
    let opened = state.db().open(caller.tenant(), opening, wave).await;
    meter.add(keyed, |s| s.claim_time += started.elapsed());
    let (tx, answers) = match opened {
        Ok(opened) => opened,
        Err(e) if e.at == Some(at) && e.error.sqlstate() == Some("55P03") => {
            meter.add(keyed, |s| s.in_flight += 1);
            tracing::info!(
                tenant = keyed.tenant.0,
                route = keyed.route.name(),
                key = keyed.hint(),
                "a keyed request waited for its key in flight"
            );
            return Err(in_flight());
        }
        Err(e) => return Err(ApiError::db(&e.error)),
    };
    let stored = match request_key::claimed(answers.get(at)) {
        Ok(stored) => stored,
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(ApiError::db(&e));
        }
    };
    if stored.ours {
        meter.add(keyed, |s| s.claimed += 1);
        return Ok(Opened::Fresh(tx, Some(Claim { keyed, token })));
    }
    if !keyed.matches(&stored) {
        let _ = tx.rollback().await;
        meter.add(keyed, |s| s.mismatched += 1);
        tracing::info!(
            tenant = keyed.tenant.0,
            route = keyed.route.name(),
            key = keyed.hint(),
            "a key was sent again for another request"
        );
        return Err(mismatch());
    }
    if stored.status == 0 {
        let _ = tx.rollback().await;
        return Err(ApiError::internal("a committed request key has no answer"));
    }
    meter.add(keyed, |s| s.replayed += 1);
    tracing::info!(
        tenant = keyed.tenant.0,
        route = keyed.route.name(),
        key = keyed.hint(),
        "a keyed request is replayed"
    );
    Ok(Opened::Replay(tx, stored))
}

/// Rolls back the replay's transaction while `read` runs: both in one round trip.
pub(crate) async fn replay<F: Future>(tx: Tx, read: F) -> F::Output {
    // The rollback changes nothing kept (the claim's no-op update goes with it); a failure closes
    // the connection, which rolls back too.
    let (_, out) = tokio::join!(tx.rollback(), read);
    out
}

/// Commits: plainly without a key; with one, the finish storing `status` and `answer` goes with
/// the `COMMIT`. The closing statements go in the order [`closing`] gives: the draw of what the
/// write numbers (docs/decisions.md 7.17), after every lock the write took; the bump that ends
/// every session of the users the write turned off (7.7 "Ending sessions": one statement for all
/// of them, the credential rows' locks); then the audit appends, the `sequence.explicit` record of
/// numbers the caller gave (7.17 part 5) and the records of what the write did to user records
/// (`audits`, 7.7 "As built (AUDIT-1, the user writers)"), so the audit head's lock is the last
/// lock the transaction takes. One statement more each, no round trip. They go in waves of at most
/// `MAX_WAVE_ITEMS` ([`waves`]): no round trip more up to that many, one per full wave past it.
///
/// # Errors
/// `422 ZN-H473` an action's answer is larger than a key keeps (rolled back, nothing written; the
/// other routes store a pointer of fixed size); the draw's refusals (`409 ZN-H812`, `409 ZN-S351`,
/// `409 ZN-H416`);
/// a refused audit record (`500`, its `ZN-A56x` in the log; nothing written); the commit errors of
/// [`ApiError::db`] (`503 ZN-H455` when the outcome is unknown).
///
/// The draw's answer once committed (`None` with nothing to draw), its numbers counted in the
/// sequence metrics (#557); a refused draw is counted by its reason.
pub(crate) async fn commit(
    state: &AppState,
    tx: Tx,
    claim: Option<&Claim<'_>>,
    (status, answer): (StatusCode, &Json),
    numbering: &Numbering,
    audits: &UserAudits,
) -> Result<Option<Drawn>, ApiError> {
    let draw = if numbering.is_empty() {
        None
    } else {
        let item = sequence::draw_item(&numbering.draw(tx.tenant()))
            .map_err(|e| ApiError::internal(&format!("the draw: {e}")))?;
        Some(item)
    };
    let parts = audits.revoke(tx.tenant()).and_then(|bump| {
        let explicit = explicit(state, &tx, numbering, audits)?;
        let appends = audits
            .appends(tx.tenant(), state.audit_body())
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        Ok((bump, explicit, appends))
    });
    let (bump, explicit, appends) = match parts {
        Ok(parts) => parts,
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(e);
        }
    };
    let Closing {
        mut items,
        drawn,
        audited,
        users,
    } = closing(draw, bump, explicit, appends);
    let audited_at = |at: Option<usize>| audit_item(at, audited, &users);
    let Some(claim) = claim else {
        if items.is_empty() {
            return tx.commit().await.map(|()| None).map_err(ApiError::from);
        }
        return match committed(tx, items, drawn).await {
            Ok(answer) => Ok(counted(state, answer)),
            Err(e) if audited_at(e.at) => Err(audit_failed(&e.error)),
            Err(e) if drawn.is_some() && e.at == drawn => Err(refused_draw(state, &e.error)),
            Err(e) => Err(ApiError::db(&e.error)),
        };
    };
    if claim.keyed.route == Route::Action
        && let Err(e) = fits(answer, state.idempotency().answer_bytes)
    {
        let _ = tx.rollback().await;
        return Err(e);
    }
    let at = items.len();
    items.push(request_key::finish(
        &claim.keyed.key_ref(),
        &claim.token,
        status.as_u16(),
        answer,
    ));
    match committed(tx, items, drawn).await {
        Ok(answer) => Ok(counted(state, answer)),
        Err(e) if drawn.is_some() && e.at == drawn => Err(refused_draw(state, &e.error)),
        Err(e) if audited_at(e.at) => Err(audit_failed(&e.error)),
        Err(e) => Err(finish_failed(&e, at, claim.keyed)),
    }
}

/// A failed finish: the guard firing (`ZNV01`, `ZN-S330`) is a bug (the claim this transaction
/// holds is gone); every other failure, the finish's own included (a timeout, a lost connection),
/// is answered as the database's.
fn finish_failed(e: &WaveError, at: usize, keyed: &Keyed) -> ApiError {
    let guard = matches!(
        e.error,
        DbError::Verdict {
            verdict: Verdict::Missing,
            ..
        }
    );
    if guard && e.at == Some(at) && e.outcome != Outcome::Unknown {
        return ApiError::internal(&format!(
            "the finish of request key {} failed: {}",
            keyed.hint(),
            e.error
        ));
    }
    ApiError::db(&e.error)
}

/// A keyed request refused before its claim: the stored answer when the same request committed
/// before (one point read, failure path only), else `e`.
pub(crate) async fn refused(
    state: &AppState,
    keyed: Option<&Keyed>,
    e: ApiError,
) -> Result<Stored, ApiError> {
    let Some(keyed) = keyed else {
        return Err(e);
    };
    match state.db().request_key(&keyed.key_ref()).await {
        Ok(Some(stored)) if keyed.matches(&stored) => {
            state.key_meter().add(keyed, |s| s.replayed += 1);
            tracing::info!(
                tenant = keyed.tenant.0,
                route = keyed.route.name(),
                key = keyed.hint(),
                "a refused keyed request is replayed"
            );
            Ok(stored)
        }
        Ok(_) => Err(e),
        Err(lookup) => {
            tracing::warn!(
                tenant = keyed.tenant.0,
                route = keyed.route.name(),
                key = keyed.hint(),
                code = lookup.code(),
                "a request key lookup failed"
            );
            Err(e)
        }
    }
}

/// `response` marked as a replay.
pub(crate) fn replayed(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(REPLAYED, HeaderValue::from_static("true"));
    response
}

/// The raw body for a request key's fingerprint (empty when it could not be read: that request is
/// refused anyway).
pub(crate) fn raw(
    bytes: &Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>,
) -> &[u8] {
    bytes.as_ref().map_or(&[], |b| b.as_ref())
}

/// The record id a stored create or update answer points at.
pub(crate) fn stored_id(stored: &Stored) -> Result<i64, ApiError> {
    stored.answer["id"]
        .as_i64()
        .ok_or_else(|| ApiError::internal("a stored answer has no record id"))
}

fn in_flight() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::CONFLICT,
        code::KEY_IN_FLIGHT,
        "a request with this Idempotency-Key is still running",
    )
    .fix("wait and send it again with the same key");
    e.retry_after = Some(Duration::from_secs(1));
    e
}

fn mismatch() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        code::KEY_REUSED,
        "this Idempotency-Key was used for another request",
    )
    .fix("send a new key for a new request; a repeat must be the same route, path and body")
}

/// `422 ZN-H473` when `answer` takes more than `max` bytes as JSON text: never cut.
fn fits(answer: &Json, max: usize) -> Result<(), ApiError> {
    let size = answer.to_string().len();
    if size > max {
        Err(too_large(size, max))
    } else {
        Ok(())
    }
}

fn too_large(size: usize, max: usize) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        code::KEY_ANSWER_TOO_LARGE,
        format!("the answer is {size} bytes, more than an Idempotency-Key keeps ({max}); nothing was saved"),
    )
    .fix("send the request without Idempotency-Key, or ask the operator to raise ZN_IDEMPOTENCY_ANSWER_BYTES")
}

/// Middleware on every route: `400 ZN-H470` for a key on a route that takes none (reads are
/// idempotent already; a password's body is a secret that is never fingerprinted). The audit
/// routes answer it themselves past their gate, so a caller without the right gets their `404`.
pub async fn other_routes(req: Request, next: Next) -> Response {
    if req.headers().contains_key(HEADER) {
        let path = req
            .extensions()
            .get::<MatchedPath>()
            .map_or("", MatchedPath::as_str);
        if Route::of(req.method(), path).is_none() && !super::audit::PATHS.contains(&path) {
            return no_key_here().into_response();
        }
    }
    next.run(req).await
}

// ── Metrics (rule 20) ──

/// What keyed writes on one route did since the process started, every tenant together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyStat {
    /// Claims taken: keyed writes that ran.
    pub claimed: u64,
    /// Repeats answered from a stored answer (after the claim, or after a refusal before it).
    pub replayed: u64,
    /// Keys sent again for another request (`422 ZN-H471`).
    pub mismatched: u64,
    /// Claims that gave up on a key in flight (`409 ZN-H472`).
    pub in_flight: u64,
    /// Time spent opening keyed transactions (`BEGIN` and the claim, its wait included), summed:
    /// over `claimed + replayed + mismatched + in_flight` it is the mean claim time.
    pub claim_time: Duration,
}

/// The counters behind [`KeyStat`], one per route: four, whatever the tenants (a tenant id is never
/// a metric label, CLAUDE.md rule 20; what one tenant's keys did is on its log lines). Each count is
/// one short lock, never held across an await. Rendered by `metrics.rs` (`zn_idempotency_*`).
#[derive(Debug, Default)]
pub struct KeyMeter {
    stats: Mutex<[KeyStat; 4]>,
}

impl KeyMeter {
    fn add(&self, keyed: &Keyed, f: impl FnOnce(&mut KeyStat)) {
        let mut stats = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut stats[keyed.route.slot()]);
    }

    /// Every route's counts, in [`Route::ALL`] order: create, update, delete, action.
    #[must_use]
    pub fn snapshot(&self) -> [(&'static str, KeyStat); 4] {
        let stats = *self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        Route::ALL.map(|route| (route.name(), stats[route.slot()]))
    }
}

// ── The `sequence.explicit` record in the commit wave | docs/decisions.md 7.17 part 5 ──

/// The append of the write's `sequence.explicit` record, when it kept numbers its caller gave: by
/// the operator, with no actor, when a tool wrote for one, as the write's user records (`audits`).
///
/// # Errors
/// `500` for a record the audit log refuses before it is sent (`ZN-A562`, `ZN-A563`).
fn explicit(
    state: &AppState,
    tx: &Tx,
    numbering: &Numbering,
    audits: &UserAudits,
) -> Result<Option<zn_sql::Fixed>, ApiError> {
    let via = zn_sql::audit::Via::named("api").map_err(|e| ApiError::internal(&e.to_string()))?;
    numbering
        .explicit(via, audits.operator())
        .map(|body| body.and_then(|b| zn_sql::audit::append(tx.tenant(), &b, state.audit_body())))
        .transpose()
        .map_err(|e| ApiError::internal(&e.to_string()))
}

// ── The order of a write's closing statements | docs/decisions.md 7.7 "Ending sessions" ──

/// A write's closing statements in order, with where the draw, the `sequence.explicit` record and
/// the user records sit, so a failure is answered for its statement.
struct Closing {
    items: Vec<zn_sql::Fixed>,
    drawn: Option<usize>,
    audited: Option<usize>,
    users: std::ops::Range<usize>,
}

/// The draw first, then the session bump (credential row locks), then every audit append (the
/// explicit record, then the user records): the audit head's lock is taken last, after every
/// other lock, as every other writer of the head and of credentials takes them.
fn closing(
    draw: Option<zn_sql::Fixed>,
    bump: Option<zn_sql::Fixed>,
    explicit: Option<zn_sql::Fixed>,
    appends: Vec<zn_sql::Fixed>,
) -> Closing {
    let drawn = draw.as_ref().map(|_| 0);
    let mut items: Vec<zn_sql::Fixed> = draw.into_iter().chain(bump).collect();
    let audited = explicit.map(|e| {
        items.push(e);
        items.len() - 1
    });
    let first = items.len();
    items.extend(appends);
    let users = first..items.len();
    Closing {
        items,
        drawn,
        audited,
        users,
    }
}

/// The answer for a failed audit append (`sequence.explicit`, a user record): the audit refusal's
/// code in the log (a missing head, a refused body, no partition), `500` either way; any other
/// failure as the database's.
pub(crate) fn audit_failed(e: &DbError) -> ApiError {
    match zn_sql::audit::body_error(e) {
        Some(audit) => ApiError::internal(&audit.to_string()),
        None => ApiError::db(e),
    }
}

/// `400 ZN-H470` for a key on a route that takes none ([`other_routes`], and the audit routes past
/// their gate).
pub(crate) fn no_key_here() -> ApiError {
    bad_key("this route takes no Idempotency-Key: only creates, updates, deletes and actions do")
}

// ── A write's closing statements in waves of at most `MAX_WAVE_ITEMS` | docs/decisions.md 7.7 "When" ──

/// `items` in their order, cut into waves of at most [`zn_sql::MAX_WAVE_ITEMS`], each with the
/// place of its first item: a write's closing statements (its draw, its audit records, its finish)
/// fit one wave below the limit and take floor((items - 1) / 64) round trips more above it, never a
/// refusal for being many (rule 18).
///
/// The split lives here, not in zn-sql's wave sender: this commit (and a schedule page's
/// [`super::apply::Writer::draw_now`]) is the only wave whose length grows with data, one audit
/// record per user written. Every other wave holds a fixed handful of statements (a claim, a lease,
/// a password, a hold release, a file commit), and a write set's own statements go in runs that
/// `ZN_LOCK_CAP` cuts. `MAX_WAVE_ITEMS` stays a protocol bound that data never reaches.
pub(crate) fn waves(items: Vec<zn_sql::Fixed>) -> Vec<(usize, Wave<'static>)> {
    let mut out: Vec<(usize, Wave<'static>)> = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        if i % zn_sql::MAX_WAVE_ITEMS == 0 {
            out.push((i, Wave::new()));
        }
        if let Some((_, wave)) = out.last_mut() {
            wave.push(Item::Fixed(item));
        }
    }
    out
}

/// `e` with its place counted from the first of all the items, its wave starting at `from`.
fn shifted(mut e: WaveError, from: usize) -> WaveError {
    e.at = e.at.map(|at| at + from);
    e
}

/// Sends `items` ([`waves`]) and commits with the last wave; a failure's place counts from the
/// first item, and a wave failing before the last rolls the transaction back. No items commit
/// plainly: an empty wave is never sent (the callers commit plainly before they get here). The
/// answer of the item at `keep` (counted from the first item), once committed.
///
/// # Errors
/// The first failing statement's, or the commit's, [`WaveError`].
async fn committed(
    tx: Tx,
    items: Vec<zn_sql::Fixed>,
    keep: Option<usize>,
) -> Result<Option<Answer>, WaveError> {
    let mut waves = waves(items);
    let Some((from, last)) = waves.pop() else {
        return tx.commit().await.map(|()| None).map_err(|error| WaveError {
            at: None,
            outcome: if matches!(error, DbError::CommitUnknown(_)) {
                Outcome::Unknown
            } else {
                Outcome::RolledBack
            },
            error,
        });
    };
    let mut kept = None;
    for (start, wave) in waves {
        match tx.send(wave).await {
            Ok(answers) => kept = kept.or_else(|| keep_at(answers.into_vec(), start, keep)),
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(shifted(e, start));
            }
        }
    }
    let answers = tx
        .finish(last, End::Commit)
        .await
        .map_err(|e| shifted(e, from))?;
    Ok(kept.or_else(|| keep_at(answers.into_vec(), from, keep)))
}

/// Sends `items` ([`waves`]) on `tx` without ending it (a schedule page, which its job commits); a
/// failure's place counts from the first item. The answer of the item at `keep` (counted from the
/// first item).
///
/// # Errors
/// The first failing statement's [`WaveError`].
pub(crate) async fn sent(
    tx: &Tx,
    items: Vec<zn_sql::Fixed>,
    keep: Option<usize>,
) -> Result<Option<Answer>, WaveError> {
    let mut kept = None;
    for (start, wave) in waves(items) {
        let answers = tx.send(wave).await.map_err(|e| shifted(e, start))?;
        kept = kept.or_else(|| keep_at(answers.into_vec(), start, keep));
    }
    Ok(kept)
}

/// Whether the item at `at` (counted from the first of all the commit's items, [`shifted`]) is an
/// audit record: the `sequence.explicit` record at `explicit` or one of the user records `users`.
fn audit_item(at: Option<usize>, explicit: Option<usize>, users: &std::ops::Range<usize>) -> bool {
    at.is_some_and(|a| Some(a) == explicit || users.contains(&a))
}

// ── The principal cache across replays | docs/decisions.md 7.1 "Principal cache" ──

/// The key of a stored answer saying its write touched a model principals are read from
/// ([`AppState::touches_principals`]), so a replay tells the cache again; never answered.
const PRINCIPALS: &str = "principals";

/// Sets the principal flag in `stored` when `changed`.
pub(crate) fn flag_principals(stored: &mut Json, changed: bool) {
    if changed && let Some(map) = stored.as_object_mut() {
        map.insert(PRINCIPALS.to_owned(), Json::Bool(true));
    }
}

/// Whether `stored` carries the principal flag. An answer without it (stored by an earlier
/// release, or by a write that changed no principal) leaves the caller to its fallback.
pub(crate) fn principals_flagged(stored: &Json) -> bool {
    stored.get(PRINCIPALS) == Some(&Json::Bool(true))
}

/// Takes the principal flag out of `answer`, which is then what the client gets.
pub(crate) fn unflag_principals(answer: &mut Json) {
    if let Some(map) = answer.as_object_mut() {
        map.remove(PRINCIPALS);
    }
}

// ── The draw's answer, counted | #557 ──

/// The answer at `keep` (counted from the first item) of a wave whose first item is `start`:
/// none when `keep` is none, in an earlier wave or past this wave's end.
fn keep_at<T>(answers: Vec<T>, start: usize, keep: Option<usize>) -> Option<T> {
    let at = keep?.checked_sub(start)?;
    answers.into_iter().nth(at)
}

/// The committed draw's answer decoded and its numbers counted (`state.sequence_meter()`). A
/// draw that committed but answered another shape is a bug: logged, counted nothing, and the
/// write still answered as committed.
pub(crate) fn counted(state: &AppState, answer: Option<Answer>) -> Option<Drawn> {
    let Answer::Rows(rows) = answer? else {
        tracing::error!("the sequence draw answered no rows");
        return None;
    };
    match sequence::drawn(&rows) {
        Ok(drawn) => {
            state.sequence_meter().drawn(&drawn);
            Some(drawn)
        }
        Err(e) => {
            tracing::error!(error = %e, "the sequence draw's answer");
            None
        }
    }
}

/// The draw's refusal ([`super::sequence::draw_error`]), counted by its reason.
pub(crate) fn refused_draw(state: &AppState, e: &DbError) -> ApiError {
    let answer = super::sequence::draw_error(e);
    state.sequence_meter().refused(&answer);
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&[u8]]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            if let Ok(v) = HeaderValue::from_bytes(v) {
                h.append(HEADER, v);
            }
        }
        h
    }

    #[test]
    fn keys_at_the_limit_pass_and_every_refusal_has_its_code() {
        assert_eq!(parse(&HeaderMap::new(), 16).ok(), Some(None));
        let at = "a".repeat(16);
        assert_eq!(
            parse(&headers(&[at.as_bytes()]), 16).ok(),
            Some(Some(at.clone()))
        );
        let all = b"AZaz09._:~+/=-";
        assert!(parse(&headers(&[all]), 16).is_ok_and(|k| k.is_some()));
        let refused = |h: HeaderMap| parse(&h, 16).err().map(|e| (e.status, e.code));
        let want = Some((StatusCode::BAD_REQUEST, code::BAD_KEY));
        assert_eq!(refused(headers(&[b"a".repeat(17).as_slice()])), want);
        assert_eq!(refused(headers(&[b""])), want);
        assert_eq!(refused(headers(&[b"a", b"a"])), want);
        for b in [b' ', b'"', b',', b';', b'%', b'\t', b'#', b'?', b'*', 0x80] {
            assert_eq!(refused(headers(&[&[b'a', b]])), want, "{b}");
        }
    }

    #[test]
    fn only_the_four_writes_take_a_key() {
        let of = |m: Method, p: &str| Route::of(&m, p);
        assert_eq!(
            of(Method::POST, "/api/v1/models/{model}/records"),
            Some(Route::Create)
        );
        assert_eq!(
            of(Method::PATCH, "/api/v1/models/{model}/records/{id}"),
            Some(Route::Update)
        );
        assert_eq!(
            of(Method::DELETE, "/api/v1/models/{model}/records/{id}"),
            Some(Route::Delete)
        );
        assert_eq!(
            of(Method::POST, "/api/v1/models/{model}/actions/{name}"),
            Some(Route::Action)
        );
        for (m, p) in [
            (Method::GET, "/api/v1/models/{model}/records/{id}"),
            (Method::POST, "/api/v1/models/{model}/search"),
            (Method::POST, "/api/v1/models/{model}/records/{id}/password"),
            (Method::POST, "/api/v1/auth/login"),
            (Method::GET, "/health/live"),
            (Method::GET, ""),
        ] {
            assert_eq!(of(m.clone(), p), None, "{m} {p}");
        }
    }

    #[test]
    fn an_answer_at_its_limit_is_kept_and_one_byte_over_is_refused() {
        let answer = serde_json::json!({ "id": 12_345 });
        let size = answer.to_string().len();
        assert!(fits(&answer, size).is_ok());
        let refused = fits(&answer, size - 1).err();
        assert_eq!(
            refused.map(|e| (e.status, e.code)),
            Some((StatusCode::UNPROCESSABLE_ENTITY, code::KEY_ANSWER_TOO_LARGE))
        );
    }

    #[test]
    fn a_key_never_reaches_debug_output_and_its_fingerprint_needs_the_same_request() {
        let keyed = |body: &[u8]| Keyed {
            key: "client-meaning-0001".to_owned(),
            principal: 7,
            tenant: TenantId(1),
            route: Route::Create,
            digest: zn_auth::token::sha256_parts(&[Route::Create.template().as_bytes(), body]),
        };
        let k = keyed(b"{}");
        let shown = format!("{k:?}");
        assert!(!shown.contains("client-meaning"), "{shown}");
        assert_eq!(k.hint().len(), 8);
        assert!(shown.contains(&k.hint()));
        let salt = [3_u8; SALT_BYTES];
        let stored = Stored {
            ours: false,
            salt,
            fingerprint: k.fingerprint(&salt),
            status: 201,
            answer: serde_json::json!({}),
        };
        assert!(k.matches(&stored));
        assert!(!keyed(b"{ }").matches(&stored), "another body");
        let other_salt = Stored {
            salt: [4; SALT_BYTES],
            ..stored
        };
        assert!(!k.matches(&other_salt));
    }

    #[test]
    fn the_settings_default_to_the_documented_values() {
        let d = Idempotency::default();
        assert_eq!(d.ttl, Duration::from_hours(24));
        assert_eq!(
            (d.key_max, d.answer_bytes, d.sweep_batch),
            (128, 65_536, 1000)
        );
        assert_eq!((KEY_MAX_MIN, KEY_MAX_MAX), (16, 255));
        assert_eq!(d.claim_wait, Duration::from_millis(500));
        assert_eq!(
            (CLAIM_WAIT_MIN, CLAIM_WAIT_MAX),
            (Duration::from_millis(10), Duration::from_secs(5))
        );
    }

    fn keyed_on(tenant: i64, route: Route) -> Keyed {
        Keyed {
            key: "client-meaning-0002".to_owned(),
            principal: 7,
            tenant: TenantId(tenant),
            route,
            digest: [0; 32],
        }
    }

    #[test]
    fn the_meter_counts_per_route_whatever_the_tenant_and_never_names_the_key() {
        let meter = KeyMeter::default();
        let zero = KeyStat::default();
        assert_eq!(
            meter.snapshot(),
            [
                ("create", zero),
                ("update", zero),
                ("delete", zero),
                ("action", zero)
            ]
        );
        let (a, b, c) = (
            keyed_on(2, Route::Create),
            keyed_on(1, Route::Action),
            keyed_on(1, Route::Create),
        );
        meter.add(&a, |s| s.claimed += 1);
        meter.add(&a, |s| s.replayed += 1);
        meter.add(&a, |s| s.claim_time += Duration::from_millis(3));
        meter.add(&b, |s| s.mismatched += 1);
        meter.add(&b, |s| s.in_flight += 2);
        // Another tenant on the same route adds to the same counts.
        meter.add(&c, |s| s.claimed += 1);
        assert_eq!(
            meter.snapshot(),
            [
                (
                    "create",
                    KeyStat {
                        claimed: 2,
                        replayed: 1,
                        claim_time: Duration::from_millis(3),
                        ..zero
                    }
                ),
                ("update", zero),
                ("delete", zero),
                (
                    "action",
                    KeyStat {
                        mismatched: 1,
                        in_flight: 2,
                        ..zero
                    }
                ),
            ]
        );
        assert!(!format!("{meter:?}").contains("client-meaning"));
        let names: Vec<_> = [Route::Create, Route::Update, Route::Delete, Route::Action]
            .map(Route::name)
            .into();
        assert_eq!(names, ["create", "update", "delete", "action"]);
    }

    #[test]
    fn only_the_guard_on_the_finish_is_a_bug_and_everything_else_is_the_databases() {
        let keyed = keyed_on(1, Route::Update);
        let wave =
            |error: DbError, at: Option<usize>, outcome: Outcome| WaveError { error, at, outcome };
        let guard = || DbError::Verdict {
            verdict: Verdict::Missing,
            op: 0,
            ids: vec![0],
        };
        let lost = || DbError::Query {
            sqlstate: Some("57014".to_owned()),
            constraint: None,
            message: "canceling statement due to statement timeout".to_owned(),
        };
        let got = |e: &WaveError| {
            let a = finish_failed(e, 3, &keyed);
            (a.status, a.code)
        };
        assert_eq!(
            got(&wave(guard(), Some(3), Outcome::RolledBack)),
            (StatusCode::INTERNAL_SERVER_ERROR, code::INTERNAL)
        );
        // The finish timed out: the database's answer, never a 500.
        let timeout = finish_failed(&wave(lost(), Some(3), Outcome::RolledBack), 3, &keyed);
        assert_eq!(timeout, ApiError::db(&lost()));
        // The guard elsewhere, or with the outcome unknown, is the database's answer too.
        for e in [
            wave(guard(), Some(2), Outcome::RolledBack),
            wave(guard(), Some(3), Outcome::Unknown),
        ] {
            assert_eq!(finish_failed(&e, 3, &keyed), ApiError::db(&e.error));
        }
    }

    /// Each route owns the meter slot of its place in `Route::ALL`, so a new route cannot share or
    /// skip a slot of `[KeyStat; 4]` without this failing.
    #[test]
    fn every_route_owns_the_slot_of_its_place() {
        for (i, route) in Route::ALL.into_iter().enumerate() {
            assert_eq!(route.slot(), i, "{}", route.name());
        }
    }

    /// A write's closing statements past one wave: a draw at 0, 70 user records at 1 to 70 and the
    /// finish at 71, sent as waves from 0 and from 64. The second wave's statement 2 is item 66, a
    /// user record: the refused body answers as the audit's failure (`500`), never as the draw or
    /// the finish, which the unshifted place (2, then 0 for the wave's first) would have blamed.
    #[test]
    fn a_body_refused_in_the_second_wave_is_the_audits_failure() {
        let (drawn, explicit, users, finish) = (Some(0), None, 1..71, 71);
        let refused = || DbError::Query {
            sqlstate: Some("ZA562".to_owned()),
            constraint: None,
            message: "audit body refused".to_owned(),
        };
        let from = zn_sql::MAX_WAVE_ITEMS;
        let in_second = |at: usize| {
            shifted(
                WaveError {
                    at: Some(at),
                    error: refused(),
                    outcome: Outcome::RolledBack,
                },
                from,
            )
        };
        let e = in_second(2);
        assert_eq!(e.at, Some(66));
        assert!(audit_item(e.at, explicit, &users));
        assert!(zn_sql::audit::body_error(&e.error).is_some());
        let answer = audit_failed(&e.error);
        assert_eq!(
            (answer.status, answer.code),
            (StatusCode::INTERNAL_SERVER_ERROR, code::INTERNAL)
        );
        // The wave's first statement is item 64, a user record, not the draw at 0.
        let first = in_second(0);
        assert_eq!(first.at, Some(64));
        assert!(audit_item(first.at, explicit, &users));
        assert_ne!(first.at, drawn);
        // Its last is the finish, never an audit record; nor are a draw, a missing place or one
        // past the items.
        assert_eq!(in_second(7).at, Some(finish));
        for at in [drawn, None, Some(finish), Some(finish + 1)] {
            assert!(!audit_item(at, explicit, &users), "{at:?}");
        }
        // The `sequence.explicit` record counts as the audit's too.
        assert!(audit_item(Some(1), Some(1), &(2..3)));
    }

    #[test]
    fn the_principal_flag_is_kept_only_when_set_and_taken_out_before_answering() {
        let mut stored = serde_json::json!({ "model": "base:user", "id": 2 });
        flag_principals(&mut stored, false);
        assert!(!principals_flagged(&stored), "nothing changed");
        flag_principals(&mut stored, true);
        assert!(principals_flagged(&stored));
        unflag_principals(&mut stored);
        assert_eq!(stored, serde_json::json!({ "model": "base:user", "id": 2 }));
        // An answer stored by an earlier release, or not an object, carries none.
        assert!(!principals_flagged(&serde_json::json!({})));
        assert!(!principals_flagged(&Json::Null));
        assert!(!principals_flagged(
            &serde_json::json!({ "principals": "yes" })
        ));
        let mut null = Json::Null;
        flag_principals(&mut null, true);
        assert_eq!(null, Json::Null);
    }

    #[test]
    fn the_session_bump_goes_after_the_draw_and_before_every_audit_append() {
        let t = TenantId(1);
        let via = || zn_sql::audit::Via::named("api").unwrap_or_else(|e| panic!("{e}"));
        let append = |body: zn_sql::audit::Body| {
            zn_sql::audit::append(t, &body, zn_sql::audit::BodyLimit::default())
                .unwrap_or_else(|e| panic!("{e}"))
        };
        // Stand-ins told apart by their `Debug` (kind and record kind, never values).
        let draw = zn_sql::secret::delete(t, "stand-in");
        let bump = zn_auth::credential::revoke_item(t, &[7], std::time::SystemTime::now())
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("a bump for one user"));
        let explicit = append(
            zn_sql::audit::Body::user_create(None, via(), "base:user", 8, (true, &[]))
                .unwrap_or_else(|e| panic!("{e}")),
        );
        let user = append(
            zn_sql::audit::Body::user_active(None, via(), "base:user", 7, false)
                .unwrap_or_else(|e| panic!("{e}")),
        );
        let shown = |f: &zn_sql::Fixed| format!("{f:?}");
        let want: Vec<String> = [&draw, &bump, &explicit, &user].map(shown).to_vec();
        let c = closing(
            Some(draw.clone()),
            Some(bump.clone()),
            Some(explicit.clone()),
            vec![user.clone()],
        );
        assert_eq!(c.items.iter().map(shown).collect::<Vec<_>>(), want);
        assert_eq!((c.drawn, c.audited, c.users), (Some(0), Some(2), 3..4));
        // Without a draw or an explicit record, the bump still leads the user records.
        let c = closing(None, Some(bump.clone()), None, vec![user.clone()]);
        assert_eq!(
            c.items.iter().map(shown).collect::<Vec<_>>(),
            [shown(&bump), shown(&user)]
        );
        assert_eq!((c.drawn, c.audited, c.users), (None, None, 1..2));
        let c = closing(None, None, None, Vec::new());
        assert_eq!((c.items.len(), c.users), (0, 0..0));
    }

    #[test]
    fn the_kept_answer_is_read_only_from_the_wave_holding_it() {
        // Items 3, 4 and 5 make up this wave.
        let wave = || vec!["a", "b", "c"];
        assert_eq!(keep_at(wave(), 3, Some(1)), None, "kept in an earlier wave");
        assert_eq!(keep_at(wave(), 3, Some(3)), Some("a"));
        assert_eq!(keep_at(wave(), 3, Some(5)), Some("c"));
        assert_eq!(keep_at(wave(), 3, None), None, "nothing kept");
        assert_eq!(keep_at(wave(), 3, Some(6)), None, "kept in a later wave");
    }
}
