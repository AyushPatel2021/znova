//! Stored secrets: tenant API tokens, AI provider keys and mail passwords, kept encrypted
//! (docs/decisions.md 7.6 "Stored secrets: design").
//!
//! Envelope encryption: one master key per deployment, read from `ZN_KEY_FILE` ([`keys`]); a data
//! key per tenant, stored only wrapped by the master key; each value sealed with its tenant's data
//! key, bound to its tenant, name, data key version, canonical origins and canonical uses
//! ([`binding`], [`rules`]). One cipher, AES-256-GCM-SIV through aws-lc-rs ([`cipher`]); random key
//! bytes from aws-lc-rs too. Values are write-only: no path here returns one but the open that
//! egress does at send time ([`attach`]).
//!
//! - [`keys`]: the key file, [`keys::keygen`], the [`keys::Wrapper`] trait and the data keys.
//! - [`keyed`]: the derived keys, one per purpose, and their keyed digests.
//! - [`store`]: set, list and delete a tenant's secrets, and the start's key check ([`store::Keys`]).
//! - [`limits`]: the settings (`ZN_KEY_FILE`, `ZN_KEY_VERSION`, `ZN_SECRET_*`).
//!
//! - [`checked`]: the one checked open of a file holding a secret (the key file, the operator
//!   listener's token file).
//! - [`attach`]: what a call job's claim fetches and what its perform hands egress; egress opens a
//!   secret only right before a hop's connection, for one of its bound origins (slice 2).
//!
//! Nothing here derives `Debug` over key material, a value or a sealed value; every such type
//! writes its own (CLAUDE.md rules 11 and 19).
#![forbid(unsafe_code)]

pub mod binding;
pub mod cipher;
pub mod error;
pub mod keyed;
pub mod keys;
pub mod limits;
pub mod rules;
pub mod store;
// ── egress attaches secrets | decisions 7.6 slice 2 ──
pub mod attach;
// ── one checked open for secret files (the key file, the metrics token file) ──
pub mod checked;

pub use cipher::Plain;
pub use error::SecretError;
pub use keyed::{Keyed, Purpose};
pub use keys::{DataKey, MasterKey, Wrapper, keygen};
pub use limits::{Limits, Settings, Version};
pub use rules::{Name, Origin, Origins, Uses};
pub use store::{Keys, NewSecret};
