//! What the control connection's role reaches ([`Control::role`]; docs/decisions.md 7.1 "The
//! control connection runs as the control role alone"): the pool role's facts ([`crate::db::ROLE`])
//! and, for the control role only, whether it is a member of the application role and the first
//! object outside its own set, the control relations, it holds any right on (docs/decisions.md 7.1
//! "Own sets, not lists of what is refused"). The pool role's facts include the first
//! table append-only for the control role it may change rows of ([`crate::append_only`]) and the
//! first table it may attach a trigger to, and the first default privilege that would give it such
//! a right on a later table. The tenant policy keys on the session setting `zn.tenant_id`, which
//! any role may set, so a control role reaching a tenant table, or a view an owner made over one,
//! could read every tenant's rows from the unauthenticated host-lookup path.
//!
//! [`Control::role`]: super::Control::role

use super::isolation::{CONTROL_RELATIONS, control_own, functions, outside};
use super::stmt;
use crate::append_only::{Holder, listed};
use crate::db::{PoolRole, pool_role, role_sql};
use crate::ddl::{AppRole, TENANT_POLICY};
use crate::error::DbError;
use crate::query::{Statement, Value};

/// The application role, when the connected role is a member of it in any way (with or without
/// `INHERIT` or `SET`): `$1` its name.
const APP_MEMBER: &str = "(SELECT m.rolname::text FROM pg_roles AS m \
     WHERE m.rolname = $1::text AND pg_has_role(current_user, m.oid, 'MEMBER'))";

/// The control connection's role, as [`PoolRole`] judges a pool's, and what it reaches of the
/// tenants' rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRole {
    /// The connected role, its login role and its way out of row-level security, if any.
    pub role: PoolRole,
    /// The application role's name when the connected role is a member of it (or is it).
    pub app_member: Option<String>,
    /// The first object (`table t`, `view v`, `sequence s`, `function f(integer)`) outside the
    /// control relations ([`CONTROL_RELATIONS`]) on which the role, a role it is a member of, or
    /// `PUBLIC` holds a right ([`outside`]).
    pub outside: Option<String>,
}

/// The one statement of [`Control::role`](super::Control::role): the pool role's columns
/// ([`role_sql`], the control role's append-only tables bound at `$3`, the tenant policy at `$2`),
/// then [`APP_MEMBER`] and the first object outside its own set ([`outside`] over the control
/// relations bound at `$4`, with its functions, none, at `$5`, and whether marks count at `$6`).
pub(super) fn statement(app_role: &AppRole, newer: bool) -> Statement {
    stmt(
        &format!(
            "SELECT q.*, {APP_MEMBER}, {} FROM ({}) AS q",
            outside("current_user", "", &control_own(4), 5, 6),
            role_sql(3, 2, Holder::Control)
        ),
        vec![
            Value::Text(app_role.ident().as_str().to_owned()),
            Value::Text(TENANT_POLICY.to_owned()),
            Value::Json(listed(Holder::Control)),
            Value::Json(serde_json::json!(CONTROL_RELATIONS)),
            Value::Json(serde_json::json!(functions(Holder::Control))),
            Value::Bool(newer),
        ],
    )
}

/// The [`ControlRole`] in the rows of [`statement`].
///
/// # Errors
/// `ZN-S322` when the answer has another shape.
pub(super) fn control_role(rows: &[Vec<Option<Value>>]) -> Result<ControlRole, DbError> {
    let text = |v: &Option<Value>| match v {
        Some(Value::Text(t)) => Some(t.clone()),
        _ => None,
    };
    match rows.first().map(Vec::as_slice) {
        Some([pool @ .., app, object]) if pool.len() == 11 => Ok(ControlRole {
            role: pool_role(&[pool.to_vec()])?,
            app_member: text(app),
            outside: text(object),
        }),
        _ => Err(DbError::Decode(
            "the control role has no row of thirteen columns".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;

    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn row(app: Option<&str>, object: Option<&str>) -> Vec<Option<Value>> {
        vec![
            Some(Value::Text("zn_control".into())),
            Some(Value::Bool(false)),
            Some(Value::Bool(false)),
            Some(Value::Text("zn_control".into())),
            None,
            Some(Value::Bool(false)),
            None,
            None,
            None,
            None,
            None,
            app.map(|a| Value::Text(a.into())),
            object.map(|t| Value::Text(t.into())),
        ]
    }

    #[test]
    fn the_statement_extends_the_pool_role_read_with_two_bound_names_and_three_lists() -> Result {
        let st = statement(&AppRole::new(Ident::new("zn_app")?)?, true);
        assert!(
            st.sql.starts_with("SELECT q.*, (SELECT m.rolname"),
            "{}",
            st.sql
        );
        assert!(
            st.sql
                .ends_with(&format!("FROM ({}) AS q", role_sql(3, 2, Holder::Control))),
            "{}",
            st.sql
        );
        assert_eq!(
            st.params,
            [
                Some(Value::Text("zn_app".into())),
                Some(Value::Text(TENANT_POLICY.into())),
                Some(Value::Json(serde_json::json!([
                    { "table": "zn_secret_check", "read_only": false }
                ]))),
                Some(Value::Json(serde_json::json!(CONTROL_RELATIONS))),
                Some(Value::Json(serde_json::json!([]))),
                Some(Value::Bool(true))
            ]
        );
        assert!(
            st.sql
                .contains(&outside("current_user", "", &control_own(4), 5, 6)),
            "{}",
            st.sql
        );
        Ok(())
    }

    #[test]
    fn a_row_reads_as_the_role_and_what_it_reaches() -> Result {
        let alone = control_role(&[row(None, None)])?;
        assert_eq!(alone.role.name, "zn_control");
        assert_eq!((alone.app_member, alone.outside), (None, None));
        let reaching = control_role(&[row(Some("zn_app"), Some("view orders_all"))])?;
        assert_eq!(reaching.app_member.as_deref(), Some("zn_app"));
        assert_eq!(reaching.outside.as_deref(), Some("view orders_all"));
        assert_eq!(reaching.role.append_only, None);
        let mut writable = row(None, None);
        writable[7] = Some(Value::Text("zn_secret_check".into()));
        let writable = control_role(&[writable])?;
        assert_eq!(
            writable.role.append_only.as_deref(),
            Some("zn_secret_check")
        );
        assert_eq!(writable.outside, None);
        let mut truncating = row(None, None);
        truncating[8] = Some(Value::Text("\"orders\"".into()));
        let truncating = control_role(&[truncating])?;
        assert_eq!(
            truncating.role.tenant_truncate.as_deref(),
            Some("\"orders\"")
        );
        assert_eq!(truncating.role.append_only, None);
        let mut trigger = row(None, None);
        trigger[9] = Some(Value::Text("zn_secret_check".into()));
        let trigger = control_role(&[trigger])?;
        assert_eq!(trigger.role.trigger.as_deref(), Some("zn_secret_check"));
        assert_eq!(
            (trigger.role.append_only, trigger.role.tenant_truncate),
            (None, None)
        );
        let mut default = row(None, None);
        default[10] = Some(Value::Text("ALTER DEFAULT PRIVILEGES REVOKE".into()));
        let default = control_role(&[default])?;
        assert_eq!(
            default.role.default_grant.as_deref(),
            Some("ALTER DEFAULT PRIVILEGES REVOKE")
        );
        assert_eq!((default.role.trigger, default.app_member), (None, None));
        Ok(())
    }

    #[test]
    fn another_shape_is_refused() {
        assert!(control_role(&[]).is_err(), "no row");
        let mut short = row(None, None);
        short.pop();
        assert!(control_role(&[short]).is_err(), "twelve columns");
        let mut bad = row(None, None);
        bad[1] = Some(Value::Text("t".into()));
        assert!(
            control_role(&[bad]).is_err(),
            "the pool role's columns are checked"
        );
    }
}
