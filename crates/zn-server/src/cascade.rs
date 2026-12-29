//! The delete job of a delete too big for one request (docs/decisions.md 2.2 "Deletes too big for
//! one request", part 3b step 5b): what a job of each root model relies on ([`edges`]).

pub mod edges;
pub mod job;
pub mod route;
pub mod start;
