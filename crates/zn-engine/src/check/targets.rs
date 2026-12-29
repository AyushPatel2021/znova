//! A declared set of targets against the table (docs/decisions.md 4.5 part 2): every name from
//! `targets::TARGETS` (`ZN-E564`), never empty and no name twice (`ZN-E565`). One function for every
//! declaration: an action's `targets` now, every later trigger that opens a screen with the same key.
//! Run while the registry is built, so the registry load at install and start refuses what `zn check`
//! refuses.

use super::{Finding, code};
use crate::targets::{self, Targets};

/// The checked set of `declared` (`None`: left out, so `["current"]`), written by `module` in the
/// declaration at `at` (its pointer; findings point at its `targets` key, built only for a finding,
/// so a declaration without targets allocates nothing). Each refusal is a finding; a refused
/// declaration answers the default, which nothing uses since an error finding stops the load.
pub(crate) fn declared(
    module: &str,
    declared: Option<&[String]>,
    at: &str,
    findings: &mut Vec<Finding>,
) -> Targets {
    let Some(names) = declared else {
        return Targets::default();
    };
    if names.is_empty() {
        findings.push(
            Finding::error(
                code::TARGETS_SET,
                module,
                format!("{at}/targets"),
                "targets is empty",
            )
            .fix(format!(
                "name one target or several, the default first ({}), or leave targets out for current",
                targets::names()
            )),
        );
        return Targets::default();
    }
    let mut checked: Vec<&'static str> = Vec::with_capacity(names.len());
    let mut refused = false;
    for (j, name) in names.iter().enumerate() {
        let Some(entry) = targets::target(name) else {
            findings.push(
                Finding::error(
                    code::TARGET_NAME,
                    module,
                    format!("{at}/targets/{j}"),
                    format!("{name:?} is not a target"),
                )
                .fix(format!("use one of {}", targets::names())),
            );
            refused = true;
            continue;
        };
        if checked.contains(&entry.name) {
            findings.push(
                Finding::error(
                    code::TARGETS_SET,
                    module,
                    format!("{at}/targets/{j}"),
                    format!("targets names {name:?} twice"),
                )
                .fix("name each target once, the default first"),
            );
            refused = true;
            continue;
        }
        checked.push(entry.name);
    }
    if refused {
        Targets::default()
    } else {
        Targets::checked(checked)
    }
}

#[cfg(test)]
mod tests {
    use super::declared;
    use crate::check::{Finding, code};
    use crate::targets::TARGETS;

    fn judge(names: Option<&[&str]>) -> (Vec<&'static str>, Vec<Finding>) {
        let owned: Option<Vec<String>> = names.map(|n| n.iter().map(|s| (*s).to_owned()).collect());
        let mut findings = Vec::new();
        let t = declared(
            "sales",
            owned.as_deref(),
            "/models/0/actions/0",
            &mut findings,
        );
        (t.iter().collect(), findings)
    }

    fn codes(findings: &[Finding]) -> Vec<(&'static str, &str)> {
        findings
            .iter()
            .map(|f| (f.code, f.pointer.as_str()))
            .collect()
    }

    #[test]
    fn each_target_alone_passes() {
        for t in TARGETS {
            let (set, findings) = judge(Some(&[t.name]));
            assert_eq!(findings, Vec::new(), "{}", t.name);
            assert_eq!(set, [t.name]);
        }
    }

    #[test]
    fn left_out_is_current() {
        let (set, findings) = judge(None);
        assert_eq!(findings, Vec::new());
        assert_eq!(set, ["current"]);
    }

    #[test]
    fn a_list_keeps_its_order_with_the_first_as_default() {
        let mut findings = Vec::new();
        let names = ["current".to_owned(), "pane".to_owned()];
        let t = declared("sales", Some(&names), "/x", &mut findings);
        assert_eq!(findings, Vec::new());
        assert_eq!(t.default_target(), "current");
        assert!(t.allows("current") && t.allows("pane"));
        for other in ["new", "main", "fullscreen", "inline"] {
            assert!(!t.allows(other), "{other}");
        }
        let (set, _) = judge(Some(&["new"]));
        assert_eq!(set, ["new"]);
        let (set, _) = judge(Some(&[
            "inline",
            "pane",
            "current",
            "new",
            "main",
            "fullscreen",
        ]));
        assert_eq!(
            set,
            ["inline", "pane", "current", "new", "main", "fullscreen"]
        );
    }

    #[test]
    fn an_unknown_name_is_e564_listing_the_targets() {
        for miss in ["nope", "Current", "dialog", ""] {
            let (set, findings) = judge(Some(&["current", miss]));
            assert_eq!(
                codes(&findings),
                [(code::TARGET_NAME, "/models/0/actions/0/targets/1")],
                "{miss:?}"
            );
            assert_eq!(set, ["current"], "a refused set answers the default");
            let finding = &findings[0];
            assert_eq!(finding.module, "sales");
            assert!(
                finding.message.contains(&format!("{miss:?}")),
                "{}",
                finding.message
            );
            assert_eq!(
                finding.fix.as_deref(),
                Some("use one of current, new, main, pane, fullscreen, inline")
            );
        }
    }

    #[test]
    fn empty_or_repeated_is_e565() {
        let (set, findings) = judge(Some(&[]));
        assert_eq!(
            codes(&findings),
            [(code::TARGETS_SET, "/models/0/actions/0/targets")]
        );
        assert_eq!(set, ["current"]);
        let (set, findings) = judge(Some(&["pane", "pane"]));
        assert_eq!(
            codes(&findings),
            [(code::TARGETS_SET, "/models/0/actions/0/targets/1")]
        );
        assert_eq!(set, ["current"]);
        assert!(
            findings[0].message.contains("\"pane\" twice"),
            "{}",
            findings[0].message
        );
    }

    #[test]
    fn every_refusal_of_one_list_is_reported() {
        let (_, findings) = judge(Some(&["pane", "nope", "pane", "Pane"]));
        assert_eq!(
            codes(&findings),
            [
                (code::TARGET_NAME, "/models/0/actions/0/targets/1"),
                (code::TARGETS_SET, "/models/0/actions/0/targets/2"),
                (code::TARGET_NAME, "/models/0/actions/0/targets/3"),
            ]
        );
    }
}
