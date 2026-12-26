// The typed filter builder. A filter is the JSON AST of `crates/zn-engine/src/filter.rs`
// (`spec/filter-ast.schema.json`), wrapped so the compiler knows which model's fields it may name.
//
//   cond("state", "in", ["new", "won"])
//   and(cond("fee", ">=", 1000), not(cond("owner", "=", ctx("user"))))
//
// `cond` infers the model from the type the filter is expected to have: a model's `constraints`, a
// record `rule(Model, ...)`, or an annotation such as `const open: Filter<typeof Lead.fields>`. Paths and
// values are then checked against that model's fields and the system columns every table has (`id`,
// `created_at`, ...: `SystemColumns`); dotted paths through references (`customer.name`) are accepted and
// checked by `zn check`.

import { CODES, DefinitionError } from "./errors.ts";
import type { AnyFields, SystemColumnName, SystemColumns, Traits, TraitsOf } from "./fields.ts";

export type EqOp = "=" | "!=";
export type OrderOp = "<" | "<=" | ">" | ">=";
export type ListOp = "in" | "not_in";
export type TextOp = "contains" | "icontains" | "starts_with";
export type Op = EqOp | OrderOp | ListOp | TextOp;

export const OPS: readonly Op[] = ["=", "!=", "<", "<=", ">", ">=", "in", "not_in", "contains", "icontains", "starts_with"];

/** A value resolved per request: the calling user, their current company or the tenant. */
export interface CtxValue<K extends "user" | "company" | "tenant" = "user" | "company" | "tenant"> {
  readonly $ctx: K;
}
/** The list of companies the calling user works in; only valid with `in` and `not_in`. */
export interface CtxList {
  readonly $ctx: "companies";
}
export type DateUnit = "d" | "w" | "m" | "y";
/** `today`, or today shifted by whole days, weeks, months or years: `today-30d`, `today+1m`. */
export type DateExpr = "today" | `today${"+" | "-"}${number}${DateUnit}`;
export interface DateValue {
  readonly $date: DateExpr;
}

export type Scalar = null | boolean | number | string;
export type ValueJson = Scalar | CtxValue | CtxList | DateValue | readonly (Scalar | CtxValue | DateValue)[];

export type FilterJson =
  | { readonly and: readonly FilterJson[] }
  | { readonly or: readonly FilterJson[] }
  | { readonly not: FilterJson }
  | readonly [string, Op, ValueJson];

declare const fieldsKey: unique symbol;

/** A filter over the fields `F`. Invariant in `F`, so a filter for one model never passes for another. */
export interface Filter<F extends AnyFields> {
  readonly ast: FilterJson;
  readonly [fieldsKey]?: (fields: F) => F;
}

/** Fields of a model the SDK cannot see (owned by another module): any path, any value. */
export interface LooseFields {
  readonly [looseKey]: true;
}
declare const looseKey: unique symbol;

type FieldNames<F> = keyof F & string;
type Traversable<F> = { [K in FieldNames<F>]: TraitsOf<F[K]>["traverse"] extends true ? K : never }[FieldNames<F>];
/** A field of the model or a system column (fields never take a system column's name). */
type Named<F> = FieldNames<F> | SystemColumnName;
type DefAt<F, P> = P extends FieldNames<F> ? F[P] : P extends SystemColumnName ? SystemColumns[P] : never;

/**
 * A field of the model, or a dotted path through one of its references: what `embed` may name (it keeps
 * text, and a system column holds none, so `zn check` refuses one there).
 */
export type FieldPath<F> = F extends LooseFields ? string : FieldNames<F> | `${Traversable<F>}.${string}`;

/**
 * A `FieldPath`, or a system column of the model (`id`, `created_at`, ...): what logic `reads`, a logic
 * constraint's `depends` and a filter may name, as `zn check` and the runtime accept them. A dotted
 * path through a reference may end at a system column of the target too (`customer.created_at`).
 */
export type Path<F> = F extends LooseFields ? string : FieldPath<F> | SystemColumnName;

/** What a filter may name: a `Path`. An alias of `Path` since system columns joined it, kept for compatibility. */
export type FilterPath<F> = Path<F>;

type LooseValue<O extends Op> = O extends ListOp
  ? readonly (Scalar | CtxValue | DateValue)[] | CtxList
  : O extends TextOp
    ? string
    : O extends OrderOp
      ? number | string | CtxValue | DateValue
      : Scalar | CtxValue | DateValue;

type ValueByOp<T extends Traits, O extends Op> = O extends EqOp
  ? T["value"] | T["scalarExtra"] | null
  : O extends OrderOp
    ? T["value"] | T["scalarExtra"]
    : O extends ListOp
      ? readonly T["value"][] | T["listExtra"]
      : string;

/** Operators valid at `P`. */
export type OpAt<F, P> = P extends Named<F> ? TraitsOf<DefAt<F, P>>["ops"] : Op;

/** The value `cond(P, O, value)` accepts. */
export type ValueAt<F, P, O extends Op> = P extends Named<F> ? ValueByOp<TraitsOf<DefAt<F, P>>, O> : LooseValue<O>;

const PATH = /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$/;
const DATE = /^today(?:[+-][1-9][0-9]*[dwmy])?$/;

/** `[path, op, value]`: compare a field, a system column or a path through references with a value. */
export function cond<F extends AnyFields, const P extends FilterPath<F>, const O extends OpAt<F, P>>(
  path: P,
  op: O,
  value: ValueAt<F, P, O>,
): Filter<F> {
  return { ast: [path, op, checkCondition(path, op, value as ValueJson)] };
}

/** True when every filter holds; `and()` is always true. */
export function and<F extends AnyFields>(...filters: readonly Filter<F>[]): Filter<F> {
  return { ast: { and: filters.map((item) => item.ast) } };
}

/** True when any filter holds; `or()` is always false. */
export function or<F extends AnyFields>(...filters: readonly Filter<F>[]): Filter<F> {
  return { ast: { or: filters.map((item) => item.ast) } };
}

export function not<F extends AnyFields>(filter: Filter<F>): Filter<F> {
  return { ast: { not: filter.ast } };
}

export function ctx<const K extends "user" | "company" | "tenant">(key: K): CtxValue<K>;
export function ctx(key: "companies"): CtxList;
export function ctx(key: "user" | "company" | "tenant" | "companies"): CtxValue | CtxList {
  if (!["user", "company", "companies", "tenant"].includes(key)) {
    throw new DefinitionError(`unknown context value ${JSON.stringify(key)}`, "use user, company, companies or tenant");
  }
  return { $ctx: key } as CtxValue | CtxList;
}

/** A date relative to the day the filter runs: `date("today")`, `date("today-30d")`. */
export function date(expr: DateExpr): DateValue {
  checkDate(expr);
  return { $date: expr };
}

function checkDate(expr: string): void {
  if (!DATE.test(expr)) {
    throw new DefinitionError(`invalid relative date ${JSON.stringify(expr)}`, 'write "today" or "today" + or - a count and d, w, m or y, e.g. "today-30d"');
  }
}

/** The same rules the engine applies when it parses a filter, so a bad filter fails at definition time. */
export function checkCondition(path: string, op: string, value: ValueJson): ValueJson {
  if (!PATH.test(path)) {
    throw new DefinitionError(`malformed filter path ${JSON.stringify(path)}`, 'use field names joined by dots, e.g. "customer.name"');
  }
  if (!(OPS as readonly string[]).includes(op)) {
    throw new DefinitionError(`unknown operator ${JSON.stringify(op)}`, `use one of ${OPS.join(" ")}`);
  }
  const isList = Array.isArray(value);
  const isCompanies = isCompaniesValue(value);
  // `$ctx companies` is a list of ids: compared with `in` or `not_in`, never another operator (the engine's
  // compiler refuses the same as ZN-F207).
  if (isCompanies && op !== "in" && op !== "not_in") {
    throw new DefinitionError(`$ctx companies is a list of ids, so "${op}" cannot compare ${path} with it`, "compare it with in or not_in: o.company.in(me.companies)", CODES.ctxCompanies);
  }
  if (op === "in" || op === "not_in") {
    if (!isList && !isCompanies) {
      throw new DefinitionError(`"${op}" on ${path} needs a list`);
    }
  } else if (isList) {
    throw new DefinitionError(`a list is only valid with "in" or "not_in", not "${op}" (on ${path})`);
  } else if (op !== "=" && op !== "!=" && (value === null || typeof value === "boolean")) {
    throw new DefinitionError(`"${op}" on ${path} cannot compare with null or a boolean`);
  }
  for (const item of isList ? (value as readonly ValueJson[]) : [value]) {
    if (Array.isArray(item)) {
      throw new DefinitionError(`lists cannot be nested (on ${path})`);
    }
    if (isList && isCompaniesValue(item)) {
      throw new DefinitionError(`$ctx companies is a list of ids, so it cannot be an item of the list compared with ${path}`, "compare with it alone: o.company.in(me.companies), joined by or with a list of other ids", CODES.ctxCompanies);
    }
    if (isPlaceholder(item) && "$date" in item) {
      checkDate(item.$date);
    }
  }
  return value;
}

function isPlaceholder(value: ValueJson): value is CtxValue | CtxList | DateValue {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Whether `value` is `$ctx companies`, the caller's list of companies. */
function isCompaniesValue(value: ValueJson): boolean {
  return isPlaceholder(value) && "$ctx" in value && value.$ctx === "companies";
}
