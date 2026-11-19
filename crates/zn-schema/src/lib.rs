//! Schema planner: compares the installed manifests with new ones and produces ordered, lock-safe
//! DDL operations (rendered by `zn-sql::ddl`) with a risk level for each.
