// @znova/sdk: define a module in TypeScript; `zn-build` compiles it to `dist/manifest.json` and bundles
// its `logic/*.ts` files into `dist/logic.js`. Definitions are pure data: no I/O, no network, no imports
// beyond this package. Logic files import only types from here (`logic-types.ts`).

export { DefinitionError } from "./errors.ts";
export { f } from "./fields.ts";
export type { AnyFields, ComputeOptions, EnumOptions, FieldDef, SystemColumns, Traits } from "./fields.ts";
export { and, cond, ctx, date, not, or } from "./filter.ts";
export type { CtxList, CtxValue, DateExpr, DateValue, Filter, FilterJson, FilterPath, LooseFields, Op, Path } from "./filter.ts";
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
export type { Action, ActionDef, PrincipalOptions } from "./logic.ts";
export type { Batch, Column, ColumnsResult, Id, Nested, Params, TextColumn, TmpRef, TypedColumn, Values, Violation, WriteOp, WriteSet } from "./logic-types.ts";
