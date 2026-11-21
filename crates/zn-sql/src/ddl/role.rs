//! The application role a plan grants table access to.

use std::fmt;

use crate::ident::Ident;

/// Role names Postgres reads as something other than one role in a `GRANT ... TO` clause, even when
/// quoted (`"public"` grants every role), plus the reserved `none`.
const SPECIAL: [&str; 5] = [
    "public",
    "none",
    "current_role",
    "current_user",
    "session_user",
];

/// A role that serves requests (no superuser, no `BYPASSRLS`) and gets DML on every planned table.
/// Never `public`, `none`, `current_role`, `current_user`, `session_user` or a built-in `pg_` role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRole(Ident);

/// `ZN-S340`: the name cannot be the application role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRoleError(pub String);

impl fmt::Display for AppRoleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ZN-S340: {:?} cannot be the application role: Postgres reads it as PUBLIC, a special role \
             or a built-in role; use the role the application connects as (zn_app)",
            self.0
        )
    }
}

impl std::error::Error for AppRoleError {}

impl AppRole {
    /// # Errors
    /// `ZN-S340` when `role` is one of the special or built-in names.
    pub fn new(role: Ident) -> Result<Self, AppRoleError> {
        let name = role.as_str();
        if SPECIAL.contains(&name) || name.starts_with("pg_") {
            return Err(AppRoleError(name.to_owned()));
        }
        Ok(Self(role))
    }

    #[must_use]
    pub fn ident(&self) -> &Ident {
        &self.0
    }
}

impl fmt::Display for AppRole {
    /// Renders quoted, like every identifier.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_and_builtin_roles_are_refused() {
        for name in [
            "public",
            "none",
            "current_role",
            "current_user",
            "session_user",
            "pg_read_all_data",
        ] {
            let role = Ident::new(name).expect("valid identifier");
            let err = AppRole::new(role).expect_err("refused");
            assert!(err.to_string().starts_with("ZN-S340:"), "{err}");
        }
        let app = AppRole::new(Ident::new("zn_app").expect("valid")).expect("accepted");
        assert_eq!(app.to_string(), "\"zn_app\"");
        assert_eq!(app.ident().as_str(), "zn_app");
    }
}
