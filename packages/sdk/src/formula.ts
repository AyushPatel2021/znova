// Formula computes (decisions 4 "Module authoring"): an expression interpreted at build time from the
// parse of its lambda (`interpret.ts`; the lambda is never called), written
// into the manifest (`compute.formula`) so the engine can check it and render it to SQL, and evaluated
// by the logic bundle until it does (`records.ts`, `formulaColumn`), with no module code involved.
//
//   amount: { formula: (l) => l.quantity.times(l.price, 2) },
//   total:  { formula: (o) => o.lines.sum((l) => l.amount).round(2) },
//
// Decimal arithmetic only, exact like `@znova/sdk/decimal`: `plus`, `minus`, `times` (exact, or cut
// to a scale), `div` (to a scale), `round`; `sum` over a relation skips records without a value and is
// 0 for none. Any operand without a value makes the result empty, a zero divisor too. A cut to a scale
// takes a rounding mode (`Rounding`, default `half_up`), recorded only when it is not the default:
//
//   net: { formula: (l) => l.amount.times(l.rate, 2, "half_even") },
//
// One exact specification for every evaluator: spec/vectors/formula.json (tools/formula_vectors.py).

import type { Spec } from "./chain.ts";
import type { Rounding } from "./decimal.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { type Closure, isClosure, type Recorder } from "./interpret.ts";
import { frozen, interpreted, parseRecorded, refusePrimitive } from "./paths.ts";
import { P } from "./primordials.ts";
import type { FieldsOf, LooseModel, SpecOf } from "./rows.ts";
import { parseRecordedLambda, type RecordingGrammar } from "./grammar.ts";
import { findRecordingOperator } from "./scan.ts";

const OPERATOR_FIX = "use methods, not operators: o.quantity.times(o.price, 2), o.total.minus(o.discount)";

/**
 * What a cut rounds to: a number of digits, or `"currency"`, the decimals of the currency of the money
 * field the formula computes (decisions 7.20 part 5).
 */
export type FormulaScale = number | "currency";

/** A formula expression whose cuts round to `S`. */
type FormulaOf<S> =
  | { readonly field: string }
  | { readonly value: string }
  | { readonly op: "add" | "sub"; readonly args: readonly [FormulaOf<S>, FormulaOf<S>] }
  | { readonly op: "mul"; readonly args: readonly [FormulaOf<S>, FormulaOf<S>] }
  | { readonly op: "mul"; readonly args: readonly [FormulaOf<S>, FormulaOf<S>]; readonly scale: S; readonly mode?: Rounding }
  | { readonly op: "div"; readonly args: readonly [FormulaOf<S>, FormulaOf<S>]; readonly scale: S; readonly mode?: Rounding }
  | { readonly op: "round"; readonly args: readonly [FormulaOf<S>]; readonly scale: S; readonly mode?: Rounding }
  | { readonly op: "sum"; readonly path: string; readonly of: FormulaOf<S> };

/** The recorded expression, as the manifest holds it: a cut's scale is digits or `"currency"`. */
export type ManifestFormulaJson = FormulaOf<FormulaScale>;

/**
 * The expression a logic bundle evaluates (`records.ts`): every cut to a number of digits. The build
 * refuses a cut to the currency until the bundle's evaluator takes the decimals as an input (`glue.ts`,
 * decisions 7.20 part 5).
 */
export type FormulaJson = FormulaOf<number>;

/** `ast` when every cut in it is to a number of digits; `undefined` when one cuts to the currency. */
export function digitsOnly(ast: ManifestFormulaJson): FormulaJson | undefined {
  return hasCurrencyCut(ast) ? undefined : (ast as FormulaJson);
}

/** Whether a cut in `ast` rounds to the currency's decimals. */
export function hasCurrencyCut(ast: ManifestFormulaJson): boolean {
  if ("field" in ast || "value" in ast) return false;
  if (ast.op === "sum") return hasCurrencyCut(ast.of);
  if ("scale" in ast && ast.scale === CURRENCY_SCALE) return true;
  return ast.args.some(hasCurrencyCut);
}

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
function num(ast: ManifestFormulaJson): Num {
  return new Num(KEY, ast);
}

/** `self` (a method's `this`), when it is a formula value the SDK made. */
function own(self: unknown, method: string): Num {
  if (!isNum(self)) throw new DefinitionError(`${method}() was called on something that is not a formula value`, "call it on a field: o.quantity.times(o.price, 2)", CODES.recordedCall);
  return self;
}

/** A number in a formula. */
export class Num {
  readonly ast: ManifestFormulaJson;

  /** Built by the recording only (`KEY`). */
  constructor(key: symbol, ast: ManifestFormulaJson) {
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

  /** Exact, or the exact product cut to `scale` digits (or the currency's, `"currency"`) by `mode` (default `half_up`, half away from zero). */
  times(other: Num | Literal, scale?: FormulaScale, mode?: Rounding): Num {
    const args: [ManifestFormulaJson, ManifestFormulaJson] = [own(this, "times").ast, operand(other)];
    if (scale === undefined) {
      if (mode !== undefined) throw new DefinitionError(`times() has the rounding mode ${printed(mode)} but no scale: an exact product is never cut`, 'give the scale first: o.quantity.times(o.price, 2, "half_even")', CODES.authoring);
      return num({ op: "mul", args });
    }
    return num({ op: "mul", args, scale: checkScale(scale), ...checkMode(mode) });
  }

  /** The exact quotient cut to `scale` digits by `mode` (default `half_up`); a zero divisor empties the result. */
  div(other: Num | Literal, scale: FormulaScale, mode?: Rounding): Num {
    return num({ op: "div", args: [own(this, "div").ast, operand(other)], scale: checkScale(scale), ...checkMode(mode) });
  }

  /** `scale` digits (or the currency's, `"currency"`): padded with zeros, or cut by `mode` (default `half_up`). */
  round(scale: FormulaScale, mode?: Rounding): Num {
    return num({ op: "round", args: [own(this, "round").ast], scale: checkScale(scale), ...checkMode(mode) });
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

function operand(value: unknown): ManifestFormulaJson {
  if (isNum(value)) return value.ast;
  if (typeof value === "number" && P.isSafeInteger(value)) return { value: String(value) };
  if (typeof value === "string" && DECIMAL.test(value)) return { value };
  if (typeof value === "object" && value !== null) {
    throw new DefinitionError("a formula operand is an object the SDK did not make (a helper's result)", 'use a field, a decimal string such as "0.21" or a whole number', CODES.recordedCall);
  }
  throw new DefinitionError(`a formula operand is ${printed(value)}`, 'use a field, a decimal string such as "0.21" or a whole number', CODES.authoring);
}

/**
 * The most decimals a formula may cut to (rule 18): the engine's expression scales are one byte
 * (`zn_sql::query::Expr`), and a scale is written into the SQL text as a power of ten.
 */
export const MAX_FORMULA_SCALE = 255;

/** The one string a scale may be: the currency's decimals (decisions 7.20 part 5). */
export const CURRENCY_SCALE = "currency";

function checkScale(scale: unknown): FormulaScale {
  if (scale === CURRENCY_SCALE) return CURRENCY_SCALE;
  if (typeof scale !== "number" || !P.isSafeInteger(scale) || scale < 0 || scale > MAX_FORMULA_SCALE) {
    throw new DefinitionError(`a formula scale is ${printed(scale)}`, `use a whole number of digits from 0 to ${MAX_FORMULA_SCALE}, or "${CURRENCY_SCALE}"`, CODES.authoring);
  }
  return scale;
}

/** The rounding modes of `@znova/sdk/decimal`, in its order. */
export const ROUNDINGS: readonly Rounding[] = P.freeze(["half_up", "half_even", "down", "up", "floor", "ceiling"]);

/** `{ mode }` for a mode other than the default `half_up`; nothing for the default, so manifests keep their bytes. */
function checkMode(mode: unknown): { readonly mode?: Rounding } {
  if (mode === undefined || mode === "half_up") return {};
  if (typeof mode !== "string" || !ROUNDINGS.includes(mode as Rounding)) {
    throw new DefinitionError(`a formula rounding mode is ${printed(mode)}`, `use one of ${ROUNDINGS.join(", ")}`, CODES.authoring);
  }
  return { mode: mode as Rounding };
}

/** A primitive as JSON; anything else by its type only (an object's own toString or toJSON is its code). */
function printed(value: unknown): string {
  if (value === null || typeof value === "string" || typeof value === "number" || typeof value === "boolean") return JSON.stringify(value);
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
export function formulaPaths(ast: ManifestFormulaJson, prefix = ""): string[] {
  // Each path once, in the order first read: `zn check` compares `depends` with exactly this list.
  return [...new Set(allPaths(ast, prefix))];
}

function allPaths(ast: ManifestFormulaJson, prefix: string): string[] {
  if ("field" in ast) return [prefix + ast.field];
  if ("value" in ast) return [];
  if (ast.op === "sum") return allPaths(ast.of, `${prefix}${ast.path}.`);
  return ast.args.flatMap((arg) => allPaths(arg, prefix));
}

const SUM_STEP = /^[a-z][a-z0-9_]*$/;

/** How many arguments each formula method takes: one more is refused, never ignored (a mode would be lost). */
const ARITY: ReadonlyMap<string, readonly [number, number]> = new Map([
  ["plus", [1, 1]],
  ["minus", [1, 1]],
  ["times", [1, 3]],
  ["div", [2, 3]],
  ["round", [1, 2]],
  ["sum", [1, 1]],
]);
const ARITY_FIX = 'plus(x), minus(x), times(x), times(x, scale), times(x, scale, mode), div(x, scale[, mode]), round(scale[, mode]), sum((row) => ...)';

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
      const [least, most] = ARITY.get(method) ?? [0, Infinity];
      if (args.length < least || args.length > most) {
        const takes = least === most ? `${least}` : `${least} to ${most}`;
        throw new DefinitionError(`the formula of ${what} calls .${method}() with ${args.length} argument${args.length === 1 ? "" : "s"}; it takes ${takes}`, ARITY_FIX, CODES.authoring);
      }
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
export function recordFormula(what: string, lambda: unknown, fields: readonly string[] | undefined): ManifestFormulaJson {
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
export function formulaValue(ast: ManifestFormulaJson): Num {
  return num(ast);
}

/**
 * {@link recordFormula} of a formula lambda given as source text, never as a function: the build checks
 * that the formula a ZN-M111 hint prints records (`arithmetic.ts`). The same operator scan, grammar and
 * recorder as a module's own formula; a refusal is a `DefinitionError` like there.
 */
export function recordFormulaSource(what: string, source: string, fields: readonly string[] | undefined): ManifestFormulaJson {
  const found = findRecordingOperator(source);
  if (found !== undefined) throw new DefinitionError(`the formula of ${what} uses the operator ${found.operator}`, OPERATOR_FIX, CODES.authoring);
  const parsed = parseRecordedLambda(source, FORMULA_GRAMMAR);
  if (!("lambda" in parsed)) throw new DefinitionError(`the formula of ${what} holds ${parsed.refused.what}`, OPERATOR_FIX, CODES.recordedCall);
  const result = interpreted(parsed.lambda, [ROOT], formulaRecorder(what, fields), (reason) => `the formula of ${what} failed: ${reason}`, CODES.authoring, OPERATOR_FIX);
  if (!isNum(result)) throw new DefinitionError(`the formula of ${what} returned ${typeof result}, not a formula value`, OPERATOR_FIX, CODES.authoring);
  return result.ast;
}
