//! Declared paths and the indexes they need (CLAUDE.md rule 18; docs/decisions.md section 5
//! "Indexes for declared paths"). `zn check` warns on a path no planned index covers and on an
//! order term its index holds although the planner would not index it alone ([`Order::wide`]), and
//! the schema planner creates a `(tenant_id, column, id)` index for every filter path it can cover
//! that nothing else covers, and one index per default order ([`orders`]). Both read [`needs`] and
//! [`orders`], so the warning and the plan can never disagree.
//!
//! A path is declared when a manifest names it in a place the framework reads rows by it:
//! - every term of a model's default `order` (one index covers them all, [`orders`]);
//! - every condition of a record rule's filter or a schedule's filter that a B-tree serves: `=`,
//!   `<`, `<=`, `>`, `>=`, `in` (and `= null`), outside any `not`; a negation (`!=`, `not_in`, a
//!   `not`) selects most rows and renders `IS NOT TRUE` or `NOT EXISTS`, which no index of the
//!   column serves, so it needs none; a
//!   substring match (`contains`, `icontains`, `starts_with`) is a [`Cover::Substring`]; `= null`
//!   through references (`customer.region = null`) also matches an empty reference, so it compiles to
//!   a `NOT EXISTS` (`compile/flip.rs`) and is a negation here too;
//! - the principal's `login` (every sign-in looks it up);
//! - every `ref` and `ref_many` field (the foreign key and the link table).
//!
//! The need is on the column the path ends at, on the model it reaches: `order.company` of an order
//! line needs `company` on the order model. Every hop on the way is covered by construction: a `ref`
//! by its foreign key index and the target's primary key, a `ref_many` by its link key and target
//! index, a `children` relation by its inverse reference's index. Search fields, `immutable_when`,
//! action `when`, check constraints and compute `depends` declare none: text search brings its own
//! index, and the others read rows by id.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use crate::compile::{Step, flips, keeps_empty};
use crate::filter::{Condition, Filter, FilterValue, Op};
use crate::manifest::{Constraint, Field, FieldKind, Manifest, Model};
use crate::physical::{FieldKey, ModelKey};
use crate::registry::{SortColumn, never_null};

mod listed;
// Appended: a view's default grouping as a declared path (docs/decisions.md 4.2 part 3, #602).
mod grouped;

/// Longest `string` (in characters) the planner indexes: a B-tree entry holds at most about 2,700
/// bytes, and 600 characters of four bytes each, with the tenant and id beside them, stay below it.
/// Longer or unbounded text could make an insert fail, so it is never indexed automatically.
pub const INDEXED_STRING_MAX: u32 = 600;

/// The column a path ends at.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Leaf {
    /// A system column other than `tenant_id` (`id`, `created_at`, ...).
    System(&'static str),
    Field(FieldKey),
}

/// Where the manifest declares the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    /// A term of the model's default order.
    Sort,
    /// A condition of the named record rule.
    Rule(String),
    /// A condition of the named schedule's filter.
    Schedule(String),
    /// The principal's sign-in name.
    Login,
    /// A `ref` or `ref_many` field.
    Reference,
    /// A term of the named view's default grouping (`grouped`).
    Grouping(String),
}

/// How the planned schema serves a need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cover {
    /// An index the planner creates anyway leads with the column: the primary key, a unique
    /// constraint whose first field it is, `index: true`, a reference's foreign key index or a link
    /// table's key and target index.
    Planned,
    /// Nothing else covers it, so the planner indexes it: a filter, login or reference gets
    /// `(tenant_id, column, id)`; a sort term is served by its order's index ([`orders`]), with the
    /// column `DESC NULLS LAST` for a descending one ([`Need::desc`]; an all-descending order of
    /// never-null terms is built ascending and read backward).
    Derived,
    /// Nothing covers it and the planner cannot index it safely; the reason names the kind.
    Unindexable(&'static str),
    /// A substring match, which no B-tree serves.
    Substring(Op),
}

/// One declared path and what serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// The module that declares the path (it may differ from the model's owner).
    pub module: String,
    /// JSON pointer of the declaration in that module's manifest.
    pub pointer: String,
    pub path: String,
    pub used: Use,
    /// The model the path ends on, and its id.
    pub model: ModelKey,
    pub model_id: String,
    pub leaf: Leaf,
    /// The condition's operator (`=` for a sort, a login or a reference).
    pub op: Op,
    pub cover: Cover,
    /// A descending term of a default order whose index holds it `DESC NULLS LAST`: the compiler
    /// sorts it `column DESC NULLS LAST`, which only such an index serves (a backward scan of an
    /// ascending one yields `DESC NULLS FIRST`), so no index the planner builds anyway covers it,
    /// the primary key included. `false` for every term of an all-descending order of never-null
    /// terms (`zn_engine::registry::never_null`): the compiler sorts that one `NULLS FIRST`, the
    /// exact reverse of its ascending twin, so its cover is that of an ascending term
    /// (docs/decisions.md section 3 "Tie-break and nulls of a descending order").
    pub desc: bool,
}

/// Every declared path of `manifests` (one installation), in manifest order. A path that does not
/// resolve is left out: `zn check` reports it with its filter or order codes.
#[must_use]
pub fn needs(manifests: &[Manifest]) -> Vec<Need> {
    let index = Index::build(manifests);
    let mut out = Vec::new();
    for manifest in manifests {
        let module = manifest.module.name.as_str();
        let mut at = |m: &str, pointer: String, path: &str, used: Use, read: Read| {
            if let Some(need) = index.need(module, m, pointer, path, used, read) {
                out.push(need);
            }
        };
        for (i, model) in manifest.models.iter().enumerate() {
            let class = index.order_class(model);
            for (k, term) in model.order.iter().enumerate() {
                if term.field.contains('.') {
                    continue;
                }
                let pointer = format!("/models/{i}/order/{k}/field");
                at(
                    &model.id,
                    pointer,
                    &term.field,
                    Use::Sort,
                    Read::sorted(term.desc && !class.twin),
                );
            }
            for (k, field) in model.fields.iter().enumerate() {
                if is_reference(field) {
                    let pointer = format!("/models/{i}/fields/{k}");
                    at(
                        &model.id,
                        pointer,
                        &field.name,
                        Use::Reference,
                        Read::by(Op::Eq),
                    );
                }
            }
        }
        for (i, extension) in manifest.extensions.iter().enumerate() {
            for (k, field) in extension.fields.iter().enumerate() {
                if is_reference(field) {
                    let pointer = format!("/extensions/{i}/fields/{k}");
                    at(
                        &extension.target,
                        pointer,
                        &field.name,
                        Use::Reference,
                        Read::by(Op::Eq),
                    );
                }
            }
        }
        for (i, rule) in manifest.rules.iter().enumerate() {
            let used = Use::Rule(rule.name.clone());
            let base = format!("/rules/{i}/filter");
            conditions(&rule.filter, &base, false, &mut |pointer, path, read| {
                at(&rule.model, pointer, path, used.clone(), read);
            });
        }
        for (i, schedule) in manifest.schedules.iter().enumerate() {
            let (Some(model), Some(filter)) = (&schedule.model, &schedule.filter) else {
                continue;
            };
            let used = Use::Schedule(schedule.name.clone());
            let base = format!("/schedules/{i}/filter");
            conditions(filter, &base, false, &mut |pointer, path, read| {
                at(model, pointer, path, used.clone(), read);
            });
        }
        if let Some(principal) = &manifest.principal {
            let pointer = "/principal/login".to_owned();
            at(
                &principal.model,
                pointer,
                &principal.login,
                Use::Login,
                Read::by(Op::Eq),
            );
        }
        for (i, view) in manifest.views.iter().enumerate() {
            let depends = &manifest.module.depends;
            // A term the grouping check refuses ends the terms, as a bucket does: an index without
            // it would not be in the page's order.
            let terms = grouped::shown(view)
                .take_while(|(_, f)| grouped::groupable(&index, module, depends, &view.model, f));
            for (k, field) in terms {
                let pointer = format!("/views/{i}/group_by/{k}");
                let used = Use::Grouping(view.id.clone());
                at(&view.model, pointer, field, used, Read::by(Op::Eq));
            }
        }
    }
    out
}

/// A model's default order and the index that serves it: `(tenant_id, t1, t2, ..., id)`, each term
/// in its direction with nulls last as the compiler orders it (zn-engine compile/order.rs), so a page
/// in the default order, the first or one after a keyset cursor, is one index range with no sort.
/// `id` is appended descending when every term is descending. An order whose every term, `id`
/// included, is descending and never null is sorted `NULLS FIRST` by the compiler, the exact reverse
/// of its ascending twin, so its index is that twin, every column ascending and read backward (the
/// same key as a filter's index on its first column when it has one term, so they share one), and
/// `-id` alone needs none: the primary key. The class is read from the full order the compiler
/// keeps, never from [`Order::terms`], which may stop early (docs/decisions.md section 3
/// "Tie-break and nulls of a descending order").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// The module that owns the model, and the pointer of its `order`.
    pub module: String,
    pub pointer: String,
    pub model: ModelKey,
    pub model_id: String,
    /// The terms the index holds, in order, with whether each is descending (`DESC NULLS LAST`):
    /// the order's terms as the compiler keeps them (a field's first term, nothing after `id`) up
    /// to the first one no index may hold (a [`Cover::Unindexable`] term, which `zn check` warns
    /// about), then `id` unless a term is `id`; every one ascending for an all-descending order of
    /// never-null terms.
    pub terms: Vec<(Leaf, bool)>,
    /// Terms the index holds although the planner never indexes their column on its own: an
    /// unbounded or secret field covered only by the author's `index: true` or a unique constraint
    /// it leads. Kept for speed; `zn check` warns (`ZN-E330`), since the order's entry is wider
    /// than the field's own and a long value could make an insert fail.
    pub wide: Vec<Wide>,
}

/// A [`Order::wide`] term: the pointer of its order term, the field, why the planner would not
/// index it on its own, and the order's index as a reader sees it (`name, number, id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wide {
    pub pointer: String,
    pub field: String,
    pub kind: &'static str,
    pub index: String,
}

/// Every default order of `manifests` an index must serve: a model's order whose index is not the
/// primary key (an empty order, or `id` ascending alone, reads the key), and not empty (its first
/// term cannot be indexed).
#[must_use]
pub fn orders(manifests: &[Manifest]) -> Vec<Order> {
    let index = Index::build(manifests);
    let mut out = Vec::new();
    for manifest in manifests {
        let module = manifest.module.name.as_str();
        for (i, model) in manifest.models.iter().enumerate() {
            let Some(key) = index.models.get(model.id.as_str()).map(|e| e.key.clone()) else {
                continue;
            };
            // Decided on the full order, before the index's terms are cut.
            let class = index.order_class(model);
            let mut terms = Vec::with_capacity(model.order.len() + 1);
            let mut wide = Vec::new();
            let mut shown = Vec::with_capacity(model.order.len() + 1);
            let mut seen = HashSet::with_capacity(model.order.len());
            for (k, term) in model.order.iter().enumerate() {
                // A related path is refused (`ZN-F212`) and never reaches the index.
                if term.field.contains('.') {
                    break;
                }
                // As the compiler keeps them: a field's first term, nothing after `id`.
                if !seen.insert(term.field.as_str()) {
                    continue;
                }
                if terms
                    .last()
                    .is_some_and(|(leaf, _)| *leaf == Leaf::System("id"))
                {
                    break;
                }
                let pointer = format!("/models/{i}/order/{k}/field");
                let desc = term.desc && !class.twin;
                let read = Read::sorted(desc);
                let Some(need) = index
                    .need(module, &model.id, pointer, &term.field, Use::Sort, read)
                    .filter(|n| matches!(n.cover, Cover::Planned | Cover::Derived))
                else {
                    break;
                };
                if let Some(kind) = index.unindexed_kind(&model.id, &term.field) {
                    wide.push(Wide {
                        pointer: need.pointer.clone(),
                        field: term.field.clone(),
                        kind,
                        index: String::new(),
                    });
                }
                shown.push(if desc {
                    format!("{} desc", term.field)
                } else {
                    term.field.clone()
                });
                terms.push((need.leaf, desc));
            }
            if terms.is_empty() && !model.order.is_empty() {
                continue;
            }
            if !terms.iter().any(|(leaf, _)| *leaf == Leaf::System("id")) {
                // The compiler's `id`: descending after an all-descending order, ascending in its
                // twin.
                let desc = class.all_desc && !class.twin;
                terms.push((Leaf::System("id"), desc));
                shown.push(if desc { "id desc" } else { "id" }.to_owned());
            }
            let shown = shown.join(", ");
            for w in &mut wide {
                w.index.clone_from(&shown);
            }
            if terms == [(Leaf::System("id"), false)] {
                continue;
            }
            out.push(Order {
                module: module.to_owned(),
                pointer: format!("/models/{i}/order"),
                model: key,
                model_id: model.id.clone(),
                terms,
                wide,
            });
        }
    }
    out
}

impl fmt::Display for Use {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Use::Sort => f.write_str("the default order"),
            Use::Rule(name) => write!(f, "record rule {name}"),
            Use::Schedule(name) => write!(f, "schedule {name}"),
            Use::Login => f.write_str("the principal login"),
            Use::Reference => f.write_str("the reference"),
            Use::Grouping(view) => write!(f, "the grouping of view {view}"),
        }
    }
}

impl Need {
    /// The last segment of the path: the field or system column it ends at.
    #[must_use]
    pub fn leaf_name(&self) -> &str {
        self.path.rsplit('.').next().unwrap_or(&self.path)
    }
}

fn is_reference(field: &Field) -> bool {
    matches!(
        field.kind,
        FieldKind::Ref { .. } | FieldKind::RefMany { .. }
    )
}

/// Calls `found(pointer, path, read)` for every condition outside a `not` whose operator an index
/// may serve or that matches substrings. The pointer is that of the condition's path (`.../0`).
fn conditions(f: &Filter, at: &str, negated: bool, found: &mut dyn FnMut(String, &str, Read)) {
    match f {
        Filter::And(items) | Filter::Or(items) => {
            let key = if matches!(f, Filter::And(_)) {
                "and"
            } else {
                "or"
            };
            for (i, item) in items.iter().enumerate() {
                conditions(item, &format!("{at}/{key}/{i}"), negated, found);
            }
        }
        Filter::Not(inner) => conditions(inner, &format!("{at}/not"), true, found),
        Filter::Cond(c) if !negated && !matches!(c.op, Op::Ne | Op::NotIn) => {
            found(format!("{at}/0"), &c.path, Read::of(c));
        }
        // A window's index is its own kind, planned with its compile (#603 PR 1): none yet.
        Filter::Cond(_) | Filter::Window(_) => {}
    }
}

/// How a path is read: by a condition's operator, or in order (`desc` for a descending one).
#[derive(Debug, Clone, Copy)]
struct Read {
    op: Op,
    desc: bool,
    /// The value compared with is null.
    null: bool,
}

impl Read {
    fn by(op: Op) -> Self {
        Self {
            op,
            desc: false,
            null: false,
        }
    }

    fn sorted(desc: bool) -> Self {
        Self {
            desc,
            ..Self::by(Op::Eq)
        }
    }

    fn of(c: &Condition) -> Self {
        Self {
            null: c.value == FilterValue::Null,
            ..Self::by(c.op)
        }
    }
}

/// System columns a path may end at, besides `tenant_id`, all of fixed width.
const SYSTEM: [&str; 6] = [
    "id",
    "version",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
];

/// A model of the installation with its fields (owner's and extensions') by name.
struct Entry<'a> {
    key: ModelKey,
    model: &'a Model,
    fields: HashMap<&'a str, (FieldKey, &'a Field)>,
}

/// Models by id, resolved once per call.
struct Index<'a> {
    models: HashMap<&'a str, Entry<'a>>,
}

impl<'a> Index<'a> {
    fn build(manifests: &'a [Manifest]) -> Self {
        let mut models = HashMap::new();
        for manifest in manifests {
            for model in &manifest.models {
                let key = ModelKey {
                    module: manifest.module.name.clone(),
                    stable_id: model.stable_id,
                };
                let fields = model
                    .fields
                    .iter()
                    .map(|f| (f.name.as_str(), (field_key(&key, &key.module, f), f)))
                    .collect();
                models
                    .entry(model.id.as_str())
                    .or_insert(Entry { key, model, fields });
            }
        }
        for manifest in manifests {
            for extension in &manifest.extensions {
                let Some(entry) = models.get_mut(extension.target.as_str()) else {
                    continue;
                };
                for f in &extension.fields {
                    let key = field_key(&entry.key, &manifest.module.name, f);
                    entry.fields.entry(f.name.as_str()).or_insert((key, f));
                }
            }
        }
        Self { models }
    }

    /// The need of `path` on `model`, or `None` when it does not resolve or needs nothing (a
    /// non-stored compute, which no filter or sort may name, or `= null` through references, which
    /// compiles to a `NOT EXISTS` no index of the column serves).
    fn need(
        &self,
        module: &str,
        model: &str,
        pointer: String,
        path: &str,
        used: Use,
        read: Read,
    ) -> Option<Need> {
        let Read { op, desc, null } = read;
        let mut entry = self.models.get(model)?;
        let (last, hops) = path
            .split('.')
            .collect::<Vec<_>>()
            .split_last()
            .map(|(l, h)| (*l, h.to_vec()))?;
        let mut steps = Vec::with_capacity(hops.len() + 1);
        for name in hops {
            let (_, f) = entry.fields.get(name)?;
            let (FieldKind::Ref { target, .. }
            | FieldKind::RefMany { target }
            | FieldKind::Children { target, .. }) = &f.kind
            else {
                return None;
            };
            steps.push(Step::of(&f.kind));
            entry = self.models.get(target.as_str())?;
        }
        let (leaf, cover) = if let Some((key, f)) = entry.fields.get(last) {
            steps.push(Step::of(&f.kind));
            (Leaf::Field(key.clone()), field_cover(entry.model, f, desc)?)
        } else {
            let system = SYSTEM.iter().copied().find(|s| *s == last)?;
            steps.push(if system == "id" {
                Step::Id
            } else {
                Step::Column
            });
            let cover = if system == "id" && !desc {
                Cover::Planned
            } else {
                Cover::Derived
            };
            (Leaf::System(system), cover)
        };
        if keeps_empty(op, null)
            && flips(&steps)
            && !std::env::var("MUTANT").is_ok_and(|v| v == "null-index")
        {
            return None;
        }
        let cover = match op {
            Op::Contains | Op::IContains | Op::StartsWith => Cover::Substring(op),
            _ => cover,
        };
        Some(Need {
            module: module.to_owned(),
            pointer,
            path: path.to_owned(),
            used,
            model: entry.key.clone(),
            model_id: entry.model.id.clone(),
            leaf,
            op,
            cover,
            desc,
        })
    }
}

fn field_key(model: &ModelKey, declared_by: &str, f: &Field) -> FieldKey {
    FieldKey {
        model: model.clone(),
        declared_by: declared_by.to_owned(),
        stable_id: f.stable_id,
    }
}

/// How the planned schema serves a path ending at `f` of `model` (`desc`: a descending sort, which
/// no index built anyway serves); `None` for a field that stores nothing of its own to filter or
/// sort on (a compute that is not stored, or a relation sorted on, which the compiler refuses).
fn field_cover(model: &Model, f: &Field, desc: bool) -> Option<Cover> {
    if f.compute.as_ref().is_some_and(|c| !c.store) {
        return None;
    }
    let many = matches!(
        f.kind,
        FieldKind::RefMany { .. } | FieldKind::Children { .. }
    );
    if desc && many {
        return None;
    }
    let leads_unique = model
        .constraints
        .iter()
        .any(|c| matches!(c, Constraint::Unique { fields, .. } if fields.first() == Some(&f.name)));
    let structural = many || matches!(f.kind, FieldKind::Ref { .. });
    if !desc && (structural || f.index || leads_unique) {
        return Some(Cover::Planned);
    }
    if f.secret {
        return Some(Cover::Unindexable("a secret field"));
    }
    Some(unbounded(&f.kind).map_or(Cover::Derived, Cover::Unindexable))
}

/// Why the planner never indexes a column of `kind` on its own (its values have no bound a B-tree
/// entry holds), or `None` when it may. The schema planner drops its own index on a column whose
/// field becomes unbounded before anything else of the plan runs.
#[must_use]
pub fn unbounded(kind: &FieldKind) -> Option<&'static str> {
    match kind {
        FieldKind::Bool
        | FieldKind::Int
        | FieldKind::Decimal { .. }
        | FieldKind::Money { .. }
        | FieldKind::Date
        | FieldKind::Datetime
        | FieldKind::Enum { .. }
        | FieldKind::Ref { .. }
        | FieldKind::RefMany { .. }
        | FieldKind::Children { .. } => None,
        FieldKind::String { max: Some(max) } if *max <= INDEXED_STRING_MAX => None,
        FieldKind::String { max: Some(_) } => Some("a string with max above 600"),
        FieldKind::String { max: None } => Some("a string without max"),
        FieldKind::Text => Some("a text field"),
        FieldKind::RichText => Some("a rich_text field"),
        FieldKind::Email => Some("an email field"),
        FieldKind::Phone => Some("a phone field"),
        FieldKind::Url => Some("a url field"),
        FieldKind::Json => Some("a json field"),
        FieldKind::File { .. } => Some("a file field"),
    }
}

impl Index<'_> {
    /// Why the planner would not index field `name` of `model` on its own (unbounded or secret),
    /// or `None` for a system column or a field it indexes.
    fn unindexed_kind(&self, model: &str, name: &str) -> Option<&'static str> {
        let (_, f) = self.models.get(model)?.fields.get(name)?;
        if f.secret {
            return Some("a secret field");
        }
        unbounded(&f.kind)
    }
}

// ── The class of a default order (docs/decisions.md section 3 "Tie-break and nulls of a descending
// order") ──

/// How the compiler sorts a default order, read from every term it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrderClass {
    /// Every kept term is descending (`id` included when the order names it), so the compiler
    /// appends `id` descending.
    all_desc: bool,
    /// All descending and no term, `id` included, ever null: the compiler sorts it `NULLS FIRST`,
    /// and its index is its ascending twin.
    twin: bool,
}

impl Index<'_> {
    /// The class of `model`'s default order over the terms the compiler keeps (zn-engine
    /// compile/order.rs): each field's first term, up to and including `id`. A related path is
    /// refused there and counts for nothing here; a field that does not resolve counts as one that
    /// may hold nulls (the order does not compile, so nothing reads it).
    fn order_class(&self, model: &Model) -> OrderClass {
        let mut seen = HashSet::with_capacity(model.order.len());
        let (mut any, mut all_desc, mut never) = (false, true, true);
        for term in &model.order {
            let name = term.field.as_str();
            if name.contains('.') || !seen.insert(name) {
                continue;
            }
            any = true;
            all_desc &= term.desc;
            never &= self.never_null(&model.id, name);
            if name == "id" {
                break;
            }
        }
        let all_desc = any && all_desc;
        OrderClass {
            all_desc,
            twin: all_desc && never,
        }
    }

    /// Whether column `name` of `model` never holds null (`registry::never_null`).
    fn never_null(&self, model: &str, name: &str) -> bool {
        if let Some((_, f)) = self.models.get(model).and_then(|e| e.fields.get(name)) {
            return never_null(SortColumn::Field {
                required: f.required,
            });
        }
        SYSTEM.contains(&name) && never_null(SortColumn::System(name))
    }
}

// ── The keys a page may be split on (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// One index the planner builds for declared paths, with the declaration that needs it: a default
/// order's ([`orders`]) or a filter path's `(column, id)`. The schema planner builds exactly these
/// (`zn_schema` `path_index.rs`) and the registry reads their keys ([`keys`]), so a page is split
/// only on an index the planner builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    /// A default order's index: its terms then `id`.
    Order(Order),
    /// A [`Cover::Derived`] filter path's `(column, id)` (`(id)` for `id` itself).
    Filter(Need),
    /// An equality condition's column, then its model's default order (`listed`).
    Listed(Need, Vec<(Leaf, bool)>),
    /// A view's default grouping, then its model's default order (`grouped`): the need of its
    /// first term and the key.
    Grouped(Need, Vec<(Leaf, bool)>),
}

impl Planned {
    /// The model whose table holds the index.
    #[must_use]
    pub fn model(&self) -> &ModelKey {
        match self {
            Self::Order(o) => &o.model,
            Self::Filter(n) | Self::Listed(n, _) | Self::Grouped(n, _) => &n.model,
        }
    }

    /// The index key after `tenant_id`, each column with whether it is `DESC NULLS LAST`.
    #[must_use]
    pub fn terms(&self) -> Vec<(Leaf, bool)> {
        match self {
            Self::Order(o) => o.terms.clone(),
            Self::Listed(_, key) | Self::Grouped(_, key) => key.clone(),
            Self::Filter(n) => {
                let id = Leaf::System("id");
                let mut key = vec![(n.leaf.clone(), false)];
                if n.leaf != id {
                    key.push((id, false));
                }
                key
            }
        }
    }
}

/// Every index the planner builds from the declared paths of `manifests` (one installation):
/// the default orders first, so an index an order and a filter share is planned for the order,
/// then each filter path. A sort is served by its order's index. An equality condition of a record
/// rule that every read of one of its roles carries (`listed::sole_rules`), on a model with a
/// default order, gets its column then that order (`listed`) in place of its `(column, id)`, since
/// a list is read in that order. Two entries may hold the same key; the planner and the registry
/// keep the first.
#[must_use]
pub fn planned(manifests: &[Manifest]) -> Vec<Planned> {
    let orders = orders(manifests);
    let index = Index::build(manifests);
    let by_model: BTreeMap<&ModelKey, &Order> = orders.iter().map(|o| (&o.model, o)).collect();
    let sole = listed::sole_rules(manifests);
    let mut filters = Vec::new();
    let mut groupings: Vec<Vec<Need>> = Vec::new();
    for need in needs(manifests) {
        if need.used == Use::Sort {
            continue;
        }
        if let Use::Grouping(_) = &need.used {
            grouped::collect(&mut groupings, need);
            continue;
        }
        let key = listed::terms(&index, &by_model, &sole, &need);
        if need.cover == Cover::Derived && key.is_none() {
            filters.push(Planned::Filter(need.clone()));
        }
        if let Some(key) = key {
            filters.push(Planned::Listed(need, key));
        }
    }
    for terms in groupings {
        if let Some((first, key)) = grouped::terms(&index, &by_model, terms) {
            filters.push(Planned::Grouped(first, key));
        }
    }
    let mut out: Vec<Planned> = orders.into_iter().map(Planned::Order).collect();
    out.extend(filters);
    out
}

/// The keys of [`planned`], per model, after `tenant_id`, each column with whether it is `DESC
/// NULLS LAST`. The primary key, `(id)`, is every model's and not listed. The registry reads these
/// once per model.
#[must_use]
pub fn keys(manifests: &[Manifest]) -> Vec<(ModelKey, Vec<(Leaf, bool)>)> {
    planned(manifests)
        .iter()
        .map(|p| (p.model().clone(), p.terms()))
        .collect()
}

#[cfg(test)]
mod tests;
