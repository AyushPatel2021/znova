//! The resolved installation: every module in install order, every model with its table, every field
//! with its column (a `ref_many` with its link table), kind and target, and the access entries and
//! record rules of each model, the actions of each model, the logic bundle of each module and the
//! principal declaration. The API, the compiler and the schema planner all read this one value.
//!
//! Lookups by model id, model key, field name, role id and module name are hash lookups.

mod actions;
mod build;
mod disable;
mod graph;
mod held;
mod mail;
mod principal;
mod privacy;
mod schedules;
mod security;
mod template;
// Appended: gapless numbering (docs/decisions.md 7.17).
mod sequence;
// Appended: views and what each model offers (docs/decisions.md 4.2 part 11).
mod views;
// Appended: the currency capability (docs/decisions.md 7.20 part 2).
pub(crate) mod currency;

use std::collections::{HashMap, HashSet};

use serde_json::Value as Json;
use zn_sql::Ident;

pub(crate) use build::build;
pub use currency::Currency;
pub use graph::{Active, Waiting, active, install_set};
pub use principal::Language;
pub use privacy::{Edge, Erasure, Fate};
pub use sequence::DateFill;
pub use views::{Offer, Offered, View, ViewPatch};

use crate::check::Finding;
use crate::filter::Filter;
use crate::manifest::{
    Accept, Ai, Capabilities, Compute, Constraint, FieldKind, Logic, MailFrom, MailRecords,
    Manifest, OrderTerm, Records, Replies, ReportRecords, Retention, RuleOps, Sequence, Stream,
    Subject,
};
use crate::physical::{Catalog, FieldKey, ModelKey};

/// The longest name or id the registry holds, in bytes: a mail, mailbox or schedule id, a module name
/// at its limit ([`zn_sql::ident::MAX_IDENT_LEN`]), a colon and a name part of `MAX_MAIL_NAME` (64;
/// a schedule's, `MAX_SCHEDULE_NAME`, is no longer). Every other name is shorter: a model id is its
/// table's name (`<module>_<entity>`, at most 63), a field or module name at most 63, a view id a
/// module name, a colon and a view name of at most 63 (one of 64 to 70 bytes is a generated view's
/// name, whose `<module>:<entity>` is a model id), and a target a word of
/// [`crate::targets::TARGETS`]. A host that would echo a name module logic gave refuses one past this
/// without echoing it.
pub const MAX_ID_BYTES: usize = zn_sql::ident::MAX_IDENT_LEN + 1 + mail::MAX_MAIL_NAME;

const _: () = {
    assert!(schedules::MAX_SCHEDULE_NAME <= mail::MAX_MAIL_NAME);
    // A written view's name part is no longer than a mail's.
    assert!(crate::check::views::NAME_MAX <= mail::MAX_MAIL_NAME);
    let mut i = 0;
    while i < crate::targets::TARGETS.len() {
        assert!(crate::targets::TARGETS[i].name.len() <= MAX_ID_BYTES);
        i += 1;
    }
};

/// Where a resolved item was declared: its module and the JSON pointer into that module's manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub module: String,
    pub pointer: String,
}

/// Handle to a model of one registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModelRef(usize);

/// Handle to a role of one registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RoleRef(usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    pub version: String,
    pub depends: Vec<String>,
    pub bridge: bool,
    /// The logic bundle, when the module has logic.
    pub logic: Option<Logic>,
    /// Files switched off in module.ts (`manifest.module.disabled`); non-empty in a dev build.
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub key: ModelKey,
    pub table: Ident,
    pub label: String,
    pub help: String,
    pub order: Vec<OrderTerm>,
    pub display: Option<String>,
    pub capabilities: Capabilities,
    pub constraints: Vec<Constraint>,
    pub origin: Origin,
    /// Actions declared by the model's owner, with their roles resolved.
    pub actions: Vec<Action>,
    /// The `ref` field whose target's rules this model's rows follow (`access.follow`).
    pub follow: Option<String>,
    /// The model represents a person: an erasure starts at one of its records.
    pub person: bool,
    /// Records past this period go in `zn maintain`'s retention run.
    pub retention: Option<Retention>,
    handle: ModelRef,
    /// Owner fields first, then extension fields in install order.
    fields: Vec<Field>,
    field_index: HashMap<String, usize>,
    grants: Vec<Grant>,
    rules: Vec<Rule>,
    /// Fields that failed to resolve (already reported); paths through them are not reported again.
    broken: HashSet<String>,
    /// The keys after `tenant_id` of the indexes the planner builds on the table, each column with
    /// whether it is `DESC NULLS LAST`, the primary key's `(id)` first ([`Model::held`]).
    keys: Vec<Vec<(Ident, bool)>>,
}

/// How a field is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// A column of the model's table.
    Column(Ident),
    /// A `ref_many` link table with `source` and `target` columns.
    Link(Ident),
    /// Nothing stored: `children` and computes without `store`.
    Virtual,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-field flags, mirrored from the manifest"
)]
pub struct Field {
    pub name: String,
    pub key: FieldKey,
    pub label: String,
    pub help: String,
    pub kind: FieldKind,
    pub storage: Storage,
    /// The model a `ref`, `ref_many` or `children` field points to.
    pub target: Option<ModelRef>,
    pub required: bool,
    pub readonly: bool,
    pub index: bool,
    pub pii: bool,
    pub secret: bool,
    /// Stored sealed (decisions 7.11 part 2); implies `pii`.
    pub sensitive: bool,
    /// A sensitive field with an equality hash.
    pub lookup: bool,
    /// The value an anonymisation writes, when the module gives one.
    pub erase: Option<Json>,
    /// A personal field AI paths may see unmasked (the masking comes with the AI path, decisions 7.11 part 7).
    pub ai: bool,
    /// Holds text from outside the tenant's people; reading a value taints an AI run (decisions 7.19 part 6).
    pub untrusted: bool,
    /// On a `ref`: what erasing the person it points at does to this record.
    pub subject: Option<Subject>,
    pub default: Option<Json>,
    pub compute: Option<Compute>,
    pub origin: Origin,
    /// Exported logic function giving new records a value when the create omits the field.
    pub default_function: Option<String>,
    /// The framework numbers the record (docs/decisions.md 7.17); nothing draws yet (SQ1).
    pub sequence: Option<Sequence>,
}

/// Model-level rights one role has, from one access entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-operation flags, mirrored from the manifest"
)]
pub struct Grant {
    pub role: RoleRef,
    pub read: bool,
    pub create: bool,
    pub update: bool,
    pub delete: bool,
    pub origin: Origin,
}

/// A record rule. With roles it grants; without roles it restricts everyone.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub name: String,
    pub roles: Vec<RoleRef>,
    pub filter: Filter,
    pub ops: RuleOps,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub id: String,
    pub label: String,
    pub help: String,
    pub implies: Vec<RoleRef>,
    pub origin: Origin,
}

/// An action of a model (manifest `actions`), its roles resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub name: String,
    pub label: String,
    pub help: String,
    /// Exported function of the declaring module's logic bundle (`origin.module`: the model's owner, or
    /// the module whose extension adds the action).
    pub function: String,
    pub ai: Ai,
    pub records: Records,
    /// Any one of them may run it (implied roles count); empty means any role that reads the model.
    pub roles: Vec<RoleRef>,
    /// Field paths loaded into the batch besides `id`.
    pub reads: Vec<String>,
    /// Arguments in display order; the host checks a call's arguments against them with the field
    /// validators and passes them as `params.args`.
    pub params: Vec<Param>,
    /// The records it applies to; the host refuses a call on any other.
    pub when: Option<Filter>,
    /// The model's fields it sets (`zn check` ZN-E234); `None` when it declares none, never an empty
    /// list (refused by the check, so it cannot stand for "any field").
    pub writes: Option<Vec<String>>,
    /// The mails it may send (`zn check` ZN-E304/E305); `None` when it sends none, never empty.
    pub sends: Option<Vec<String>>,
    /// Where a screen it opens may appear, checked (decisions 4.5); `["current"]` when left out.
    pub targets: crate::targets::Targets,
    pub origin: Origin,
}

/// An argument of an action (manifest `params`), its reference target resolved. Never stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub label: String,
    pub help: String,
    pub kind: FieldKind,
    /// The caller must give a non-null value.
    pub required: bool,
    pub pii: bool,
    /// Used when the caller omits the argument.
    pub default: Option<Json>,
    /// The model a `ref` argument points at; `None` for other kinds (and for a target `zn check`
    /// reported as unknown or not visible).
    pub target: Option<ModelRef>,
}

/// The resolved principal declaration: where the framework reads users. Every name is a field of
/// `model` declared by `module` (the role key a field of the role model), checked by `zn check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// The declaring module.
    pub module: String,
    /// The user model.
    pub model: ModelRef,
    /// Required `string`/`email` field, unique on its own.
    pub login: String,
    /// `bool` field; only `true` signs in.
    pub active: String,
    /// `ref_many` field to the role model.
    pub roles: String,
    /// The role model.
    pub role_model: ModelRef,
    /// Required `string` field of the role model holding role ids, unique on its own.
    pub role_key: String,
    /// `ref` field: the current company.
    pub company: String,
    /// `ref_many` field to the company model.
    pub companies: String,
    /// `string` field with the user's IANA time zone, when declared.
    pub tz: Option<String>,
    /// Where a user's language is read, when declared (docs/decisions.md 7.20 part 8).
    pub language: Option<Language>,
}

/// A module schedule (manifest `schedules`), its cron, role and model resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// `<module>:<name>`: the key of its state and of its jobs.
    pub id: String,
    pub name: String,
    pub label: String,
    pub help: String,
    pub cron: crate::cron::Cron,
    /// The cron as written: the job tick recomputes the next firing when it changes.
    pub cron_text: String,
    /// Exported function of the declaring module's logic bundle.
    pub function: String,
    /// The role the job runs as.
    pub run_as: RoleRef,
    /// The model whose records the job reads, when it reads any.
    pub model: Option<ModelRef>,
    pub filter: Option<Filter>,
    /// Field paths loaded into the batch besides `id`.
    pub reads: Vec<String>,
    pub origin: Origin,
}

/// A mail a module sends (manifest `mails`), its model and roles resolved. Paths and combinations are
/// checked by `check::mail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    /// `<module>:<name>`.
    pub id: String,
    pub label: String,
    pub help: String,
    pub model: ModelRef,
    pub records: MailRecords,
    pub stream: Stream,
    /// Paths from `model` ending in an `email` field.
    pub to: Vec<String>,
    pub language: Option<String>,
    pub company: Option<String>,
    pub from: MailFrom,
    pub replies: Option<Replies>,
    /// Any one of them may send it (implied roles count).
    pub roles: Vec<RoleRef>,
    /// Roles that may add addresses of their own.
    pub extra: Vec<RoleRef>,
    pub subject: String,
    pub reads: Vec<String>,
    /// Exported function of the declaring module's logic bundle.
    pub data: Option<String>,
    pub list: Option<String>,
    pub expires_s: Option<u32>,
    pub timeline: bool,
    pub ai: Ai,
    /// Roles that may save a tenant's override, besides account-wide administrators.
    pub customize: Vec<RoleRef>,
    /// The body, its stylesheet and its hand-written text part (docs/decisions.md 7.24).
    pub html: String,
    pub css: String,
    pub text: Option<String>,
    pub origin: Origin,
}

/// An inbound handler (manifest `mailboxes`), its model and role resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailbox {
    /// `<module>:<name>`.
    pub id: String,
    pub label: String,
    pub help: String,
    pub model: ModelRef,
    /// The role its functions run as.
    pub role: RoleRef,
    pub accept: Accept,
    /// Exported functions of the declaring module's logic bundle.
    pub create: String,
    pub reply: Option<String>,
    /// The id of a transactional mail on `model`.
    pub acknowledge: Option<String>,
    /// The fields of `model` its functions may set.
    pub writes: Vec<String>,
    pub origin: Origin,
}

/// A report a module prints (manifest `reports`), its model and roles resolved. Its paths, layout and
/// file name are checked by `check::templates` (docs/decisions.md 7.24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// `<module>:<name>`.
    pub id: String,
    pub label: String,
    pub help: String,
    pub model: ModelRef,
    /// Any one of them may print it (implied roles count).
    pub roles: Vec<RoleRef>,
    pub records: ReportRecords,
    pub language: Option<String>,
    pub filename: Option<String>,
    /// Exported function of the declaring module's logic bundle.
    pub data: Option<String>,
    pub reads: Vec<String>,
    /// Roles that may save a tenant's override, besides account-wide administrators.
    pub customize: Vec<RoleRef>,
    pub ai: Ai,
    pub layout: String,
    pub assets: Vec<String>,
    pub origin: Origin,
}

/// A partial or a patch of templates (manifest `partials`, `patches`): its id and its source, parsed
/// and checked by `check::templates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFile {
    /// `<module>:<name>`.
    pub id: String,
    pub source: String,
    pub origin: Origin,
}

/// The roles a caller holds, with everything they imply. Membership is a bit test.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleSet(Vec<bool>);

/// What a statement does to the rows of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    Read,
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Registry {
    modules: Vec<Module>,
    module_index: HashMap<String, usize>,
    inactive_bridges: Vec<String>,
    models: Vec<Model>,
    model_index: HashMap<String, ModelRef>,
    key_index: HashMap<ModelKey, ModelRef>,
    roles: Vec<Role>,
    role_index: HashMap<String, RoleRef>,
    /// Models that failed to resolve (already reported).
    broken_models: HashSet<String>,
    warnings: Vec<Finding>,
    principal: Option<Principal>,
    schedules: Vec<Schedule>,
    mails: Vec<Mail>,
    mail_index: HashMap<String, usize>,
    mailboxes: Vec<Mailbox>,
    privacy: privacy::Privacy,
    reports: Vec<Report>,
    report_index: HashMap<String, usize>,
    partials: Vec<TemplateFile>,
    template_patches: Vec<TemplateFile>,
    views: Vec<View>,
    view_index: HashMap<String, usize>,
    view_types: crate::view_types::ViewTypes,
    /// What each model offers, by [`ModelRef`].
    offered: Vec<Offered>,
    /// Every view patch, in install order of the declaring modules, then by id (4.4).
    view_patches: Vec<ViewPatch>,
    /// Each module's bases, every module it depends on directly or not (4.4 part 6): built once at
    /// load, and only when a module patches a view, the merge being its one reader.
    bases: HashMap<String, HashSet<String>>,
    /// The currency capability, resolved ([`Registry::currency`]).
    currency: Option<Currency>,
}

impl Registry {
    /// Resolve an installation from its manifests and the physical names already installed.
    ///
    /// # Errors
    /// Every finding of `zn check` when at least one of them is an error.
    pub fn load(manifests: &[Manifest], catalog: &Catalog) -> Result<Registry, Vec<Finding>> {
        let (mut registry, findings) = crate::check::run(manifests, catalog);
        if findings.iter().any(Finding::is_error) {
            return Err(findings);
        }
        registry.warnings = findings;
        Ok(registry)
    }

    /// Modules in install order: every module after all of its dependencies.
    #[must_use]
    pub fn modules(&self) -> &[Module] {
        &self.modules
    }

    #[must_use]
    pub fn module(&self, name: &str) -> Option<&Module> {
        self.module_index
            .get(name)
            .and_then(|&i| self.modules.get(i))
    }

    /// Bridges left out because one of their dependencies is not installed.
    #[must_use]
    pub fn inactive_bridges(&self) -> &[String] {
        &self.inactive_bridges
    }

    /// Models in install order of their owning modules.
    #[must_use]
    pub fn models(&self) -> &[Model] {
        &self.models
    }

    #[must_use]
    pub fn model(&self, id: &str) -> Option<&Model> {
        self.model_index.get(id).and_then(|&r| self.get(r))
    }

    #[must_use]
    pub fn model_by_key(&self, key: &ModelKey) -> Option<&Model> {
        self.key_index.get(key).and_then(|&r| self.get(r))
    }

    #[must_use]
    pub fn get(&self, model: ModelRef) -> Option<&Model> {
        self.models.get(model.0)
    }

    #[must_use]
    pub fn roles(&self) -> &[Role] {
        &self.roles
    }

    #[must_use]
    pub fn role(&self, id: &str) -> Option<RoleRef> {
        self.role_index.get(id).copied()
    }

    #[must_use]
    pub fn role_at(&self, role: RoleRef) -> Option<&Role> {
        self.roles.get(role.0)
    }

    /// The roles named in `ids` plus every role they imply, transitively. Unknown ids (roles of a
    /// module that is no longer installed) grant nothing and are skipped.
    #[must_use]
    pub fn role_set<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> RoleSet {
        let mut set = vec![false; self.roles.len()];
        let mut todo: Vec<RoleRef> = ids.into_iter().filter_map(|id| self.role(id)).collect();
        while let Some(r) = todo.pop() {
            if let Some(slot) = set.get_mut(r.0)
                && !*slot
            {
                *slot = true;
                if let Some(role) = self.roles.get(r.0) {
                    todo.extend(role.implies.iter().copied());
                }
            }
        }
        RoleSet(set)
    }

    /// Warnings found while loading (empty for the registry `zn check` builds).
    #[must_use]
    pub fn warnings(&self) -> &[Finding] {
        &self.warnings
    }

    /// Whether module `from` may use what module `owner` declares: its own items and those of the
    /// modules it lists directly in `depends`.
    #[must_use]
    pub fn sees(&self, from: &str, owner: &str) -> bool {
        from == owner
            || self
                .module(from)
                .is_some_and(|m| m.depends.iter().any(|d| d == owner))
    }

    pub(crate) fn is_broken_model(&self, id: &str) -> bool {
        self.broken_models.contains(id)
    }

    /// Where users live, when an installed module declares it. `None` means nobody can sign in.
    #[must_use]
    pub fn principal(&self) -> Option<&Principal> {
        self.principal.as_ref()
    }

    /// The logic bundle of `module`, when it has one.
    #[must_use]
    pub fn logic(&self, module: &str) -> Option<&Logic> {
        self.module(module).and_then(|m| m.logic.as_ref())
    }

    /// Whether some module of the installation is a dev build (files switched off in module.ts). The
    /// installer refuses to apply such an installation to a non-dev database (docs/decisions.md 5).
    #[must_use]
    pub fn has_disabled(&self) -> bool {
        self.modules.iter().any(|m| !m.disabled.is_empty())
    }

    /// Every module schedule, in install order of the declaring modules.
    #[must_use]
    pub fn schedules(&self) -> &[Schedule] {
        &self.schedules
    }

    /// The schedule `<module>:<name>`.
    #[must_use]
    pub fn schedule(&self, id: &str) -> Option<&Schedule> {
        self.schedules.iter().find(|s| s.id == id)
    }

    /// Every mail definition, in install order of the declaring modules.
    #[must_use]
    pub fn mails(&self) -> &[Mail] {
        &self.mails
    }

    /// The mail `<module>:<name>` (a hash lookup: the send path asks for it on every op).
    #[must_use]
    pub fn mail(&self, id: &str) -> Option<&Mail> {
        self.mail_index.get(id).and_then(|&i| self.mails.get(i))
    }

    /// Every mailbox, in install order of the declaring modules.
    #[must_use]
    pub fn mailboxes(&self) -> &[Mailbox] {
        &self.mailboxes
    }

    /// The erasure plan of every person model, in model order (decisions 7.11 part 3).
    #[must_use]
    pub fn erasures(&self) -> &[Erasure] {
        &self.privacy.erasures
    }

    /// The erasure plan that starts at a record of `person`; `None` when it is not a person model.
    #[must_use]
    pub fn erasure(&self, person: ModelRef) -> Option<&Erasure> {
        self.privacy.erasures.iter().find(|e| e.person == person)
    }

    /// Whether an anonymisation can reach records of `model`: an erasure reaches it, or its retention
    /// policy anonymises.
    #[must_use]
    pub fn anonymisable(&self, model: ModelRef) -> bool {
        self.privacy.anonymisable.contains(&model)
    }

    // ── Templates (docs/decisions.md 7.24) ──

    /// Every report, in install order of the declaring modules.
    #[must_use]
    pub fn reports(&self) -> &[Report] {
        &self.reports
    }

    /// The report `<module>:<name>`.
    #[must_use]
    pub fn report(&self, id: &str) -> Option<&Report> {
        self.report_index.get(id).and_then(|&i| self.reports.get(i))
    }

    /// Every template partial, in install order of the declaring modules.
    #[must_use]
    pub fn partials(&self) -> &[TemplateFile] {
        &self.partials
    }

    /// Every patch of a template, in install order of the declaring modules (the order they apply).
    #[must_use]
    pub fn template_patches(&self) -> &[TemplateFile] {
        &self.template_patches
    }
}

impl Model {
    #[must_use]
    pub fn handle(&self) -> ModelRef {
        self.handle
    }

    /// Owner fields first, then extension fields in install order.
    #[must_use]
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.field_index.get(name).and_then(|&i| self.fields.get(i))
    }

    #[must_use]
    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    #[must_use]
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Whether any role in `roles` has the model-level right for `op`. No access entry means no right.
    #[must_use]
    pub fn allows(&self, roles: &RoleSet, op: Operation) -> bool {
        self.grants
            .iter()
            .any(|g| roles.contains(g.role) && op.granted_by(g))
    }

    pub(crate) fn is_broken_field(&self, name: &str) -> bool {
        self.broken.contains(name)
    }

    #[must_use]
    pub fn action(&self, name: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.name == name)
    }
}

impl Field {
    /// The column of a field stored in its model's table.
    #[must_use]
    pub fn column(&self) -> Option<&Ident> {
        match &self.storage {
            Storage::Column(c) => Some(c),
            Storage::Link(_) | Storage::Virtual => None,
        }
    }
}

impl RoleSet {
    #[must_use]
    pub fn contains(&self, role: RoleRef) -> bool {
        self.0.get(role.0).copied().unwrap_or(false)
    }
}

impl Operation {
    pub const ALL: [Operation; 4] = [
        Operation::Read,
        Operation::Create,
        Operation::Update,
        Operation::Delete,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Read => "read",
            Operation::Create => "create",
            Operation::Update => "update",
            Operation::Delete => "delete",
        }
    }

    #[must_use]
    pub fn granted_by(self, grant: &Grant) -> bool {
        match self {
            Operation::Read => grant.read,
            Operation::Create => grant.create,
            Operation::Update => grant.update,
            Operation::Delete => grant.delete,
        }
    }

    #[must_use]
    pub fn in_rule(self, ops: RuleOps) -> bool {
        match self {
            Operation::Read => ops.read,
            Operation::Create => ops.create,
            Operation::Update => ops.update,
            Operation::Delete => ops.delete,
        }
    }
}

#[cfg(test)]
impl Registry {
    /// A model to change in a unit test, for states `zn check` would refuse.
    pub(crate) fn model_mut(&mut self, model: ModelRef) -> Option<&mut Model> {
        self.models.get_mut(model.0)
    }
}

#[cfg(test)]
impl Model {
    /// The record rules, to break one in a unit test.
    pub(crate) fn rules_mut(&mut self) -> &mut Vec<Rule> {
        &mut self.rules
    }

    /// The fields, to flag one in a unit test.
    pub(crate) fn fields_mut(&mut self) -> &mut [Field] {
        &mut self.fields
    }
}

// ── Nulls of a sort column (docs/decisions.md section 3 "Tie-break and nulls of a descending order") ──

/// A sort column, for [`never_null`]: a field with its `required` flag, or a system column by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn<'a> {
    Field { required: bool },
    System(&'a str),
}

/// Whether a sort column never holds null: `id`, `version`, `created_at`, `updated_at` and a
/// required field (created `NOT NULL`, and the planner refuses to make a field required later)
/// never do; `created_by`, `updated_by`, an optional field and any other name may. The one list the
/// compiler (an all-descending order of never-null terms sorts `NULLS FIRST`), `paths` (that order's
/// index is its ascending twin) and zn-server's cursors (`zn_sql::keyset`'s nullability) all read,
/// so they never disagree.
#[must_use]
pub fn never_null(column: SortColumn<'_>) -> bool {
    match column {
        SortColumn::Field { required } => required,
        SortColumn::System(name) => matches!(name, "id" | "version" | "created_at" | "updated_at"),
    }
}
