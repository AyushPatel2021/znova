// Recipe kinds of volume generators (decisions 7.26 part 5, "Recipe kinds per field"): what one field of a generated
// record holds. A recipe is plain JSON, the form `dist/generators.json` keeps; `recipe.*` writes it, typed by the
// field's kind, and `checkRecipe` checks any recipe, written by `recipe.*` or by hand, the moment `generator` or
// `extendGenerator` is called (a refusal is `ZN-E505`). What only the registry knows (the field exists, the kind
// fits it, a decimal range fits its scale, a personal field takes only the catalogue or `fn`) is `zn check`'s
// (`ZN-E505`-`ZN-E509`).
//
// Shares (`bool`, the null share, `trashed`) are written as fractions from 0 to 1 with at most four decimals and kept
// as whole basis points (of 10,000), so every implementation draws them exactly.
//
//   fields: {
//     state: recipe.enum({ draft: 3, confirmed: 5, cancelled: 1 }),
//     ordered_at: recipe.instant(-365, 0),
//     customer: recipe.pick({ dist: "zipf" }),
//     terms: recipe.text(5, 30, { null: 0.4 }),
//   }

import type { Spec } from "./chain.ts";
import { CODES, DefinitionError, FUNCTION_NAME } from "./errors.ts";
import { type FakeKind, FAKE_KINDS } from "./generate-catalogue.ts";
import { RECIPE, RECIPE_OPTIONS } from "./shapes.ts";
import { plainCopy } from "./snapshot.ts";
import { BASIS, type Dist, DISTS, MAX_SPAN } from "./generate-counter.ts";

/** Most words one `text` value holds. */
export const MAX_TEXT_WORDS = 1_000;
/** Most characters of a `pattern`. */
export const MAX_PATTERN_CHARS = 500;
/** Widest zero-padded item index in a pattern (`{n:20}`): an `int8` has at most 19 digits. */
export const MAX_PATTERN_WIDTH = 20;
/** Most values an `enum` recipe weighs, and the largest weight. */
export const MAX_ENUM_WEIGHTS = 1_000;
export const MAX_WEIGHT = 1_000_000;
/** Farthest a `date` or `instant` range reaches from the run's start, in days (100 years). */
export const MAX_RECIPE_DAYS = 36_525;
/** Most digits of a decimal bound, so it fits a 64-bit integer at its own scale. */
export const MAX_DECIMAL_DIGITS = 18;

const INT8_MIN = -(1n << 63n);
const INT8_MAX = (1n << 63n) - 1n;

/** A null share in basis points, on any recipe of an optional field. */
interface Nullable {
  readonly null_bp?: number;
}

export interface IntRecipe extends Nullable {
  readonly kind: "int";
  /** Whole numbers as decimal text, so every `int8` is exact. */
  readonly min: string;
  readonly max: string;
  readonly dist: Dist;
}

export interface DecimalRecipe<K extends "decimal" | "money" = "decimal" | "money"> extends Nullable {
  readonly kind: K;
  /** Canonical decimal text; values are drawn in units of the field's scale. */
  readonly min: string;
  readonly max: string;
  readonly dist: Dist;
}

export interface DateRecipe<K extends "date" | "instant" = "date" | "instant"> extends Nullable {
  readonly kind: K;
  /** Days from the run's start: a date uniformly by day, an instant uniformly by second. */
  readonly from: number;
  readonly to: number;
}

export interface EnumRecipe<V extends string = string> extends Nullable {
  readonly kind: "enum";
  /** Values and their whole weights, in order. */
  readonly weights: readonly (readonly [V, number])[];
}

export interface BoolRecipe extends Nullable {
  readonly kind: "bool";
  /** The share of `true`, in basis points. */
  readonly share_bp: number;
}

export interface TextRecipe extends Nullable {
  readonly kind: "text";
  /** Words from the built-in list: a count in [min, max]. */
  readonly min: number;
  readonly max: number;
}

export interface PickRecipe extends Nullable {
  readonly kind: "pick";
  /** How the target records are drawn: `zipf` lets a few customers hold most orders. */
  readonly dist: Dist;
}

export interface PatternRecipe extends Nullable {
  readonly kind: "pattern";
  /** Literal text with `{n}` (the item index), `{n:W}` (zero-padded to W digits), `{{` and `}}`. */
  readonly pattern: string;
}

export interface FakeRecipe<F extends FakeKind = FakeKind> extends Nullable {
  readonly kind: "fake";
  readonly fake: F;
}

export interface FnRecipe extends Nullable {
  readonly kind: "fn";
  /** An exported function of the module's `generators/` file, called by batch in the logic sandbox. */
  readonly function: string;
}

/** Any recipe, as `dist/generators.json` holds it. */
export type RecipeJson = IntRecipe | DecimalRecipe | DateRecipe | EnumRecipe | BoolRecipe | TextRecipe | PickRecipe | PatternRecipe | FakeRecipe | FnRecipe;

/** The recipe kinds. */
export type RecipeKind = RecipeJson["kind"];

/** A recipe without a null share, for a required field. */
type NotNull<R> = R extends unknown ? R & { readonly null_bp?: never } : never;

/** The recipes a field of spec `S` takes: by its kind, never for a computed, `children` or `file` field. */
export type RecipeFor<S extends Spec> = Spec extends S ? RecipeJson : S["computed"] extends true ? never : S["required"] extends true ? NotNull<ByKind<S>> : ByKind<S>;

type ByKind<S extends Spec> = S["kind"] extends "int"
  ? IntRecipe | FnRecipe
  : S["kind"] extends "decimal"
    ? DecimalRecipe<"decimal"> | FnRecipe
    : S["kind"] extends "money"
      ? DecimalRecipe<"money"> | FnRecipe
      : S["kind"] extends "date"
        ? DateRecipe<"date"> | FnRecipe
        : S["kind"] extends "datetime"
          ? DateRecipe<"instant"> | FnRecipe
          : S["kind"] extends "enum"
            ? EnumRecipe<S["values"]> | FnRecipe
            : S["kind"] extends "bool"
              ? BoolRecipe | FnRecipe
              : S["kind"] extends "string" | "text" | "rich_text"
                ? TextRecipe | PatternRecipe | FakeRecipe | FnRecipe
                : S["kind"] extends "email"
                  ? FakeRecipe<"email"> | FnRecipe
                  : S["kind"] extends "phone"
                    ? FakeRecipe<"phone"> | FnRecipe
                    : S["kind"] extends "url"
                      ? PatternRecipe | FnRecipe
                      : S["kind"] extends "ref"
                        ? PickRecipe | FnRecipe
                        : S["kind"] extends "ref_many" | "json"
                          ? FnRecipe
                          : never;

// ── Checks ──

/** A malformed recipe: ZN-E505, the code `zn check` gives the recipes it refuses against the registry. */
function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix, CODES.recipe);
}

/** A share from 0 to 1 with at most four decimals, as basis points. */
export function basisPoints(what: string, share: unknown): number {
  if (typeof share !== "number" || !Number.isFinite(share) || share < 0 || share > 1) bad(what, `share ${String(share)} is not a number from 0 to 1`);
  const bp = Math.round(share * BASIS);
  if (bp / BASIS !== share) bad(what, `share ${share} has more than four decimals`, "round it to basis points, e.g. 0.0525");
  return bp;
}

function requireBasis(what: string, bp: unknown): number {
  if (typeof bp !== "number" || !Number.isSafeInteger(bp) || bp < 0 || bp > BASIS) bad(what, `${String(bp)} is not a whole number of basis points from 0 to ${BASIS}`);
  return bp;
}

function requireCount(what: string, n: unknown, min: number, max: number): number {
  if (typeof n !== "number" || !Number.isSafeInteger(n) || n < min || n > max) bad(what, `${String(n)} is not a whole number from ${min} to ${max}`);
  return n;
}

function requireDist(what: string, dist: unknown): Dist {
  if (!DISTS.includes(dist as Dist)) bad(what, `distribution ${JSON.stringify(dist)}`, `use one of ${DISTS.join(", ")}`);
  return dist as Dist;
}

const INT_TEXT = /^(?:0|-?[1-9][0-9]*)$/;
const DECIMAL_TEXT = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;

function requireIntText(what: string, text: unknown): bigint {
  if (typeof text !== "string" || !INT_TEXT.test(text)) bad(what, `${JSON.stringify(text)} is not a whole number as decimal text`);
  const n = BigInt(text);
  if (n < INT8_MIN || n > INT8_MAX) bad(what, `${text} is outside a 64-bit integer`);
  return n;
}

/** A decimal bound: canonical text, at most 18 digits; its value scaled by `10^scale` for comparing. */
function requireDecimalText(what: string, text: unknown): { readonly digits: bigint; readonly scale: number } {
  if (typeof text !== "string" || !DECIMAL_TEXT.test(text) || text === "-0" || /^-0\.0*$/.test(text)) bad(what, `${JSON.stringify(text)} is not a canonical decimal`, 'write it as text, e.g. "19.90"');
  const plain = text.replace("-", "").replace(".", "").replace(/^0+(?=.)/, "");
  if (plain.length > MAX_DECIMAL_DIGITS) bad(what, `${text} has more than ${MAX_DECIMAL_DIGITS} digits`);
  const scale = text.includes(".") ? text.length - text.indexOf(".") - 1 : 0;
  return { digits: BigInt(text.replace(".", "")), scale };
}

function compareDecimals(a: { readonly digits: bigint; readonly scale: number }, b: { readonly digits: bigint; readonly scale: number }): number {
  const s = Math.max(a.scale, b.scale);
  const x = a.digits * 10n ** BigInt(s - a.scale);
  const y = b.digits * 10n ** BigInt(s - b.scale);
  return x < y ? -1 : x > y ? 1 : 0;
}

/** Check a pattern's parts; return it. */
function requirePattern(what: string, pattern: unknown): string {
  if (typeof pattern !== "string" || pattern === "") bad(what, "pattern must be a non-empty string");
  if (pattern.length > MAX_PATTERN_CHARS) bad(what, `pattern is ${pattern.length} characters long, over ${MAX_PATTERN_CHARS}`);
  for (let i = 0; i < pattern.length; ) {
    if (pattern.startsWith("{{", i) || pattern.startsWith("}}", i)) {
      i += 2;
    } else if (pattern[i] === "{") {
      const end = pattern.indexOf("}", i);
      const part = end < 0 ? pattern.slice(i) : pattern.slice(i + 1, end);
      const width = /^n(?::([0-9]{1,2}))?$/.exec(part);
      if (end < 0 || width === null) bad(what, `pattern part {${part}} is unknown`, "use {n} or {n:W} for the item index, {{ and }} for braces");
      if (width[1] !== undefined && (Number(width[1]) < 1 || Number(width[1]) > MAX_PATTERN_WIDTH)) bad(what, `pattern width ${width[1]} is outside 1 to ${MAX_PATTERN_WIDTH}`);
      i = end + 1;
    } else if (pattern[i] === "}") {
      bad(what, "pattern has an unpaired }", "write }} for a literal brace");
    } else {
      i += 1;
    }
  }
  return pattern;
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Check one recipe and return it in its canonical form, keys in their order; an option its kind does not take is ZN-M295. */
export function checkRecipe(what: string, given: unknown): RecipeJson {
  if (!isRecord(given)) bad(what, "a recipe must be an object", "write it with recipe.int(...), recipe.fake(...), ...");
  const value = plainCopy(given, what, RECIPE) as Readonly<Record<string, unknown>>;
  const kind = value["kind"];
  if (typeof kind !== "string" || !Object.hasOwn(RECIPE.of, kind)) bad(what, `recipe kind ${JSON.stringify(kind)}`, `use one of ${Object.keys(RECIPE.of).join(", ")}`);
  const k = kind as RecipeKind;
  const nullable = value["null_bp"] === undefined ? {} : { null_bp: requireBasis(`${what}: null_bp`, value["null_bp"]) };
  switch (k) {
    case "int": {
      const min = requireIntText(`${what}: min`, value["min"]);
      const max = requireIntText(`${what}: max`, value["max"]);
      if (min > max) bad(what, `min ${min} is above max ${max}`);
      if (max - min + 1n > MAX_SPAN) bad(what, `the range spans ${max - min + 1n} values, over 2^62`);
      return { kind: k, min: String(min), max: String(max), dist: requireDist(what, value["dist"]), ...nullable };
    }
    case "decimal":
    case "money": {
      const min = requireDecimalText(`${what}: min`, value["min"]);
      const max = requireDecimalText(`${what}: max`, value["max"]);
      if (compareDecimals(min, max) > 0) bad(what, `min ${String(value["min"])} is above max ${String(value["max"])}`);
      return { kind: k, min: value["min"] as string, max: value["max"] as string, dist: requireDist(what, value["dist"]), ...nullable };
    }
    case "date":
    case "instant": {
      const from = requireCount(`${what}: from`, value["from"], -MAX_RECIPE_DAYS, MAX_RECIPE_DAYS);
      const to = requireCount(`${what}: to`, value["to"], -MAX_RECIPE_DAYS, MAX_RECIPE_DAYS);
      if (from > to) bad(what, `from ${from} is after to ${to}`);
      return { kind: k, from, to, ...nullable };
    }
    case "enum": {
      const weights = value["weights"];
      if (!Array.isArray(weights) || weights.length === 0) bad(what, "weights must list at least one value");
      if (weights.length > MAX_ENUM_WEIGHTS) bad(what, `weights lists ${weights.length} values, over ${MAX_ENUM_WEIGHTS}`);
      const seen = new Set<string>();
      const out: (readonly [string, number])[] = [];
      for (const [i, entry] of weights.entries()) {
        if (!Array.isArray(entry) || entry.length !== 2 || typeof entry[0] !== "string") bad(`${what}: weights/${i}`, "must be a [value, weight] pair");
        const [key, weight] = entry as [string, unknown];
        if (seen.has(key)) bad(`${what}: weights/${i}`, `value ${JSON.stringify(key)} is weighed twice`);
        seen.add(key);
        out.push([key, requireCount(`${what}: weights/${i}`, weight, 1, MAX_WEIGHT)]);
      }
      return { kind: k, weights: out, ...nullable };
    }
    case "bool":
      return { kind: k, share_bp: requireBasis(`${what}: share_bp`, value["share_bp"]), ...nullable };
    case "text": {
      const min = requireCount(`${what}: min`, value["min"], 1, MAX_TEXT_WORDS);
      const max = requireCount(`${what}: max`, value["max"], 1, MAX_TEXT_WORDS);
      if (min > max) bad(what, `min ${min} is above max ${max}`);
      return { kind: k, min, max, ...nullable };
    }
    case "pick":
      return { kind: k, dist: requireDist(what, value["dist"]), ...nullable };
    case "pattern":
      return { kind: k, pattern: requirePattern(what, value["pattern"]), ...nullable };
    case "fake": {
      const fake = value["fake"];
      if (!FAKE_KINDS.includes(fake as FakeKind)) bad(what, `fake kind ${JSON.stringify(fake)}`, `use one of ${FAKE_KINDS.join(", ")}`);
      return { kind: k, fake: fake as FakeKind, ...nullable };
    }
    case "fn": {
      const name = value["function"];
      if (typeof name !== "string" || !FUNCTION_NAME.test(name)) bad(what, `function ${JSON.stringify(name)} is not a function name`, "name a function the generators/ file exports");
      return { kind: k, function: name, ...nullable };
    }
  }
}

// ── The builders ──

/** Options every builder takes: the distribution where one applies, and a null share for an optional field. */
export interface RecipeOptions {
  readonly dist?: Dist;
  /** The share of nulls, 0 to 1 with at most four decimals: only on an optional field. */
  readonly null?: number;
}

/**
 * A recipe `R` with a null share when the options give one, without one when they surely give none (so a required
 * field takes it), and either when the options' type cannot tell.
 */
export type WithNull<R, O> = O extends { readonly null: number } ? R & { readonly null_bp: number } : "null" extends keyof O ? R : R & { readonly null_bp?: never };

/** Options not given. */
type None = Record<never, never>;

type NullOnly = Omit<RecipeOptions, "dist">;

/** The options of a builder, copied and judged: with a distribution where one applies (`drawn`), else the null share alone. */
function optionsOf(what: string, options: RecipeOptions | undefined, kind: keyof typeof RECIPE_OPTIONS = "plain"): RecipeOptions {
  return options === undefined ? {} : (plainCopy(options, what, RECIPE_OPTIONS[kind]) as RecipeOptions);
}

function finish<R extends RecipeJson>(what: string, json: R, options: RecipeOptions): R {
  const withNull = options.null === undefined ? json : { ...json, null_bp: basisPoints(`${what}: null`, options.null) };
  return Object.freeze(checkRecipe(what, withNull)) as R;
}

function wholeText(what: string, n: unknown): string {
  if (typeof n === "bigint") return String(n);
  if (typeof n === "number" && Number.isSafeInteger(n)) return String(n);
  return bad(what, `${String(n)} is not a whole number`, "use a safe integer or a bigint");
}

function dateRecipe<K extends "date" | "instant", const O extends NullOnly = None>(kind: K, from: number, to: number, options?: O): WithNull<DateRecipe<K>, O> {
  return finish(`recipe.${kind}`, { kind, from, to } as DateRecipe<K>, optionsOf(`recipe.${kind}`, options)) as WithNull<DateRecipe<K>, O>;
}

/** The recipe builders: each writes one recipe's JSON and checks it. */
export const recipe = Object.freeze({
  /** A whole number in [min, max]. */
  int<const O extends RecipeOptions = None>(min: number | bigint, max: number | bigint, options?: O): WithNull<IntRecipe, O> {
    const o = optionsOf("recipe.int", options, "drawn");
    return finish("recipe.int", { kind: "int", min: wholeText("recipe.int: min", min), max: wholeText("recipe.int: max", max), dist: o.dist ?? "uniform" }, o) as WithNull<IntRecipe, O>;
  },
  /** A decimal in [min, max] at the field's scale; bounds as text ("0.50"). */
  decimal<const O extends RecipeOptions = None>(min: string, max: string, options?: O): WithNull<DecimalRecipe<"decimal">, O> {
    const o = optionsOf("recipe.decimal", options, "drawn");
    return finish("recipe.decimal", { kind: "decimal", min, max, dist: o.dist ?? "uniform" } as DecimalRecipe<"decimal">, o) as WithNull<DecimalRecipe<"decimal">, O>;
  },
  /** An amount in [min, max] at the currency's scale; bounds as text ("19.90"). */
  money<const O extends RecipeOptions = None>(min: string, max: string, options?: O): WithNull<DecimalRecipe<"money">, O> {
    const o = optionsOf("recipe.money", options, "drawn");
    return finish("recipe.money", { kind: "money", min, max, dist: o.dist ?? "uniform" } as DecimalRecipe<"money">, o) as WithNull<DecimalRecipe<"money">, O>;
  },
  /** A date from `from` to `to` days after the run's start (negative: before). */
  date<const O extends NullOnly = None>(from: number, to: number, options?: O): WithNull<DateRecipe<"date">, O> {
    return dateRecipe("date", from, to, options);
  },
  /** An instant (a `datetime` field) from `from` to `to` days after the run's start, to the second. */
  instant<const O extends NullOnly = None>(from: number, to: number, options?: O): WithNull<DateRecipe<"instant">, O> {
    return dateRecipe("instant", from, to, options);
  },
  /**
   * An enum value by whole weights: `{ draft: 3, confirmed: 5 }`. Integer-like keys are listed first in ascending
   * order (`Object.entries`), so the stored order can differ from the written order.
   */
  enum<const V extends string, const O extends NullOnly = None>(weights: { readonly [K in V]: number }, options?: O): WithNull<EnumRecipe<V>, O> {
    if (!isRecord(weights)) bad("recipe.enum", "weights must be an object of values and weights");
    const json: EnumRecipe<V> = { kind: "enum", weights: Object.entries(weights) as [V, number][] };
    return finish("recipe.enum", json as EnumRecipe, optionsOf("recipe.enum", options)) as WithNull<EnumRecipe<V>, O>;
  },
  /** `true` with the share given (0 to 1). */
  bool<const O extends NullOnly = None>(share: number, options?: O): WithNull<BoolRecipe, O> {
    return finish("recipe.bool", { kind: "bool", share_bp: basisPoints("recipe.bool", share) }, optionsOf("recipe.bool", options)) as WithNull<BoolRecipe, O>;
  },
  /** Words from the built-in list, between `min` and `max` of them. */
  text<const O extends NullOnly = None>(min: number, max: number, options?: O): WithNull<TextRecipe, O> {
    return finish("recipe.text", { kind: "text", min, max }, optionsOf("recipe.text", options)) as WithNull<TextRecipe, O>;
  },
  /** A record of the reference's target model, drawn by the distribution. */
  pick<const O extends RecipeOptions = None>(options?: O): WithNull<PickRecipe, O> {
    const o = optionsOf("recipe.pick", options, "drawn");
    return finish("recipe.pick", { kind: "pick", dist: o.dist ?? "uniform" }, o) as WithNull<PickRecipe, O>;
  },
  /** Literal text with the item index: "SO-{n:6}". */
  pattern<const O extends NullOnly = None>(pattern: string, options?: O): WithNull<PatternRecipe, O> {
    return finish("recipe.pattern", { kind: "pattern", pattern }, optionsOf("recipe.pattern", options)) as WithNull<PatternRecipe, O>;
  },
  /** A plainly invented value from the fake catalogue: the only built-in kind a personal field takes. */
  fake<const F extends FakeKind, const O extends NullOnly = None>(what: F, options?: O): WithNull<FakeRecipe<F>, O> {
    return finish("recipe.fake", { kind: "fake", fake: what }, optionsOf("recipe.fake", options)) as WithNull<FakeRecipe<F>, O>;
  },
  /** An exported function of the module's `generators/` file, called by batch with the rows' seeds. */
  fn<const O extends NullOnly = None>(name: string, options?: O): WithNull<FnRecipe, O> {
    return finish("recipe.fn", { kind: "fn", function: name }, optionsOf("recipe.fn", options)) as WithNull<FnRecipe, O>;
  },
});
