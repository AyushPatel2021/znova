//! Whether a server may serve the installed schema without migrating (`ZN_MIGRATE_ON_START=off`,
//! docs/decisions.md section 5 "Migrations run outside server startup"): the executor's own rules for
//! a start, read from the releases the server's one statement returned, with nothing applied.

use std::fmt;

use zn_engine::manifest::Manifest;
use zn_sql::control::Release;

use crate::apply::from_rows;
use crate::error::InstallError;
use crate::newer::{Newer, NewerCause};
use crate::release::State;
use crate::stand::{Stand, stand};

/// How the installed schema fits a release's modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    /// The settled release is this target.
    Same,
    /// The target is the release directly before the settled one, whose contract has not run: an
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
    /// A run toward another target stopped part way, and the settled release is not this target.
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
    /// The target lowers these modules' versions and is not the release directly before the settled
    /// one, or that one ran its contract or a later release expands: the schema may no longer hold
    /// what it needs (docs/decisions.md 5 "The release before serves until the contract").
    TooOld(Vec<String>),
    /// A newer zn migrated the database and these modules are neither the installed ones nor the
    /// release before (`ZN-M114`): this binary's own `zn migrate` would refuse too.
    Newer(Newer),
}

impl Behind {
    /// What the log tells the operator to do, after the reason: nothing for a newer database, whose
    /// reason says it.
    #[must_use]
    pub fn advice(&self) -> &'static str {
        match self {
            Self::Newer(_) => "",
            Self::TooOld(_) => {
                "; deploy the installed release, or go back on purpose with zn migrate --downgrade"
            }
            _ => "; run zn migrate",
        }
    }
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
            Self::TooOld(modules) => write!(
                f,
                "this release lowers the version of {}, and it is not the release before the \
                 installed one, or that one has run its contract",
                modules.join(", ")
            ),
            Self::Newer(newer) => write!(f, "ZN-M114: {newer}"),
        }
    }
}

/// How the installed schema, the newest releases `latest` (newest first, at most three, as
/// `zn_sql::control::Control::schema_version` reads them), fits `target`, the modules on the module
/// path; with the state served against (the settled release's; empty when none). `newer`: the
/// ledger's framework migrations this binary does not know. The same rules as the executor's start
/// without a downgrade ([`crate::stand`]): the settled target serves, beside a release in progress
/// too, and so does the release directly before it until its contract runs.
///
/// # Errors
/// `ZN-M079` for a release state this code cannot read.
pub fn fit(
    latest: Vec<Release>,
    target: &[Manifest],
    newer: &[String],
) -> Result<(Fit, State), InstallError> {
    let r = from_rows(latest)?;
    let refused = |cause| {
        Fit::Behind(Behind::Newer(Newer {
            ids: newer.to_vec(),
            cause,
        }))
    };
    let on_newer = !newer.is_empty();
    let fit = match stand(&r, target, on_newer) {
        Stand::Installed | Stand::Beside => Fit::Same,
        Stand::OneBehind => Fit::Older,
        Stand::Resume(release)
        | Stand::Other {
            expanding: Some(release),
            ..
        } if on_newer => refused(NewerCause::Unfinished { release }),
        Stand::Nothing | Stand::Other { .. } if on_newer => refused(NewerCause::Target),
        Stand::Resume(release) => Fit::Behind(Behind::Expanding { release }),
        Stand::Nothing => Fit::Behind(Behind::Nothing),
        Stand::Other { versions, .. } if versions.only_lower() => {
            Fit::Behind(Behind::TooOld(versions.lower))
        }
        Stand::Other {
            expanding: Some(release),
            ..
        } => Fit::Behind(Behind::Unfinished { release }),
        Stand::Other { versions, .. } if !versions.removed.is_empty() => {
            Fit::Behind(Behind::Removed(versions.removed))
        }
        Stand::Other { versions, .. } if !versions.lower.is_empty() => {
            Fit::Behind(Behind::Lowered(versions.lower))
        }
        Stand::Other { .. } => Fit::Behind(Behind::Target),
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
        fit(latest, target, &[]).map_or_else(|e| panic!("{e}"), |(f, _)| f)
    }

    /// [`of`] on a database a newer zn migrated.
    fn of_newer(latest: Vec<Release>, target: &[Manifest]) -> Fit {
        let newer = ["later-0001-x".to_owned()];
        fit(latest, target, &newer).map_or_else(|e| panic!("{e}"), |(f, _)| f)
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
        let upgraded = |phase| {
            vec![
                release(2, phase, &v2),
                release(1, ReleasePhase::Contracted, &v1),
            ]
        };
        assert_eq!(
            of(upgraded(ReleasePhase::Expanded), &v1),
            Fit::Older,
            "a rolling deploy"
        );
        assert_eq!(
            of(upgraded(ReleasePhase::Contracted), &v1),
            Fit::Behind(Behind::TooOld(vec!["shop".to_owned()])),
            "the contract ran"
        );
        assert_eq!(
            of(settled(&v2), &v1),
            Fit::Behind(Behind::TooOld(vec!["shop".to_owned()])),
            "never installed here"
        );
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
        let (_, state) =
            fit(upgraded(ReleasePhase::Expanded), &v1, &[]).unwrap_or_else(|e| panic!("{e}"));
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
                release(1, ReleasePhase::Contracted, &v2),
            ]
        };
        assert_eq!(
            of(going(&v3), &v3),
            Fit::Behind(Behind::Expanding { release: 2 })
        );
        assert_eq!(of(going(&v3), &v2), Fit::Same, "the settled target");
        assert_eq!(
            of(going(&v3), &v1),
            Fit::Behind(Behind::TooOld(vec!["shop".to_owned()])),
            "the contract of the settled one ran before the expand"
        );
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
            (
                Behind::TooOld(vec!["m".to_owned()]),
                "lowers the version of m, and it is not the release before",
            ),
        ];
        for (b, text) in all {
            assert!(b.to_string().contains(text), "{b}");
            assert!(b.advice().contains("zn migrate"), "{b}");
        }
        let newer = Behind::Newer(Newer {
            ids: vec!["later-0001-x".to_owned()],
            cause: NewerCause::Target,
        });
        let text = newer.to_string();
        assert!(
            text.starts_with("ZN-M114: ") && text.contains("later-0001-x"),
            "{text}"
        );
        assert_eq!(newer.advice(), "", "this binary's zn migrate refuses too");
        let bad = Release {
            id: 1,
            phase: ReleasePhase::Expanded,
            plan_sha256: String::new(),
            state: json!({"nope": 1}),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
        };
        assert!(fit(vec![bad], &[], &[]).is_err());
    }

    // ── an older binary on a newer database | #986 ──

    #[test]
    fn on_a_newer_database_the_settled_release_and_the_one_before_serve_and_nothing_else() {
        let v1 = [manifest("shop", "1.0.0")];
        let v2 = [manifest("shop", "1.1.0")];
        let v3 = [manifest("shop", "1.2.0")];
        let behind = |cause| {
            Fit::Behind(Behind::Newer(Newer {
                ids: vec!["later-0001-x".to_owned()],
                cause,
            }))
        };
        let both = |phase| {
            vec![
                release(2, phase, &v2),
                release(1, ReleasePhase::Contracted, &v1),
            ]
        };
        assert_eq!(of_newer(both(ReleasePhase::Expanded), &v2), Fit::Same);
        assert_eq!(of_newer(both(ReleasePhase::Expanded), &v1), Fit::Older);
        assert_eq!(
            of_newer(both(ReleasePhase::Contracted), &v1),
            behind(NewerCause::Target)
        );
        assert_eq!(
            of_newer(both(ReleasePhase::Expanded), &v3),
            behind(NewerCause::Target)
        );
        assert_eq!(of_newer(vec![], &v1), behind(NewerCause::Target));
        // Stopped part way on the same modules: they serve; on others: the newer zn finishes it.
        let again = vec![
            release(3, ReleasePhase::Expanding, &v2),
            release(2, ReleasePhase::Contracted, &v2),
        ];
        assert_eq!(of_newer(again.clone(), &v2), Fit::Same);
        assert_eq!(
            of(again, &v2),
            Fit::Behind(Behind::Expanding { release: 3 }),
            "this zn's own, on a database it knows"
        );
        for target in [&v3, &v1] {
            let going = vec![
                release(3, ReleasePhase::Expanding, &v3),
                release(2, ReleasePhase::Contracted, &v2),
            ];
            assert_eq!(
                of_newer(going, target),
                behind(NewerCause::Unfinished { release: 3 })
            );
        }
    }

    /// A module of a newer release with every key this release reads and does not build.
    fn with_every_unbuilt_key() -> serde_json::Value {
        let value = json!([{"name": "rule", "where": ["id", "=", {"$row": "product"}], "take": 1}]);
        let action = json!({
            "name": "confirm", "label": "Confirm", "help": "Confirms orders", "function": "run",
            "ai": "confirm", "records": "many", "points": value, "runs": value, "batch": {"of": [true]},
            "finds": value, "then": value, "changes": {"shop:line": {"set": ["price"]}},
            "splits": false, "files": {"reads": ["scan"]}, "form": value,
            "settings": ["quote_days"], "settings_of": "company",
            "params": [{"name": "payer", "label": "Payer", "help": "Who pays",
                        "type": {"kind": "int"}, "fits": ["$as", "payer"]}]
        });
        let compute = json!({"function": "sum", "depends": ["price"], "points": value,
                             "zones": true});
        // Worked out on read, with no function.
        let on_read =
            json!({"depends": [], "on_read": {"where": ["due", "<", {"$date": "today"}]}});
        json!({
            "format": 1,
            "module": {"name": "shop", "version": "1.1.0", "framework": "^0.1", "label": "Shop",
                       "summary": "Shop"},
            "models": [{
                "id": "shop:order", "stable_id": 1, "label": "Order", "help": "An order",
                "fields": [{"name": "total", "stable_id": 1, "label": "Total", "help": "Sum",
                            "type": {"kind": "int"}, "compute": compute, "fits": value,
                            "default_reads": ["product.price"], "duplicate": false,
                            "default_settings": ["quote_days"], "by": "company"},
                           {"name": "late", "stable_id": 3, "label": "Late", "help": "Past its day",
                            "type": {"kind": "bool"}, "compute": on_read},
                           {"name": "scan", "stable_id": 2, "label": "Scan", "help": "The paper order",
                            "type": {"kind": "file", "encodings": ["iso-8859-1"]}}],
                "constraints": [{"kind": "logic", "name": "limit", "function": "limit",
                                 "depends": ["total"], "message": "Too much", "finds": value,
                                 "settings": ["limit"], "settings_of": null}],
                "actions": [action],
                "capabilities": {"company": "company"},
                "points": value, "guards": value, "database_rules": value, "archive": "active",
                "duplicate": false, "tree": "parent", "settings": {"defaults": {"quote_days": 14}}
            }],
            "extensions": [{
                "target": "mail:message", "fields": [],
                "constraints": value, "overrides": value, "fills": value, "guards": value,
                "steps": [{"after": "send", "runAs": "shop:clerk", "then": null}],
                "fits": {"payer": value}, "database_rules": value
            }],
            "schedules": [{"name": "nightly", "label": "Nightly", "help": "Every night",
                           "cron": "0 2 * * *", "function": "run", "run_as": "shop:clerk",
                           "runs": value, "finds": value, "then": value, "changes": {"shop:line": {}},
                           "splits": value, "files": {"writes": ["scan"]},
                           "archived": "with"}],
            "field_access": value, "migrations": value, "apps": value, "app_extensions": value,
            "setting_defaults": [{"target": "sales:settings", "values": {"quote_days": null}}]
        })
    }

    /// A newer release's state holds keys this release does not build (docs/decisions.md 4.2 part 11.3): it is
    /// still read, serves as [`Fit::Older`] and is written back with every value as it was.
    #[test]
    fn a_newer_state_with_keys_not_built_yet_is_read_and_written_back() {
        let newer = with_every_unbuilt_key();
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
        let (found, read) = fit(vec![recorded], &[manifest("shop", "1.0.0")], &[])
            .unwrap_or_else(|e| panic!("{e}"));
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
        let refused =
            fit(vec![recorded], &[manifest("shop", "1.0.0")], &[]).map_err(|e| e.to_string());
        assert!(
            refused.is_err_and(|e| e.contains("pionts")),
            "a key nobody declared"
        );
    }
}
