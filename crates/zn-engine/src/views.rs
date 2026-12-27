//! The views pipeline in zn-engine (docs/decisions.md 4.4): the ids of a view file's elements
//! ([`ids`]), the element policy of one element ([`policy`]) and the merge of a view with every patch
//! of the module set ([`merge`]). `zn check` runs them (`check::view_tree`, `check::view_patches`) at
//! `zn check`, at install and at every start.

pub mod ids;
pub mod merge;
pub mod policy;
