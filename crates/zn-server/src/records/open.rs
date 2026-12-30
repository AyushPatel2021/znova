//! The screen an action's answer opens (docs/decisions.md 2.2 "Where an action's screen opens", 4.5):
//! the write set's `open`, judged before its first op and answered after its last.
//!
//! [`check`] runs in [`super::ops::apply`] before any op, for every caller of the shared write path,
//! so a caller with no screen (a schedule run, and any later caller that fills
//! [`super::ops::Origin::screen`] with `None`) refuses alike. Each refusal is a module contract
//! breach that answers through `ZN-H423` (500) and rolls the transaction back, naming only the
//! action, the target words, the model, view and label names and a filter's code and pointer, never
//! a record value, a filter value or an argument:
//!
//! - `ZN-L631 logic.open_no_screen`: an `open` from a call with no screen.
//! - `ZN-L630 logic.open_target`: a `target` the action does not declare (an unknown word included).
//! - `ZN-L632 logic.open_unresolved`: a model unknown or not visible to the declaring module; a view
//!   that is not one the model offers or not visible; an id with a filter; a temporary label no
//!   earlier create of that model declares; a filter the engine refuses (parsed, held to the
//!   caller-filter caps, compiled as the declaring module wrote it).
//!
//! The host never reads the record `open` names: whether it exists or the caller may read it is the
//! opened screen's own read (CLAUDE.md rules 9 and 19), so `open` cannot tell. Nothing here sends a
//! statement (rule 17): registry lookups, an in-process compile, and the labels the ops resolved.

use std::collections::HashMap;

use serde_json::{Value as Json, json};
use zn_engine::compile::Compiler;
use zn_engine::registry::{Model, Registry};
use zn_engine::targets::Targets;
use zn_logic::LogicFault;
use zn_runtime::{IdRef, LogicCode, LogicError, Open, WriteSet};

use super::apply::fault;
use super::ops::Origin;
use crate::caller::Caller;
use crate::error::ApiError;
use crate::state::AppState;

/// The largest id a record holds (2^53 - 1, the identities' bound since #958).
const MAX_SAFE_ID: i64 = (1 << 53) - 1;

/// The screen a caller has: the action and its declared targets.
pub struct Screen<'a> {
    pub action: &'a str,
    pub targets: &'a Targets,
}

/// An `open` that passed [`check`], its id still a label until [`Checked::resolve`].
#[derive(Debug)]
pub(super) struct Checked {
    model: String,
    id: Option<IdRef>,
    filter: Option<Json>,
    view: Option<String>,
    target: Option<String>,
}

fn refused(o: &Origin<'_>, code: LogicCode, message: String) -> ApiError {
    fault(LogicFault::Logic {
        module: o.module.to_owned(),
        function: o.function.to_owned(),
        error: LogicError::new(code, message),
    })
}

/// Judges `set`'s `open` as `o` may answer it; `None` when the set opens nothing.
///
/// # Errors
/// `ZN-L630`, `ZN-L631`, `ZN-L632` through `ZN-H423` (see the module docs).
pub(super) fn check(
    state: &AppState,
    caller: &Caller,
    o: &Origin<'_>,
    set: &WriteSet,
) -> Result<Option<Checked>, ApiError> {
    let Some(open) = &set.open else {
        return Ok(None);
    };
    let Some(screen) = &o.screen else {
        return Err(refused(
            o,
            LogicCode::OpenNoScreen,
            "the write set opens a screen, but this run has none to open it in: only an action's \
             answer opens one"
                .to_owned(),
        ));
    };
    if let Some(target) = &open.target
        && !screen.targets.allows(target)
    {
        let declared: Vec<&str> = screen.targets.iter().collect();
        return Err(refused(
            o,
            LogicCode::OpenTarget,
            format!(
                "action {:?} opens a screen at target {target:?}, which it does not declare \
                 (it declares {})",
                screen.action,
                declared.join(", ")
            ),
        ));
    }
    let unresolved = |message: String| refused(o, LogicCode::OpenUnresolved, message);
    let registry = state.registry();
    let model_id = open.model.as_deref().unwrap_or(o.writes.0);
    let Some(model) = registry.model(model_id) else {
        return Err(unresolved(format!(
            "`open` names model {model_id:?}, which is not installed"
        )));
    };
    if !registry.sees(o.module, &model.origin.module) {
        return Err(unresolved(format!(
            "`open` names model {model_id:?} of {:?}, which {:?} does not depend on",
            model.origin.module, o.module
        )));
    }
    if open.id.is_some() && open.filter.is_some() {
        return Err(unresolved(
            "`open` gives an id and a filter: give one record or one filter".to_owned(),
        ));
    }
    // No record holds an id past 2^53 - 1 (#958), and the answer could not carry it exactly.
    if let Some(IdRef::Id(id)) = &open.id
        && *id > MAX_SAFE_ID
    {
        return Err(unresolved(
            "`open` gives an id past 2^53 - 1, which no record holds".to_owned(),
        ));
    }
    if let Some(IdRef::Tmp(label)) = &open.id {
        set.labels()
            .resolve(set.ops.len(), label, model_id, "`open`: `id`")
            .map_err(|e| unresolved(e.message))?;
    }
    if let Some(view) = &open.view {
        offered(registry, model, view, o.module).map_err(unresolved)?;
    }
    if let Some(filter) = &open.filter {
        Compiler::new(registry, &caller.ctx)
            .logic_filter_json(model.handle(), filter, o.module)
            .map_err(|errors| {
                let found: Vec<String> = errors
                    .iter()
                    .map(|e| {
                        let at = if e.pointer.is_empty() {
                            "/"
                        } else {
                            &e.pointer
                        };
                        format!("{} at {at}", e.code)
                    })
                    .collect();
                unresolved(format!(
                    "the filter of `open` is refused: {}",
                    found.join(", ")
                ))
            })?;
    }
    Ok(Some(checked(model, open)))
}

/// The checked form of `open` on `model`.
fn checked(model: &Model, open: &Open) -> Checked {
    Checked {
        model: model.id.clone(),
        id: open.id.clone(),
        filter: open.filter.clone(),
        view: open.view.clone(),
        target: open.target.clone(),
    }
}

/// Whether `view` is a view `model` offers (one a module wrote, or a generated one) that module
/// `from` sees; the refusal's text otherwise. Any kind: the client picks how it shows it (4.3).
fn offered(registry: &Registry, model: &Model, view: &str, from: &str) -> Result<(), String> {
    let offer = registry.offered(model.handle()).and_then(|o| {
        o.records
            .iter()
            .chain(&o.record)
            .chain(&o.search)
            .find(|offer| offer.id == view)
    });
    match (offer, registry.view(view)) {
        (Some(offer), written) => {
            // A generated view is the model owner's, which the model check above already judged.
            let owner = match written {
                Some(v) if !offer.generated => v.origin.module.as_str(),
                _ => model.origin.module.as_str(),
            };
            if registry.sees(from, owner) {
                Ok(())
            } else {
                Err(format!(
                    "`open` names view {view:?} of {owner:?}, which {from:?} does not depend on"
                ))
            }
        }
        (None, Some(v)) if v.model == model.handle() => Err(format!(
            "`open` names view {view:?}, which is not a view {:?} offers (a part view, or a kind not built)",
            model.id
        )),
        (None, Some(_)) => Err(format!(
            "`open` names view {view:?}, which is not a view of {:?}",
            model.id
        )),
        (None, None) => Err(format!("`open` names view {view:?}, which does not exist")),
    }
}

impl Checked {
    /// The answer's `open`: `model` always, the id a label named resolved to the record its create
    /// made (`labels`, [`super::ops::Applied::labels`]), and the other keys as given.
    ///
    /// # Errors
    /// `ZN-S` internal when a label [`check`] passed made no record (a framework bug).
    pub(super) fn resolve(self, labels: &HashMap<String, i64>) -> Result<Json, ApiError> {
        let mut answer = json!({ "model": self.model });
        match self.id {
            Some(IdRef::Id(id)) => answer["id"] = json!(id),
            Some(IdRef::Tmp(label)) => {
                let Some(&id) = labels.get(&label) else {
                    return Err(ApiError::internal(
                        "a checked open names a label no create made",
                    ));
                };
                answer["id"] = json!(id);
            }
            None => {}
        }
        if let Some(filter) = self.filter {
            answer["filter"] = filter;
        }
        if let Some(view) = self.view {
            answer["view"] = json!(view);
        }
        if let Some(target) = self.target {
            answer["target"] = json!(target);
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;
    use zn_runtime::IdRef;

    use super::Checked;

    fn checked(id: Option<IdRef>) -> Checked {
        Checked {
            model: "demo:item".into(),
            id,
            filter: None,
            view: None,
            target: None,
        }
    }

    #[test]
    fn a_checked_open_answers_its_keys_and_resolves_its_label() {
        let labels = HashMap::from([("x".to_owned(), 42)]);
        let plain = checked(None).resolve(&labels).map_err(|e| e.code);
        assert_eq!(plain, Ok(json!({ "model": "demo:item" })));
        let stored = checked(Some(IdRef::Id(7)))
            .resolve(&labels)
            .map_err(|e| e.code);
        assert_eq!(stored, Ok(json!({ "model": "demo:item", "id": 7 })));
        let made = checked(Some(IdRef::Tmp("x".into())))
            .resolve(&labels)
            .map_err(|e| e.code);
        assert_eq!(made, Ok(json!({ "model": "demo:item", "id": 42 })));
        let full = Checked {
            model: "demo:item".into(),
            id: None,
            filter: Some(json!(["name", "=", "a"])),
            view: Some("demo:item_list".into()),
            target: Some("pane".into()),
        };
        assert_eq!(
            full.resolve(&labels).map_err(|e| e.code),
            Ok(json!({
                "model": "demo:item",
                "filter": ["name", "=", "a"],
                "view": "demo:item_list",
                "target": "pane",
            }))
        );
        // A label no create made is a framework bug, never a module's answer.
        let lost = checked(Some(IdRef::Tmp("y".into()))).resolve(&labels);
        assert!(lost.is_err());
    }
}
