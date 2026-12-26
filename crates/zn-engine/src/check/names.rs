//! Small name and version grammars shared by the checks.

/// `snake_case`: lowercase words of letters and digits joined by single underscores, starting with a
/// letter. No leading, trailing or doubled underscore, so `__` stays free for derived physical names.
pub(crate) fn is_snake(s: &str) -> bool {
    let mut words = s.split('_');
    let first_ok = words
        .next()
        .and_then(|w| w.chars().next())
        .is_some_and(|c| c.is_ascii_lowercase());
    first_ok
        && s.split('_').all(|w| {
            !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// `MAJOR.MINOR.PATCH` with an optional `-pre` and `+build`, numbers without leading zeros.
pub(crate) fn is_semver(s: &str) -> bool {
    let (core, build) = s.split_once('+').unwrap_or((s, ""));
    let (core, pre) = core.split_once('-').unwrap_or((core, ""));
    let tag_ok = |t: &str| {
        t.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| is_number(p))
        && (pre.is_empty() || tag_ok(pre))
        && (build.is_empty() || tag_ok(build))
        && !(s.contains('-') && pre.is_empty())
        && !(s.contains('+') && build.is_empty())
}

fn is_number(p: &str) -> bool {
    !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))
}

/// A range of framework versions: `*`, or comparators separated by spaces, each an optional operator
/// (`^ ~ = > >= < <=`) and a version of one to three numbers (`^0.1`, `>=0.1.2 <0.3`).
pub(crate) fn is_version_range(s: &str) -> bool {
    if s == "*" {
        return true;
    }
    let mut any = false;
    for comparator in s.split(' ') {
        any = true;
        let version = [">=", "<=", "^", "~", "=", ">", "<"]
            .iter()
            .find_map(|op| comparator.strip_prefix(op))
            .unwrap_or(comparator);
        let parts: Vec<&str> = version.split('.').collect();
        if parts.is_empty() || parts.len() > 3 || !parts.iter().all(|p| is_number(p)) {
            return false;
        }
    }
    any
}

/// A JavaScript export name: `[A-Za-z_$][A-Za-z0-9_$]*`.
pub(crate) fn is_js_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// `<module>:<name>` split into its parts when both are `snake_case`.
pub(crate) fn scoped(id: &str) -> Option<(&str, &str)> {
    let (module, name) = id.split_once(':')?;
    (is_snake(module) && is_snake(name)).then_some((module, name))
}

/// `a, b, c`, or `(none)` for an empty list, for fix texts.
pub(crate) fn list<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> String {
    let mut all: Vec<String> = names.into_iter().map(|s| s.as_ref().to_owned()).collect();
    all.sort();
    all.dedup();
    if all.is_empty() {
        "(none)".to_owned()
    } else {
        all.join(", ")
    }
}

/// Text written for people (labels, help) must not be blank.
pub(crate) fn is_blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// A view's file name (`views/<name>.vue`, docs/decisions.md 4.2 part 11.1): `snake_case` of at
/// most 63 bytes, or up to 70 for a generated view's name (a 63-byte entity and `_list`, `_form` or
/// `_search`), so the owner can always write that view.
pub(crate) fn is_view_name(name: &str) -> bool {
    const ENTITY_MAX: usize = 63;
    let generated = ["_list", "_form", "_search"]
        .iter()
        .any(|s| name.strip_suffix(s).is_some_and(|e| e.len() <= ENTITY_MAX));
    is_snake(name) && (name.len() <= ENTITY_MAX || generated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_case() {
        for ok in ["a", "order_line", "x2", "country_be"] {
            assert!(is_snake(ok), "{ok}");
        }
        for bad in ["", "_a", "a_", "a__b", "A", "2a", "a-b", "a:b"] {
            assert!(!is_snake(bad), "{bad}");
        }
    }

    #[test]
    fn semver() {
        for ok in ["0.1.0", "1.20.3", "1.0.0-rc.1", "1.0.0+b7", "1.0.0-a-b+c"] {
            assert!(is_semver(ok), "{ok}");
        }
        for bad in [
            "1.0",
            "01.0.0",
            "1.0.0-",
            "1.0.0+",
            "a.b.c",
            "1.0.0-a..b",
            "",
        ] {
            assert!(!is_semver(bad), "{bad}");
        }
    }

    #[test]
    fn ranges() {
        for ok in ["*", "^0.1", "~1.2.3", ">=0.1 <0.3", "1", "=0.1.0"] {
            assert!(is_version_range(ok), "{ok}");
        }
        for bad in ["", "^", "^0.1.2.3", ">=a", "^0.1  <1", "^01"] {
            assert!(!is_version_range(bad), "{bad}");
        }
    }

    #[test]
    fn view_names_run_to_63_bytes_or_70_for_a_generated_name() {
        let entity = format!("a{}", "b".repeat(62));
        assert!(is_view_name("order_board") && is_view_name(&entity));
        assert!(
            !is_view_name(&format!("{entity}c")),
            "64 bytes, not a generated name"
        );
        for suffix in ["_list", "_form", "_search"] {
            assert!(is_view_name(&format!("{entity}{suffix}")), "{suffix}");
            assert!(
                !is_view_name(&format!("{entity}c{suffix}")),
                "a 64-byte entity{suffix}"
            );
        }
        assert!(!is_view_name(&format!("{entity}_lists")));
        assert!(!is_view_name("Order") && !is_view_name("order__board") && !is_view_name(""));
    }

    #[test]
    fn js_idents_scopes_lists_and_blanks() {
        assert!(is_js_ident("computeTotal") && is_js_ident("$x") && is_js_ident("_y1"));
        assert!(!is_js_ident("") && !is_js_ident("1a") && !is_js_ident("a-b"));
        assert_eq!(scoped("sales:order"), Some(("sales", "order")));
        assert_eq!(scoped("sales"), None);
        assert_eq!(scoped("Sales:order"), None);
        assert_eq!(list(["b", "a", "b"]), "a, b");
        assert_eq!(list(Vec::<String>::new()), "(none)");
        assert!(is_blank(" \t") && !is_blank("x"));
    }
}
