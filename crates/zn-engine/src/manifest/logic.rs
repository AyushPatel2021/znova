//! The module logic contract in the manifest (docs/decisions.md section 2.2): the logic bundle, model
//! actions with their arguments, and the principal declaration. Function defaults (`Field::default_function`) and logic
//! constraints (`Constraint::Logic`) live with the field and constraint types.

use serde::{Deserialize, Serialize};

use super::{FieldKind, Unbuilt};
use crate::filter::Filter;

/// Where the build writes the bundle, relative to the module folder; the only value `logic.file` takes.
pub const LOGIC_FILE: &str = "dist/logic.js";

/// The module's logic: every `logic/*.ts` file of the module, types stripped (line and column kept),
/// joined into one ES module by the build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logic {
    /// [`LOGIC_FILE`].
    pub file: String,
    /// SHA-256 of the bundle's bytes, 64 lowercase hex digits; installing refuses a bundle that differs.
    pub sha256: String,
    /// The exported functions, sorted; every function the manifest names must be one of them.
    pub exports: Vec<String>,
    /// The source files in bundle order with the bundle line each starts on (the first on line 1), so
    /// a position in the bundle maps back to `logic/<file>.ts` line and column.
    pub files: Vec<LogicFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogicFile {
    /// `logic/<name>.ts`, relative to the module folder, or `@znova/sdk/<library>` for an SDK library
    /// the build inlined (`@znova/sdk/decimal`), which opens the bundle.
    pub path: String,
    /// Bundle line of the file's first line, from 1.
    pub line: u32,
}

/// An operation on records of a model, run by a user or by AI as that user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// `snake_case`, unique on the model.
    pub name: String,
    pub label: String,
    pub help: String,
    /// Exported logic function; returns `{ ops, messages? }` (and, once the answer is built, `open?`;
    /// decisions 4.5).
    pub function: String,
    /// What AI may do with the action. Required: there is no default (CLAUDE.md rule 10).
    pub ai: Ai,
    /// How many records the action runs on.
    pub records: Records,
    /// Roles allowed to run it (any one, implied roles included); empty means every role that can read
    /// the model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Field paths loaded into the batch besides `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Arguments the caller gives, in display order; the host checks them with the field validators
    /// and passes them to the function as `params.args`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<Param>,
    /// The records the action applies to; it is refused when a record of the batch does not match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Filter>,
    /// The fields of the model the action sets, sorted; it may set no other on the model's records.
    /// Declared, its write set and the computes it sets off are known before it runs. `None` when
    /// not declared (it may set any field it can write); present it is never empty (`zn check`
    /// ZN-E234), so an empty list cannot be read as "not declared" and fail open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    /// The mails the action may send (`ctx.after.mail`), sorted; it may send no other. An action that
    /// sends has an outbound effect, so `zn check` refuses `ai: auto` on it (ZN-E305). Present it is
    /// never empty (ZN-E304).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sends: Option<Vec<String>>,
    /// Where a screen the action opens may appear (decisions 4.5): an ordered set of target names,
    /// the first the default, the rest allowed and the fallback order. `None` when left out, which
    /// means `["current"]`; present it is never empty and never repeats a name (`zn check` ZN-E565),
    /// and each name is in `targets::TARGETS` (ZN-E564), so an empty list cannot be read as "every
    /// target" and fail open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<String>>,
    /// Not built yet (`ZN-E625`): the points the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub points: Unbuilt,
    /// Not built yet (`ZN-E625`): the actions the function runs.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub runs: Unbuilt,
    /// Not built yet (`ZN-E625`): how the action takes records another action gives it.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub batch: Unbuilt,
    /// Not built yet (`ZN-E625`): the lookups the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub finds: Unbuilt,
    /// Not built yet (`ZN-E625`): the steps after this one.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub then: Unbuilt,
    /// Not built yet (`ZN-E625`): the other models the function writes.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub changes: Unbuilt,
    /// Not built yet (`ZN-E625`): whether the host may run this over any part of the records and commit
    /// each part by itself.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub splits: Unbuilt,
    /// Not built yet (`ZN-E625`): the file fields the host reads for the call and the ones it may create.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub files: Unbuilt,
    /// Not built yet (`ZN-E625`): the form that asks for the parameters of the action.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub form: Unbuilt,
    /// Not built yet (`ZN-E625`): the settings the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub settings: Unbuilt,
    /// Not built yet (`ZN-E625`): the record whose company's settings the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub settings_of: Unbuilt,
}

/// Most arguments one action may declare (`ZN-E194`, CLAUDE.md rule 18): as many as the paths of its
/// `reads` list.
pub const MAX_ACTION_PARAMS: usize = 64;

/// One argument of an action: a value of a field kind, never stored in a record. Secrets, files and
/// many-valued relations are not arguments (`zn check` refuses `file`, `ref_many` and `children`; there
/// is no `secret` key), and no key acts on a field's stored value: no `sensitive`, `lookup`, `erase`,
/// `ai`, `subject` or `sequence`. A sealed value never travels as an argument, since arguments are copied
/// in clear into an AI proposal's request and the chat steps (decisions 2.2 "Action arguments", 7.19).
/// Nor is an argument `untrusted` (decisions 7.19 part 6): it comes from the calling user and is never
/// stored in a record, so no tool that reads records returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    /// `snake_case`, unique on the action; the key in `params.args`.
    pub name: String,
    pub label: String,
    pub help: String,
    /// Serialized as `"type": {"kind": "<name>", ...options}`, as on a field. A `money` argument's
    /// `currency` names a `ref` argument of the same action.
    #[serde(rename = "type")]
    pub kind: FieldKind,
    /// The caller must give a non-null value.
    #[serde(default, skip_serializing_if = "super::is_false")]
    pub required: bool,
    /// Personal data, as on a field; mandatory on the same kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii: Option<bool>,
    /// The value used when the caller omits the argument; must match the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    /// Not built yet (`ZN-E625`): which records a reference given as this argument may be.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub fits: Unbuilt,
}

/// What AI may do with an action (docs/decisions.md section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ai {
    /// Applied without asking, unless the session has read untrusted content.
    Auto,
    /// Run as a dry run in a rolled-back savepoint, applied on the user's confirmation.
    Confirm,
    /// Never offered to or run by AI.
    Never,
}

/// How many records an action runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Records {
    /// Exactly one record.
    One,
    /// One or more records.
    Many,
    /// No record: a model-level action, called with an empty batch.
    #[serde(rename = "none")]
    NoRecords,
}

/// The model the framework reads users from, and which of its own fields mean what. Lets the server
/// build a `Principal` without importing any module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Principal {
    /// A model of the declaring module.
    pub model: String,
    /// Required `string` or `email` field, unique on its own: the sign-in name.
    pub login: String,
    /// `bool` field; only `true` signs in.
    pub active: String,
    /// `<ref_many field>.<key field>`: the user's role records and the field of the role model that
    /// holds a role id (`sales:manager`).
    pub roles: String,
    /// `ref` field: the company the user works in now.
    pub company: String,
    /// `ref_many` field to the same model as `company`: every company the user may work in.
    pub companies: String,
    /// Optional `string` field holding the user's IANA time zone (`Europe/Brussels`); without it, or
    /// for a null or unknown value, calls use `UTC`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    /// Where a user's language is read (docs/decisions.md 7.20 part 8; `ZN-E478`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<PrincipalLanguage>,
}

/// `principal.language`: a model of the declaring module holding one row per user (`user`, its
/// required `ref` to the principal model, unique on its own) and the path from that row to a `string`
/// field holding a BCP 47 tag, through at most two `ref` hops (`language.code`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrincipalLanguage {
    pub model: String,
    pub user: String,
    pub path: String,
}

/// Logic the framework runs on a timetable (`schedules.ts`): one job per firing, run as `run_as`
/// (docs/decisions.md "Jobs and schedules"). With a `model`, the job reads the records `run_as` may
/// read that match `filter`, in pages by id, and calls `function` once per page with `id` plus the
/// `reads` paths; without one, it calls `function` once with an empty batch. The function returns a
/// write set, applied as `run_as`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// `snake_case`, unique in the module; the schedule's id is `<module>:<name>`.
    pub name: String,
    pub label: String,
    pub help: String,
    /// Five-field cron expression, read in UTC (`crate::cron`).
    pub cron: String,
    /// Exported logic function: `(batch, params) => ({ ops, messages? })`.
    pub function: String,
    /// The role the job runs as: one the module declares or sees through `depends`.
    pub run_as: String,
    /// The model whose records the job reads; `None` for one call with an empty batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Which records of `model` to read, within what `run_as` may read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<crate::filter::Filter>,
    /// Field paths loaded into the batch besides `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Not built yet (`ZN-E625`): the actions the function runs.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub runs: Unbuilt,
    /// Not built yet (`ZN-E625`): the lookups the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub finds: Unbuilt,
    /// Not built yet (`ZN-E625`): the steps after this one.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub then: Unbuilt,
    /// Not built yet (`ZN-E625`): the other models the function writes.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub changes: Unbuilt,
    /// Not built yet (`ZN-E625`): whether the host may run this over any part of the records and commit
    /// each part by itself.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub splits: Unbuilt,
    /// Not built yet (`ZN-E625`): the file fields the host reads for each page and the ones it may create.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub files: Unbuilt,
    /// Not built yet (`ZN-E625`): whether the page holds archived records.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub archived: Unbuilt,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn actions_require_ai_and_round_trip_without_defaults() {
        let src = json!({"name": "confirm", "label": "Confirm", "help": "Confirms orders",
                         "function": "confirmOrders", "ai": "confirm", "records": "many"});
        let action: Action = serde_json::from_value(src.clone()).expect("valid action");
        assert_eq!((action.ai, action.records), (Ai::Confirm, Records::Many));
        assert_eq!(serde_json::to_value(&action).expect("serializes"), src);
        let mut no_ai = src.clone();
        no_ai.as_object_mut().map(|o| o.remove("ai"));
        assert!(serde_json::from_value::<Action>(no_ai).is_err());
        let mut bad = src;
        bad["ai"] = json!("sometimes");
        assert!(serde_json::from_value::<Action>(bad).is_err());
    }

    #[test]
    fn action_params_round_trip_and_refuse_field_only_keys() {
        let src = json!({"name": "cancel", "label": "Cancel", "help": "Cancels orders",
                         "function": "cancelOrders", "ai": "confirm", "records": "many",
                         "params": [{"name": "reason", "label": "Reason", "help": "Why",
                                     "type": {"kind": "text"}, "required": true, "pii": false}]});
        let action: Action = serde_json::from_value(src.clone()).expect("valid action");
        assert_eq!(action.params.len(), 1);
        assert_eq!(action.params[0].kind, FieldKind::Text);
        assert!(action.params[0].required);
        assert_eq!(serde_json::to_value(&action).expect("serializes"), src);
        for key in [
            "secret",
            "stable_id",
            "compute",
            "default_function",
            "readonly",
            "index",
            // Refs #879: the keys that act on a stored value (decisions 2.2 "Action arguments").
            "sensitive",
            "lookup",
            "erase",
            "ai",
            "subject",
            "sequence",
            "untrusted",
        ] {
            let mut bad = src.clone();
            bad["params"][0][key] = json!(true);
            assert!(serde_json::from_value::<Action>(bad).is_err(), "{key}");
        }
    }

    #[test]
    fn logic_and_principal_refuse_unknown_keys() {
        let logic = json!({"file": LOGIC_FILE, "sha256": "0".repeat(64), "exports": ["f"],
                           "files": [{"path": "logic/order.ts", "line": 1}]});
        let parsed: Logic = serde_json::from_value(logic.clone()).expect("valid logic");
        assert_eq!(serde_json::to_value(&parsed).expect("serializes"), logic);
        let mut extra = logic;
        extra["entry"] = json!("x");
        assert!(serde_json::from_value::<Logic>(extra).is_err());
        let principal = json!({"model": "base:user", "login": "login", "active": "active",
                               "roles": "roles.key", "company": "company", "companies": "companies"});
        assert!(serde_json::from_value::<Principal>(principal.clone()).is_ok());
        let mut missing = principal;
        missing.as_object_mut().map(|o| o.remove("companies"));
        assert!(serde_json::from_value::<Principal>(missing).is_err());
    }

    /// `targets` (decisions 4.5) round-trips in its declared order, is left out when not declared,
    /// and an explicit empty list stays an empty list, never read as left out (`zn check` refuses it).
    #[test]
    fn action_targets_round_trip_and_an_empty_list_stays_empty() {
        let src = json!({"name": "open", "label": "Open", "help": "Opens the record",
                         "function": "openIt", "ai": "auto", "records": "one",
                         "targets": ["pane", "current"]});
        let action: Action = serde_json::from_value(src.clone()).expect("valid action");
        assert_eq!(
            action.targets.as_deref(),
            Some(&["pane".to_owned(), "current".to_owned()][..])
        );
        assert_eq!(serde_json::to_value(&action).expect("serializes"), src);
        let mut plain = src.clone();
        plain.as_object_mut().map(|o| o.remove("targets"));
        let action: Action = serde_json::from_value(plain.clone()).expect("valid action");
        assert_eq!(action.targets, None);
        assert_eq!(serde_json::to_value(&action).expect("serializes"), plain);
        let mut empty = src;
        empty["targets"] = json!([]);
        let action: Action =
            serde_json::from_value(empty.clone()).expect("parses; the check refuses");
        assert_eq!(action.targets, Some(Vec::new()));
        assert_eq!(serde_json::to_value(&action).expect("serializes"), empty);
    }
}
