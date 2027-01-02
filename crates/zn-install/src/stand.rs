//! Where a target stands against the recorded releases, decided once for the executor
//! ([`crate::apply`]) and for a start that migrates nothing ([`crate::fit`]), from the three releases
//! a run reads anyway (docs/decisions.md section 5 "The release before serves until the contract" and
//! "An older binary on a newer database"; #986, #265). Pure: no statement, nothing written.

use zn_engine::manifest::Manifest;
use zn_sql::control::ReleasePhase;

use crate::apply::{Releases, Versions, versions};
use crate::error::InstallError;
use crate::newer::{Newer, NewerCause};

/// Where a target stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stand {
    /// The settled release is this target and no other is expanding.
    Installed,
    /// The settled release is this target; one after it stopped part way, which only adds what the
    /// settled one tolerates.
    Beside,
    /// The release directly before the settled one, whose contract has not run ([`one_behind`]).
    OneBehind,
    /// This release, toward this target, stopped part way.
    Resume(i64),
    /// No release is recorded.
    Nothing,
    /// Any other target, compared with what is installed; `expanding`, a release toward another
    /// target that stopped part way.
    Other {
        versions: Versions,
        expanding: Option<i64>,
    },
}

/// Where `target` stands against `r`. On a `newer` database a release expanding toward the settled
/// modules is the newer zn's own work on them, so they serve instead of resuming it.
pub(crate) fn stand(r: &Releases, target: &[Manifest], newer: bool) -> Stand {
    let settled = r.settled.is_some() && r.state.target == target;
    match &r.expanding {
        Some(e) if e.state.target == target && !(newer && settled) => return Stand::Resume(e.id),
        Some(_) if settled => return Stand::Beside,
        None if settled => return Stand::Installed,
        None if r.settled.is_none() => return Stand::Nothing,
        _ => {}
    }
    // Every module counts here, a bridge that held nothing too: a release that only adds one that
    // waits still has a release before it.
    if one_behind(r, target, &versions(&r.state.installed, target)) {
        return Stand::OneBehind;
    }
    Stand::Other {
        versions: r.compared(target),
        expanding: r.expanding.as_ref().map(|e| e.id),
    }
}

/// Whether `target` is the release directly before the settled one, proven older, while the schema
/// still holds everything it needs: a release was recorded before the settled one (never the empty
/// state of a first release) and went to this target; the settled one is `expanded`, so its contract
/// has not run, and nothing expands after it; no module of the target has a higher version, and at
/// least one has a lower one or is missing (an edit undone at the same version is a new plan, not an
/// older release).
fn one_behind(r: &Releases, target: &[Manifest], versions: &Versions) -> bool {
    r.expanding.is_none()
        && r.has_before
        && r.before.target == target
        && r.settled
            .as_ref()
            .is_some_and(|s| s.phase == ReleasePhase::Expanded)
        && versions.higher.is_empty()
        && !(versions.lower.is_empty() && versions.removed.is_empty())
}

/// What decides a run's answer besides the releases.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked<'a> {
    /// The ledger's framework migrations this binary does not know.
    pub newer: &'a [String],
    /// [`crate::apply::Gate::downgrade`].
    pub downgrade: bool,
    /// [`crate::apply::Gate::resumes`].
    pub resumes: Option<i64>,
}

/// Why a target serves with nothing planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsIs {
    /// It is the settled release's.
    Settled,
    /// It is the release before's.
    OneBehind,
}

/// Whether a run toward `target` serves as it is, with nothing planned (`Some`), or plans (`None`).
///
/// # Errors
/// `ZN-M114` on a newer database, `ZN-M084`, `ZN-M085` and `ZN-M086`: the targets a run refuses.
pub(crate) fn answer(
    r: &Releases,
    target: &[Manifest],
    asked: Asked<'_>,
) -> Result<Option<AsIs>, InstallError> {
    let newer = !asked.newer.is_empty();
    let refused = |cause| {
        Err(InstallError::NewerFramework(Newer {
            ids: asked.newer.to_vec(),
            cause,
        }))
    };
    let (versions, expanding) = match stand(r, target, newer) {
        Stand::Beside => return Ok(Some(AsIs::Settled)),
        Stand::OneBehind => return Ok(Some(AsIs::OneBehind)),
        Stand::Installed => return Ok(newer.then_some(AsIs::Settled)),
        // The run's own release, planned again without its numbered builds, is still its own.
        Stand::Resume(release) if newer && asked.resumes != Some(release) => {
            return refused(NewerCause::Unfinished { release });
        }
        Stand::Nothing if newer && !asked.downgrade => return refused(NewerCause::Target),
        Stand::Resume(_) | Stand::Nothing => return Ok(None),
        Stand::Other {
            versions,
            expanding,
        } => (versions, expanding),
    };
    if let Some(release) = expanding {
        if newer {
            return refused(NewerCause::Unfinished { release });
        }
        if !asked.downgrade && versions.only_lower() {
            return Err(InstallError::TooOld {
                modules: versions.lower,
            });
        }
        return Err(InstallError::Unfinished { release });
    }
    if asked.downgrade {
        // The contract a downgrade would run first is the newer zn's own.
        let pending = r
            .settled
            .as_ref()
            .filter(|s| newer && s.phase == ReleasePhase::Expanded);
        return match pending {
            Some(s) => refused(NewerCause::ContractPending { release: s.id }),
            None => Ok(None),
        };
    }
    if newer {
        return refused(NewerCause::Target);
    }
    if !versions.removed.is_empty() {
        return Err(InstallError::Removed {
            modules: versions.removed,
        });
    }
    if versions.only_lower() {
        return Err(InstallError::TooOld {
            modules: versions.lower,
        });
    }
    if !versions.lower.is_empty() {
        return Err(InstallError::Downgrade {
            modules: versions.lower,
        });
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zn_sql::control::Release;

    use super::*;
    use crate::apply::from_rows;
    use crate::release::State;

    fn module(name: &str, version: &str) -> Manifest {
        serde_json::from_value(json!({
            "format": 1,
            "module": {"name": name, "version": version, "framework": "^0.1", "label": "Mod",
                       "summary": "Mod"}
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    /// `shop` at `version` beside `mail` 1.0.0.
    fn at(version: &str) -> Vec<Manifest> {
        vec![module("shop", version), module("mail", "1.0.0")]
    }

    /// The releases of `rows` (newest first: id, phase, target).
    fn releases(rows: &[(i64, ReleasePhase, &[Manifest])]) -> Releases {
        let rows = rows
            .iter()
            .map(|(id, phase, target)| {
                let state = State {
                    target: target.to_vec().into(),
                    installed: target.to_vec(),
                    ..State::default()
                };
                Release {
                    id: *id,
                    phase: *phase,
                    plan_sha256: String::new(),
                    state: state.to_json().unwrap_or_else(|e| panic!("{e}")),
                    numbered_indexes: true,
                    ids_always: true,
                    steps: None,
                    held: None,
                    loose: None,
                }
            })
            .collect();
        from_rows(rows).unwrap_or_else(|e| panic!("{e}"))
    }

    const DONE: ReleasePhase = ReleasePhase::Contracted;
    const OPEN: ReleasePhase = ReleasePhase::Expanded;
    const PART: ReleasePhase = ReleasePhase::Expanding;

    /// The answer as a short text: `plans`, `settled`, `before`, or the code with the cause.
    fn said(r: &Releases, target: &[Manifest], newer: &[String], downgrade: bool) -> String {
        let asked = Asked {
            newer,
            downgrade,
            resumes: None,
        };
        match answer(r, target, asked) {
            Ok(None) => "plans".to_owned(),
            Ok(Some(AsIs::Settled)) => "settled".to_owned(),
            Ok(Some(AsIs::OneBehind)) => "before".to_owned(),
            Err(InstallError::NewerFramework(n)) => {
                assert_eq!(n.ids, newer);
                format!("ZN-M114 {:?}", n.cause)
            }
            Err(e) => e.code().to_owned(),
        }
    }

    /// `(as it is, with --downgrade)` on a database this binary knows, then on a newer one.
    fn answers(r: &Releases, target: &[Manifest]) -> [String; 4] {
        let newer = ["later-0001-x".to_owned()];
        [
            said(r, target, &[], false),
            said(r, target, &[], true),
            said(r, target, &newer, false),
            said(r, target, &newer, true),
        ]
    }

    #[test]
    fn the_installed_target_plans_only_where_every_migration_is_known() {
        for phase in [OPEN, DONE] {
            let r = releases(&[(1, phase, &at("1.0.0"))]);
            assert_eq!(stand(&r, &at("1.0.0"), false), Stand::Installed);
            assert_eq!(
                answers(&r, &at("1.0.0")),
                ["plans", "plans", "settled", "settled"]
            );
        }
    }

    #[test]
    fn the_release_before_serves_until_the_contract_with_or_without_the_flag() {
        let (v1, v2) = (at("1.0.0"), at("1.1.0"));
        let open = releases(&[(2, OPEN, &v2), (1, DONE, &v1)]);
        assert_eq!(answers(&open, &v1), ["before"; 4]);
        let closed = releases(&[(2, DONE, &v2), (1, DONE, &v1)]);
        assert_eq!(
            answers(&closed, &v1),
            ["ZN-M085", "plans", "ZN-M114 Target", "plans"]
        );
        // Two behind, and the release before of modules a later release only repeated.
        let v3 = at("1.2.0");
        let pending = "ZN-M114 ContractPending { release: 3 }";
        let two = releases(&[(3, OPEN, &v3), (2, DONE, &v2), (1, DONE, &v1)]);
        assert_eq!(
            answers(&two, &v1),
            ["ZN-M085", "plans", "ZN-M114 Target", pending]
        );
        let again = releases(&[(3, OPEN, &v2), (2, DONE, &v2), (1, DONE, &v1)]);
        assert_eq!(
            answers(&again, &v1),
            ["ZN-M085", "plans", "ZN-M114 Target", pending]
        );
    }

    #[test]
    fn one_behind_needs_a_real_release_before_and_a_target_proven_older() {
        let (v1, v2) = (at("1.0.0"), at("1.1.0"));
        // A first release: nothing before it, so an empty module path is a mistake, not a rollback.
        let first = releases(&[(1, OPEN, &v1)]);
        assert_eq!(said(&first, &[], &[], false), "ZN-M084");
        assert_eq!(said(&first, &at("0.9.0"), &[], false), "ZN-M085");
        // V2 only added a module: V1 lowers nothing, it lacks one.
        let mut more = v1.clone();
        more.push(module("notes", "1.0.0"));
        let added = releases(&[(2, OPEN, &more), (1, DONE, &v1)]);
        assert_eq!(answers(&added, &v1), ["before"; 4]);
        // V2 deployed again after a downgrade to V1: higher, so it plans.
        let back = releases(&[(3, OPEN, &v1), (2, DONE, &v2), (1, DONE, &v1)]);
        assert_eq!(said(&back, &v2, &[], false), "plans");
        // An edit undone at the same version is a new plan.
        let mut edited = v1.clone();
        edited[0].module.summary = "Edited".to_owned();
        let undone = releases(&[(2, OPEN, &edited), (1, DONE, &v1)]);
        assert_eq!(said(&undone, &v1, &[], false), "plans");
        // One module lower and one higher: the release before, but not older.
        let mixed = vec![module("shop", "0.9.0"), module("mail", "1.2.0")];
        let r = releases(&[(2, OPEN, &v1), (1, DONE, &mixed)]);
        assert_eq!(said(&r, &mixed, &[], false), "ZN-M085");
    }

    #[test]
    fn a_release_stopped_part_way_serves_the_settled_target_and_resumes_only_its_own() {
        let (v1, v2, v3) = (at("1.0.0"), at("1.1.0"), at("1.2.0"));
        let r = releases(&[(3, PART, &v3), (2, DONE, &v2), (1, DONE, &v1)]);
        let part = "ZN-M114 Unfinished { release: 3 }";
        assert_eq!(stand(&r, &v2, false), Stand::Beside);
        assert_eq!(answers(&r, &v2), ["settled"; 4]);
        assert_eq!(stand(&r, &v3, false), Stand::Resume(3));
        assert_eq!(answers(&r, &v3), ["plans", "plans", part, part]);
        assert_eq!(answers(&r, &v1), ["ZN-M085", "ZN-M086", part, part]);
        let v4 = at("1.3.0");
        assert_eq!(answers(&r, &v4), ["ZN-M086", "ZN-M086", part, part]);
        // Never the release before while one expands, even over a release still expanded.
        let open = releases(&[(3, PART, &v3), (2, OPEN, &v2), (1, DONE, &v1)]);
        assert_eq!(said(&open, &v1, &[], false), "ZN-M085");
        // The run's own release on a newer database, planned again part way.
        let newer = ["later-0001-x".to_owned()];
        let asked = Asked {
            newer: &newer,
            downgrade: true,
            resumes: Some(3),
        };
        assert_eq!(answer(&r, &v3, asked), Ok(None));
    }

    #[test]
    fn a_newer_zn_stopped_on_the_same_modules_leaves_them_serving() {
        let v1 = at("1.0.0");
        let r = releases(&[(2, PART, &v1), (1, DONE, &v1)]);
        assert_eq!(stand(&r, &v1, false), Stand::Resume(2));
        assert_eq!(stand(&r, &v1, true), Stand::Beside);
        assert_eq!(answers(&r, &v1), ["plans", "plans", "settled", "settled"]);
        // Nothing settled: only the newer zn finishes it.
        let first = releases(&[(1, PART, &v1)]);
        let part = "ZN-M114 Unfinished { release: 1 }";
        assert_eq!(answers(&first, &v1), ["plans", "plans", part, part]);
        assert_eq!(
            answers(&first, &at("1.1.0")),
            ["ZN-M086", "ZN-M086", part, part]
        );
    }

    #[test]
    fn a_new_target_and_an_empty_database_plan_only_where_every_migration_is_known() {
        let (v1, v2) = (at("1.0.0"), at("1.1.0"));
        let closed = releases(&[(1, DONE, &v1)]);
        assert_eq!(
            answers(&closed, &v2),
            ["plans", "plans", "ZN-M114 Target", "plans"]
        );
        let open = releases(&[(1, OPEN, &v1)]);
        let pending = "ZN-M114 ContractPending { release: 1 }";
        assert_eq!(
            answers(&open, &v2),
            ["plans", "plans", "ZN-M114 Target", pending]
        );
        let none = releases(&[]);
        assert_eq!(stand(&none, &v1, false), Stand::Nothing);
        assert_eq!(
            answers(&none, &v1),
            ["plans", "plans", "ZN-M114 Target", "plans"]
        );
        // A module gone, and one lowered while another rises.
        assert_eq!(said(&closed, &v1[..1], &[], false), "ZN-M084");
        assert_eq!(said(&closed, &v1[..1], &[], true), "plans");
        let mixed = vec![module("shop", "0.9.0"), module("mail", "1.2.0")];
        assert_eq!(said(&closed, &mixed, &[], false), "ZN-M085");
        assert_eq!(said(&closed, &mixed, &[], true), "plans");
    }

    // ── a bridge that waits counts as a module of its release | #1083 ──

    /// The release before serves beside one that only adds a bridge that waits; taking a bridge off
    /// the module path is a removal only when it held something.
    #[test]
    fn a_waiting_bridge_has_a_release_before_it_and_is_removed_only_when_it_held_something() {
        let bridge = {
            let mut bridge = module("joined", "1.0.0");
            bridge.module.bridge = true;
            bridge.module.depends = vec!["sales".to_owned()];
            bridge
        };
        let v1 = at("1.0.0");
        let mut with = v1.clone();
        with.push(bridge.clone());
        for (kept, off) in [
            (json!(null), "plans"),
            (json!({"manifest": bridge, "owners": {}}), "ZN-M084"),
        ] {
            let held = json!([{"name": "joined", "version": "1.0.0", "missing": ["sales"],
                               "kept": kept}]);
            let row = |id, phase, target: &[Manifest], held| {
                let state = State {
                    target: target.to_vec().into(),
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
                    held,
                    loose: None,
                }
            };
            let of = |rows| from_rows(rows).unwrap_or_else(|e| panic!("{e}"));
            let open = of(vec![
                row(2, OPEN, &with, Some(held.clone())),
                row(1, DONE, &v1, None),
            ]);
            assert_eq!(answers(&open, &v1), ["before"; 4]);
            let closed = of(vec![row(1, DONE, &with, Some(held))]);
            assert_eq!(said(&closed, &v1, &[], false), off);
            assert_eq!(said(&closed, &v1, &[], true), "plans");
            assert_eq!(said(&closed, &with, &[], false), "plans");
        }
    }
}
