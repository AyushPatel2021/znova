//! The compiled module manifest: the contract between module authoring (`@znova/sdk`), the core and
//! every derived artifact. `spec/manifest.schema.json` describes the same shape for other languages.
//!
//! Unknown keys are rejected everywhere, so a typo in a manifest is an error, never a silent default. A
//! key a later release builds is read here first, by name only ([`Unbuilt`]), and refused by `zn check`
//! (`ZN-E625`; docs/decisions.md 4.2 part 11.3).

mod formula;
mod logic;
mod mail;
mod privacy;
mod sequence;
mod template;
mod unbuilt;
mod view;

use serde::{Deserialize, Serialize};

pub use formula::{
    Arith, CURRENCY_SCALE, FieldNode, Formula, FormulaScale, MAX_SCALE, OpNode, ResultScale,
    Rounding, Scale, SumNode, SumOp, ValueNode,
};
pub use logic::{
    Action, Ai, LOGIC_FILE, Logic, LogicFile, MAX_ACTION_PARAMS, Param, Principal,
    PrincipalLanguage, Records, Schedule,
};
pub use mail::{
    Accept, MAX_MAIL_EXPIRES_S, MAX_MAIL_TO, Mail, MailFrom, MailRecords, Mailbox, Replies, Stream,
    Timeline,
};
pub use privacy::{MAX_RETENTION_DAYS, PLACEHOLDER_MAX_CHARS, Retention, RetentionAction, Subject};
pub use sequence::{
    Assign, COUNTER_MAX, Date, FORMAT_MAX_CHARS, Format, FormatError, Part, Reset, SCOPE_MAX,
    Sequence, SequenceKind, WHEN_MAX, WIDTH_MAX,
};
pub use template::{Brand, Partial, Report, ReportRecords, TemplatePatch};
pub use unbuilt::Unbuilt;
pub use view::grammar::{Grammar, GrammarError};
pub(crate) use view::option::distinct;
pub use view::option::{ALL, OptionScalar, OptionValue};
pub use view::patch::{Op, OpKind, Place, ViewPatch};
pub use view::policy::{Arity, DirectivePolicy, Grammars, ViewPolicy, view_policy};
pub use view::template::{Directive, Element, Node};
pub use view::{
    Axis, Bucket, GroupTerm, MAX_GROUP_DEFAULT_TERMS, MAX_MERGED_VIEW_DEPTH, MAX_MERGED_VIEW_NODES,
    MAX_PATCH_OPS, MAX_TARGET_STEPS, MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS, MAX_VIEW_BYTES,
    MAX_VIEW_DEPTH, MAX_VIEW_ID_BYTES, MAX_VIEW_NODES, MAX_VIEW_OPTION_TEXT, MAX_VIEW_PAGE,
    MAX_VIEW_PATCHES, MAX_VIEWS, View,
};

use crate::filter::Filter;

// Serialization writes only what differs from the default, so a manifest holds exactly what the author
// set. Deserialization accepts both forms.
#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes skip predicates by reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// Version of the manifest format itself. Bumped only with a manifest upcaster.
pub const MANIFEST_FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: u32,
    pub module: ModuleInfo,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Model>,
    /// Fields added to models owned by other modules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<ModelExtension>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<Role>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access: Vec<ModelAccess>,
    /// Not built yet (`ZN-E625`): who may read and write a field, per role.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub field_access: Unbuilt,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RecordRule>,
    /// Where the framework finds users; at most one installed module declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    /// Logic the framework runs on a timetable (`schedules.ts`), each firing a job run as a declared
    /// role. Serialized before `logic`, which the build appends last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<Schedule>,
    /// Mail the module sends (`mail/<name>/<name>.ts`), sorted by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mails: Vec<Mail>,
    /// Inbound handlers the module offers (`mailboxes.ts`), sorted by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mailboxes: Vec<Mailbox>,
    /// Reports the module prints (`reports/<name>/<name>.ts`), sorted by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<Report>,
    /// Template partials (`partials/<name>.html`), sorted by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partials: Vec<Partial>,
    /// Patches of templates by block name (`patches/<name>.html`), sorted by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<TemplatePatch>,
    /// Views (`views/<name>.vue`): each root's declaration, sorted by id (docs/decisions.md 4.2 part
    /// 11). Serialized before `logic`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<View>,
    /// View patches (`views/<name>.vue` whose root is `<patch>`), sorted by id (docs/decisions.md
    /// 4.4 parts 1 and 6). Serialized after `views` and before `logic`; left out when empty and
    /// refused when written empty, so a module without them writes a byte-identical manifest.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "view::template::non_empty_list"
    )]
    pub view_patches: Vec<ViewPatch>,
    /// Not built yet (`ZN-E625`): the data steps of a release of the module.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub migrations: Unbuilt,
    /// The module's logic bundle, written by the build when the module has `logic/*.ts` files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logic: Option<Logic>,
    /// Not built yet (`ZN-E625`): the apps of the launcher, with their menus.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub apps: Unbuilt,
    /// Not built yet (`ZN-E625`): what this module adds to another module's app.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub app_extensions: Unbuilt,
    /// Not built yet (`ZN-E625`): other defaults for the settings of a module this one depends on.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub setting_defaults: Unbuilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleInfo {
    /// `snake_case`, unique across the catalogue.
    pub name: String,
    /// Semver of the module.
    pub version: String,
    /// Semver range of compatible framework versions, e.g. `^0.1`.
    pub framework: String,
    pub label: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    /// Installs automatically once every dependency is installed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bridge: bool,
    /// Module files switched off for debugging (`models/<name>.ts`, `logic/<name>.ts`), sorted. Their
    /// definitions are not loaded, but their tables and data stay: a manifest that lists any is a dev
    /// build, which is never applied to a non-dev database (docs/decisions.md section 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    /// The BCP 47 tag of the language the module's labels are written in (docs/decisions.md 7.20
    /// part 8); absent is `en`, which is never written (`ZN-E479`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// `<module>:<entity>`; the module part equals the owning module's name.
    pub id: String,
    /// Stable id from `schema.lock.json`, unique within the module, never reused.
    pub stable_id: u32,
    pub label: String,
    pub help: String,
    pub fields: Vec<Field>,
    /// Default sort; when empty the engine sorts by `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<OrderTerm>,
    /// Field used to display a record in references and search results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default, skip_serializing_if = "Capabilities::is_empty")]
    pub capabilities: Capabilities,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<Constraint>,
    /// Operations users (and AI, as the user) run on the model's records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// A `ref` field of the model: a row is readable when the row it points at is, and writable when
    /// that row is updatable (`access.follow`, docs/decisions.md section 4 "Module authoring").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<String>,
    /// The model represents a person: an erasure starts at one of its records (decisions 7.11 part 3).
    #[serde(default, skip_serializing_if = "is_false")]
    pub person: bool,
    /// Records past this period are deleted or anonymised by `zn maintain` (decisions 7.11 part 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// Not built yet (`ZN-E625`): values this model's logic asks other modules to add to.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub points: Unbuilt,
    /// Not built yet (`ZN-E625`): checks before one of the actions.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub guards: Unbuilt,
    /// Not built yet (`ZN-E625`): rules the database holds under a condition or over a range.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub database_rules: Unbuilt,
    /// Not built yet (`ZN-E625`): the `bool` field that says whether a record is in use.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub archive: Unbuilt,
    /// Not built yet (`ZN-E625`): whether a record may be copied.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub duplicate: Unbuilt,
    /// Not built yet (`ZN-E625`): the reference to the record's parent.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub tree: Unbuilt,
    /// Not built yet (`ZN-E625`): the model holds the module's settings.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub settings: Unbuilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelExtension {
    /// Model id owned by a module listed in `depends`.
    pub target: String,
    /// Fields this module adds; their stable ids come from this module's lockfile.
    pub fields: Vec<Field>,
    /// Logic or caller checks of the target this module switches off, by name, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable: Vec<String>,
    /// Actions this module adds to the target (decisions 2.2 "Actions"): run by this module's bundle
    /// and judged in its perspective; a name is unique on the model across modules (`ZN-E179`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Not built yet (`ZN-E625`): checks on the target.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub constraints: Unbuilt,
    /// Not built yet (`ZN-E625`): changes of its stored computes.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub overrides: Unbuilt,
    /// Not built yet (`ZN-E625`): what this module adds to the target's points.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub fills: Unbuilt,
    /// Not built yet (`ZN-E625`): checks before one of the target's actions.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub guards: Unbuilt,
    /// Not built yet (`ZN-E625`): what runs after one of the target's actions.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub steps: Unbuilt,
    /// Not built yet (`ZN-E625`): narrower conditions on what the target's references may choose.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub fits: Unbuilt,
    /// Not built yet (`ZN-E625`): rules the database holds under a condition or over a range.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub database_rules: Unbuilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-field flags, mirrored 1:1 in the JSON contract"
)]
pub struct Field {
    /// `snake_case`; references are named after their target, never with an `_id` suffix.
    pub name: String,
    /// Stable id from `schema.lock.json`, never reused. Unique within (declaring module, model): an
    /// extension's fields are numbered by the extending module's own lockfile (`physical::FieldKey`).
    pub stable_id: u32,
    pub label: String,
    pub help: String,
    /// Serialized as `"type": {"kind": "<name>", ...options}`.
    #[serde(rename = "type")]
    pub kind: FieldKind,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub readonly: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub index: bool,
    /// Personal data. Mandatory on string-like, json, file, date and datetime kinds (`zn check` refuses
    /// `None` there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii: Option<bool>,
    /// Never returned, logged, exported, embedded or sent to a model provider.
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
    /// Personal data stored sealed (decisions 7.11 part 2); implies `pii`. Compared only for equality,
    /// and only with `lookup`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sensitive: bool,
    /// A sensitive field with an equality hash, so it can be filtered on with `=`, `in` and null tests
    /// and carry a unique rule.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lookup: bool,
    /// The value an anonymisation writes to this personal field; null (or the kind's placeholder on a
    /// required field) when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erase: Option<serde_json::Value>,
    /// A personal field AI paths may see; without it, the field will be masked in a prompt, a tool
    /// result or an embedding once the AI path is built (decisions 7.11 part 7).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ai: bool,
    /// A text-holding field whose value comes from outside the tenant's people (inbound mail, what a
    /// call writes): a non-null value read by an AI tool taints the run (decisions 7.19 part 6).
    #[serde(default, skip_serializing_if = "is_false")]
    pub untrusted: bool,
    /// On a `ref`: what erasing the person it points at does to this record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Subject>,
    /// JSON default for new records; must match the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<Compute>,
    /// Exported logic function that gives a new record its value when the create omits the field;
    /// called once per batch of new rows. Exclusive with `default` and `compute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_function: Option<String>,
    /// On a stored `string` field: the framework numbers the record (docs/decisions.md 7.17).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<Sequence>,
    /// Not built yet (`ZN-E625`): which records a reference of this record may choose.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub fits: Unbuilt,
    /// Not built yet (`ZN-E625`): the field paths `default_function` reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub default_reads: Unbuilt,
    /// Not built yet (`ZN-E625`): whether a copy of the record takes the value.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub duplicate: Unbuilt,
    /// Not built yet (`ZN-E625`): the settings the default reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub default_settings: Unbuilt,
    /// Not built yet (`ZN-E625`): what the field holds a value of its own for, such as a company.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub by: Unbuilt,
}

/// The storage and behaviour of a field: `{"kind": "<name>", ...options}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldKind {
    String {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
    Text,
    /// Sanitized HTML.
    RichText,
    Email,
    Phone,
    Url,
    Bool,
    Int,
    Decimal {
        precision: u8,
        scale: u8,
    },
    /// Decimal amount whose currency comes from `currency`, a reference field on the same model.
    Money {
        currency: String,
    },
    Date,
    Datetime,
    Enum {
        values: Vec<EnumValue>,
    },
    /// Points to one record of `target`.
    Ref {
        target: String,
        #[serde(default, skip_serializing_if = "OnDelete::is_default")]
        on_delete: OnDelete,
    },
    /// Points to many records of `target` (stored in a link table).
    RefMany {
        target: String,
    },
    /// The records of `target` whose `inverse` reference points here. Stores nothing itself.
    Children {
        target: String,
        inverse: String,
    },
    Json,
    File {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mime: Vec<String>,
        /// Not built yet (`ZN-E625`): the text encodings besides UTF-8 a file may have.
        #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
        encodings: Unbuilt,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumValue {
    /// `snake_case`; stored as text.
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnDelete {
    #[default]
    Restrict,
    Cascade,
    SetNull,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compute {
    /// Exported function in the module's logic bundle; takes the whole batch. Empty, and not written,
    /// only beside `on_read`, which has none; `zn check` refuses it empty elsewhere (`ZN-E136`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub function: String,
    /// Field paths (`lines.amount`) whose change triggers recomputation.
    pub depends: Vec<String>,
    /// Stored computes are written to a column and can be filtered and sorted on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub store: bool,
    /// A formula compute's recorded expression; `function` is the bundle's evaluation of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<Formula>,
    /// Not built yet (`ZN-E625`): the points the function reads.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub points: Unbuilt,
    /// Not built yet (`ZN-E625`): whether the function converts between time zones.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub zones: Unbuilt,
    /// Not built yet (`ZN-E625`): how the value is worked out when it is read, with no function.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub on_read: Unbuilt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderTerm {
    pub field: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub desc: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-field flags, mirrored 1:1 in the JSON contract"
)]
pub struct Capabilities {
    /// Field-level change history.
    #[serde(default, skip_serializing_if = "is_false")]
    pub history: bool,
    /// Messages, notes and threads on each record, with the roles that post and see internal notes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "mail::timeline"
    )]
    pub timeline: Option<Timeline>,
    /// Included in global and full-text search over these fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search: Vec<String>,
    /// Kept in the semantic index over these field paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embed: Vec<String>,
    /// Records may carry attachments.
    #[serde(default, skip_serializing_if = "is_false")]
    pub files: bool,
    /// Projected to the analytics store when one is configured.
    #[serde(default, skip_serializing_if = "is_false")]
    pub analytics: bool,
    /// Rows cannot change once `immutable_when` holds (e.g. posted entries): an update or a delete of one
    /// is refused (`ZN-H449`, docs/decisions.md 2.2 "Locked records"), judged on the row as it stood before
    /// the write. Its match refuses, so it compiles through `Compiler::denying_filter`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immutable_when: Option<Filter>,
    /// The company model's logo and colours for templates (docs/decisions.md 7.24 part 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<Brand>,
    /// The model that holds currencies, and which of its fields hold the code, the decimals and the
    /// symbol (docs/decisions.md 7.20 part 2; `ZN-E474`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<CurrencyCapability>,
    /// Not built yet (`ZN-E625`): the reference to the record's company.
    #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
    pub company: Unbuilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Constraint {
    Unique {
        name: String,
        fields: Vec<String>,
        message: String,
    },
    /// Every row must satisfy `filter` (same-row fields only).
    Check {
        name: String,
        filter: Filter,
        message: String,
    },
    /// An exported logic function returns the rows that break the rule (`[{ row, message, field? }]`);
    /// `message` summarises the rule for docs, tools and the error title.
    Logic {
        name: String,
        function: String,
        /// Field paths the function receives; a change to one of them checks the row again.
        depends: Vec<String>,
        message: String,
        /// Not built yet (`ZN-E625`): the lookups the function reads.
        #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
        finds: Unbuilt,
        /// Not built yet (`ZN-E625`): the settings the function reads.
        #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
        settings: Unbuilt,
        /// Not built yet (`ZN-E625`): the record whose company's settings the function reads.
        #[serde(default, skip_serializing_if = "Unbuilt::is_absent")]
        settings_of: Unbuilt,
    },
    /// A condition on the written row that names the caller (`$ctx user`, `company` or `companies`),
    /// judged under the caller's context on every created row and on an update when the op or the write
    /// path sets a path it reads (docs/decisions.md 2.2 "Caller checks"). Its depends are the paths
    /// `filter` reads, derived ([`Constraint::caller_depends`]), never stored. No database object: the
    /// planner renders nothing.
    Caller {
        name: String,
        filter: Filter,
        message: String,
        /// The field a failure points the user at: one `filter` names.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
}

/// The fix text of a check constraint the planner cannot render (`ZN-M060` at install, `ZN-E335` in
/// `zn check`): one text, so the two never drift.
pub const CHECK_UNPLANNED_FIX: &str =
    "enforce it in a constraint function in logic until the planner renders filter checks";

/// The system columns the write path sets on every update, whatever the op names (decisions 2.2
/// "Caller checks", "When it runs"): the row's `version` and who changed it when.
pub const UPDATE_SETS: [&str; 3] = ["version", "updated_at", "updated_by"];

impl Constraint {
    /// Whether the schema planner can render this constraint today. A `where` check cannot until the
    /// filter compiler renders DDL checks (decisions 5); `zn check` refuses what the planner refuses.
    #[must_use]
    pub const fn planner_renders(&self) -> bool {
        !matches!(self, Self::Check { .. })
    }

    /// The constraint's name, unique on its model.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Unique { name, .. }
            | Self::Check { name, .. }
            | Self::Logic { name, .. }
            | Self::Caller { name, .. } => name,
        }
    }

    /// A caller check's depends: the distinct paths its filter reads, in the order it first reads
    /// them. An update runs the check exactly when the op or the write path sets one of these
    /// ([`Constraint::caller_runs`]; decisions 2.2 "Caller checks", "When it runs"). Empty for any
    /// other kind.
    #[must_use]
    pub fn caller_depends(&self) -> Vec<&str> {
        let Self::Caller { filter, .. } = self else {
            return Vec::new();
        };
        let mut out: Vec<&str> = Vec::new();
        let mut todo = vec![filter];
        while let Some(f) = todo.pop() {
            match f {
                Filter::And(items) | Filter::Or(items) => todo.extend(items.iter().rev()),
                Filter::Not(inner) => todo.push(inner),
                Filter::Cond(c) => {
                    if !out.contains(&c.path.as_str()) {
                        out.push(&c.path);
                    }
                }
                // A window reads its start and its end (#603).
                Filter::Window(w) => {
                    for path in std::iter::once(&w.start).chain(&w.end) {
                        if !out.contains(&path.as_str()) {
                            out.push(path);
                        }
                    }
                }
            }
        }
        out
    }

    /// Whether a write runs this caller check (decisions 2.2 "Caller checks", "When it runs"): on
    /// every created row; on an update only when the op or the write path sets a path the filter
    /// reads. `sets` holds the fields the op names, one it sets to the value it already holds included
    /// (no old value is read); the write path adds [`UPDATE_SETS`] to every update, while `created_by`
    /// and `created_at` are set only on a create. Never for any other kind.
    #[must_use]
    pub fn caller_runs(&self, create: bool, sets: &[&str]) -> bool {
        matches!(self, Self::Caller { .. })
            && (create
                || self
                    .caller_depends()
                    .iter()
                    .any(|p| sets.contains(p) || UPDATE_SETS.contains(p)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    /// `<module>:<role>`.
    pub id: String,
    pub label: String,
    pub help: String,
    /// Roles whose rights this role includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implies: Vec<String>,
}

/// Which operations a role may perform on a model. A user has a right if any of their roles grants it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-field flags, mirrored 1:1 in the JSON contract"
)]
pub struct ModelAccess {
    pub model: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub read: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub create: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub delete: bool,
}

/// Row-level rule. Rules with roles grant (a user passes if any of their roles' rules match); rules without roles restrict
/// everyone (all must match). Both compile to SQL on read, update and delete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordRule {
    pub name: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    pub filter: Filter,
    pub ops: RuleOps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-field flags, mirrored 1:1 in the JSON contract"
)]
pub struct RuleOps {
    #[serde(default, skip_serializing_if = "is_false")]
    pub read: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub create: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub delete: bool,
}

/// `capabilities.currency` (docs/decisions.md 7.20 part 2): field names of the declaring model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrencyCapability {
    /// A required `string` field with a unique constraint on it alone: the ISO 4217 code.
    pub code: String,
    /// A required `int` field: the currency's minor unit, the decimals its amounts keep.
    pub decimals: String,
    /// An optional `string` field: the symbol shown beside an amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

impl Capabilities {
    /// No capability is turned on.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl OnDelete {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Folders whose files `disabled` may name: the folders the build loads definitions and logic from.
pub const DISABLED_FOLDERS: [&str; 2] = ["models", "logic"];
/// The folder of views `disabled` may name as `views/<name>.vue` (docs/decisions.md 4.2 part 11.3):
/// the build parses no disabled view and writes no entry for it.
pub const DISABLED_VIEWS: &str = "views";

impl Manifest {
    /// A dev build: the module has files switched off. Installing it on a non-dev database is refused.
    #[must_use]
    pub fn is_dev_build(&self) -> bool {
        !self.module.disabled.is_empty()
    }

    /// Whether this module switched off the file that defines `model_id` ([`model_file`]).
    #[must_use]
    pub fn disables_model(&self, model_id: &str) -> bool {
        model_file(&self.module.name, model_id).is_some_and(|f| self.module.disabled.contains(&f))
    }
}

/// The file of `module` that defines `model_id`: `models/<entity>.ts` for its own model,
/// `models/<owner>_<entity>.ts` for its extension of another module's model. `None` for a malformed id.
#[must_use]
pub fn model_file(module: &str, model_id: &str) -> Option<String> {
    let (owner, entity) = model_id.split_once(':')?;
    Some(if owner == module {
        format!("models/{entity}.ts")
    } else {
        format!("models/{owner}_{entity}.ts")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_not_written_and_round_trip() {
        let src = json!({
            "format": 1,
            "module": {"name": "crm", "version": "0.1.0", "framework": "^0.1", "label": "CRM",
                       "summary": "Leads"},
            "models": [{"id": "crm:lead", "stable_id": 1, "label": "Lead", "help": "A sales lead",
                        "fields": [{"name": "name", "stable_id": 1, "label": "Name", "help": "Lead name",
                                    "type": {"kind": "string", "max": 120}, "required": true,
                                    "pii": false}]}]
        });
        let manifest: Manifest = serde_json::from_value(src.clone()).expect("valid manifest");
        assert_eq!(serde_json::to_value(&manifest).expect("serializes"), src);
    }

    #[test]
    fn disabled_files_name_own_models_and_extensions() {
        let src = json!({
            "format": 1,
            "module": {"name": "sales", "version": "0.1.0", "framework": "^0.1", "label": "Sales",
                       "summary": "Orders", "disabled": ["logic/order.ts", "models/contacts_contact.ts",
                                                         "models/order_line.ts"]}
        });
        let manifest: Manifest = serde_json::from_value(src.clone()).expect("valid manifest");
        assert_eq!(serde_json::to_value(&manifest).expect("serializes"), src);
        assert!(manifest.is_dev_build());
        assert!(manifest.disables_model("sales:order_line"));
        assert!(manifest.disables_model("contacts:contact"));
        assert!(!manifest.disables_model("sales:order"));
        assert!(!manifest.disables_model("order_line"));
        let mut plain = manifest.clone();
        plain.module.disabled.clear();
        assert!(!plain.is_dev_build());
        assert!(!plain.disables_model("sales:order_line"));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let bad = json!({"format": 1, "modul": {}});
        assert!(serde_json::from_value::<Manifest>(bad).is_err());
    }

    #[test]
    fn privacy_keys_round_trip_in_their_order() {
        let src = json!({
            "format": 1,
            "module": {"name": "crm", "version": "0.1.0", "framework": "^0.1", "label": "CRM",
                       "summary": "Leads"},
            "models": [{"id": "crm:lead", "stable_id": 1, "label": "Lead", "help": "A sales lead",
                        "fields": [{"name": "tax", "stable_id": 1, "label": "Tax", "help": "Tax number",
                                    "type": {"kind": "string"}, "pii": true, "sensitive": true,
                                    "lookup": true, "erase": "none", "default": "x"},
                                   {"name": "name", "stable_id": 2, "label": "Name", "help": "Name",
                                    "type": {"kind": "text"}, "pii": true, "ai": true},
                                   {"name": "owner", "stable_id": 3, "label": "Owner", "help": "Owner",
                                    "type": {"kind": "ref", "target": "crm:lead"},
                                    "subject": {"retain": "Kept"}},
                                   {"name": "closed", "stable_id": 4, "label": "Closed", "help": "End",
                                    "type": {"kind": "date"}, "pii": false},
                                   {"name": "every", "stable_id": 5, "label": "Every", "help": "All keys",
                                    "type": {"kind": "ref", "target": "crm:lead"}, "pii": true,
                                    "secret": true, "sensitive": true, "lookup": true, "erase": 0,
                                    "ai": true, "subject": "delete", "default": 1}],
                        "person": true,
                        "retention": {"field": "closed", "after": 30, "action": "delete", "min": 7}}]
        });
        let manifest: Manifest = serde_json::from_value(src.clone()).expect("valid manifest");
        let back = serde_json::to_string(&manifest).expect("serializes");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&back).expect("json"),
            src
        );
        // One field holding every key (serde alone: zn check would refuse the mix) pins where each sits.
        let every = serde_json::to_string(&manifest.models[0].fields[4]).expect("serializes");
        let order = [
            "\"pii\"",
            "\"secret\"",
            "\"sensitive\"",
            "\"lookup\"",
            "\"erase\"",
            "\"ai\"",
            "\"subject\"",
            "\"default\"",
        ];
        let at: Vec<usize> = order.iter().filter_map(|k| every.find(k)).collect();
        assert!(at.len() == order.len() && at.is_sorted(), "{every}");
        let tax = serde_json::to_string(&manifest.models[0].fields[0]).expect("serializes");
        assert!(tax.find("\"secret\"").is_none() && tax.find("\"ai\"").is_none());
        // Model keys: person and retention after the fields.
        let lead = serde_json::to_string(&manifest.models[0]).expect("serializes");
        let keys = ["\"fields\"", "\"person\"", "\"retention\""];
        let at: Vec<usize> = keys.iter().filter_map(|k| lead.find(k)).collect();
        assert!(at.len() == keys.len() && at.is_sorted(), "{lead}");
        let model = &manifest.models[0];
        assert!(model.person);
        assert_eq!(model.retention.as_ref().map(Retention::least), Some(7));
        assert_eq!(
            model.fields[2].subject,
            Some(Subject::Retain("Kept".to_owned()))
        );
        let mut bad = src;
        bad["models"][0]["fields"][2]["subject"] = json!("retain");
        assert!(serde_json::from_value::<Manifest>(bad).is_err());
    }
}
