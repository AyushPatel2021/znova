// Caller checks (decisions 2.2 "Caller checks"): a `model()` check whose condition may name the caller, which
// the write path judges under the caller's context, on every created row and on an update that sets a field
// the condition names.
//
//   checks: {
//     own_company: { caller: (o, me) => o.company.isEmpty().or(o.company.in(me.companies)), message: "Pick one of your companies", field: "company" },
//   }
//
// The condition is recorded like a rule's (`condition.ts`) into the manifest constraint
// `{ kind: "caller", name, filter, message, field? }`; `defineModel` has no builder for it. The SDK refuses at
// authoring what `zn check` refuses as ZN-E540 to ZN-E542: a path past the written row (ZN-M200), a condition
// that never names the caller or names the tenant (ZN-M201), and a `field` that is not an editable field of the
// model the condition names (ZN-M202).

import { chainComputed, chainLock, chainType, type FieldChain } from "./chain.ts";
import { recordCondition } from "./condition.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { isSystemColumnName } from "./fields.ts";
import type { FilterJson, ValueJson } from "./filter.ts";
import type { ConstraintJson } from "./manifest.ts";

/** The manifest constraint of one caller check. */
export type CallerConstraintJson = Extract<ConstraintJson, { readonly kind: "caller" }>;

/**
 * The `$ctx` keys that name the caller. `tenant` is never a key: every statement is filtered by the tenant
 * already, so a condition naming it judges nothing about who writes, and it is refused wherever it stands.
 */
export const CALLER_KEYS: readonly string[] = ["user", "company", "companies"];

/**
 * The manifest constraint of the caller check `name` of the model `model`: `lambda` recorded against the
 * model's own `fields` (its field chains), with `message` and the optional `field` a failure points at.
 */
export function callerConstraint(model: string, name: string, lambda: unknown, message: string, field: unknown, fields: { readonly [name: string]: FieldChain }): CallerConstraintJson {
  const what = `caller check ${name} of ${model}`;
  const filter = recordCondition(what, lambda, Object.keys(fields));
  const named = new Set<string>();
  const keys = new Set<string>();
  for (const [path, , value] of leaves(filter)) {
    ownPath(what, path, fields);
    named.add(path);
    contextKeys(value, keys);
  }
  if (keys.has("tenant")) {
    throw new DefinitionError(
      `${what} names me.tenant, which is never a key of a caller check`,
      "every statement is filtered by the tenant already: drop the me.tenant branch and compare the row with me.user, me.company or me.companies",
      CODES.callerContext,
    );
  }
  if (!CALLER_KEYS.some((key) => keys.has(key))) {
    throw new DefinitionError(
      `${what} names neither me.user, me.company nor me.companies`,
      "a caller check compares the written row with the caller: o.company.in(me.companies). A rule on the row alone is a { where } check (or a logic check for a message), and access is an access rule",
      CODES.callerContext,
    );
  }
  const wrong = field === undefined ? undefined : fieldRefusal(field, named, fields);
  if (wrong !== undefined) {
    const editable = [...named].filter((name) => fieldRefusal(name, named, fields) === undefined).sort();
    throw new DefinitionError(
      `${what} points at ${wrong}`,
      editable.length > 0 ? `point at an editable field the condition names: ${editable.join(", ")}` : "the condition names no editable field: leave field out",
      CODES.callerField,
    );
  }
  return { kind: "caller", name, filter, message, ...(field === undefined ? {} : { field: field as string }) };
}

/** Refuses a path a caller check may not read: past the written row, a list of records or a computed field. */
function ownPath(what: string, path: string, fields: { readonly [name: string]: FieldChain }): void {
  const dot = path.indexOf(".");
  const head = dot === -1 ? path : path.slice(0, dot);
  const chain = Object.hasOwn(fields, head) ? fields[head] : undefined;
  const fix = "a caller check reads the written row's own stored fields and system columns: compare a reference itself (o.company.in(me.companies)), or judge related or computed values in a logic check { uses, test }";
  // recordCondition has refused a name that is neither a field nor a system column already.
  if (chain !== undefined) {
    const kind = chainType(chain).kind;
    if (kind === "ref_many" || kind === "children") throw new DefinitionError(`${what} reads ${head}, a ${kind} field`, fix, CODES.callerRead);
    if (chainComputed(chain) !== undefined) throw new DefinitionError(`${what} reads ${head}, a computed field`, fix, CODES.callerRead);
  }
  if (dot !== -1) throw new DefinitionError(`${what} reads ${path}, a field of another model through ${head}`, fix, CODES.callerRead);
}

/** Every comparison of a filter, in order. */
function leaves(ast: FilterJson): (readonly [string, unknown, ValueJson])[] {
  if (Array.isArray(ast)) return [ast as readonly [string, unknown, ValueJson]];
  const group = ast as { readonly and?: readonly FilterJson[]; readonly or?: readonly FilterJson[]; readonly not?: FilterJson };
  if (group.not !== undefined) return leaves(group.not);
  // A window compares no value with the caller's context: no leaf (and zn check refuses it here, ZN-F219).
  return (group.and ?? group.or ?? []).flatMap(leaves);
}

/** The `$ctx` keys a comparison's value names, in a list too. */
function contextKeys(value: ValueJson, into: Set<string>): void {
  if (Array.isArray(value)) {
    for (const item of value as readonly ValueJson[]) contextKeys(item, into);
  } else if (typeof value === "object" && value !== null && "$ctx" in value) {
    into.add(value.$ctx);
  }
}

/**
 * What is wrong with `field` as the field a caller check's failure points at, or `undefined`: it must be a
 * declared field of the model, editable (not a system column, computed, numbered or readonly) and named by the
 * condition.
 */
function fieldRefusal(field: unknown, named: ReadonlySet<string>, fields: { readonly [name: string]: FieldChain }): string | undefined {
  if (typeof field !== "string") return `a ${typeof field}, not a field name`;
  if (isSystemColumnName(field)) return `${field}, a system column`;
  const chain = Object.hasOwn(fields, field) ? fields[field] : undefined;
  if (chain === undefined) return `${field}, which is not a field of the model`;
  const lock = chainLock(chain);
  if (lock !== undefined) return `${field}, a ${lock} field`;
  return named.has(field) ? undefined : `${field}, which its condition does not name`;
}
