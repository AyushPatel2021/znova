//! What a release recorded of the bridges that waited and of its loose columns
//! (`zn_schema_release.held` and `.loose`), and how a run reads and writes them (docs/decisions.md 5
//! "A held bridge" and "The columns of a release row", #1083).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zn_engine::manifest::Manifest;
use zn_schema::{Bridges, Held, Loose, Modules};
use zn_sql::control::{RelaxedColumn, Release};

use crate::error::InstallError;
use crate::release::State;

/// What one release recorded beside its state; nothing for one that does not exist.
#[derive(Debug, Clone, Default)]
pub(crate) struct Recorded {
    /// The bridges that waited; `None` for a release of a framework that did not know of them,
    /// which planned a waiting bridge like any module.
    held: Option<Vec<Held>>,
    /// Its loose columns.
    pub loose: Vec<Loose>,
}

impl Recorded {
    /// # Errors
    /// `ZN-M079` for a document this crate did not write.
    pub(crate) fn of(release: &Release) -> Result<Self, InstallError> {
        let mut loose: Vec<Loose> = read(release.loose.as_ref())?.unwrap_or_default();
        for l in &mut loose {
            l.since.get_or_insert(release.id);
        }
        Ok(Self {
            held: read(release.held.as_ref())?,
            loose,
        })
    }

    pub(crate) fn held(&self) -> &[Held] {
        self.held.as_deref().unwrap_or_default()
    }

    /// Who of `target` is active after this release, `state` its state.
    pub(crate) fn modules(&self, state: &State, target: &[Manifest]) -> Modules {
        zn_schema::modules(
            target,
            &zn_schema::Recorded {
                installed: &state.installed,
                held: self.held(),
            },
        )
    }

    /// How a plan from this release takes the bridges.
    pub(crate) fn judged(&self) -> Bridges<'_> {
        Bridges::Judged(self.held())
    }

    /// How the release that recorded `planned` took them when it planned from this one, for its
    /// plan made again.
    pub(crate) fn as_planned(&self, planned: &Self) -> Bridges<'_> {
        if planned.held.is_some() {
            self.judged()
        } else {
            Bridges::AsListed
        }
    }

    /// Whether the release planned `file` fields as handles ([`State::file_handles`]). Only a
    /// framework from before file references did, and none of them recorded bridges: a state of a
    /// later one may hold a `file` field without a column, in a bridge that waits.
    pub(crate) fn file_handles(&self, state: &State) -> bool {
        self.held.is_none() && state.file_handles()
    }

    /// Whether `module` waited and held nothing in the database: taking it off the module path
    /// removes nothing.
    pub(crate) fn held_nothing(&self, module: &str) -> bool {
        self.held()
            .iter()
            .any(|h| h.name == module && h.kept.is_none())
    }
}

/// The columns of `loose`, as the relaxed list holds them.
pub(crate) fn columns(loose: &[Loose]) -> Vec<RelaxedColumn> {
    loose
        .iter()
        .map(|l| RelaxedColumn {
            table: l.table.clone(),
            column: l.column.clone(),
        })
        .collect()
}

/// `rows` as the document a release records.
///
/// # Errors
/// `ZN-M079` in the unlikely case a manifest does not serialise.
pub(crate) fn document<T: Serialize>(rows: &[T]) -> Result<serde_json::Value, InstallError> {
    serde_json::to_value(rows).map_err(|e| InstallError::Record(e.to_string()))
}

fn read<T: DeserializeOwned>(
    document: Option<&serde_json::Value>,
) -> Result<Option<Vec<T>>, InstallError> {
    document
        .map(Vec::<T>::deserialize)
        .transpose()
        .map_err(|e| InstallError::Record(format!("the release's bridges: {e}")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zn_sql::control::ReleasePhase;

    use super::*;

    fn release(held: Option<serde_json::Value>, loose: Option<serde_json::Value>) -> Release {
        Release {
            id: 7,
            phase: ReleasePhase::Contracted,
            plan_sha256: String::new(),
            state: json!({}),
            numbered_indexes: true,
            ids_always: true,
            steps: None,
            held,
            loose,
        }
    }

    fn recorded(held: Option<serde_json::Value>, loose: Option<serde_json::Value>) -> Recorded {
        Recorded::of(&release(held, loose)).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_release_of_an_older_framework_is_planned_again_with_every_module_as_listed() {
        let older = recorded(None, None);
        let own = recorded(Some(json!([])), Some(json!([])));
        assert_eq!(own.as_planned(&older), Bridges::AsListed);
        assert_eq!(own.as_planned(&own), Bridges::Judged(&[]));
        // The one before decides nothing: its bridges are judged from what it recorded, if anything.
        assert_eq!(older.as_planned(&own), Bridges::Judged(&[]));
        assert_eq!(older.judged(), Bridges::Judged(&[]));
    }

    #[test]
    fn a_loose_column_gets_the_release_it_was_read_from_once() {
        let field = json!({"model": {"module": "contacts", "stable_id": 2},
                           "declared_by": "joined", "stable_id": 1});
        let loose = json!([
            {"field": field, "table": "contacts_tag", "column": "code"},
            {"field": field, "table": "contacts_tag", "column": "mark", "since": 3}
        ]);
        let read = recorded(None, Some(loose));
        let since: Vec<Option<i64>> = read.loose.iter().map(|l| l.since).collect();
        assert_eq!(since, [Some(7), Some(3)]);
        let columns: Vec<String> = columns(&read.loose).into_iter().map(|c| c.column).collect();
        assert_eq!(columns, ["code", "mark"]);
    }

    #[test]
    fn a_bridge_that_kept_nothing_is_told_from_one_that_did() {
        let header = json!({"format": 1, "module": {"name": "joined", "version": "1.0.0",
            "framework": "^0.1", "label": "Joined", "summary": "Joined", "bridge": true}});
        let read = recorded(
            Some(json!([
                {"name": "joined", "version": "1.0.0", "missing": ["sales"],
                 "kept": {"manifest": header, "owners": {}}},
                {"name": "over", "version": "1.0.0", "missing": ["sales"]}
            ])),
            None,
        );
        assert!(read.held_nothing("over"));
        assert!(!read.held_nothing("joined") && !read.held_nothing("contacts"));
    }

    #[test]
    fn a_foreign_document_is_refused() {
        for (held, loose) in [
            (Some(json!({"joined": 1})), None),
            (None, Some(json!([{"table": "contacts_tag"}]))),
        ] {
            let code = Recorded::of(&release(held, loose)).err().map(|e| e.code());
            assert_eq!(code, Some("ZN-M079"));
        }
    }

    #[test]
    fn a_file_field_of_a_waiting_bridge_is_no_sign_of_an_older_framework() {
        let manifest: Manifest = serde_json::from_value(json!({
            "format": 1,
            "module": {"name": "joined", "version": "1.0.0", "framework": "^0.1",
                       "label": "Joined", "summary": "Joined", "bridge": true,
                       "depends": ["sales"]},
            "models": [{"id": "joined:sheet", "stable_id": 1, "label": "Sheet", "help": "A sheet",
                        "fields": [{"name": "scan", "stable_id": 1, "label": "Scan",
                                    "help": "A scan", "type": {"kind": "file"}}]}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let state = State {
            target: vec![manifest].into(),
            ..State::default()
        };
        assert!(state.file_handles(), "what it alone would say");
        assert!(!recorded(Some(json!([])), None).file_handles(&state));
        assert!(recorded(None, None).file_handles(&state));
    }
}
