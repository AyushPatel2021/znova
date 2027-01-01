//! `zn check`: validates a set of manifests and reports every finding, never only the first.
//!
//! Checks run in four passes over one installation:
//! 1. each manifest on its own ([`local`]): names, ids, field options, defaults, security entries;
//! 2. the installation as a whole, while the [`Registry`] is built: dependency order, cycles, missing
//!    dependencies, bridges, targets across modules, merged extensions, physical names;
//! 3. against the resolved registry ([`models`], [`filters`], [`logic`]): display, order,
//!    capabilities, constraints, compute dependencies, logic field paths, and every filter
//!    type-checked by the real compiler;
//! 4. every declared filter, sort and login path against the indexes the planner will create
//!    ([`indexes`], warnings only).
//!
//! The module logic contract (docs/decisions.md section 2.2) is checked per manifest in [`bundle`]
//! (the bundle entry, every function named is exported, function defaults, action names) and against
//! the registry in [`logic`]; the principal declaration while the registry is built.
//!
//! Every finding carries a stable code from [`code`], a JSON pointer into its module's manifest and a
//! concrete fix that lists the valid names where there are any.

mod authoring;
mod bundle;
mod fields;
mod filters;
mod formula;
mod indexes;
mod local;
mod logic;
mod mail;
mod models;
pub(crate) mod names;
mod params;
mod privacy;
mod schedules;
mod sequence;
mod templates;
// Appended: record rules writing user records (docs/decisions.md 7.9 "Account administration").
mod accounts;
// Appended: views against the registry (docs/decisions.md 4.2 part 11.5).
pub(crate) mod views;
// Appended: view trees, view patches and the merged trees (docs/decisions.md 4.4).
mod view_patches;
mod view_tree;
// Appended: caller checks (docs/decisions.md 2.2 "Caller checks").
mod callers;
// Appended: money and languages (docs/decisions.md 7.20).
mod money;
// Appended: action targets (docs/decisions.md 4.5).
pub(crate) mod targets;
// Appended: a view's options against its kind's (docs/decisions.md 4.2 part 12).
mod view_options;
// Appended: keys read and not built yet (docs/decisions.md 4.2 part 11.3).
mod unbuilt;

/// A view merged as `zn check` merges it, for `Registry::merged`.
pub(crate) use view_patches::merged as merged_view;

use serde::Serialize;

use crate::manifest::Manifest;
use crate::physical::Catalog;
use crate::registry::Registry;

/// Every stable code `zn check` emits. Each one is listed in `docs/error-codes.md`.
pub mod code {
    // Module and dependency graph.
    pub const FORMAT: &str = "ZN-E100";
    pub const MODULE_NAME: &str = "ZN-E101";
    pub const DUPLICATE_MODULE: &str = "ZN-E102";
    pub const VERSION: &str = "ZN-E103";
    pub const FRAMEWORK: &str = "ZN-E104";
    pub const MISSING_DEPENDENCY: &str = "ZN-E105";
    pub const DEPENDENCY_CYCLE: &str = "ZN-E106";
    pub const DEPENDS_ENTRY: &str = "ZN-E107";
    pub const BRIDGE_DEPENDS: &str = "ZN-E108";
    pub const BRIDGE_INACTIVE: &str = "ZN-E109";
    // Models.
    pub const MODEL_ID: &str = "ZN-E110";
    pub const MODEL_OWNER: &str = "ZN-E111";
    pub const DUPLICATE_MODEL: &str = "ZN-E112";
    pub const DUPLICATE_MODEL_STABLE_ID: &str = "ZN-E113";
    pub const TABLE_NAME: &str = "ZN-E114";
    pub const TABLE_COLLISION: &str = "ZN-E115";
    pub const COLUMN_COLLISION: &str = "ZN-E116";
    pub const DISPLAY: &str = "ZN-E117";
    pub const ORDER: &str = "ZN-E118";
    pub const BLANK_TEXT: &str = "ZN-E119";
    // Fields.
    pub const FIELD_NAME: &str = "ZN-E120";
    pub const DUPLICATE_FIELD: &str = "ZN-E121";
    /// A reserved field name: a system column, a hidden Postgres column or a record member.
    pub const SYSTEM_COLUMN: &str = "ZN-E122";
    pub const DUPLICATE_FIELD_STABLE_ID: &str = "ZN-E123";
    pub const REF_ID_SUFFIX: &str = "ZN-E124";
    pub const PII_MISSING: &str = "ZN-E125";
    pub const DECIMAL_OPTIONS: &str = "ZN-E126";
    pub const STRING_MAX: &str = "ZN-E127";
    pub const MONEY_CURRENCY: &str = "ZN-E128";
    pub const ENUM_VALUES: &str = "ZN-E129";
    pub const UNKNOWN_TARGET: &str = "ZN-E130";
    pub const TARGET_NOT_VISIBLE: &str = "ZN-E131";
    pub const CHILDREN_INVERSE: &str = "ZN-E132";
    pub const SET_NULL_REQUIRED: &str = "ZN-E133";
    pub const DEFAULT_MISMATCH: &str = "ZN-E134";
    pub const DEFAULT_NOT_ALLOWED: &str = "ZN-E135";
    pub const COMPUTE_FUNCTION: &str = "ZN-E136";
    pub const COMPUTE_DEPENDS: &str = "ZN-E137";
    pub const FILE_OPTIONS: &str = "ZN-E138";
    pub const SECRET_MISUSE: &str = "ZN-E139";
    // Capabilities and constraints.
    pub const SEARCH_FIELD: &str = "ZN-E140";
    pub const EMBED_PATH: &str = "ZN-E141";
    pub const CONSTRAINT_NAME: &str = "ZN-E142";
    pub const UNIQUE_FIELDS: &str = "ZN-E143";
    pub const CHECK_SAME_ROW: &str = "ZN-E144";
    // Extensions.
    pub const EXTENSION_TARGET: &str = "ZN-E150";
    pub const EXTENSION_NOT_VISIBLE: &str = "ZN-E151";
    pub const EXTENSION_OWN_MODEL: &str = "ZN-E152";
    pub const EXTENSION_EMPTY: &str = "ZN-E153";
    // Roles, access and record rules.
    pub const ROLE_ID: &str = "ZN-E160";
    pub const DUPLICATE_ROLE: &str = "ZN-E161";
    pub const ROLE_IMPLIES: &str = "ZN-E162";
    pub const ROLE_CYCLE: &str = "ZN-E163";
    pub const ACCESS_MODEL: &str = "ZN-E164";
    pub const ACCESS_ROLE: &str = "ZN-E165";
    pub const ACCESS_EMPTY: &str = "ZN-E166";
    pub const DUPLICATE_ACCESS: &str = "ZN-E167";
    pub const RULE_NAME: &str = "ZN-E168";
    pub const RULE_MODEL: &str = "ZN-E169";
    pub const RULE_ROLE: &str = "ZN-E170";
    pub const RULE_OPS: &str = "ZN-E171";
    pub const NO_ACCESS: &str = "ZN-E172";
    pub const DUPLICATE_RULE: &str = "ZN-E173";
    pub const FOREIGN_ROLE_ACCESS: &str = "ZN-E174";
    pub const REF_ORDER: &str = "ZN-E175";
    // Module logic and the principal.
    pub const NOT_EXPORTED: &str = "ZN-E176";
    pub const LOGIC_ENTRY: &str = "ZN-E177";
    pub const LOGIC_TARGET: &str = "ZN-E178";
    pub const ACTION_NAME: &str = "ZN-E179";
    pub const ACTION_ROLE: &str = "ZN-E180";
    pub const PRINCIPAL_TWICE: &str = "ZN-E181";
    pub const PRINCIPAL_MODEL: &str = "ZN-E182";
    pub const PRINCIPAL_FIELD: &str = "ZN-E183";
    // Disabled files (module.ts `disabled`).
    pub const DISABLED_MODEL: &str = "ZN-E184";
    pub const DISABLED_ENTRY: &str = "ZN-E185";
    pub const DEV_BUILD: &str = "ZN-E186";
    // Action arguments.
    pub const ACTION_PARAM: &str = "ZN-E187";
    pub const ACTION_PARAMS: &str = "ZN-E194";
    // Module schedules.
    pub const SCHEDULE_NAME: &str = "ZN-E188";
    pub const SCHEDULE_CRON: &str = "ZN-E189";
    pub const SCHEDULE_ROLE: &str = "ZN-E190";
    pub const SCHEDULE_MODEL: &str = "ZN-E191";
    pub const SCHEDULE_COMPANY: &str = "ZN-E192";
    pub const SCHEDULE_COMPANIES: &str = "ZN-E193";
    // The authoring contract (decisions 4 "Module authoring").
    pub const FORMULA: &str = "ZN-E230";
    pub const FOLLOW: &str = "ZN-E231";
    pub const DISABLE: &str = "ZN-E232";
    pub const ACTION_WHEN: &str = "ZN-E233";
    pub const ACTION_WRITES: &str = "ZN-E234";
    pub const WRITES_SUGGESTED: &str = "ZN-E235";
    pub const LOGIC_PATHS: &str = "ZN-E236";
    pub const FORMULA_MODE: &str = "ZN-E272";
    pub const FORMULA_SCALE: &str = "ZN-E270";
    pub const FORMULA_SIZE: &str = "ZN-E271";
    pub const FORMULA_SCALE_MAX: &str = "ZN-E273";
    pub const SUM_THROUGH_REF: &str = "ZN-E296";
    pub const FORMULA_CYCLE: &str = "ZN-E275";
    // Mail definitions, the actions that send them, mailboxes and the timeline (decisions 4 "Mail").
    pub const MAIL_PATH: &str = "ZN-E300";
    pub const MAIL_SHAPE: &str = "ZN-E301";
    pub const MAIL_EXPIRES: &str = "ZN-E302";
    pub const MAIL_REFERENCE: &str = "ZN-E303";
    pub const ACTION_SENDS: &str = "ZN-E304";
    pub const SENDS_AI: &str = "ZN-E305";
    pub const MAILBOX: &str = "ZN-E306";
    /// A mailbox writes inbound text to a field that holds text and is not declared `untrusted`.
    pub const MAILBOX_UNTRUSTED: &str = "ZN-E307";
    /// A mail's `company` path ends in a ref that does not point to the company model.
    pub const MAIL_COMPANY: &str = "ZN-E309";
    /// Warning: no role that may run an action may send a mail it lists in `sends`.
    pub const SENDS_ROLES: &str = "ZN-E308";
    // Declared paths and their indexes (CLAUDE.md rule 18, `crate::paths`).
    /// Warning: a declared filter, sort or login path ends at a column no planned index covers.
    pub const UNINDEXED_PATH: &str = "ZN-E330";
    /// Warning: a declared filter matches substrings, which no index serves.
    pub const SUBSTRING_PATH: &str = "ZN-E331";
    /// A `where` check constraint, which the schema planner refuses at install (`ZN-M060`); reported by
    /// `check()` only, not by the registry load.
    pub const CHECK_NOT_PLANNED: &str = "ZN-E335";
    // Reserved relation names (decisions 7.1 "Reserved module names").
    /// A module named `zn`, `pg`, `zn_*` or `pg_*`, whose tables would start with a reserved prefix.
    pub const RESERVED_MODULE: &str = "ZN-E340";
    // Privacy declarations (decisions 7.11 part 1).
    /// `sensitive` on a kind or field that cannot be sealed, or without `pii: true`.
    pub const SENSITIVE_FIELD: &str = "ZN-E260";
    /// `lookup` on a kind other than string, email, phone and url, or without `sensitive`.
    pub const LOOKUP_FIELD: &str = "ZN-E261";
    /// A sensitive field where its value would be compared, ordered or grouped in SQL.
    pub const SEALED_PLACE: &str = "ZN-E262";
    /// A stored compute depends on a sensitive field and is not sensitive itself.
    pub const SEALED_COMPUTE: &str = "ZN-E263";
    /// A `ref` to a person model without the `subject` answer it needs, or a malformed one.
    pub const SUBJECT: &str = "ZN-E264";
    /// A cycle of delete edges in the person graph.
    pub const DELETE_CYCLE: &str = "ZN-E265";
    /// A required personal field an anonymisation cannot fill, or a misused `erase` value.
    pub const ERASE_VALUE: &str = "ZN-E266";
    /// A retention policy on the wrong field, or with a period that cannot hold.
    pub const RETENTION: &str = "ZN-E267";
    /// `ai: true` misused, or an `embed` capability naming a personal field without it.
    pub const AI_FIELD: &str = "ZN-E268";
    /// A `search` or `embed` capability names a sensitive field.
    pub const SEALED_PROJECTION: &str = "ZN-E269";
    // Sequences (docs/decisions.md 7.17 part 2). `ZN-E438` (an `extend()` patch changing a series) stays
    // reserved: extensions add fields only, so there is no field patch to refuse yet.
    /// A sequence on a field that is not a stored string, or a `start` out of range.
    pub const SEQUENCE: &str = "ZN-E430";
    /// A malformed sequence format.
    pub const SEQUENCE_FORMAT: &str = "ZN-E431";
    /// A reset period the format does not show.
    pub const SEQUENCE_RESET: &str = "ZN-E432";
    /// A scope field that cannot pick a series.
    pub const SEQUENCE_SCOPE: &str = "ZN-E433";
    /// A series date that is not a stored, non-computed date field.
    pub const SEQUENCE_DATE: &str = "ZN-E434";
    /// A malformed `assign: { when }`, or `when` on a fast sequence.
    pub const SEQUENCE_ASSIGN: &str = "ZN-E435";
    /// A maximum length that cannot hold the widest number.
    pub const SEQUENCE_LENGTH: &str = "ZN-E436";
    /// A numbered field that also declares what the framework must own.
    pub const SEQUENCE_ALSO: &str = "ZN-E437";
    /// A stored compute that reads a numbered field.
    pub const SEQUENCE_COMPUTED: &str = "ZN-E439";
    // Templates and PDF reports (docs/decisions.md 7.24 part 18); `zn-template` raises the same codes.
    /// Template markup refused, a template over a contract constant, or mail CSS outside its allowlist.
    pub const TEMPLATE_MARKUP: &str = "ZN-E495";
    /// A template expression or path refused.
    pub const TEMPLATE_EXPR: &str = "ZN-E496";
    /// A template loop or include refused.
    pub const TEMPLATE_LOOP: &str = "ZN-E497";
    /// A template block or patch refused.
    pub const TEMPLATE_BLOCK: &str = "ZN-E498";
    /// A report definition, report folder, asset or brand capability refused.
    pub const REPORT: &str = "ZN-E499";
    // Filters (also returned by the compiler at run time).
    pub const FILTER_SYNTAX: &str = "ZN-F200";
    pub const UNKNOWN_FIELD: &str = "ZN-F201";
    pub const NOT_A_RELATION: &str = "ZN-F202";
    pub const OPERATOR: &str = "ZN-F203";
    pub const VALUE_TYPE: &str = "ZN-F204";
    pub const ENUM_KEY: &str = "ZN-F205";
    pub const DATE_EXPR: &str = "ZN-F206";
    pub const CTX_KIND: &str = "ZN-F207";
    pub const NOT_STORED: &str = "ZN-F208";
    pub const NOT_READABLE: &str = "ZN-F209";
    pub const PATH_DEPTH: &str = "ZN-F210";
    pub const NULL_IN_LIST: &str = "ZN-F211";
    pub const SORT_PATH: &str = "ZN-F212";
    pub const NOT_SORTABLE: &str = "ZN-F213";
    pub const FILTER_SIZE: &str = "ZN-F214";
    pub const LIST_SIZE: &str = "ZN-F215";
    pub const FIELD_NOT_VISIBLE: &str = "ZN-F216";
    pub const INTERNAL: &str = "ZN-F299";
    /// A caller's filter, sort, group or measure on a sensitive field past what decisions 7.11
    /// allows (raised by the compiler and the group route, so every channel answers it).
    pub const SENSITIVE: &str = "ZN-H687";
    /// A record rule granting create, update or delete on the principal model: the roles it names
    /// are no account administrators (a warning; docs/decisions.md 7.9 "Account administration").
    pub const ACCOUNT_RULE: &str = "ZN-E520";
    /// A `ref` on the principal model with `on_delete: cascade`: deleting its target would delete
    /// users (docs/decisions.md 7.9 "Account administration").
    pub const USER_CASCADE: &str = "ZN-E521";
    // Views (docs/decisions.md 4.2 part 11.5).
    /// A view's kind or kind keys: an unknown, reserved or module kind, a key the kind does not take
    /// or one it needs missing, a malformed size, `start` or `end`.
    pub const VIEW_KIND: &str = "ZN-E517";
    /// A view's default grouping: too many terms, a term twice, a field that cannot be grouped, or a
    /// bucket or an axis before the group route takes them.
    pub const VIEW_GROUP: &str = "ZN-E518";
    /// The view itself: its file, folder or root (raised by the build), the count, its id, its model,
    /// or a generated view's name used for another model or kind.
    pub const VIEW: &str = "ZN-E519";
    // The views pipeline (docs/decisions.md 4.4 part 8): view templates and patches.
    /// The element policy: an element, attribute, URL, directive, argument or modifier refused, a
    /// name outside its grammar, two forms of one key, a broken `v-else` chain or `v-slot` place.
    pub const VIEW_POLICY: &str = "ZN-E530";
    /// A component: unknown, a prop it does not take or lacks, children it does not take.
    pub const VIEW_COMPONENT: &str = "ZN-E531";
    /// A reference (a field, widget, action, role or view) unknown, of another model, bound, or not
    /// visible to the module that wrote it.
    pub const VIEW_REFERENCE: &str = "ZN-E532";
    /// An id: malformed, bound, or twice in a file or among the merged tree's live ids.
    pub const VIEW_ID: &str = "ZN-E533";
    /// Warning: an element reached by a repeated name, a position or an index place, or added with
    /// no id.
    pub const VIEW_FRAGILE: &str = "ZN-E534";
    /// A patch file: its id, view key, ops, op keys, target grammar, place and index, counts, bounds,
    /// set keys, wrap content.
    pub const VIEW_PATCH: &str = "ZN-E535";
    /// A patch target: the view, a missing, gone or stand-in element, a move to one, an element of a
    /// module not built on, a failed path, a leaf, an index past the count, a move into itself.
    pub const PATCH_TARGET: &str = "ZN-E536";
    /// A conflict between modules that do not build on each other.
    pub const PATCH_CONFLICT: &str = "ZN-E537";
    /// The merged tree: past its bounds, or breaking a single file's rule.
    pub const MERGED_VIEW: &str = "ZN-E538";
    // Caller checks (docs/decisions.md 2.2 "Caller checks"); `ZN-E544` stays reserved.
    /// A caller check reads past the written row: another model, a `ref_many` or `children` field, or
    /// a computed field.
    pub const CALLER_READ: &str = "ZN-E540";
    /// A caller check names no `$ctx user`, `company` or `companies`, or names `$ctx tenant`.
    pub const CALLER_CONTEXT: &str = "ZN-E541";
    /// A caller check's `field` is not one its condition names, or not one a write sets.
    pub const CALLER_FIELD: &str = "ZN-E542";
    /// A caller check names `$ctx user` or `$ctx company` on a model a schedule's role writes (a
    /// warning).
    pub const CALLER_ROLE_RUN: &str = "ZN-E543";
    // Money and languages (docs/decisions.md 7.20); `ZN-E475`-`ZN-E477` stay reserved for catalogs.
    /// A cut to the currency's decimals in a formula whose target is not money.
    pub const CURRENCY_CUT: &str = "ZN-E470";
    /// A money target whose formula's result scale is not known.
    pub const MONEY_TARGET: &str = "ZN-E471";
    /// A formula into money or a decimal reading money of two currencies, or through a reference.
    pub const MONEY_MIX: &str = "ZN-E472";
    /// A money field's currency reference not a required reference to the currency model, or no
    /// currency model.
    pub const CURRENCY_REF: &str = "ZN-E473";
    /// The currency capability declared twice, or naming a field that is not what its key needs.
    pub const CURRENCY_CAPABILITY: &str = "ZN-E474";
    /// `principal.language`: its model, its user reference or its path.
    pub const PRINCIPAL_LANGUAGE: &str = "ZN-E478";
    /// A module's source `language` that is not a language tag, or written as `en`.
    pub const MODULE_LANGUAGE: &str = "ZN-E479";
    // The AI contract's `untrusted` field flag (decisions 7.19 part 6).
    /// `untrusted` on a field whose kind holds no text.
    pub const UNTRUSTED_KIND: &str = "ZN-E251";
    /// `untrusted` on a field whose value comes from module code or the framework: a secret, a
    /// compute, a function default or a sequence.
    pub const UNTRUSTED_SOURCE: &str = "ZN-E450";
    /// A window filter (docs/decisions.md 4.2 part 3, #603) a caller sends: compiled from #603 PR 1,
    /// refused until then.
    pub const WINDOW: &str = "ZN-F217";
    /// A window filter in a declared filter (a rule, a check, a caller check, an action's `when`,
    /// an `immutable_when` or a schedule's filter): a window is a screen's read only.
    pub const WINDOW_DECLARED: &str = "ZN-F219";
    // Action targets (docs/decisions.md 4.5); `ZN-E566` comes with the view prop, the rest of the
    // range stays reserved.
    /// A target name that is not one of `targets::TARGETS`.
    pub const TARGET_NAME: &str = "ZN-E564";
    /// A declared `targets` list that is empty or names a target twice.
    pub const TARGETS_SET: &str = "ZN-E565";
    // View options (docs/decisions.md 4.2 part 12); `ZN-E570` stays reserved.
    /// An option the view's kind does not declare.
    pub const VIEW_OPTION: &str = "ZN-E571";
    /// A value the option does not take, a device class that does not exist, or a size the view also
    /// sets at its top level.
    pub const VIEW_OPTION_VALUE: &str = "ZN-E572";
    /// A value per device class on an option that has one value for every device.
    pub const VIEW_OPTION_DEVICES: &str = "ZN-E573";
    /// A retired option (a warning).
    pub const VIEW_OPTION_RETIRED: &str = "ZN-E574";
    // Logic lookups and logic across modules (#1059, #1063).
    /// A manifest key this release reads, so that it runs beside a newer one, and does not build.
    pub const UNBUILT_KEY: &str = "ZN-E625";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// One problem, precise enough for a coding agent to fix without guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Stable code, never reused: `ZN-E1xx` manifest, `ZN-F2xx` filter, `ZN-M0xx` schema plan.
    pub code: &'static str,
    pub severity: Severity,
    /// Module the finding belongs to.
    pub module: String,
    /// JSON pointer into that module's manifest, e.g. `/models/0/fields/3/pii`.
    pub pointer: String,
    pub message: String,
    /// Concrete fix, listing valid names or values where there are any.
    pub fix: Option<String>,
}

impl Finding {
    pub(crate) fn error(
        code: &'static str,
        module: &str,
        pointer: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            severity: Severity::Error,
            module: module.to_owned(),
            pointer: pointer.into(),
            message: message.into(),
            fix: None,
        }
    }

    pub(crate) fn warning(
        code: &'static str,
        module: &str,
        pointer: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(code, module, pointer, message)
        }
    }

    #[must_use]
    pub(crate) fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// Validate `manifests` as one new installation (dependencies resolved among them, no installed
/// physical names).
///
/// This is the author's path (`zn check`): besides everything [`run`] finds, it reports `ZN-E335` for a `where`
/// check the schema planner refuses at install (`ZN-M060`). [`run`], which `Registry::load` shares with every
/// runtime path, does not: it would refuse the spec examples, which keep `where` checks and are never planned.
#[must_use]
pub fn check(manifests: &[Manifest]) -> Vec<Finding> {
    let (registry, mut findings) = run(manifests, &Catalog::default());
    models::unplanned(&registry, &mut findings);
    findings.sort_by(|a, b| (&a.module, &a.pointer, a.code).cmp(&(&b.module, &b.pointer, b.code)));
    findings
}

/// Validate `manifests` against the physical names already installed, returning the registry built on
/// the way. The registry is complete only when no finding is an error.
pub(crate) fn run(manifests: &[Manifest], catalog: &Catalog) -> (Registry, Vec<Finding>) {
    let mut findings = Vec::new();
    for manifest in manifests {
        local::check(manifest, &mut findings);
        bundle::check(manifest, &mut findings);
        money::language(manifest, &mut findings);
        unbuilt::check(manifest, &mut findings);
    }
    let registry = crate::registry::build(manifests, catalog, &mut findings);
    models::check(&registry, &mut findings);
    filters::check(&registry, &mut findings);
    logic::check(&registry, &mut findings);
    schedules::check(&registry, &mut findings);
    mail::check(&registry, &mut findings);
    authoring::check(&registry, &mut findings);
    privacy::check(&registry, &mut findings);
    sequence::check(&registry, &mut findings);
    templates::check(&registry, &mut findings);
    indexes::check(manifests, &mut findings);
    accounts::check(&registry, &mut findings);
    views::check(&registry, &mut findings);
    let clean_views = view_tree::check(&registry, &mut findings);
    view_patches::check(&registry, &clean_views, &mut findings);
    callers::check(&registry, &mut findings);
    money::check(&registry, &mut findings);
    findings.sort_by(|a, b| (&a.module, &a.pointer, a.code).cmp(&(&b.module, &b.pointer, b.code)));
    findings.dedup();
    (registry, findings)
}
