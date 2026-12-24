//! Who runs a `zn` command, as every audit record and stored secret names them (docs/decisions.md
//! 7.7 "One operator format"): `<$USER> on <host name>`, `unknown` for an unset or empty `$USER`,
//! so no command needs the variable, and a control or invisible character refused (`ZN-C711`),
//! since it could forge a line of the record.

use crate::Env;
use crate::error::CliError;
use crate::tenant::bootstrap::hostname;
use crate::tenant::release::plain;

/// The operator: `$USER` trimmed (`unknown` when unset or empty), ` on `, this machine's name.
///
/// # Errors
/// `ZN-C711` for a control or invisible character in `$USER`.
pub(crate) fn operator(env: &Env) -> Result<String, CliError> {
    let user = env.var("USER").unwrap_or_default();
    let user = match user.trim() {
        "" => "unknown",
        named => named,
    };
    plain("operator ($USER)", user)?;
    Ok(format!("{user} on {}", hostname()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn env(user: Option<&str>) -> Env {
        let vars: BTreeMap<String, String> = user
            .map(|u| ("USER".to_owned(), u.to_owned()))
            .into_iter()
            .collect();
        Env::new(std::env::temp_dir(), vars)
    }

    #[test]
    fn the_operator_is_user_on_host_and_never_required() {
        let host = hostname();
        let named = operator(&env(Some(" ops "))).map_err(|e| e.code());
        assert_eq!(named, Ok(format!("ops on {host}")));
        for unset in [None, Some(""), Some("  ")] {
            let got = operator(&env(unset)).map_err(|e| e.code());
            assert_eq!(got, Ok(format!("unknown on {host}")), "{unset:?}");
        }
        let forged = operator(&env(Some("ops\nreleased by nobody"))).map_err(|e| e.code());
        assert_eq!(forged, Err("ZN-C711"));
    }
}
