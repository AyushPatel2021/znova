//! The steps of a release, stored with it (`zn_schema_release.steps`) and read back
//! (`docs/decisions.md` section 5 "The install executor", #985).
//!
//! A release records every step of its plan, both phases, in order, so a run that finishes it or
//! contracts it later runs what was planned and approved, whatever the planner of that run's
//! framework would plan. The stored form holds names and typed values, never SQL text, and names
//! its form (`v`) and the plan it belongs to (`plan_sha256`):
//!
//! ```json
//! {"v": 1, "plan_sha256": "...", "steps": [{"stage": "drop_index", "risk": "r1", "subject": "shop:item",
//!   "reason": "unique constraint removed", "op": {"kind": "drop_index", "name": "shop_item__code__uq"}}]}
//! ```
//!
//! What still has to run is not recorded: the migrator skips a step already in place. The phase is
//! the stage's ([`Stage::phase`]).
//!
//! Reading back, every name and value goes through the same check it was built with, each stage
//! takes only its own kinds of op ([`takes`]) and the stages never go back. The steps belong to
//! the row when they name the row's plan hash. They are never rendered again to compare: a later
//! renderer that prints an op otherwise would strand the release. Anything else, no steps, another
//! form, a kind this framework does not know, steps of another plan, reads as *not recorded*: the
//! caller plans the release again, whose hash must then match. A kind is added without another
//! `v`, since a framework that does not know it reads "not recorded".

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_schema::{Plan, Risk, Stage, Step};
use zn_sql::Ident;
use zn_sql::ddl::{
    AppRole, Check, Column, ColumnType, CommentOn, CreateTable, DdlOp, Decimal, DefaultExpr,
    ForeignKey, Generated, Identity, Index, IndexFilter, Json, Literal, NamedCheck, OnDelete,
    PartialIndex, PrimaryKey, SqlText, TableColumn,
};

use crate::error::InstallError;

/// The stored form this framework writes and reads.
const VERSION: u64 = 1;

/// Why a release's steps cannot be run as they are stored, so its plan is made again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NotRecorded(pub String);

/// The stored form of the steps of `plan`, whose hash is `sha`.
///
/// # Errors
/// `ZN-M079` for an op the planner never emits, which has no stored form, and for steps [`read`]
/// would not take back ([`placed`]): stored, they would strand the release at the next planner
/// change.
pub(crate) fn to_json(plan: &Plan, sha: &str) -> Result<Value, InstallError> {
    let mut steps = Vec::with_capacity(plan.steps.len());
    let mut last = None;
    for s in &plan.steps {
        steps.push(StoredStep::of(s)?);
        placed(last, s.stage, &s.op, &s.subject).map_err(InstallError::Record)?;
        last = Some(s.stage);
    }
    let stored = Stored {
        v: VERSION,
        plan_sha256: sha.to_owned(),
        steps,
    };
    serde_json::to_value(stored).map_err(|e| InstallError::Record(e.to_string()))
}

/// The steps `stored` holds for a release whose plan hash is `sha`, in order.
///
/// # Errors
/// [`NotRecorded`] with the cause (see the module docs).
pub(crate) fn read(sha: &str, stored: Option<&Value>) -> Result<Vec<Step>, NotRecorded> {
    let not = |why: String| NotRecorded(why);
    let Some(stored) = stored else {
        return Err(not("it recorded no steps".to_owned()));
    };
    let v = stored.get("v").and_then(Value::as_u64);
    if v != Some(VERSION) {
        return Err(not(format!(
            "its steps are not of the form {VERSION} this framework reads"
        )));
    }
    let stored =
        Stored::deserialize(stored).map_err(|e| not(format!("its steps cannot be read: {e}")))?;
    if stored.plan_sha256 != sha {
        return Err(not("its steps are of another plan".to_owned()));
    }
    let mut steps: Vec<Step> = Vec::with_capacity(stored.steps.len());
    for s in stored.steps {
        let stage = Stage::from(s.stage);
        let op = DdlOp::from(s.op);
        placed(steps.last().map(|s| s.stage), stage, &op, &s.subject).map_err(not)?;
        steps.push(Step {
            op,
            stage,
            phase: stage.phase(),
            risk: s.risk.into(),
            subject: s.subject,
            reason: s.reason,
        });
    }
    Ok(steps)
}

/// Refuses the recorded `steps` of `release` when a table they create grants another role than the
/// run's `role`.
///
/// # Errors
/// `ZN-M079`.
pub(crate) fn same_role(release: i64, steps: &[Step], role: &AppRole) -> Result<(), InstallError> {
    let other = steps.iter().find_map(|s| match &s.op {
        DdlOp::CreateTable(CreateTable { app_role, .. })
        | DdlOp::CreateLinkTable { app_role, .. }
            if app_role != role =>
        {
            Some(app_role)
        }
        _ => None,
    });
    match other {
        None => Ok(()),
        Some(other) => Err(InstallError::Record(format!(
            "release {release} was planned for the application role {other}, this run's is {role}; \
             run it with that role"
        ))),
    }
}

/// Whether the step of `subject` may stand after one of the stage `last`: its stage takes its kind
/// of op and is not an earlier one.
///
/// # Errors
/// The cause, as text.
fn placed(last: Option<Stage>, stage: Stage, op: &DdlOp, subject: &str) -> Result<(), String> {
    if !takes(stage, op) {
        return Err(format!(
            "the step of {subject:?} is of a kind its stage {stage:?} does not take"
        ));
    }
    if last.is_some_and(|last| last > stage) {
        return Err(format!(
            "the step of {subject:?} comes after a later stage than its own, {stage:?}"
        ));
    }
    Ok(())
}

/// Whether a step of `stage` may hold `op`: the kinds the planner emits in it. Every stage is
/// named, so a new one does not compile until it names its kinds.
fn takes(stage: Stage, op: &DdlOp) -> bool {
    match stage {
        Stage::CreateTable => {
            matches!(op, DdlOp::CreateTable(_) | DdlOp::CreateLinkTable { .. })
        }
        Stage::DropUnboundIndex | Stage::DropIndex => matches!(op, DdlOp::DropIndex { .. }),
        Stage::AddColumn => matches!(op, DdlOp::AddColumn { .. }),
        Stage::AlterColumn => matches!(
            op,
            DdlOp::DropNotNull { .. }
                | DdlOp::SetDefault {
                    default: Some(_),
                    ..
                }
        ),
        Stage::Comment => matches!(op, DdlOp::Comment { .. }),
        Stage::Check => matches!(op, DdlOp::AddCheck { .. } | DdlOp::DropConstraint { .. }),
        Stage::ForeignKey => matches!(op, DdlOp::AddForeignKey(_)),
        Stage::Validate => matches!(op, DdlOp::ValidateConstraint { .. }),
        Stage::Index => matches!(op, DdlOp::CreateIndex(_) | DdlOp::CreatePartialIndex(_)),
        Stage::IdsAlways => matches!(op, DdlOp::IdentityAlways { .. }),
        Stage::DropDefault => matches!(op, DdlOp::SetDefault { default: None, .. }),
        Stage::DropForeignKey => matches!(op, DdlOp::DropConstraint { .. }),
    }
}

// ── the stored form ──
//
// An optional value is always written, null or not. `Option::deserialize` refuses one left out, which
// serde would else read as null: a comment without its column would go on the table.

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    v: u64,
    plan_sha256: String,
    steps: Vec<StoredStep>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredStep {
    stage: StoredStage,
    risk: StoredRisk,
    subject: String,
    reason: String,
    op: StoredOp,
}

/// An enum stored by its variants' names in snake case, and its conversions to and from the type
/// it stores, each a match without a wildcard.
macro_rules! stored_names {
    ($stored:ident, $of:ident, $($variant:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum $stored { $($variant),+ }

        impl From<$of> for $stored {
            fn from(v: $of) -> Self {
                match v { $($of::$variant => Self::$variant),+ }
            }
        }

        impl From<$stored> for $of {
            fn from(v: $stored) -> Self {
                match v { $($stored::$variant => Self::$variant),+ }
            }
        }
    };
}

stored_names!(
    StoredStage,
    Stage,
    CreateTable,
    DropUnboundIndex,
    AddColumn,
    AlterColumn,
    Comment,
    Check,
    ForeignKey,
    Validate,
    Index,
    IdsAlways,
    DropDefault,
    DropForeignKey,
    DropIndex,
);
stored_names!(StoredRisk, Risk, R0, R1, R2, R3);
stored_names!(StoredGenerated, Generated, Always, ByDefault);

/// A checked value stored as its text and read back only through its own check.
macro_rules! stored_text {
    ($stored:ident, $of:ident, $read:expr, $text:expr) => {
        #[derive(Clone, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        struct $stored($of);

        impl TryFrom<String> for $stored {
            type Error = String;

            fn try_from(text: String) -> Result<Self, String> {
                let read: fn(&str) -> Result<$of, String> = $read;
                read(&text).map(Self)
            }
        }

        impl From<$stored> for String {
            fn from(v: $stored) -> Self {
                let text: fn(&$of) -> &str = $text;
                text(&v.0).to_owned()
            }
        }

        impl From<&$of> for $stored {
            fn from(v: &$of) -> Self {
                Self(v.clone())
            }
        }
    };
}

stored_text!(
    Name,
    Ident,
    |s| Ident::new(s).map_err(|e| format!("{s:?}: {e}")),
    Ident::as_str
);
stored_text!(
    Role,
    AppRole,
    |s| {
        let role = Ident::new(s).map_err(|e| format!("{s:?}: {e}"))?;
        AppRole::new(role).map_err(|e| e.to_string())
    },
    |r| r.ident().as_str()
);
stored_text!(
    Text,
    SqlText,
    |s| SqlText::new(s).ok_or_else(|| "a text holds NUL".to_owned()),
    SqlText::as_str
);
stored_text!(
    Number,
    Decimal,
    |s| Decimal::new(s).ok_or_else(|| format!("{s:?} is not a decimal")),
    Decimal::as_str
);
// Its text, since `jsonb` would write its numbers otherwise.
stored_text!(
    JsonText,
    Json,
    |s| Json::from_text(s).ok_or_else(|| "a default is not JSON".to_owned()),
    |j| j.text().as_str()
);

fn names(idents: &[Ident]) -> Vec<Name> {
    idents.iter().map(Name::from).collect()
}

fn idents(names: Vec<Name>) -> Vec<Ident> {
    names.into_iter().map(|n| n.0).collect()
}

/// One op by its kind; every kind the planner emits, and no other.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum StoredOp {
    CreateTable {
        table: Name,
        columns: Vec<StoredTableColumn>,
        primary_key: Name,
        key_columns: Vec<Name>,
        checks: Vec<StoredCheck>,
        app_role: Role,
    },
    CreateLinkTable {
        table: Name,
        source: Name,
        target: Name,
        primary_key: Name,
        app_role: Role,
    },
    AddColumn {
        table: Name,
        column: StoredColumn,
    },
    /// A null `default` drops it.
    SetDefault {
        table: Name,
        column: Name,
        #[serde(deserialize_with = "Option::deserialize")]
        default: Option<StoredDefault>,
    },
    DropNotNull {
        table: Name,
        column: Name,
    },
    /// A null `column` comments the table.
    Comment {
        table: Name,
        #[serde(deserialize_with = "Option::deserialize")]
        column: Option<Name>,
        text: Text,
    },
    AddCheck {
        table: Name,
        check: StoredCheck,
        replace: bool,
    },
    DropConstraint {
        table: Name,
        name: Name,
    },
    AddForeignKey {
        table: Name,
        name: Name,
        columns: Vec<Name>,
        ref_table: Name,
        ref_columns: Vec<Name>,
        on_delete: StoredOnDelete,
        replace: bool,
    },
    ValidateConstraint {
        table: Name,
        name: Name,
    },
    CreateIndex {
        index: StoredIndex,
    },
    /// The unique index of the numbered field `numbered` ([`IndexFilter::Numbered`]).
    CreatePartialIndex {
        index: StoredIndex,
        numbered: Name,
    },
    DropIndex {
        name: Name,
    },
    IdentityAlways {
        table: Name,
        column: Name,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredTableColumn {
    Plain(StoredColumn),
    Identity(StoredIdentity),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredIdentity {
    column: Name,
    sequence: Name,
    start: i64,
    generated: StoredGenerated,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredColumn {
    name: Name,
    #[serde(rename = "type")]
    ty: StoredType,
    not_null: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    default: Option<StoredDefault>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredType {
    Text,
    Boolean,
    Bigint,
    /// `[precision, scale]`, or null for one without them.
    Numeric(Option<(u16, u16)>),
    Date,
    Timestamptz,
    Jsonb,
    Bytea,
    Int4Array,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredDefault {
    Bool(bool),
    Int(i64),
    Decimal(Number),
    Text(Text),
    Json(JsonText),
    Now,
    SessionUser,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCheck {
    name: Name,
    rule: StoredRule,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum StoredRule {
    MaxChars { column: Name, max: u32 },
    OneOf { column: Name, values: Vec<Text> },
    Octets { column: Name, min: u32, max: u32 },
    AtLeast { column: Name, min: i64 },
    Between { column: Name, min: i64, max: i64 },
    JsonOctets { column: Name, max: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredOnDelete {
    Restrict,
    Cascade,
    SetNull(Vec<Name>),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredIndex {
    name: Name,
    table: Name,
    columns: Vec<Name>,
    unique: bool,
    desc_nulls_last: Vec<Name>,
}

// ── to the stored form ──

impl StoredStep {
    /// # Errors
    /// `ZN-M079` for an op without a stored form.
    fn of(s: &Step) -> Result<Self, InstallError> {
        Ok(Self {
            stage: s.stage.into(),
            risk: s.risk.into(),
            subject: s.subject.clone(),
            reason: s.reason.clone(),
            op: StoredOp::of(&s.op).ok_or_else(|| {
                InstallError::Record(format!("the step {:?} has no stored form", s.note()))
            })?,
        })
    }
}

impl StoredOp {
    /// The stored form of `op`; `None` for one the planner never emits (the framework's own
    /// tables, functions, partitions and grants). A new op does not compile until it is placed.
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per kind of op, without a wildcard"
    )]
    fn of(op: &DdlOp) -> Option<Self> {
        Some(match op {
            DdlOp::CreateTable(t) => Self::CreateTable {
                table: (&t.table).into(),
                columns: t.columns.iter().map(Into::into).collect(),
                primary_key: (&t.primary_key.name).into(),
                key_columns: names(&t.primary_key.columns),
                checks: t.checks.iter().map(Into::into).collect(),
                app_role: (&t.app_role).into(),
            },
            DdlOp::CreateLinkTable {
                table,
                source,
                target,
                primary_key,
                app_role,
            } => Self::CreateLinkTable {
                table: table.into(),
                source: source.into(),
                target: target.into(),
                primary_key: primary_key.into(),
                app_role: app_role.into(),
            },
            DdlOp::AddColumn { table, column } => Self::AddColumn {
                table: table.into(),
                column: column.into(),
            },
            DdlOp::SetDefault {
                table,
                column,
                default,
            } => Self::SetDefault {
                table: table.into(),
                column: column.into(),
                default: default.as_ref().map(Into::into),
            },
            DdlOp::DropNotNull { table, column } => Self::DropNotNull {
                table: table.into(),
                column: column.into(),
            },
            DdlOp::Comment { on, text } => {
                let (table, column) = match on {
                    CommentOn::Table(table) => (table, None),
                    CommentOn::Column { table, column } => (table, Some(column)),
                };
                Self::Comment {
                    table: table.into(),
                    column: column.map(Into::into),
                    text: text.into(),
                }
            }
            DdlOp::AddCheck {
                table,
                check,
                replace,
            } => Self::AddCheck {
                table: table.into(),
                check: check.into(),
                replace: *replace,
            },
            DdlOp::DropConstraint { table, name } => Self::DropConstraint {
                table: table.into(),
                name: name.into(),
            },
            DdlOp::AddForeignKey(fk) => Self::AddForeignKey {
                table: (&fk.table).into(),
                name: (&fk.name).into(),
                columns: names(&fk.columns),
                ref_table: (&fk.ref_table).into(),
                ref_columns: names(&fk.ref_columns),
                on_delete: (&fk.on_delete).into(),
                replace: fk.replace,
            },
            DdlOp::ValidateConstraint { table, name } => Self::ValidateConstraint {
                table: table.into(),
                name: name.into(),
            },
            DdlOp::CreateIndex(index) => Self::CreateIndex {
                index: index.into(),
            },
            DdlOp::CreatePartialIndex(p) => Self::CreatePartialIndex {
                index: (&p.index).into(),
                numbered: match &p.filter {
                    IndexFilter::Numbered { column } => column.into(),
                    IndexFilter::Equals { .. }
                    | IndexFilter::OneOf { .. }
                    | IndexFilter::EqualsAndCompare { .. } => return None,
                },
            },
            DdlOp::DropIndex { name } => Self::DropIndex { name: name.into() },
            DdlOp::IdentityAlways { table, column } => Self::IdentityAlways {
                table: table.into(),
                column: column.into(),
            },
            DdlOp::CreateControlTable(_)
            | DdlOp::Function(_)
            | DdlOp::AppendOnly { .. }
            | DdlOp::GrantRead { .. }
            | DdlOp::Trigger(_)
            | DdlOp::CreatePartitioned(_)
            | DdlOp::CreatePartition(_)
            | DdlOp::IndexOnParent(_)
            | DdlOp::AttachIndex { .. }
            | DdlOp::DetachPartition { .. }
            | DdlOp::FinalizeDetach { .. }
            | DdlOp::DropDetached { .. }
            | DdlOp::ReadOnly { .. }
            | DdlOp::Grant { .. }
            | DdlOp::Data(_)
            | DdlOp::NoDelete { .. }
            | DdlOp::FillFactor { .. }
            | DdlOp::NumberKey(_) => return None,
        })
    }
}

impl From<&TableColumn> for StoredTableColumn {
    fn from(c: &TableColumn) -> Self {
        match c {
            TableColumn::Plain(c) => Self::Plain(c.into()),
            TableColumn::Identity(i) => Self::Identity(StoredIdentity {
                column: (&i.column).into(),
                sequence: (&i.sequence).into(),
                start: i.start,
                generated: i.generated.into(),
            }),
        }
    }
}

impl From<&Column> for StoredColumn {
    fn from(c: &Column) -> Self {
        Self {
            name: (&c.name).into(),
            ty: c.ty.into(),
            not_null: c.not_null,
            default: c.default.as_ref().map(Into::into),
        }
    }
}

impl From<ColumnType> for StoredType {
    fn from(ty: ColumnType) -> Self {
        match ty {
            ColumnType::Text => Self::Text,
            ColumnType::Boolean => Self::Boolean,
            ColumnType::Bigint => Self::Bigint,
            ColumnType::Numeric(p) => Self::Numeric(p),
            ColumnType::Date => Self::Date,
            ColumnType::Timestamptz => Self::Timestamptz,
            ColumnType::Jsonb => Self::Jsonb,
            ColumnType::Bytea => Self::Bytea,
            ColumnType::Int4Array => Self::Int4Array,
        }
    }
}

impl From<&DefaultExpr> for StoredDefault {
    fn from(d: &DefaultExpr) -> Self {
        match d {
            DefaultExpr::Value(Literal::Bool(b)) => Self::Bool(*b),
            DefaultExpr::Value(Literal::Int(n)) => Self::Int(*n),
            DefaultExpr::Value(Literal::Decimal(d)) => Self::Decimal(d.into()),
            DefaultExpr::Value(Literal::Text(t)) => Self::Text(t.into()),
            DefaultExpr::Value(Literal::Json(j)) => Self::Json(j.into()),
            DefaultExpr::Now => Self::Now,
            DefaultExpr::SessionUser => Self::SessionUser,
        }
    }
}

impl From<&NamedCheck> for StoredCheck {
    fn from(c: &NamedCheck) -> Self {
        let rule = match &c.check {
            Check::MaxChars { column, max } => StoredRule::MaxChars {
                column: column.into(),
                max: *max,
            },
            Check::OneOf { column, values } => StoredRule::OneOf {
                column: column.into(),
                values: values.iter().map(Into::into).collect(),
            },
            Check::Octets { column, min, max } => StoredRule::Octets {
                column: column.into(),
                min: *min,
                max: *max,
            },
            Check::AtLeast { column, min } => StoredRule::AtLeast {
                column: column.into(),
                min: *min,
            },
            Check::Between { column, min, max } => StoredRule::Between {
                column: column.into(),
                min: *min,
                max: *max,
            },
            Check::JsonOctets { column, max } => StoredRule::JsonOctets {
                column: column.into(),
                max: *max,
            },
        };
        Self {
            name: (&c.name).into(),
            rule,
        }
    }
}

impl From<&OnDelete> for StoredOnDelete {
    fn from(on: &OnDelete) -> Self {
        match on {
            OnDelete::Restrict => Self::Restrict,
            OnDelete::Cascade => Self::Cascade,
            OnDelete::SetNull(columns) => Self::SetNull(names(columns)),
        }
    }
}

impl From<&Index> for StoredIndex {
    fn from(i: &Index) -> Self {
        Self {
            name: (&i.name).into(),
            table: (&i.table).into(),
            columns: names(&i.columns),
            unique: i.unique,
            desc_nulls_last: names(&i.desc_nulls_last),
        }
    }
}

// ── from the stored form ──

impl From<StoredOp> for DdlOp {
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per kind of op, without a wildcard"
    )]
    fn from(op: StoredOp) -> Self {
        match op {
            StoredOp::CreateTable {
                table,
                columns,
                primary_key,
                key_columns,
                checks,
                app_role,
            } => Self::CreateTable(CreateTable {
                table: table.0,
                columns: columns.into_iter().map(Into::into).collect(),
                primary_key: PrimaryKey {
                    name: primary_key.0,
                    columns: idents(key_columns),
                },
                checks: checks.into_iter().map(Into::into).collect(),
                app_role: app_role.0,
            }),
            StoredOp::CreateLinkTable {
                table,
                source,
                target,
                primary_key,
                app_role,
            } => Self::CreateLinkTable {
                table: table.0,
                source: source.0,
                target: target.0,
                primary_key: primary_key.0,
                app_role: app_role.0,
            },
            StoredOp::AddColumn { table, column } => Self::AddColumn {
                table: table.0,
                column: column.into(),
            },
            StoredOp::SetDefault {
                table,
                column,
                default,
            } => Self::SetDefault {
                table: table.0,
                column: column.0,
                default: default.map(Into::into),
            },
            StoredOp::DropNotNull { table, column } => Self::DropNotNull {
                table: table.0,
                column: column.0,
            },
            StoredOp::Comment {
                table,
                column,
                text,
            } => Self::Comment {
                on: match column {
                    None => CommentOn::Table(table.0),
                    Some(column) => CommentOn::Column {
                        table: table.0,
                        column: column.0,
                    },
                },
                text: text.0,
            },
            StoredOp::AddCheck {
                table,
                check,
                replace,
            } => Self::AddCheck {
                table: table.0,
                check: check.into(),
                replace,
            },
            StoredOp::DropConstraint { table, name } => Self::DropConstraint {
                table: table.0,
                name: name.0,
            },
            StoredOp::AddForeignKey {
                table,
                name,
                columns,
                ref_table,
                ref_columns,
                on_delete,
                replace,
            } => Self::AddForeignKey(ForeignKey {
                table: table.0,
                name: name.0,
                columns: idents(columns),
                ref_table: ref_table.0,
                ref_columns: idents(ref_columns),
                on_delete: on_delete.into(),
                replace,
            }),
            StoredOp::ValidateConstraint { table, name } => Self::ValidateConstraint {
                table: table.0,
                name: name.0,
            },
            StoredOp::CreateIndex { index } => Self::CreateIndex(index.into()),
            StoredOp::CreatePartialIndex { index, numbered } => {
                Self::CreatePartialIndex(PartialIndex {
                    index: index.into(),
                    filter: IndexFilter::Numbered { column: numbered.0 },
                })
            }
            StoredOp::DropIndex { name } => Self::DropIndex { name: name.0 },
            StoredOp::IdentityAlways { table, column } => Self::IdentityAlways {
                table: table.0,
                column: column.0,
            },
        }
    }
}

impl From<StoredTableColumn> for TableColumn {
    fn from(c: StoredTableColumn) -> Self {
        match c {
            StoredTableColumn::Plain(c) => Self::Plain(c.into()),
            StoredTableColumn::Identity(i) => Self::Identity(Identity {
                column: i.column.0,
                sequence: i.sequence.0,
                start: i.start,
                generated: i.generated.into(),
            }),
        }
    }
}

impl From<StoredColumn> for Column {
    fn from(c: StoredColumn) -> Self {
        Self {
            name: c.name.0,
            ty: c.ty.into(),
            not_null: c.not_null,
            default: c.default.map(Into::into),
        }
    }
}

impl From<StoredType> for ColumnType {
    fn from(ty: StoredType) -> Self {
        match ty {
            StoredType::Text => Self::Text,
            StoredType::Boolean => Self::Boolean,
            StoredType::Bigint => Self::Bigint,
            StoredType::Numeric(p) => Self::Numeric(p),
            StoredType::Date => Self::Date,
            StoredType::Timestamptz => Self::Timestamptz,
            StoredType::Jsonb => Self::Jsonb,
            StoredType::Bytea => Self::Bytea,
            StoredType::Int4Array => Self::Int4Array,
        }
    }
}

impl From<StoredDefault> for DefaultExpr {
    fn from(d: StoredDefault) -> Self {
        Self::Value(match d {
            StoredDefault::Bool(b) => Literal::Bool(b),
            StoredDefault::Int(n) => Literal::Int(n),
            StoredDefault::Decimal(d) => Literal::Decimal(d.0),
            StoredDefault::Text(t) => Literal::Text(t.0),
            StoredDefault::Json(j) => Literal::Json(j.0),
            StoredDefault::Now => return Self::Now,
            StoredDefault::SessionUser => return Self::SessionUser,
        })
    }
}

impl From<StoredCheck> for NamedCheck {
    fn from(c: StoredCheck) -> Self {
        let check = match c.rule {
            StoredRule::MaxChars { column, max } => Check::MaxChars {
                column: column.0,
                max,
            },
            StoredRule::OneOf { column, values } => Check::OneOf {
                column: column.0,
                values: values.into_iter().map(|v| v.0).collect(),
            },
            StoredRule::Octets { column, min, max } => Check::Octets {
                column: column.0,
                min,
                max,
            },
            StoredRule::AtLeast { column, min } => Check::AtLeast {
                column: column.0,
                min,
            },
            StoredRule::Between { column, min, max } => Check::Between {
                column: column.0,
                min,
                max,
            },
            StoredRule::JsonOctets { column, max } => Check::JsonOctets {
                column: column.0,
                max,
            },
        };
        Self {
            name: c.name.0,
            check,
        }
    }
}

impl From<StoredOnDelete> for OnDelete {
    fn from(on: StoredOnDelete) -> Self {
        match on {
            StoredOnDelete::Restrict => Self::Restrict,
            StoredOnDelete::Cascade => Self::Cascade,
            StoredOnDelete::SetNull(columns) => Self::SetNull(idents(columns)),
        }
    }
}

impl From<StoredIndex> for Index {
    fn from(i: StoredIndex) -> Self {
        Self {
            name: i.name.0,
            table: i.table.0,
            columns: idents(i.columns),
            unique: i.unique,
            desc_nulls_last: idents(i.desc_nulls_last),
        }
    }
}

#[cfg(test)]
mod tests;
