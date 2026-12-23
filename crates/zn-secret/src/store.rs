//! A tenant's secrets in the database, and the start's key check (docs/decisions.md 7.6).
//!
//! - [`Keys::checked`] (the server's start, after [`Keys::load`]): without `ZN_KEY_FILE` no key
//!   ([`Keys::master`] answers `ZN-G840`); with it, the key file is loaded (a bad file refuses the
//!   start at once) and checked against its version's check value on the control connection,
//!   inserted if absent and then re-read: a key that does not open it refuses every secret use with
//!   `ZN-G846` instead of failing per call. Only the server start stores the check.
//! - [`Keys::start_verified`] (the `zn secret` commands): the same load and judgement, but the check
//!   is only read; while none is stored it refuses with `ZN-G864`, so an operator's key file never
//!   becomes the deployment's.
//! - [`set`]: one transaction in two round trips, for any value: `BEGIN` with the tenant (2
//!   statements) and the tenant's data key (version 1 made when it has none, then the newest read
//!   back; a fresh candidate is wrapped beforehand, one AES operation, so the first key costs no
//!   extra trip), then the sealed row upserted, its audit record and `COMMIT`: 6 statements in 2
//!   round trips (`tests/store.rs` holds the budget). A racing first key costs one statement more,
//!   once.
//! - [`list`]: 1 statement in 1 round trip, a keyset page by name, never the value.
//! - [`delete`]: one write with its audit record, 5 statements in 1 round trip; an absent name is
//!   `ZN-G859` and writes no record.
//! - [`open`]: a fetched row opened with its data key (for egress at send time, a later slice, and
//!   the tests); the plaintext is wiped when dropped.
//!
//! Every function takes the tenant the caller was admitted for; the admission itself (held and
//! suspended tenants refused) is the caller's, as for every channel.

use std::fmt;
use std::sync::Arc;

use zn_sql::audit::{self, Body, BodyLimit};
use zn_sql::control::Control;
use zn_sql::query::TenantId;
use zn_sql::query::Verdict;
use zn_sql::secret::{self, Fetched, Page, SetSecret};
use zn_sql::{Answer, Db, DbError, End, Item, Opening, Tx, Wave, WaveError};

use crate::cipher::Plain;
use crate::error::SecretError;
use crate::keys::{MasterKey, NewDataKey, Wrapper, new_data_key};
use crate::limits::{Limits, Settings, Version};
use crate::rules::{Name, Origins, Uses};

/// The master key as the start found it.
#[derive(Clone)]
pub struct Keys(State);

#[derive(Clone)]
enum State {
    /// `ZN_KEY_FILE` is not set.
    Absent,
    /// The key does not open its version's check value.
    Wrong(Version),
    Ready(Arc<MasterKey>),
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            State::Absent => f.write_str("Keys::Absent"),
            State::Wrong(v) => write!(f, "Keys::Wrong({})", v.get()),
            State::Ready(k) => write!(f, "Keys::Ready({})", k.version().get()),
        }
    }
}

impl Keys {
    /// No key: every secret use answers `ZN-G840`.
    #[must_use]
    pub fn absent() -> Self {
        Self(State::Absent)
    }

    /// The key file of `settings`, loaded; `None` without `ZN_KEY_FILE`. No database: the server
    /// loads it before it waits for the schema, so a bad file refuses the start at once.
    ///
    /// # Errors
    /// The key file's `ZN-G841` to `ZN-G845`, `ZN-G847`.
    pub fn load(settings: &Settings) -> Result<Option<MasterKey>, SecretError> {
        let Some(path) = &settings.key_file else {
            tracing::info!("ZN_KEY_FILE is not set: stored secrets are unavailable (ZN-G840)");
            return Ok(None);
        };
        MasterKey::load(path, settings.key_version).map(Some)
    }

    /// A key [`Keys::load`] gave, checked on `control`; no key is [`Keys::absent`].
    ///
    /// # Errors
    /// As [`Keys::check`].
    pub async fn checked(key: Option<MasterKey>, control: &Control) -> Result<Self, SecretError> {
        match key {
            Some(key) => Self::check(key, control).await,
            None => Ok(Self::absent()),
        }
    }

    /// `key` checked against the stored check value on `control` (inserted first if none is).
    ///
    /// # Errors
    /// `ZN-G862` when the stored check is another version's; the control connection's `ZN-S`
    /// errors (`42P01` before `zn migrate`); `ZN-G861` when no check value comes back; `ZN-G847`.
    pub async fn check(key: MasterKey, control: &Control) -> Result<Self, SecretError> {
        let version = key.version();
        let ours = key.check_value()?;
        let (stored_version, stored) = control
            .secret_check(i64::from(version.get()), &ours)
            .await
            .map_err(db_error)?;
        Self::judge(key, stored_version, &stored)
    }

    /// The master key, for a secret use.
    ///
    /// # Errors
    /// `ZN-G840` without a key file, `ZN-G846` with a wrong one.
    pub fn master(&self) -> Result<&MasterKey, SecretError> {
        match &self.0 {
            State::Absent => Err(SecretError::KeyFileUnset),
            State::Wrong(v) => Err(SecretError::WrongKey { version: v.get() }),
            State::Ready(k) => Ok(k),
        }
    }

    /// `absent`, `wrong` or `ready`, for the start's log and the operator.
    #[must_use]
    pub fn state(&self) -> &'static str {
        match self.0 {
            State::Absent => "absent",
            State::Wrong(_) => "wrong",
            State::Ready(_) => "ready",
        }
    }

    // ── verify only: the zn secret commands never store the check | review 2026-12-18b ──

    /// The key of `settings` verified on `control` without storing anything: [`Keys::load`], then
    /// [`Keys::verify`]; no key file is [`Keys::absent`]. The `zn secret` commands use it, so the
    /// first command run with an operator's key file never fixes that key as the deployment's.
    ///
    /// # Errors
    /// As [`Keys::load`] and [`Keys::verify`].
    pub async fn start_verified(
        settings: &Settings,
        control: &Control,
    ) -> Result<Self, SecretError> {
        match Self::load(settings)? {
            Some(key) => Self::verify(key, control).await,
            None => Ok(Self::absent()),
        }
    }

    /// `key` checked against the stored check value on `control`, read only: unlike
    /// [`Keys::check`] it never stores one.
    ///
    /// # Errors
    /// `ZN-G864` when no check value is stored yet (the server's start stores it); then as
    /// [`Keys::check`].
    pub async fn verify(key: MasterKey, control: &Control) -> Result<Self, SecretError> {
        let Some((stored_version, stored)) =
            control.stored_secret_check().await.map_err(db_error)?
        else {
            return Err(SecretError::NoCheck {
                version: key.version().get(),
            });
        };
        Self::judge(key, stored_version, &stored)
    }

    /// `key` against the stored check, whether this start stored it or another did: another
    /// version's is `ZN-G862`, a check the key does not open leaves every use refused (`ZN-G846`).
    fn judge(key: MasterKey, stored_version: i64, stored: &[u8]) -> Result<Self, SecretError> {
        let version = key.version();
        if stored_version != i64::from(version.get()) {
            let stored = u32::try_from(stored_version).map_err(|_| {
                SecretError::Shape(format!("a stored master key version {stored_version}"))
            })?;
            return Err(SecretError::CheckVersion {
                stored,
                given: version.get(),
            });
        }
        match key.verify_check(stored) {
            Ok(()) => {
                tracing::info!(
                    version = version.get(),
                    "master key checked: stored secrets available"
                );
                Ok(Self(State::Ready(Arc::new(key))))
            }
            Err(e) => {
                tracing::error!(version = version.get(), code = e.code(), "{e}");
                Ok(Self(State::Wrong(version)))
            }
        }
    }
}

/// A secret to set, checked: its name, origins and uses canonical, its value within the limit.
/// Its `Debug` shows the value's length only.
pub struct NewSecret {
    name: Name,
    origins: Origins,
    uses: Uses,
    value: Plain,
}

impl fmt::Debug for NewSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSecret")
            .field("name", &self.name)
            .field("origins", &self.origins)
            .field("uses", &self.uses)
            .field("value", &self.value)
            .finish()
    }
}

impl NewSecret {
    /// The secret `name` with `origins`, `uses` and `value`, checked against `limits`.
    ///
    /// # Errors
    /// `ZN-G850` to `ZN-G855`.
    pub fn new<S: AsRef<str>>(
        limits: &Limits,
        name: &str,
        origins: &[S],
        uses: &[S],
        value: Plain,
    ) -> Result<Self, SecretError> {
        let name = Name::new(name, limits)?;
        let origins = Origins::new(origins, limits)?;
        let uses = Uses::new(uses, limits)?;
        if value.is_empty() || value.len() > limits.value_bytes {
            return Err(SecretError::ValueSize {
                bytes: value.len(),
                max: limits.value_bytes,
            });
        }
        Ok(Self {
            name,
            origins,
            uses,
            value,
        })
    }

    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    #[must_use]
    pub fn origins(&self) -> &Origins {
        &self.origins
    }

    #[must_use]
    pub fn uses(&self) -> &Uses {
        &self.uses
    }
}

/// A stored version number as a [`Version`].
fn version(n: i64, what: &str) -> Result<Version, SecretError> {
    u32::try_from(n)
        .ok()
        .and_then(Version::new)
        .ok_or_else(|| SecretError::Shape(format!("a stored {what} version {n} is out of range")))
}

/// Stores `secret` for `tenant`, sealed under the tenant's data key (made when it has none), set by
/// `set_by`, with its `secret.set` audit record (docs/decisions.md 7.7). Setting a name again
/// replaces its value, origins and uses whole. One transaction in two round trips: `BEGIN` with the
/// tenant and the data key (ensured), then the sealed row, the record and `COMMIT`; a failure in
/// between rolls it back, so no data key is kept without its secret and no secret without its
/// record.
///
/// # Errors
/// `ZN-A562` or `ZN-A563` for a record refused before anything is sent (`audit` is
/// `ZN_AUDIT_BODY_BYTES`), `ZN-A561` for a tenant without its audit head, `ZN-G847`, `ZN-G848` or
/// `ZN-G860` for a data key that does not unwrap, `ZN-G861`, the database's `ZN-S` errors.
pub async fn set(
    db: &Db,
    master: &MasterKey,
    tenant: TenantId,
    secret: &NewSecret,
    set_by: &str,
    audit: BodyLimit,
) -> Result<(), SecretError> {
    let origins = secret.origins.as_strings();
    let uses = secret.uses.as_strings();
    let record = Body::secret_set(set_by, secret.name.as_str(), &origins, &uses)
        .and_then(|body| audit::append(tenant, &body, audit))
        .map_err(SecretError::Audit)?;
    let candidate = new_data_key(master, tenant.0, Version::FIRST)?;
    let (wave, at) = single(ensure(master, tenant, &candidate));
    let (tx, answers) = db
        .open(tenant, Opening::default(), wave)
        .await
        .map_err(|e| SecretError::Db(e.error))?;
    let row = match sealed(&tx, master, tenant, secret, &candidate, answers.get(at)).await {
        Ok(row) => row,
        Err(e) => {
            // The rollback's own failure closes the connection, which rolls back too.
            let _ = tx.rollback().await;
            return Err(e);
        }
    };
    let (sealed, key_version) = row;
    let row = SetSecret {
        tenant,
        name: secret.name.as_str(),
        origins: &origins,
        uses: &uses,
        sealed: &sealed,
        key_version,
        set_by,
    };
    let (mut wave, at) = single(secret::set(&row));
    let appended = wave.push(Item::Fixed(record));
    let answers = tx.finish(wave, End::Commit).await.map_err(wave_error)?;
    audit::appended(answers.get(appended)).map_err(SecretError::Audit)?;
    match answers.get(at) {
        Some(Answer::Count(1)) => Ok(()),
        other => Err(SecretError::Shape(format!(
            "storing a secret answered {other:?}"
        ))),
    }
}

/// The statement that stores `candidate` as the tenant's first data key unless it has one, and
/// returns the newest.
fn ensure(master: &MasterKey, tenant: TenantId, candidate: &NewDataKey) -> zn_sql::Fixed {
    secret::ensure_key(
        tenant,
        &candidate.wrapped,
        i64::from(master.version().get()),
    )
}

/// A wave of one statement, and its position.
fn single(item: zn_sql::Fixed) -> (Wave<'static>, usize) {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(item));
    (wave, at)
}

/// The value of `secret` sealed under the tenant's data key, which `first` (the answer of the
/// ensure statement) returned, and that key's version. A racing first key hides both rows from the
/// statement's snapshot once; one more statement in the same transaction (read committed) sees the
/// committed one.
async fn sealed(
    tx: &Tx,
    master: &MasterKey,
    tenant: TenantId,
    secret: &NewSecret,
    candidate: &NewDataKey,
    first: Option<&Answer>,
) -> Result<(Vec<u8>, i64), SecretError> {
    let mut stored = secret::ensured(first)?;
    if stored.is_none() {
        let (wave, at) = single(ensure(master, tenant, candidate));
        let answers = tx.send(wave).await.map_err(|e| SecretError::Db(e.error))?;
        stored = secret::ensured(answers.get(at))?;
    }
    let Some(stored) = stored else {
        return Err(SecretError::Shape(
            "the tenant's data key was neither stored nor found".to_owned(),
        ));
    };
    let data_version = version(stored.version, "data key")?;
    let unwrapped;
    let key = if stored.wrapped == candidate.wrapped && data_version == Version::FIRST {
        &candidate.key
    } else {
        unwrapped = master.unwrap(
            tenant.0,
            data_version,
            version(stored.master_version, "master key")?,
            &stored.wrapped,
        )?;
        &unwrapped
    };
    let sealed = key.seal(
        &secret.name,
        &secret.origins,
        &secret.uses,
        secret.value.expose(),
    )?;
    Ok((sealed, stored.version))
}

/// One page of `tenant`'s secrets by name after `after`, at most `limit`: names, origins, uses,
/// when and by whom, never a value.
///
/// # Errors
/// The database's `ZN-S` errors.
pub async fn list(db: &Db, tenant: TenantId, after: &str, limit: u32) -> Result<Page, SecretError> {
    Ok(db.secrets(tenant, after, limit).await?)
}

/// Deletes `tenant`'s secret `name` for the operator `by`, with its `secret.delete` audit record
/// (docs/decisions.md 7.7): the delete, the record and `COMMIT` in one round trip. A name with no
/// secret raises in the delete's own statement, so it rolls back and leaves no record.
///
/// # Errors
/// `ZN-G859` when it has none of that name; `ZN-A562`, `ZN-A563` or `ZN-A561` for a refused
/// record; the database's `ZN-S` errors.
pub async fn delete(
    db: &Db,
    tenant: TenantId,
    name: &Name,
    by: &str,
    audit: BodyLimit,
) -> Result<(), SecretError> {
    let record = Body::secret_delete(by, name.as_str())
        .and_then(|body| audit::append(tenant, &body, audit))
        .map_err(SecretError::Audit)?;
    let (mut wave, at) = single(secret::delete(tenant, name.as_str()));
    let appended = wave.push(Item::Fixed(record));
    let answers = match db
        .write(tenant, Opening::default(), wave, End::Commit)
        .await
    {
        Ok(answers) => answers,
        Err(e)
            if matches!(
                &e.error,
                DbError::Verdict {
                    verdict: Verdict::Missing,
                    ..
                }
            ) =>
        {
            return Err(SecretError::NotFound {
                name: name.as_str().to_owned(),
            });
        }
        Err(e) => return Err(wave_error(e)),
    };
    audit::appended(answers.get(appended)).map_err(SecretError::Audit)?;
    match answers.get(at) {
        Some(Answer::Rows(rows)) if rows.len() == 1 => Ok(()),
        other => Err(SecretError::Shape(format!(
            "deleting a secret answered {other:?}"
        ))),
    }
}

/// A failed wave's error: the audit refusal it is when the record failed (`ZN-A561`, `ZN-A562`,
/// `ZN-A564`), else the database's.
fn wave_error(e: WaveError) -> SecretError {
    audit::body_error(&e.error).map_or(SecretError::Db(e.error), SecretError::Audit)
}

/// The value of `row`, fetched for `tenant`, opened under its data key: refused when the row was
/// moved to another tenant or name, or its origins or uses were edited without the key.
///
/// # Errors
/// `ZN-G848`, `ZN-G849`, `ZN-G860`, `ZN-G861`, `ZN-G847`.
pub fn open(master: &MasterKey, tenant: TenantId, row: &Fetched) -> Result<Plain, SecretError> {
    let key = master.unwrap(
        tenant.0,
        version(row.key.version, "data key")?,
        version(row.key.master_version, "master key")?,
        &row.key.wrapped,
    )?;
    let name = Name::stored(row.name.clone());
    let origins = Origins::stored(row.origins.clone());
    let uses = Uses::stored(row.uses.clone());
    key.open(&name, &origins, &uses, &row.sealed)
}

/// A control connection's error as a secret error: an answer of another shape is `ZN-G861`.
fn db_error(e: zn_sql::DbError) -> SecretError {
    match e {
        zn_sql::DbError::Decode(m) => SecretError::Shape(m),
        other => SecretError::Db(other),
    }
}

// ── tests of the attach path | decisions 7.6 slice 2 ──
#[cfg(test)]
impl Keys {
    /// A ready key without the start's check, for unit tests that never touch a database.
    pub(crate) fn ready(key: MasterKey) -> Self {
        Self(State::Ready(Arc::new(key)))
    }
}
