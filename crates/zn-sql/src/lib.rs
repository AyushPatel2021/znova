//! The only crate that produces SQL text or talks to Postgres.
//!
//! Input is the typed query model in [`query`]; output is a [`query::Statement`] with bound parameters. No other crate
//! may format SQL or hold a Postgres client.

pub mod ddl;
pub mod ident;
pub mod query;

pub use ident::{Ident, IdentError};
