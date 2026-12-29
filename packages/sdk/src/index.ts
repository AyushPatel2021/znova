// @znova/sdk: define a module in TypeScript; `zn-build` compiles it to `dist/manifest.json` and bundles
// its `logic/*.ts` files into `dist/logic.js`. Definitions are pure data: no I/O, no network, no imports
// beyond this package. Logic files import only types from here (`logic-types.ts`).

export { DefinitionError } from "./errors.ts";
export { f } from "./fields.ts";
export type { AnyFields, ComputeOptions, EnumOptions, FieldDef, SystemColumnName, SystemColumns, Traits } from "./fields.ts";
export { and, cond, ctx, date, not, or } from "./filter.ts";
export type { CtxList, CtxValue, DateExpr, DateValue, FieldPath, Filter, FilterJson, FilterPath, LooseFields, Op, Path } from "./filter.ts";
export { check, defineModel, extendModel, unique } from "./model.ts";
export type { Capabilities, Constraint, Extension, Fields, Model, ModelDef, ModelOptions, OrderTerm } from "./model.ts";
export { defineModule } from "./module.ts";
export type { Module, ModuleDef } from "./module.ts";
export { allow, defineRole, defineSecurity, modelRef, rule } from "./security.ts";
export type { Access, ModelRef, Ops, Role, Rule, RuleDef, Security } from "./security.ts";
export type { AiMode, ManifestJson, RecordsMode } from "./manifest.ts";
export { action, logic } from "./logic.ts";
export { defineSchedule } from "./schedule.ts";
export type { Schedule, ScheduleDef } from "./schedule.ts";
// Mail (decisions 4 "Mail definitions"): what a module sends and the inbound handlers it offers.
export { mail } from "./mail.ts";
export type { Mail, MailDef } from "./mail.ts";
export { mailbox } from "./mailbox.ts";
export type { InboundMail, Mailbox, MailboxCtx, MailboxDef } from "./mailbox.ts";
export type { MailAccept, MailboxJson, MailFromJson, MailJson, MailStream, TimelineJson } from "./manifest.ts";
export type { Action, ActionDef, PrincipalOptions } from "./logic.ts";
export type { Batch, Column, ColumnsResult, Id, Nested, Params, TextColumn, TmpRef, TypedColumn, Values, Violation, WriteOp, WriteSet } from "./logic-types.ts";
// The authoring contract (decisions 4 "Module authoring"): one file per model with sections.
export { model, extend } from "./define.ts";
export type { AccessSection, ActionCtx, ActionEntry, AfterCtx, SendOptions, AuthoredExtension, AuthoredModel, CallCtx, ChainFields, CheckEntry, ComputeEntry, DefaultEntry, Effect, ExtendSections, Failure, ModelSections, OpList, OpName, RuleEntry, SuggestEntry } from "./define.ts";
// FieldChain is a type only: chains are made by `f`, never with `new`.
export type { FieldChain, Spec } from "./chain.ts";
// Condition and Num are types only: their values are built by the recording, never with `new`.
export { always, me, never, today } from "./condition.ts";
export type { Condition, ConditionOf, Me, RelativeDate, Where } from "./condition.ts";
export type { Calc, FormulaEntry, FormulaJson, FormulaScale, ManifestFormulaJson, Num } from "./formula.ts";
export type { ChildList, Created, Draft, FieldsOf, LooseModel, Models, PathRef, Paths, RefInput, RefList, Row, Values as RecordValues } from "./rows.ts";
export { defineRoles } from "./roles.ts";
export type { RoleDef, Roles } from "./roles.ts";
// The one bundle path a manifest's logic.file takes, for checkers outside the SDK.
export { LOGIC_FILE } from "./manifest.ts";
// Privacy declarations (decisions 7.11): `.pii({...})`, `.subject(...)`, `person` and `retention`.
export type { PiiOptions } from "./chain.ts";
export type { Retention } from "./model.ts";
export type { RetentionJson, SubjectJson } from "./manifest.ts";
// Sequences (decisions 7.17): `.sequence({...})` numbers a string field; `sequenceOf` in `@znova/sdk/testing`.
export type { SequenceOptions } from "./chain.ts";
export type { SequenceJson } from "./manifest.ts";
// Templates (decisions 7.24): reports, and the manifest shapes of reports, partials, patches and the brand.
export { report } from "./report.ts";
export type { Report, ReportDef } from "./report.ts";
export type { BrandJson, ReportJson, TemplateFileJson } from "./manifest.ts";
// Volume generators (decisions 7.26 part 5): recipes per model, the fake catalogue and the counter-based generator.
export { extendGenerator, generator } from "./generator.ts";
export type { ChildrenRecipe, ExtendGeneratorDef, Generator, GeneratorDef, GeneratorJson } from "./generator.ts";
export { recipe } from "./generate-recipe.ts";
export type { BoolRecipe, DateRecipe, DecimalRecipe, EnumRecipe, FakeRecipe, FnRecipe, IntRecipe, PatternRecipe, PickRecipe, RecipeFor, RecipeJson, RecipeKind, RecipeOptions, TextRecipe } from "./generate-recipe.ts";
export type { FakeKind } from "./generate-catalogue.ts";
export type { Dist, Draws } from "./generate-counter.ts";
export { generators } from "./generate-value.ts";
export type { GeneratedValue, GeneratorBatch, GeneratorFunction, ValuePlace } from "./generate-value.ts";
export { within } from "./filter.ts";
export type { WindowDef, WindowJson } from "./filter.ts";
// Action targets (decisions 4.5): where a screen an action opens appears.
export { TARGET_NAMES } from "./targets.ts";
export type { Target } from "./targets.ts";
