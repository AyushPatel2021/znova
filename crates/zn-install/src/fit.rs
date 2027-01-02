//! Whether a server may serve the installed schema without migrating (`ZN_MIGRATE_ON_START=off`,
//! docs/decisions.md section 5 "Migrations run outside server startup"): the executor's own rules for
//! a start, read from the releases the server's one statement returned, with nothing applied.

use std::fmt;

use zn_engine::manifest::Manifest;
use zn_sql::control::Release;

use crate::apply::{from_rows, versions};
use crate::error::InstallError;
use crate::release::State;

/// How the installed schema fits a release's modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    /// The settled release is this target.
    Same,
    /// The settled release is a newer one of the same modules (the target only lowers versions): an
    /// older release serving during a rolling deploy, against a schema that still holds what it needs.
    Older,
    /// Not servable until `zn migrate` runs.
    Behind(Behind),
}

/// Why the installed schema does not fit yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Behind {
    /// Framework migrations this binary knows are not applied (their ids, in order).
    Framework(Vec<String>),
    /// No schema release is recorded: the modules were never installed.
    Nothing,
    /// The release toward this target is still expanding: a run is in progress or stopped part way.
    Expanding { release: i64 },
    /// A run toward another target stopped part way, and the settled release is neither this target
    /// nor a newer one.
    Unfinished { release: i64 },
    /// The target drops installed modules.
    Removed(Vec<String>),
    /// The target lowers these modules' versions while raising others.
    Lowered(Vec<String>),
    /// The target is not installed yet (new modules, higher versions or changed manifests).
    Target,
    /// The target's release is recorded but a migration run still holds the lock: its data half
    /// (recompute, shipped data) may not have reached every tenant yet. Never returned by [`fit`]:
    /// the caller adds it when the lock is held and the fit is [`Fit::Same`].
    Running,
}

impl fmt::Display for Behind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Framework(ids) => write!(
                f,
                "{} framework migration(s) are not applied ({})",
                ids.len(),
                ids.join(", ")
            ),
            Self::Nothing => f.write_str("no module is installed"),
            Self::Expanding { release } => write!(
                f,
                "schema release {release} toward this release is still being applied"
            ),
            Self::Unfinished { release } => write!(
                f,
                "schema release {release} toward another release stopped part way"
            ),
            Self::Removed(modules) => write!(
                f,
                "this release drops installed modules ({})",
                modules.join(", ")
            ),
            Self::Lowered(modules) => write!(
                f,
                "this release lowers the version of {} while raising others",
                modules.join(", ")
            ),
            Self::Target => f.write_str("this release's modules are not installed yet"),
            Self::Running => f.write_str(
                "a migration run holds the migration lock; its data steps may not have reached \
                 every tenant yet",
            ),
        }
    }
}

/// How the installed schema, the newest releases `latest` (newest first, at most three, as
/// `zn_sql::control::Control::schema_version` reads them), fits `target`, the modules on the module
/// path; with the state served against (the settled release's; empty when none). The same rules as
/// the executor's start without a downgrade: a release in progress toward another target still
/// serves the settled target or an older one.
///
/// # Errors
/// `ZN-M080` for a release state this code cannot read.
pub fn fit(latest: Vec<Release>, target: &[Manifest]) -> Result<(Fit, State), InstallError> {
    let r = from_rows(latest)?;
    let compared = versions(&r.state.installed, target);
    let only_lower =
        compared.removed.is_empty() && compared.higher.is_empty() && !compared.lower.is_empty();
    let fit = if let Some(newer) = &r.expanding {
        if newer.state.target == target {
            Fit::Behind(Behind::Expanding { release: newer.id })
        } else if r.settled.is_some() && r.state.target == target {
            Fit::Same
        } else if r.settled.is_some() && only_lower {
            Fit::Older
        } else {
            Fit::Behind(Behind::Unfinished { release: newer.id })
        }
    } else if r.settled.is_none() {
        Fit::Behind(Behind::Nothing)
    } else if r.state.target == target {
        Fit::Same
    } else if !compared.removed.is_empty() {
        Fit::Behind(Behind::Removed(compared.removed))
    } else if only_lower {
        Fit::Older
    } else if !compared.lower.is_empty() {
        Fit::Behind(Behind::Lowered(compared.lower))
    } else {
        Fit::Behind(Behind::Target)
    };
    Ok((fit, r.state))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zn_sql::control::ReleasePhase;

    use super::*;

    fn manifest(name: &str, version: &str) -> Manifest {
        serde_json::from_value(json!({
            "format": 1,
            "module": {"name": name, "version": version, "framework": "^0.1", "label": "Mod",
                       "summary": "Mod"}
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn release(id: i64, phase: ReleasePhase, target: &[Manifest]) -> Release {
        let state = State {
            target: target.to_vec(),
            installed: target.to_vec(),
            ..State::default()
        };
        Release {
            id,
            phase,
            plan_sha256: String::new(),
            state: state.to_json().unwrap_or_else(|e| panic!("{e}")),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
        }
    }

    fn of(latest: Vec<Release>, target: &[Manifest]) -> Fit {
        fit(latest, target).map_or_else(|e| panic!("{e}"), |(f, _)| f)
    }

    #[test]
    fn the_installed_target_or_an_older_one_serves() {
        let v1 = [manifest("shop", "1.0.0"), manifest("mail", "1.0.0")];
        let v2 = [manifest("shop", "1.1.0"), manifest("mail", "1.0.0")];
        let settled = |t: &[Manifest]| vec![release(1, ReleasePhase::Expanded, t)];
        assert_eq!(of(settled(&v1), &v1), Fit::Same);
        assert_eq!(
            of(vec![release(1, ReleasePhase::Contracted, &v1)], &v1),
            Fit::Same
        );
        assert_eq!(of(settled(&v2), &v1), Fit::Older, "a rolling deploy");
        assert_eq!(of(settled(&v1), &v2), Fit::Behind(Behind::Target));
        assert_eq!(of(vec![], &v1), Fit::Behind(Behind::Nothing));
        assert_eq!(of(vec![], &[]), Fit::Behind(Behind::Nothing));
        assert_eq!(
            of(settled(&v1), &v1[..1]),
            Fit::Behind(Behind::Removed(vec!["mail".to_owned()]))
        );
        let mixed = [manifest("shop", "0.9.0"), manifest("mail", "1.2.0")];
        assert_eq!(
            of(settled(&v1), &mixed),
            Fit::Behind(Behind::Lowered(vec!["shop".to_owned()]))
        );
        let (_, state) = fit(settled(&v2), &v1).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(state.target, v2, "served against the installed state");
    }

    #[test]
    fn a_release_in_progress_waits_unless_the_settled_one_serves() {
        let v1 = [manifest("shop", "1.0.0")];
        let v2 = [manifest("shop", "1.1.0")];
        let v3 = [manifest("shop", "1.2.0")];
        let going = |t: &[Manifest]| {
            vec![
                release(2, ReleasePhase::Expanding, t),
                release(1, ReleasePhase::Expanded, &v2),
            ]
        };
        assert_eq!(
            of(going(&v3), &v3),
            Fit::Behind(Behind::Expanding { release: 2 })
        );
        assert_eq!(of(going(&v3), &v2), Fit::Same, "the settled target");
        assert_eq!(of(going(&v3), &v1), Fit::Older);
        assert_eq!(
            of(going(&v1), &v3),
            Fit::Behind(Behind::Unfinished { release: 2 })
        );
        assert_eq!(
            of(vec![release(1, ReleasePhase::Expanding, &v3)], &v2),
            Fit::Behind(Behind::Unfinished { release: 1 }),
            "nothing settled"
        );
    }

    #[test]
    fn every_reason_reads_plainly_and_a_bad_state_is_refused() {
        let all = [
            (
                Behind::Framework(vec!["a".to_owned(), "b".to_owned()]),
                "2 framework migration(s) are not applied (a, b)",
            ),
            (Behind::Nothing, "no module is installed"),
            (Behind::Expanding { release: 3 }, "schema release 3 toward"),
            (
                Behind::Unfinished { release: 4 },
                "schema release 4 toward another",
            ),
            (
                Behind::Removed(vec!["m".to_owned()]),
                "drops installed modules (m)",
            ),
            (
                Behind::Lowered(vec!["m".to_owned()]),
                "lowers the version of m",
            ),
            (Behind::Target, "not installed yet"),
            (Behind::Running, "holds the migration lock"),
        ];
        for (b, text) in all {
            assert!(b.to_string().contains(text), "{b}");
        }
        let bad = Release {
            id: 1,
            phase: ReleasePhase::Expanded,
            plan_sha256: String::new(),
            state: json!({"nope": 1}),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
        };
        assert!(fit(vec![bad], &[]).is_err());
    }

    /// A newer release's state holds keys this release does not build (docs/decisions.md 4.2 part 11.3): it is
    /// still read, serves as [`Fit::Older`] and is written back with every value as it was.
    #[test]
    fn a_newer_state_with_keys_not_built_yet_is_read_and_written_back() {
        let value = json!([{"name": "rule", "where": ["id", "=", {"$row": "product"}], "take": 1}]);
        let action = json!({
            "name": "confirm", "label": "Confirm", "help": "Confirms orders", "function": "run",
            "ai": "confirm", "records": "many", "points": value, "runs": value, "batch": {"of": [true]},
            "finds": value, "then": value, "changes": {"shop:line": {"set": ["price"]}},
            "splits": false, "files": {"reads": ["scan"]}, "form": value,
            "params": [{"name": "payer", "label": "Payer", "help": "Who pays",
                        "type": {"kind": "int"}, "fits": ["$as", "payer"]}]
        });
        let compute = json!({"function": "sum", "depends": ["price"], "points": value,
                             "zones": true});
        let newer = json!({
            "format": 1,
            "module": {"name": "shop", "version": "1.1.0", "framework": "^0.1", "label": "Shop",
                       "summary": "Shop"},
            "models": [{
                "id": "shop:order", "stable_id": 1, "label": "Order", "help": "An order",
                "fields": [{"name": "total", "stable_id": 1, "label": "Total", "help": "Sum",
                            "type": {"kind": "int"}, "compute": compute, "fits": value,
                            "default_reads": ["product.price"]},
                           {"name": "scan", "stable_id": 2, "label": "Scan", "help": "The paper order",
                            "type": {"kind": "file", "encodings": ["iso-8859-1"]}}],
                "constraints": [{"kind": "logic", "name": "limit", "function": "limit",
                                 "depends": ["total"], "message": "Too much", "finds": value}],
                "actions": [action],
                "points": value, "guards": value
            }],
            "extensions": [{
                "target": "mail:message", "fields": [],
                "constraints": value, "overrides": value, "fills": value, "guards": value,
                "steps": [{"after": "send", "runAs": "shop:clerk", "then": null}],
                "fits": {"payer": value}
            }],
            "schedules": [{"name": "nightly", "label": "Nightly", "help": "Every night",
                           "cron": "0 2 * * *", "function": "run", "run_as": "shop:clerk",
                           "runs": value, "finds": value, "then": value, "changes": {"shop:line": {}},
                           "splits": value, "files": {"writes": ["scan"]}}],
            "field_access": value, "migrations": value
        });
        let state = json!({
            "target": [newer], "installed": [newer], "retired_models": [], "retired_fields": [],
            "tables": [], "columns": []
        });
        let recorded = Release {
            id: 2,
            phase: ReleasePhase::Expanded,
            plan_sha256: String::new(),
            state: state.clone(),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
        };
        let (found, read) =
            fit(vec![recorded], &[manifest("shop", "1.0.0")]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(found, Fit::Older);
        assert_eq!(read.to_json().unwrap_or_else(|e| panic!("{e}")), state);

        let mut unknown = state;
        unknown["target"][0]["models"][0]["pionts"] = json!([]);
        let recorded = Release {
            id: 2,
            phase: ReleasePhase::Expanded,
            plan_sha256: String::new(),
            state: unknown,
            numbered_indexes: true,
            ids_always: true,
            steps: None,
        };
        let refused = fit(vec![recorded], &[manifest("shop", "1.0.0")]).map_err(|e| e.to_string());
        assert!(
            refused.is_err_and(|e| e.contains("pionts")),
            "a key nobody declared"
        );
    }
}
