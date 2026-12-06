// Formula computes (decisions 4 "Module authoring"): an expression interpreted at build time from the
// parse of its lambda (`interpret.ts`; the lambda is never called), written
// into the manifest (`compute.formula`) so the engine can check it and render it to SQL, and evaluated
// by the logic bundle until it does (`records.ts`, `formulaColumn`), with no module code involved.
//
//   amount: { formula: (l) => l.quantity.times(l.price, 2) },
//   total:  { formula: (o) => o.lines.sum((l) => l.amount).round(2) },
//
// Decimal arithmetic only, exact like `@znova/sdk/decimal`: `plus`, `minus`, `times` (exact, or rounded
// to a scale), `div` (to a scale), `round`; `sum` over a relation skips records without a value and is
// 0 for none. Any operand without a value makes the result empty.

import type { Spec } from "./chain.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { type Closure, isClosure, type Recorder } from "./interpret.ts";
import { frozen, interpreted, parseRecorded, refusePrimitive } from "./paths.ts";
import { P } from "./primordials.ts";
import type { FieldsOf, LooseModel, SpecOf } from "./rows.ts";
import type { RecordingGrammar } from "./grammar.ts";

const OPERATOR_FIX = "use methods, not operators: o.quantity.times(o.price, 2), o.total.minus(o.discount)";

/** The recorded expression, as the manifest holds it. */
export type FormulaJson =
  | { readonly field: string }
  | { readonly value: string }
  | { readonly op: "add" | "sub"; readonly args: readonly [FormulaJson, FormulaJson] }
  | { readonly op: "mul"; readonly args: readonly [FormulaJson, FormulaJson]; readonly scale?: number }
  | { readonly op: "div"; readonly args: readonly [FormulaJson, FormulaJson]; readonly scale: number }
  | { readonly op: "round"; readonly args: readonly [FormulaJson]; readonly scale: number }
  | { readonly op: "sum"; readonly path: string; readonly of: FormulaJson };

/** A decimal literal (`"0.5"`) or a whole number. */
export type Literal = string | number;

/**
 * The formula values the SDK made (ZN-M092, the second layer of `grammar.ts`): an operand is taken only
 * when it is one, checked with a lookup that runs none of the value's own code.
 */
const nums = new WeakSet<object>();

function isNum(value: unknown): value is Num {
  return typeof value === "object" && value !== null && nums.has(value);
}

/** The key only this file holds: `new Num` without it throws (the package exports `Num` as a type only). */
const KEY: unique symbol = Symbol("num");

/** A formula value of `ast`, deep-frozen so a kept reference cannot change what was recorded. */
function num(ast: FormulaJson): Num {
  return new Num(KEY, ast);
}

/** `self` (a method's `this`), when it is a formula value the SDK made. */
function own(self: unknown, method: string): Num {
  if (!isNum(self)) throw new DefinitionError(`${method}() was called on something that is not a formula value`, "call it on a field: o.quantity.times(o.price, 2)", CODES.recordedCall);
  return self;
}

/** A number in a formula. */
export class Num {
  readonly ast: FormulaJson;

  /** Built by the recording only (`KEY`). */
  constructor(key: symbol, ast: FormulaJson) {
    if (key !== KEY) throw new DefinitionError("a formula value was built with new", "build formulas from fields: o.quantity.times(o.price, 2)", CODES.recordedCall);
    this.ast = frozen(ast);
    nums.add(this);
    P.freeze(this);
  }

  plus(other: Num | Literal): Num {
    return num({ op: "add", args: [own(this, "plus").ast, operand(other)] });
  }

  minus(other: Num | Literal): Num {
    return num({ op: "sub", args: [own(this, "minus").ast, operand(other)] });
  }

  /** Exact, or rounded half away from zero to `scale` digits. */
  times(other: Num | Literal, scale?: number): Num {
    const args: [FormulaJson, FormulaJson] = [own(this, "times").ast, operand(other)];
    return num(scale === undefined ? { op: "mul", args } : { op: "mul", args, scale: checkScale(scale) });
  }

  /** Rounded half away from zero to `scale` digits; division by zero empties the result. */
  div(other: Num | Literal, scale: number): Num {
    return num({ op: "div", args: [own(this, "div").ast, operand(other)], scale: checkScale(scale) });
  }

  /** Half away from zero to `scale` digits. */
  round(scale: number): Num {
    return num({ op: "round", args: [own(this, "round").ast], scale: checkScale(scale) });
  }

  /** A formula value is a recording: `a > b`, `a + b` and `${a}` throw instead of using "[object Object]". */
  [Symbol.toPrimitive](): never {
    return refusePrimitive("a formula value", CODES.authoring, OPERATOR_FIX)();
  }
}
// Module code runs in the same realm as the recorder: a patched `times` would receive the recording.
// `--frozen-intrinsics` freezes only the built-ins, so the SDK freezes its own.
P.freeze(Num);
P.freeze(Num.prototype);

/** The members a formula value answers, taken once from the frozen prototype; never looked up on a chain. */
const NUM_METHODS: ReadonlyMap<string, unknown> = new Map(["plus", "minus", "times", "div", "round"].map((name) => [name, P.getOwnPropertyDescriptor(Num.prototype, name)?.value]));

/** The methods of a formula value and a relation: all a formula may call (ZN-M092). */
export const FORMULA_METHODS: readonly string[] = ["plus", "minus", "times", "div", "round", "sum"];
/** The grammar of a formula and of a `.sum()` lambda (`grammar.ts`): one parameter, no SDK function. */
const FORMULA_GRAMMAR: RecordingGrammar = {
  methods: new Set(FORMULA_METHODS),
  lambdas: new Set(["sum"]),
  free: new Set(),
  shifted: new Set(),
  params: 1,
  // A step with one of these names answers the value's member, not a field (ZN-M093).
  members: {
    names: new Set(["ast", ...FORMULA_METHODS]),
    code: CODES.formulaMember,
    fix: "rename the field: a formula cannot read a field named ast, plus, minus, times, div, round or sum",
  },
};

const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;

function operand(value: unknown): FormulaJson {
  if (isNum(value)) return value.ast;
  if (typeof value === "number" && P.isSafeInteger(value)) return { value: String(value) };
  if (typeof value === "string" && DECIMAL.test(value)) return { value };
  if (typeof value === "object" && value !== null) {
    throw new DefinitionError("a formula operand is an object the SDK did not make (a helper's result)", 'use a field, a decimal string such as "0.21" or a whole number', CODES.recordedCall);
  }
  throw new DefinitionError(`a formula operand is ${printed(value)}`, 'use a field, a decimal string such as "0.21" or a whole number', CODES.authoring);
}

function checkScale(scale: unknown): number {
  if (typeof scale !== "number" || !P.isSafeInteger(scale) || scale < 0 || scale > 16383) {
    throw new DefinitionError(`a formula scale is ${printed(scale)}`, "use a whole number of digits from 0", CODES.authoring);
  }
  return scale;
}

/** A primitive as JSON; anything else by its type only (an object's own toString or toJSON is its code). */
function printed(value: unknown): string {
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") return JSON.stringify(value);
  return `${typeof value === "object" || typeof value === "undefined" ? "an" : "a"} ${typeof value}`;
}

interface Relation<T extends string> {
  /** The sum of `of` over the related records. */
  sum(of: (row: Calc<FieldsOf<T>>) => Num): Num;
}

type CalcNode<S extends Spec> = Spec extends S
  ? LooseCalc
  : S["kind"] extends "decimal" | "money" | "int"
    ? Num
    : S["kind"] extends "ref"
      ? Calc<FieldsOf<S["target"]>>
      : S["kind"] extends "ref_many" | "children"
        ? Relation<S["target"]>
        : never;

type LooseCalc = Num & Relation<string> & { readonly [name: string]: LooseCalc };

/** What a formula lambda receives: numeric fields as `Num`, relations to sum over. */
export type Calc<F> = F extends LooseModel ? { readonly [name: string]: LooseCalc } : { readonly [K in keyof F & string]: CalcNode<SpecOf<F[K]>> };

/** A formula compute entry. */
export interface FormulaEntry<F> {
  readonly formula: (record: Calc<F>) => Num;
}

/** Fields a formula reads, as dotted paths from the record (sums contribute `<relation>.<path>`). */
export function formulaPaths(ast: FormulaJson, prefix = ""): string[] {
  // Each path once, in the order first read: `zn check` compares `depends` with exactly this list.
  return [...new Set(allPaths(ast, prefix))];
}

function allPaths(ast: FormulaJson, prefix: string): string[] {
  if ("field" in ast) return [prefix + ast.field];
  if ("value" in ast) return [];
  if (ast.op === "sum") return allPaths(ast.of, `${prefix}${ast.path}.`);
  return ast.args.flatMap((arg) => allPaths(arg, prefix));
}

const SUM_STEP = /^[a-z][a-z0-9_]*$/;

/** The record a formula lambda receives: what its parameter stands for. */
const ROOT: object = P.freeze({ record: true });
/** The field path of each formula value that is a field read (`o.lines`, `l.amount`); `""` is a `.sum()` row. */
const fieldPaths = new WeakMap<Num, string>();

function field(path: string): Num {
  const value = num({ field: path });
  fieldPaths.set(value, path);
  return value;
}

/** What the steps of a formula lambda of `what` do: the SDK's builders on the SDK's values. */
function formulaRecorder(what: string, fields: readonly string[] | undefined): Recorder {
  const refuse = (text: string): never => {
    throw new DefinitionError(`the formula of ${what} ${text}`, OPERATOR_FIX, CODES.authoring);
  };
  return {
    read(of, name) {
      if (of === ROOT) {
        if (fields !== undefined && !fields.includes(name)) throw new DefinitionError(`the formula of ${what} names ${name}, which is not a field of the model`, `use one of ${fields.join(", ")}`, CODES.authoring);
        return field(name);
      }
      const path = isNum(of) ? fieldPaths.get(of) : undefined;
      if (path === undefined) return refuse(`reads .${name} on a value`);
      if (!SUM_STEP.test(name)) throw new DefinitionError(`a formula names ${JSON.stringify(name)}`, "use snake_case field names", CODES.authoring);
      return field(path === "" ? name : `${path}.${name}`);
    },
    call(of, method, args) {
      if (!isNum(of)) return refuse(`calls .${method}() on ${of === ROOT ? "the record itself" : "a value"}`);
      if (method === "sum") {
        const path = fieldPaths.get(of);
        if (path === undefined) return refuse("calls .sum() on a computed value: sum a relation, o.lines.sum((l) => l.amount)");
        const lambda = args[0];
        if (!isClosure(lambda)) throw new DefinitionError(`${path}.sum() needs a lambda`, `${path}.sum((row) => row.amount)`, CODES.authoring);
        const inner = (lambda as Closure)(field(""));
        if (!isNum(inner)) throw new DefinitionError(`${path}.sum() did not return a formula value`, "return a field or arithmetic on fields", CODES.authoring);
        return num({ op: "sum", path, of: inner.ast });
      }
      const build = NUM_METHODS.get(method);
      if (build === undefined) return refuse(`calls .${method}(), which a formula value does not have`);
      return P.apply(build as (...a: unknown[]) => unknown, of, args);
    },
    free: (name) => refuse(`calls ${name}(), which a formula cannot use`),
    literal: (value) => value,
  };
}

/** The expression of a formula lambda of `what`, interpreted from its parse (ZN-M047 when it is not one). */
export function recordFormula(what: string, lambda: unknown, fields: readonly string[] | undefined): FormulaJson {
  if (typeof lambda !== "function") throw new DefinitionError(`${what} has no formula lambda`, "formula: (o) => o.quantity.times(o.price, 2)", CODES.authoring);
  const parsed = parseRecorded(`the formula of ${what}`, lambda as (...args: never[]) => unknown, CODES.authoring, OPERATOR_FIX, FORMULA_GRAMMAR);
  const result = interpreted(parsed, [ROOT], formulaRecorder(what, fields), (reason) => `the formula of ${what} failed: ${reason}`, CODES.authoring, OPERATOR_FIX);
  if (!isNum(result)) {
    throw new DefinitionError(`the formula of ${what} returned ${typeof result}, not a formula value`, OPERATOR_FIX, CODES.authoring);
  }
  // A bare field path left as `{ field }` through a relation (o.lines) is not a number.
  return result.ast;
}

/**
 * A formula value of `ast` for the SDK's own tests. Not part of the package (`@znova/sdk` exports `Num`
 * as a type only), so module code cannot reach it.
 */
export function formulaValue(ast: FormulaJson): Num {
  return num(ast);
}
