// @znova/sdk: define a module in TypeScript; `zn-build` compiles it to `dist/manifest.json`.
// Definitions are pure data: no I/O, no network, no imports beyond this package.

export { DefinitionError } from "./errors.ts";
export { f } from "./fields.ts";
export type { AnyFields, ComputeOptions, EnumOptions, FieldDef, Traits } from "./fields.ts";
export { and, cond, ctx, date, not, or } from "./filter.ts";
export type { CtxList, CtxValue, DateExpr, DateValue, Filter, FilterJson, LooseFields, Op, Path } from "./filter.ts";
export { check, defineModel, extendModel, unique } from "./model.ts";
export type { Capabilities, Constraint, Extension, Fields, Model, ModelDef, ModelOptions, OrderTerm } from "./model.ts";
export { defineModule } from "./module.ts";
export type { Module, ModuleDef } from "./module.ts";
export { allow, defineRole, defineSecurity, modelRef, rule } from "./security.ts";
export type { Access, ModelRef, Ops, Role, Rule, RuleDef, Security } from "./security.ts";
export type { ManifestJson } from "./manifest.ts";
