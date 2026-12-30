//! The screen an action's answer opens (docs/decisions.md 2.2 "Where an action's screen opens", 4.5):
//! the write set's `open`, judged before its first op and answered after its last.
//!
//! [`check`] runs in [`super::ops::apply`] before any op, for every caller of the shared write path,
//! so a caller with no screen (a schedule run, and any later caller that fills
//! [`super::ops::Origin::screen`] with `None`) refuses alike. Each refusal is a module contract
//! breach that answers through `ZN-H423` (500) and rolls the transaction back, naming only the
//! action, the target words, the model, view and label names (a target, model or view longer than any
//! registry name by its length only, [`super::echoable`]) and a filter's code and pointer, never a
//! record value, a filter value or an argument:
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
use zn_engine::registry::{Model, Offer, Registry};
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
        super::echoable("`open` names a target", target)
            .map_err(|e| refused(o, LogicCode::OpenTarget, e))?;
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
    let model = seen(registry, model_id, o.module).map_err(unresolved)?;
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

/// The model `model_id` when module `from` sees it; the refusal's text otherwise.
fn seen<'r>(registry: &'r Registry, model_id: &str, from: &str) -> Result<&'r Model, String> {
    let Some(model) = registry.model(model_id) else {
        super::echoable("`open` names a model", model_id)?;
        return Err(format!(
            "`open` names model {model_id:?}, which is not installed"
        ));
    };
    if registry.sees(from, &model.origin.module) {
        Ok(model)
    } else {
        Err(format!(
            "`open` names model {model_id:?} of {:?}, which {from:?} does not depend on",
            model.origin.module
        ))
    }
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
    super::echoable("`open` names a view", view)?;
    let offer = registry.offered(model.handle()).and_then(|o| {
        o.records
            .iter()
            .chain(&o.record)
            .chain(&o.search)
            .find(|offer| offer.id == view)
    });
    judged(registry, model, view, from, offer)
}

/// [`offered`]'s answer for `view` once its `offer` (if `model` offers it) is found. A view of the
/// model it does not offer is a part view: the registry's load refuses every part kind today (they are
/// reserved, `ZN-E517`), so only a later built part kind reaches that refusal.
fn judged(
    registry: &Registry,
    model: &Model,
    view: &str,
    from: &str,
    offer: Option<&Offer>,
) -> Result<(), String> {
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

    use serde_json::{Value as Json, json};
    use zn_engine::manifest::Manifest;
    use zn_engine::registry::{MAX_ID_BYTES, Model, Registry};
    use zn_runtime::IdRef;

    use super::{Checked, judged, offered, seen};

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

    /// The spec examples, `sales` also writing `sales:customer_list`, a list of `contacts:contact`:
    /// `contacts` and `invoicing` do not see `sales`, the `sales_invoicing` bridge sees both.
    fn examples() -> Registry {
        let texts = [
            include_str!("../../../../spec/examples/base/dist/manifest.json"),
            include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
            include_str!("../../../../spec/examples/sales/dist/manifest.json"),
            include_str!("../../../../spec/examples/invoicing/dist/manifest.json"),
            include_str!("../../../../spec/examples/sales_invoicing/dist/manifest.json"),
        ];
        let mut values: Vec<Json> = texts
            .iter()
            .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
            .collect();
        let views = values[2]["views"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("sales has views"));
        views.insert(
            0,
            json!({ "id": "sales:customer_list", "kind": "list", "model": "contacts:contact",
                    "template": [{ "tag": "field", "line": 3, "attributes": { "name": "name" } }] }),
        );
        let manifests: Vec<Manifest> = values
            .into_iter()
            .map(|v| serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}")))
            .collect();
        Registry::load(&manifests, &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:#?}"))
    }

    fn model<'r>(registry: &'r Registry, id: &str) -> &'r Model {
        registry
            .model(id)
            .unwrap_or_else(|| panic!("no model {id}"))
    }

    /// `open` names a model the declaring module sees: its own, or one of a module it depends on.
    #[test]
    fn an_open_names_only_a_model_its_module_sees() {
        let reg = examples();
        let id = |r: Result<&Model, String>| r.map(|m| m.id.clone());
        assert_eq!(
            id(seen(&reg, "sales:order", "sales")),
            Ok("sales:order".into())
        );
        assert_eq!(
            id(seen(&reg, "contacts:contact", "sales")),
            Ok("contacts:contact".into())
        );
        for from in ["contacts", "invoicing"] {
            assert_eq!(
                id(seen(&reg, "sales:order", from)),
                Err(format!(
                    "`open` names model \"sales:order\" of \"sales\", which {from:?} does not depend on"
                ))
            );
        }
        assert_eq!(
            id(seen(&reg, "other:thing", "sales")),
            Err("`open` names model \"other:thing\", which is not installed".into())
        );
        // At the longest registry name the name is echoed; one byte past it, only its length.
        let at = format!("a:{}", "b".repeat(MAX_ID_BYTES - 2));
        let past = format!("{at}b");
        let refused = id(seen(&reg, &at, "sales")).err().unwrap_or_default();
        assert!(
            refused.contains(&at) && refused.ends_with("is not installed"),
            "{refused}"
        );
        let refused = id(seen(&reg, &past, "sales")).err().unwrap_or_default();
        assert_eq!(
            refused,
            "`open` names a model of 129 bytes, longer than any name the registry holds (128)"
        );
    }

    /// `open` names a view the model offers, written by a module the declaring module sees or
    /// generated for the model's owner.
    #[test]
    fn an_open_names_only_a_view_the_model_offers_and_its_module_sees() {
        let reg = examples();
        let contact = model(&reg, "contacts:contact");
        let order = model(&reg, "sales:order");
        for from in ["sales", "sales_invoicing"] {
            assert_eq!(offered(&reg, contact, "sales:customer_list", from), Ok(()));
        }
        // Written by sales, which invoicing does not depend on.
        assert_eq!(
            offered(&reg, contact, "sales:customer_list", "invoicing"),
            Err("`open` names view \"sales:customer_list\" of \"sales\", which \"invoicing\" does not \
                 depend on"
                .into())
        );
        // Generated: the model owner's, which invoicing sees.
        assert_eq!(
            offered(&reg, contact, "contacts:contact_form", "invoicing"),
            Ok(())
        );
        assert_eq!(
            offered(&reg, order, "sales:customer_list", "sales"),
            Err(
                "`open` names view \"sales:customer_list\", which is not a view of \"sales:order\""
                    .into()
            )
        );
        assert_eq!(
            offered(&reg, order, "sales:nothing", "sales"),
            Err("`open` names view \"sales:nothing\", which does not exist".into())
        );
        // A view of the model it does not offer: a served registry holds none today (every part kind
        // is reserved and refused at load), so the offer is left out by hand.
        assert_eq!(
            judged(&reg, order, "sales:order_list", "sales", None),
            Err("`open` names view \"sales:order_list\", which is not a view \"sales:order\" offers \
                 (a part view, or a kind not built)"
                .into())
        );
        let at = format!("sales:{}", "v".repeat(MAX_ID_BYTES - 6));
        let refused = offered(&reg, order, &at, "sales").err().unwrap_or_default();
        assert!(
            refused.contains(&at) && refused.ends_with("does not exist"),
            "{refused}"
        );
        let refused = offered(&reg, order, &format!("{at}v"), "sales")
            .err()
            .unwrap_or_default();
        assert_eq!(
            refused,
            "`open` names a view of 129 bytes, longer than any name the registry holds (128)"
        );
    }
}
