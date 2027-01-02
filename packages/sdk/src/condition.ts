// The condition language (decisions 4 "Module authoring"): typed lambdas recorded once at build time
// into the filter AST of `filter.ts` (`spec/filter-ast.schema.json`), for record rules, action `when`,
// `immutable_when` and checks that the database can hold.
//
//   where: (o, me) => o.salesperson.is(me.user)
//   where: (o, me) => o.company.in(me.companies).and(o.state.isNot("cancelled"))
//   when:  (o) => o.total.gt("10000").or(o.customer.blocked.is(true))
//   where: (o) => o.date.gte(today().minus(30, "days"))
//   where: (o) => o.lines.any((l) => l.product.kind.is("service"))
//
// Methods, never JavaScript operators (ZN-M048): `a && b` would mean one thing to JavaScript and another
// to the rule, so the lambda's source is scanned for those operators (`scan.ts`), parsed against the
// recorded-lambda grammar (`grammar.ts`, ZN-M092) and interpreted (`interpret.ts`): the lambda is never
// called, the SDK's own builders build the condition. A condition built but never used is refused.
// Semantics are the engine's (decisions 4
// "Filters"): `isNot` and `notIn` match rows without a value, a condition on `me.user` fails closed in
// a run without a user.

import type { Spec } from "./chain.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { isSystemColumnName, type SYSTEM_COLUMN_CLASSES, type SystemColumnName } from "./fields.ts";
import { checkCondition, type CtxList, type CtxValue, ctx, type DateExpr, type DateValue, type FilterJson, type Op, type ValueJson } from "./filter.ts";
import { type Closure, isClosure, type Recorder } from "./interpret.ts";
import { frozen, interpreted, parseRecorded, refusePrimitive } from "./paths.ts";
import { P } from "./primordials.ts";
import type { FieldsOf, LooseModel, SpecOf } from "./rows.ts";
import type { RecordingGrammar } from "./grammar.ts";

const OPERATOR_FIX = "use methods, not operators: .and(), .or(), .not(), .is(), .isNot(), .gt(); o.state.is(\"draft\") instead of o.state === \"draft\"";

/**
 * The conditions built while a lambda is recorded and not yet used: by `and`, `or`, `not`, `any` or as
 * the result. One left over was dropped by the lambda (a helper's `a && b` keeps only `b`), so the
 * recording is refused.
 */
let unused: Set<Condition> | undefined;

/**
 * What the SDK made (ZN-M092, the second layer of the grammar in `grammar.ts`): conditions, `today()`'s
 * dates and `me`'s values. A recorded lambda may call `today()`, but the SDK cannot see which function
 * that name resolves to, so a value is taken only when it is one of these: checked with a lookup that
 * runs none of the value's own code (no getter, no proxy trap, no `toString`).
 */
const conditions = new WeakSet<object>();
const values = new WeakSet<object>();

/** Whether `value` is a condition the SDK built. */
export function isCondition(value: unknown): value is Condition {
  return typeof value === "object" && value !== null && conditions.has(value);
}

/**
 * The key only this file holds: `new Condition` without it throws, so outer code that reaches the class
 * (through an instance's `constructor`) cannot build a condition past `checkCondition` and
 * `requireExistsShape`. The package exports the class as a type only.
 */
const KEY: unique symbol = Symbol("condition");

/** A condition of `ast`, deep-frozen so a kept reference cannot change what was recorded. */
function condition(ast: FilterJson): Condition {
  return new Condition(KEY, ast);
}

/** `self` (a method's `this`), when it is a condition the SDK built. */
function own(self: unknown, method: string): Condition {
  if (!isCondition(self)) throw new DefinitionError(`${method}() was called on something that is not a condition`, "call it on a condition: o.state.is(\"a\").and(...)", CODES.recordedCall);
  return self;
}

function use(condition: Condition): void {
  unused?.delete(condition);
}

/** A recorded condition: the filter AST it stands for, combinable with `and`, `or` and `not`. */
export class Condition {
  readonly ast: FilterJson;

  /** Built by field methods, `and`, `or`, `not`, `always()` and `never()` only (`KEY`). */
  constructor(key: symbol, ast: FilterJson) {
    if (key !== KEY) throw new DefinitionError("a condition was built with new", "build conditions with field methods: o.state.is(\"draft\")", CODES.recordedCall);
    this.ast = frozen(ast);
    unused?.add(this);
    conditions.add(this);
    P.freeze(this);
  }

  /** Every condition holds. */
  and(...others: readonly Condition[]): Condition {
    const self = own(this, "and");
    use(self);
    return condition({ and: [self.ast, ...others.map((c) => conditionAst(c, "and"))] });
  }

  /** Any condition holds. */
  or(...others: readonly Condition[]): Condition {
    const self = own(this, "or");
    use(self);
    return condition({ or: [self.ast, ...others.map((c) => conditionAst(c, "or"))] });
  }

  /** The condition does not hold (a row without a value does not hold it). */
  not(): Condition {
    const self = own(this, "not");
    use(self);
    return condition({ not: self.ast });
  }

  /** A condition is not a value: `a > b`, `a + b` and `${a}` throw instead of comparing "[object Object]". */
  [Symbol.toPrimitive](): never {
    return refusePrimitive("a condition", CODES.condition, OPERATOR_FIX)();
  }
}
// Module code runs in the same realm as the recorder: a patched `not` returning `this` would invert a
// rule unseen. `--frozen-intrinsics` freezes only the built-ins, so the SDK freezes its own.
P.freeze(Condition);
P.freeze(Condition.prototype);

/** The methods of a condition, taken once from the frozen prototype. */
const CONDITION_METHODS: ReadonlyMap<string, unknown> = new Map(["and", "or", "not"].map((name) => [name, P.getOwnPropertyDescriptor(Condition.prototype, name)?.value]));

function conditionAst(value: unknown, where: string): FilterJson {
  if (!isCondition(value)) {
    throw new DefinitionError(`${where}() was given ${typeof value}, not a condition the SDK built`, "combine conditions built with field methods: o.state.is(\"draft\").and(o.total.gt(0))", CODES.condition);
  }
  use(value);
  return value.ast;
}

// ── Types ──

/** A record id in a condition: a number, a bigint or its decimal text ("42", never "042" or "+42"). */
export type IdValue = number | bigint | string;

interface Presence {
  /** The field has a value. */
  isSet(): Condition;
  /**
   * The field has no value (a relation: no records), or a reference on the way to it is empty, unless a list
   * follows that reference.
   */
  isEmpty(): Condition;
}

/** A bool: the engine compares it with one value, never with a list. */
interface Truth extends Presence {
  is(value: boolean): Condition;
  /**
   * Not equal; a row without a value matches, and so does one whose reference on the way is empty, unless a list
   * follows it: `o.customer.tags.name.isNot("x")` asks for a tag with another name.
   */
  isNot(value: boolean): Condition;
}

interface Equality<V> extends Presence {
  is(value: V): Condition;
  /**
   * Not equal; a row without a value matches, and so does one whose reference on the way is empty, unless a list
   * follows it: `o.customer.tags.name.isNot("x")` asks for a tag with another name.
   */
  isNot(value: V): Condition;
  in(values: readonly V[]): Condition;
  /**
   * None of the values; a row without a value matches, and so does one whose reference on the way is empty, unless
   * a list follows it.
   */
  notIn(values: readonly V[]): Condition;
}

interface Ordered<V> extends Equality<V> {
  gt(value: V): Condition;
  gte(value: V): Condition;
  lt(value: V): Condition;
  lte(value: V): Condition;
}

interface TextField extends Ordered<string> {
  contains(text: string): Condition;
  /** Contains, ignoring case. */
  icontains(text: string): Condition;
  startsWith(text: string): Condition;
}

/** A date relative to the day the condition runs: `today()`, `today().minus(30, "days")`. */
export interface RelativeDate extends DateValue {
  plus(count: number, unit: DateUnitName): RelativeDate;
  minus(count: number, unit: DateUnitName): RelativeDate;
}

export type DateUnitName = "days" | "weeks" | "months" | "years";

type RefIs = IdValue | CtxValue<"user" | "company">;

interface RefCondition extends Presence {
  is(value: RefIs): Condition;
  isNot(value: RefIs): Condition;
  in(values: readonly IdValue[] | CtxList): Condition;
  notIn(values: readonly IdValue[] | CtxList): Condition;
}

interface ManyCondition<T extends string> extends RefCondition {
  /**
   * Some related record satisfies `test` (one condition, or conditions joined by `or`): `o.tags.any((t) => t.id.isNot(5))`
   * asks for a tag other than 5, where `o.tags.isNot(5)` asks that tag 5 is not among them.
   */
  any(test: (row: Where<FieldsOf<T>>) => Condition): Condition;
}

type CondNode<S extends Spec> = Spec extends S
  ? LooseNode
  : S["kind"] extends "ref"
    ? RefCondition & Where<FieldsOf<S["target"]>>
    : S["kind"] extends "ref_many" | "children"
      ? ManyCondition<S["target"]> & Where<FieldsOf<S["target"]>>
      : S["kind"] extends "bool"
        ? Truth
        : S["kind"] extends "enum"
          ? Equality<S["values"]>
          : S["kind"] extends "int"
            ? Ordered<number | bigint>
            : S["kind"] extends "decimal" | "money"
              ? Ordered<number | string>
              : S["kind"] extends "date" | "datetime"
                ? Ordered<string | DateValue>
                : S["kind"] extends "json" | "file"
                  ? Presence
                  : TextField;

type LooseNode = TextField & Ordered<ValueJson> & RefCondition & ManyCondition<string> & { readonly [name: string]: LooseNode };

/** What a condition may do with a system column of each engine class (`SYSTEM_COLUMN_CLASSES`). */
interface ClassConditions {
  readonly id: RefCondition;
  readonly int: Ordered<number | bigint>;
  readonly datetime: Ordered<string | DateValue>;
}

type SystemConditions = { readonly [K in SystemColumnName]: ClassConditions[(typeof SYSTEM_COLUMN_CLASSES)[K]] };

/** The record a condition lambda receives: its fields, relations and system columns. */
export type Where<F> = F extends LooseModel ? { readonly [name: string]: LooseNode } : { readonly [K in keyof F & string]: CondNode<SpecOf<F[K]>> } & SystemConditions;

/** The caller a condition may compare with, resolved per request. */
export interface Me {
  /** The calling user; a run without a user (a job as a role) matches no row through it. */
  readonly user: CtxValue<"user">;
  /** Their current company. */
  readonly company: CtxValue<"company">;
  /** Every company they work in; only with `in` and `notIn`. */
  readonly companies: CtxList;
  readonly tenant: CtxValue<"tenant">;
}

/** A condition lambda. */
export type ConditionOf<F> = (record: Where<F>, me: Me) => Condition;

/**
 * The fields of the written row a caller check may read (decisions 2.2 "Caller checks"): neither a `ref_many`
 * nor a `children` field, nor a computed one.
 */
type OwnNames<F> = {
  [K in keyof F & string]: SpecOf<F[K]>["kind"] extends "ref_many" | "children" ? never : SpecOf<F[K]>["computed"] extends true ? never : K;
}[keyof F & string];

/** A field of the written row as a caller check sees it: a `ref` is its id, with no path through it. */
type OwnNode<S extends Spec> = Spec extends S ? LooseNode : S["kind"] extends "ref" ? RefCondition : CondNode<S>;

/** The record a caller check's lambda receives: the written row's own stored fields and its system columns. */
export type OwnWhere<F> = F extends LooseModel ? { readonly [name: string]: LooseNode } : { readonly [K in OwnNames<F>]: OwnNode<SpecOf<F[K]>> } & SystemConditions;

/** A caller check's condition lambda: the written row against the caller (`me.user`, `me.company`, `me.companies`). */
export type CallerConditionOf<F> = (record: OwnWhere<F>, me: Me) => Condition;

// ── Values ──

/** The caller's context for condition lambdas (`(o, me) => o.owner.is(me.user)`). */
export const me: Me = P.freeze({ user: made(ctx("user")), company: made(ctx("company")), companies: made(ctx("companies")), tenant: made(ctx("tenant")) });

/** `value`, frozen and branded as the SDK's own. */
function made<T extends object>(value: T): T {
  values.add(P.freeze(value));
  return value;
}

const UNITS: Readonly<Record<DateUnitName, string>> = P.freeze({ days: "d", weeks: "w", months: "m", years: "y" });

function relative(expr: DateExpr): RelativeDate {
  const shift = (sign: "+" | "-", count: unknown, unit: unknown): RelativeDate => {
    if (expr !== "today") throw new DefinitionError(`today() is shifted twice (${expr})`, "shift once: today().minus(30, \"days\")", CODES.condition);
    // Only primitives are printed: an object's toString would be code of its own.
    if (typeof count !== "number" || !P.isSafeInteger(count) || count < 1) {
      throw new DefinitionError(`today() shifted by ${typeof count === "number" ? count : `a ${typeof count}`}`, "shift by a whole number from 1", CODES.condition);
    }
    if (typeof unit !== "string" || !P.hasOwn(UNITS, unit)) {
      throw new DefinitionError(`unknown date unit ${typeof unit === "string" ? JSON.stringify(unit) : `(a ${typeof unit})`}`, "use days, weeks, months or years", CODES.condition);
    }
    return relative(`today${sign}${count}${UNITS[unit as DateUnitName]}` as DateExpr);
  };
  return made({ $date: expr, plus: (count: number, unit: DateUnitName) => shift("+", count, unit), minus: (count: number, unit: DateUnitName) => shift("-", count, unit) });
}

/** Today in the user's time zone, when the condition runs. */
export function today(): RelativeDate {
  return relative("today");
}

/** One value of a condition as the filter AST holds it. */
function valueJson(value: unknown, path: string): ValueJson {
  if (typeof value === "bigint") return P.isSafeInteger(Number(value)) ? Number(value) : value.toString();
  if (typeof value === "object" && value !== null && P.isProxy(value)) {
    throw new DefinitionError(`a condition on ${path} uses a proxy as a value`, "compare with a value, a list, me.user, me.companies or today()", CODES.recordedCall);
  }
  if (P.isArray(value)) return listJson(value, path);
  if (typeof value === "object" && value !== null) {
    // The SDK's own dates and `me` values only, looked up before any property is read: a property read
    // on an object the SDK did not make runs that object's getter or proxy trap.
    if (!values.has(value)) {
      throw new DefinitionError(
        `a condition on ${path} compares with an object the SDK did not make (a field, a helper's result)`,
        "compare with a value, a list, me.user, me.companies or today()",
        CODES.recordedCall,
      );
    }
    if ("$date" in value) return { $date: (value as DateValue).$date };
    return { $ctx: (value as CtxValue).$ctx } as CtxValue;
  }
  if (value === undefined || typeof value === "function" || typeof value === "symbol") {
    throw new DefinitionError(`a condition on ${path} compares with ${typeof value}`, "compare with a value", CODES.condition);
  }
  return value as ValueJson;
}

function leaf(path: string, op: Op, value: unknown): Condition {
  const json = valueJson(value, path);
  try {
    return condition([path, op, checkCondition(path, op, json)]);
  } catch (error) {
    const reason = error instanceof DefinitionError ? error.reason : String(error);
    // A refusal with a code of its own (ZN-M174) keeps it; the others are the condition's.
    throw new DefinitionError(`condition on ${path}: ${reason}`, error instanceof DefinitionError ? error.fix : undefined, (error instanceof DefinitionError ? error.code : undefined) ?? CODES.condition);
  }
}

const METHODS: Readonly<Record<string, (path: string) => (value?: unknown) => Condition>> = P.freeze({
  is: (p) => (v) => leaf(p, "=", v),
  isNot: (p) => (v) => leaf(p, "!=", v),
  in: (p) => (v) => leaf(p, "in", v),
  notIn: (p) => (v) => leaf(p, "not_in", v),
  gt: (p) => (v) => leaf(p, ">", v),
  gte: (p) => (v) => leaf(p, ">=", v),
  lt: (p) => (v) => leaf(p, "<", v),
  lte: (p) => (v) => leaf(p, "<=", v),
  contains: (p) => (v) => leaf(p, "contains", v),
  icontains: (p) => (v) => leaf(p, "icontains", v),
  startsWith: (p) => (v) => leaf(p, "starts_with", v),
  isSet: (p) => () => leaf(p, "!=", null),
  isEmpty: (p) => () => leaf(p, "=", null),
  any: (p) => (test) => anyOf(p, test),
});

/** A field path the interpretation reached (`lines.product`); built and read by this file only. */
class Field {
  readonly path: string;

  constructor(path: string) {
    this.path = path;
    P.freeze(this);
  }
}
P.freeze(Field);
P.freeze(Field.prototype);

/** The record a condition lambda receives: what its first parameter stands for. */
const ROOT: object = P.freeze({ record: true });

/** `any` over a relation: the lambda is interpreted with paths through `path`. */
function anyOf(path: string, test: unknown): Condition {
  if (!isClosure(test)) throw new DefinitionError(`${path}.any() needs a lambda`, `${path}.any((row) => row.field.is(value))`, CODES.condition);
  const result = (test as Closure)(new Field(path));
  const ast = conditionAst(result, `${path}.any`);
  requireExistsShape(path, ast);
  return condition(ast);
}

/** What the steps of a condition lambda of `what` do: the SDK's builders on the SDK's values. */
function conditionRecorder(what: string, fields: readonly string[] | undefined): Recorder {
  const refuse = (text: string): never => {
    throw new DefinitionError(`the condition of ${what} ${text}`, OPERATOR_FIX, CODES.condition);
  };
  return {
    read(of, field) {
      if (of === ROOT) {
        if (fields !== undefined && !isSystemColumnName(field) && !fields.includes(field)) {
          throw new DefinitionError(`${what} names ${field}, which is not a field of the model`, `use one of ${fields.join(", ")}`, CODES.condition);
        }
        return new Field(field);
      }
      if (of instanceof Field) return new Field(`${of.path}.${field}`);
      // `me.user`: the caller's values, own properties only.
      if (of === me) return P.hasOwn(me, field) ? (me as unknown as Record<string, unknown>)[field] : undefined;
      return refuse(`reads .${field} on a value`);
    },
    call(of, method, args) {
      if (of instanceof Field) {
        const build = P.hasOwn(METHODS, method) ? METHODS[method] : undefined;
        if (build === undefined) return refuse(`calls .${method}() on the field ${of.path}, which has no such method`);
        return build(of.path)(args[0]);
      }
      if (isCondition(of)) {
        const combine = CONDITION_METHODS.get(method);
        if (combine === undefined) return refuse(`calls .${method}() on a condition, which has and(), or() and not() only`);
        return P.apply(combine as (...a: unknown[]) => unknown, of, args);
      }
      return refuse(`calls .${method}() on ${of === ROOT ? "the record itself" : "a value"}`);
    },
    free(name, shift) {
      if (name === "always") return always();
      if (name === "never") return never();
      const day = today();
      if (shift === undefined) return day;
      // oxlint-disable-next-line typescript/unbound-method -- today()'s plus and minus are arrows, they take no this
      return (shift.method === "plus" ? day.plus : day.minus)(shift.count as number, shift.unit as DateUnitName);
    },
    literal: (value) => value,
  };
}

/**
 * Inside `any`, a dotted path is "some related record matches" per condition, so `or` of conditions
 * keeps that meaning and `and` or `not` would not (two conditions could match two different records):
 * refused until the filter AST has a scoped form.
 */
function requireExistsShape(path: string, ast: FilterJson): void {
  if (P.isArray(ast)) return;
  const group = ast as { readonly or?: readonly FilterJson[] };
  if (group.or !== undefined) {
    for (const item of group.or) requireExistsShape(path, item);
    return;
  }
  throw new DefinitionError(
    `${path}.any() holds an and or a not, which the filter AST cannot scope to one related record`,
    `write one condition per any(), joined outside: ${path}.any((l) => a).and(${path}.any((l) => b)) means two records may differ`,
    CODES.condition,
  );
}

/**
 * Run a condition lambda of `what` once and return its filter AST (ZN-M048 when it is not a condition).
 * `fields` are the model's own; `undefined` (an extension, which does not see its target's fields here)
 * leaves every name to `zn check`.
 */
export function recordCondition(what: string, lambda: unknown, fields: readonly string[] | undefined): FilterJson {
  if (typeof lambda !== "function") throw new DefinitionError(`${what} is not a condition lambda`, "write (o, me) => o.owner.is(me.user)", CODES.condition);
  const parsed = parseRecorded(`the condition of ${what}`, lambda as (...args: never[]) => unknown, CODES.condition, OPERATOR_FIX, conditionGrammar(2));
  const outer = unused;
  const built = new Set<Condition>();
  unused = built;
  let result: unknown;
  try {
    result = interpreted(parsed, [ROOT, me], conditionRecorder(what, fields), (reason) => `the condition of ${what} failed: ${reason}`, CODES.condition, "build the condition from field methods only");
  } finally {
    unused = outer;
  }
  if (!isCondition(result)) {
    throw new DefinitionError(`the condition of ${what} returned ${typeof result}, not a condition`, OPERATOR_FIX, CODES.condition);
  }
  built.delete(result);
  const dropped = built.values().next();
  if (dropped.done !== true) {
    throw new DefinitionError(
      `the condition of ${what} builds ${JSON.stringify(dropped.value.ast)} and never uses it (an operator such as && or ! dropped it)`,
      OPERATOR_FIX,
      CODES.condition,
    );
  }
  return result.ast;
}

/** Every record: a rule that grants all rows (`where: () => always()`). */
export function always(): Condition {
  return condition({ and: [] });
}

/** No record. */
export function never(): Condition {
  return condition({ or: [] });
}

// ── Builder names (ZN-M092) ──

/** Every method a condition field offers (`is`, `gt`, `any`, ...), for tests and the grammar. */
export const FIELD_METHODS: readonly string[] = P.keys(METHODS);

/** The grammar of a condition (`grammar.ts`): field and condition methods, the SDK functions, `(o, me)`. */
function conditionGrammar(params: number): RecordingGrammar {
  return {
    methods: new Set([...FIELD_METHODS, "and", "or", "not"]),
    lambdas: new Set(["any"]),
    free: new Set(["today", "always", "never"]),
    shifted: new Set(["today"]),
    params,
  };
}

/**
 * A list value copied index by index from its own data properties up to its own length, into a fresh
 * array: no iterator, species constructor, getter or prototype of the list is used.
 */
function listJson(list: readonly unknown[], path: string): ValueJson {
  const length: unknown = P.getOwnPropertyDescriptor(list, "length")?.value;
  const out: unknown[] = [];
  for (let i = 0; typeof length === "number" && i < length; i += 1) {
    const item = P.getOwnPropertyDescriptor(list, i);
    if (item === undefined || !P.hasOwn(item, "value")) {
      throw new DefinitionError(`a condition on ${path} compares with a list holding a hole or a getter`, "list values: o.state.in([\"a\", \"b\"])", CODES.recordedCall);
    }
    out.push(valueJson(item.value, path));
  }
  return out as ValueJson;
}

/**
 * The condition the field method `method` builds on `path` with `value`, for the SDK's own tests of the
 * value checks (no value from module code reaches them since recording interprets the parse). Not part
 * of the package: `@znova/sdk` does not export it, so module code cannot reach it.
 */
export function fieldCondition(path: string, method: string, value?: unknown): Condition {
  const build = P.hasOwn(METHODS, method) ? METHODS[method] : undefined;
  if (build === undefined) throw new DefinitionError(`no field method ${method}`, `use one of ${FIELD_METHODS.join(", ")}`, CODES.condition);
  return build(path)(value);
}
