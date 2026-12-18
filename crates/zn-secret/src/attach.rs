//! Stored secrets attached to outbound calls (docs/decisions.md 7.6 "Opening", "Who may use a
//! secret", slice 2): what a call job's claim fetches and what its perform hands egress.
//!
//! - **Claim.** The claim's first wave carries [`fetch`] (the sealed rows of every distinct secret
//!   name its units need, with their tenant's wrapped data keys) beside its own select: one more
//!   statement in the same round trip, the same for 1 unit and 100 (`tests/attach.rs` counts it).
//!   [`Batch::read`] turns the answer into a [`Batch`], which keeps the rows sealed.
//! - **Perform.** [`Batch::attach`] gives one secret for one use (the module or call kind that
//!   names it), which the handler puts in `zn_egress::HeaderValue::secret` with a template such as
//!   `Bearer {{secret}}`. Nothing is opened here: egress opens it when a hop's request is built, only for one of the secret's
//!   bound origins ([`Attached`]), so the plaintext exists only in the request about to be sent.
//! - **The open** ([`Attached`] as a `zn_egress::Secret`): a use the secret does not list is refused
//!   (`ZN-G872`), then a missing or wrong master key (`ZN-G873` with `ZN-G840` or `ZN-G846`), then a
//!   sealed value that does not open under its binding (`ZN-G874` with the store's code, such as
//!   `ZN-G848`): uses or origins edited in the database without the key never open, so a widened
//!   use passes the list check and still sends nothing.
//!
//! No plaintext cache: every hop opens again (one AES operation). The [`Batch`] and every
//! [`Attached`] show names, origins and uses in `Debug`, never a sealed or opened byte.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use zn_egress::{Opened, Refused, Secret};
use zn_sql::Answer;
use zn_sql::query::TenantId;
use zn_sql::secret::{self, Fetched};

use crate::error::SecretError;
use crate::store::{Keys, open};

/// The statement a call job's claim adds to its first wave: the sealed rows of `names` (distinct)
/// with their data keys. Read its answer with [`Batch::read`].
#[must_use]
pub fn fetch(tenant: TenantId, names: &[String]) -> zn_sql::Fixed {
    secret::fetch(tenant, names)
}

/// The secrets a claim fetched for one tenant, still sealed, by name.
#[derive(Clone)]
pub struct Batch {
    tenant: TenantId,
    keys: Keys,
    rows: BTreeMap<String, Arc<Fetched>>,
}

impl fmt::Debug for Batch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Batch")
            .field("tenant", &self.tenant)
            .field("keys", &self.keys)
            .field("names", &self.rows.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Batch {
    /// The rows of a [`fetch`]'s answer for `tenant`, to be opened under `keys`.
    ///
    /// # Errors
    /// `ZN-G861` for an answer of another shape.
    pub fn read(
        keys: &Keys,
        tenant: TenantId,
        answer: Option<&Answer>,
    ) -> Result<Self, SecretError> {
        let rows = secret::fetched(answer).map_err(|e| match e {
            zn_sql::DbError::Decode(m) => SecretError::Shape(m),
            other => SecretError::Db(other),
        })?;
        Ok(Self::of(keys, tenant, rows))
    }

    /// `rows`, fetched for `tenant`, to be opened under `keys`.
    #[must_use]
    pub fn of(keys: &Keys, tenant: TenantId, rows: Vec<Fetched>) -> Self {
        Self {
            tenant,
            keys: keys.clone(),
            rows: rows
                .into_iter()
                .map(|r| (r.name.clone(), Arc::new(r)))
                .collect(),
        }
    }

    /// How many secrets were fetched.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The secret `name`, for the module or call kind `user`, as egress opens it.
    ///
    /// # Errors
    /// `ZN-G859` when the tenant has no secret of that name.
    pub fn attach(&self, name: &str, user: &str) -> Result<Arc<Attached>, SecretError> {
        let row = self.rows.get(name).ok_or_else(|| SecretError::NotFound {
            name: name.to_owned(),
        })?;
        Ok(Arc::new(Attached {
            tenant: self.tenant,
            keys: self.keys.clone(),
            row: row.clone(),
            user: user.to_owned(),
        }))
    }
}

/// One fetched secret attached for one use: what egress opens per hop.
pub struct Attached {
    tenant: TenantId,
    keys: Keys,
    row: Arc<Fetched>,
    user: String,
}

impl fmt::Debug for Attached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attached")
            .field("tenant", &self.tenant)
            .field("row", &self.row)
            .field("user", &self.user)
            .field("keys", &self.keys)
            .finish()
    }
}

impl Secret for Attached {
    fn name(&self) -> &str {
        &self.row.name
    }

    /// The stored origins are canonical (`scheme://host:port`), as egress gives `origin`.
    fn allows(&self, origin: &str) -> bool {
        self.row.origins.iter().any(|o| o == origin)
    }

    fn open(&self) -> Result<Opened, Refused> {
        if !self.row.uses.contains(&self.user) {
            return Err(Refused::Use);
        }
        let master = self.keys.master().map_err(|e| Refused::Key(e.code()))?;
        let plain = open(master, self.tenant, &self.row).map_err(|e| Refused::Sealed(e.code()))?;
        Ok(Opened::new(plain.expose().to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::MasterKey;
    use crate::limits::Version;

    fn row(name: &str, uses: &[&str]) -> Fetched {
        Fetched {
            name: name.to_owned(),
            origins: vec!["https://api.example.com:443".to_owned()],
            uses: uses.iter().map(|u| (*u).to_owned()).collect(),
            sealed: vec![1; 40],
            key: secret::StoredKey {
                version: 1,
                // The algorithm id of the format, then bytes no key sealed.
                wrapped: std::iter::once(1).chain([2; 60]).collect(),
                master_version: 1,
            },
        }
    }

    #[test]
    fn attach_finds_by_name_and_shows_no_bytes() -> Result<(), SecretError> {
        let batch = Batch::of(
            &Keys::absent(),
            TenantId(3),
            vec![row("b", &["zn.call"]), row("a", &["contacts"])],
        );
        assert_eq!((batch.len(), batch.is_empty()), (2, false));
        let debug = format!("{batch:?}");
        assert!(debug.contains(r#"names: ["a", "b"]"#), "{debug}");
        assert!(debug.contains("Keys::Absent"), "{debug}");
        let a = batch.attach("a", "contacts")?;
        assert_eq!(a.name(), "a");
        assert!(a.allows("https://api.example.com:443"));
        assert!(!a.allows("https://api.example.com"));
        assert!(!a.allows("http://api.example.com:443"));
        let debug = format!("{a:?}");
        assert!(debug.contains("sealed_bytes: 40"), "{debug}");
        assert!(debug.contains(r#"user: "contacts""#), "{debug}");
        assert_eq!(
            batch.attach("c", "contacts").err(),
            Some(SecretError::NotFound { name: "c".into() })
        );
        assert!(Batch::of(&Keys::absent(), TenantId(3), Vec::new()).is_empty());
        Ok(())
    }

    #[test]
    fn the_open_checks_uses_then_the_key_then_the_seal() -> Result<(), SecretError> {
        let batch = Batch::of(&Keys::absent(), TenantId(3), vec![row("a", &["contacts"])]);
        assert_eq!(
            batch.attach("a", "billing")?.open().err(),
            Some(Refused::Use)
        );
        assert_eq!(
            batch.attach("a", "contacts")?.open().err(),
            Some(Refused::Key("ZN-G840"))
        );
        let ready = Keys::ready(MasterKey::random(Version::FIRST)?);
        let batch = Batch::of(&ready, TenantId(3), vec![row("a", &["contacts"])]);
        // Bytes that were never sealed under this key do not open.
        assert_eq!(
            batch.attach("a", "contacts")?.open().err(),
            Some(Refused::Sealed("ZN-G848"))
        );
        Ok(())
    }

    #[test]
    fn read_takes_the_fetch_answer_and_refuses_another_shape() {
        let keys = Keys::absent();
        let empty = Answer::Rows(Vec::new());
        assert!(Batch::read(&keys, TenantId(1), Some(&empty)).is_ok_and(|b| b.is_empty()));
        let e = Batch::read(&keys, TenantId(1), Some(&Answer::Count(1))).err();
        assert_eq!(e.map(|e| e.code()), Some("ZN-G861"));
        let st = fetch(TenantId(1), &["a".to_owned()]);
        assert!(format!("{st:?}").contains("secret fetch"));
    }
}
