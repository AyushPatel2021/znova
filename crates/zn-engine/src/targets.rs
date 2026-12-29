//! Where an opened screen appears (docs/decisions.md 4.5): the table of target names an action (and
//! later every trigger that opens a screen) declares, and the checked set it declares. Names are owned
//! values checked against [`TARGETS`] by name, never a closed serde enum, so a later target joins as
//! an entry. The SDK holds the same names in `packages/sdk/src/targets.ts`; a test below reads that
//! file and fails when the two lists differ.

/// One target: its name, the version of its meaning, and whether it needs a calling view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetEntry {
    /// The word a declaration names.
    pub name: &'static str,
    /// Raised when the meaning of the target changes.
    pub version: u32,
    /// The target shows only inside a calling view (`inline`): from the API, a launcher hit or a menu
    /// entry the client falls back to the next declared target (decisions 4.5 part 4).
    pub in_view: bool,
}

/// Every target, in the order the decisions list them.
pub const TARGETS: &[TargetEntry] = &[
    // In the screen in front, adding a crumb.
    TargetEntry {
        name: "current",
        version: 1,
        in_view: false,
    },
    // A dialog over the screen; closing it returns to the screen.
    TargetEntry {
        name: "new",
        version: 1,
        in_view: false,
    },
    // A new root, replacing the crumb trail.
    TargetEntry {
        name: "main",
        version: 1,
        in_view: false,
    },
    // A docked pane beside the main one.
    TargetEntry {
        name: "pane",
        version: 1,
        in_view: false,
    },
    // The screen alone, the shell stepped away.
    TargetEntry {
        name: "fullscreen",
        version: 1,
        in_view: false,
    },
    // Inside the calling view, in place.
    TargetEntry {
        name: "inline",
        version: 1,
        in_view: true,
    },
];

/// What a declaration that names no target means (owner, 2026-12-29).
pub const DEFAULT_TARGET: &str = "current";

/// The table's entry named `name`, matched exactly (`Current` is no target).
#[must_use]
pub fn target(name: &str) -> Option<&'static TargetEntry> {
    TARGETS.iter().find(|t| t.name == name)
}

/// Every target name, joined for a message or a fix.
#[must_use]
pub fn names() -> String {
    TARGETS
        .iter()
        .map(|t| t.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A declared set of targets, checked: never empty, no name twice, every name from [`TARGETS`]. The
/// first is the default, every one is allowed, and the order is the client's fallback order. Built only
/// by `check::targets` (and [`Targets::default`] for a declaration left out), so no unchecked list exists
/// past the check. A declaration left out borrows a static one-name set, so the registry load
/// allocates nothing for an action that declares no targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Targets(std::borrow::Cow<'static, [&'static str]>);

impl Targets {
    /// The checked names, in declared order; `names` is never empty (the check's contract).
    pub(crate) fn checked(names: Vec<&'static str>) -> Self {
        Self(std::borrow::Cow::Owned(names))
    }

    /// The target that applies when neither the answer nor the trigger picks one.
    #[must_use]
    pub fn default_target(&self) -> &'static str {
        self.0.first().copied().unwrap_or(DEFAULT_TARGET)
    }

    /// Whether the declaration allows `name`; an unknown name is in no set.
    #[must_use]
    pub fn allows(&self, name: &str) -> bool {
        self.0.contains(&name)
    }

    /// The names in declared order: the default first, then the fallback order.
    pub fn iter(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.iter().copied()
    }
}

impl Default for Targets {
    /// A declaration left out: `["current"]`.
    fn default() -> Self {
        Self(std::borrow::Cow::Borrowed(&[DEFAULT_TARGET]))
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_TARGET, TARGETS, Targets, names, target};

    #[test]
    fn the_table_holds_six_distinct_lowercase_names() {
        let listed: Vec<&str> = TARGETS.iter().map(|t| t.name).collect();
        assert_eq!(
            listed,
            ["current", "new", "main", "pane", "fullscreen", "inline"]
        );
        for t in TARGETS {
            assert!(t.name.bytes().all(|b| b.is_ascii_lowercase()), "{}", t.name);
            assert_eq!(t.version, 1, "{}", t.name);
            assert_eq!(t.in_view, t.name == "inline", "{}", t.name);
        }
        assert!(target(DEFAULT_TARGET).is_some());
        assert_eq!(names(), "current, new, main, pane, fullscreen, inline");
    }

    #[test]
    fn lookup_is_exact() {
        assert_eq!(target("pane").map(|t| t.name), Some("pane"));
        for miss in [
            "Current",
            "PANE",
            " pane",
            "pane ",
            "",
            "dialog",
            "current,new",
        ] {
            assert!(target(miss).is_none(), "{miss:?}");
        }
    }

    #[test]
    fn a_declaration_left_out_is_current_alone() {
        let t = Targets::default();
        assert_eq!(t.default_target(), "current");
        assert!(t.allows("current"));
        assert!(!t.allows("pane"));
        assert_eq!(t.iter().collect::<Vec<_>>(), ["current"]);
    }

    #[test]
    fn a_checked_set_keeps_its_order_and_allows_only_its_names() {
        let t = Targets::checked(vec!["new", "current"]);
        assert_eq!(t.default_target(), "new");
        assert_eq!(t.iter().collect::<Vec<_>>(), ["new", "current"]);
        assert!(t.allows("new") && t.allows("current"));
        for other in ["pane", "main", "fullscreen", "inline", "nope", "New"] {
            assert!(!t.allows(other), "{other}");
        }
    }

    /// The SDK's mirror names the same targets in the same order (decisions 4.5 part 1): read from
    /// `packages/sdk/src/targets.ts`, every string literal of its `TARGET_NAMES` list.
    #[test]
    fn the_sdk_mirror_names_the_same_targets() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/sdk/src/targets.ts"
        );
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let start = text
            .find("export const TARGET_NAMES = Object.freeze([")
            .unwrap_or_else(|| panic!("{path} declares no TARGET_NAMES list"));
        let rest = &text[start..];
        let list = &rest[rest.find('[').unwrap_or(0) + 1..rest.find(']').unwrap_or(0)];
        let sdk: Vec<&str> = list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_matches('"'))
            .collect();
        let ours: Vec<&str> = TARGETS.iter().map(|t| t.name).collect();
        assert_eq!(
            sdk, ours,
            "packages/sdk/src/targets.ts differs from TARGETS"
        );
    }
}
