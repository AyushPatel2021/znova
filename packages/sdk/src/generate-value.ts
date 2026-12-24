// The value function of volume generators (decisions 7.26 part 5): a recipe's value for one item, a pure function
// of (seed, model stable key, field stable key, item index) through the counter-based generator
// (`generate-counter.ts`). `zn generate` runs its own Rust copy at speed; this one is the SDK's, held to the same
// shared vectors (`spec/vectors/generate.json`), for module tests and tools that preview what a recipe makes.
//
// Values are canonical text, as the vectors write them: int and pick decimal text (a pick is a position among the
// targets), decimal and money a point and exactly `scale` digits, date `YYYY-MM-DD`, instant
// `YYYY-MM-DDTHH:MM:SSZ`, bool a boolean, null for null.

import { fakeValue, WORDS } from "./generate-catalogue.ts";
import { type Dist, draw, draws, holds, inRange, rowSeed, streamKey, TRASHED_STREAM } from "./generate-counter.ts";
import type { RecipeJson } from "./generate-recipe.ts";

/** Where a value is drawn: the stream's four inputs and what the recipe's kind needs besides. */
export interface ValuePlace {
  readonly seed: bigint;
  /** The model's stable key, `<module>:<stable id>`. */
  readonly model: string;
  /** The field's stable key, `<declaring module>:<stable id>`. */
  readonly field: string;
  /** The item index, 0 to 2^63 - 1. */
  readonly index: bigint;
  /** The run's start, `YYYY-MM-DDTHH:MM:SSZ`: for `date` and `instant` recipes. */
  readonly start?: string;
  /** The field's scale: for `decimal` and `money` recipes. */
  readonly scale?: number;
  /** How many records the pick draws among: for `pick` recipes. */
  readonly targets?: bigint;
}

export type GeneratedValue = string | boolean | null;

const DAY_MS = 86_400_000;
const START = /^(19[0-9]{2}|2[01][0-9]{2}|2200)-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$/;

/** The run's start as epoch seconds; refused unless it is a real instant written canonically, in 1900 to 2200. */
function startSeconds(start: string | undefined): number {
  const ms = typeof start === "string" && START.test(start) ? Date.parse(start) : Number.NaN;
  if (start === undefined || !Number.isFinite(ms) || new Date(ms).toISOString() !== start.replace("Z", ".000Z")) throw new RangeError(`start ${JSON.stringify(start)} is not an instant YYYY-MM-DDTHH:MM:SSZ in the years 1900 to 2200`);
  return ms / 1000;
}

/** A decimal's units at `scale`: refused when it has more decimals than the scale holds. */
function units(text: string, scale: number): bigint {
  const negative = text.startsWith("-");
  const [whole = "0", frac = ""] = text.replace("-", "").split(".");
  if (frac.length > scale) throw new RangeError(`${text} has more decimals than scale ${scale}`);
  const u = BigInt(whole) * 10n ** BigInt(scale) + BigInt(frac.padEnd(scale, "0") || "0");
  return negative ? -u : u;
}

/** Canonical decimal text of `u` units at `scale`. */
export function decimalText(u: bigint, scale: number): string {
  const body = String(u < 0n ? -u : u).padStart(scale + 1, "0");
  const out = scale === 0 ? body : `${body.slice(0, -scale)}.${body.slice(-scale)}`;
  return u < 0n ? `-${out}` : out;
}

/** A pattern's text for item `index`: `{n}`, `{n:W}` zero-padded, `{{` and `}}` braces. */
export function patternText(pattern: string, index: bigint): string {
  let out = "";
  for (let i = 0; i < pattern.length; ) {
    if (pattern.startsWith("{{", i) || pattern.startsWith("}}", i)) {
      out += pattern[i];
      i += 2;
    } else if (pattern[i] === "{") {
      const end = pattern.indexOf("}", i);
      const part = /^n(?::([0-9]+))?$/.exec(pattern.slice(i + 1, end));
      if (end < 0 || part === null) throw new RangeError(`pattern ${JSON.stringify(pattern)} has an unknown part`);
      out += part[1] === undefined ? String(index) : String(index).padStart(Number(part[1]), "0");
      i = end + 1;
    } else {
      out += pattern[i];
      i += 1;
    }
  }
  return out;
}

function need<T>(value: T | undefined, what: string, kind: string): T {
  if (value === undefined) throw new RangeError(`a ${kind} recipe needs ${what}`);
  return value;
}

/** The seed of one item's row in one field's stream: what a `fn` recipe is handed for that row. */
export function rowSeedOf(seed: bigint, model: string, field: string, index: bigint): bigint {
  return rowSeed(streamKey(seed, model, field), index);
}

/** The value `recipe` gives at `at`. A `fn` recipe runs in the logic sandbox, not here: it is refused. */
export function generateValue(recipe: RecipeJson, at: ValuePlace): GeneratedValue {
  const seed = rowSeedOf(at.seed, at.model, at.field, at.index);
  if (recipe.null_bp !== undefined && holds(draw(seed, 0), recipe.null_bp)) return null;
  const row = draws(seed);
  switch (recipe.kind) {
    case "int":
      return String(inRange(row, recipe.dist, BigInt(recipe.min), BigInt(recipe.max)));
    case "decimal":
    case "money": {
      const scale = need(at.scale, "the field's scale", recipe.kind);
      return decimalText(inRange(row, recipe.dist, units(recipe.min, scale), units(recipe.max, scale)), scale);
    }
    case "date": {
      const day = BigInt(Math.floor(startSeconds(at.start) / 86_400));
      const value = inRange(row, "uniform", day + BigInt(recipe.from), day + BigInt(recipe.to));
      return new Date(Number(value) * DAY_MS).toISOString().slice(0, 10);
    }
    case "instant": {
      const start = BigInt(startSeconds(at.start));
      const value = inRange(row, "uniform", start + BigInt(recipe.from) * 86_400n, start + BigInt(recipe.to) * 86_400n);
      return new Date(Number(value) * 1000).toISOString().replace(/\.000Z$/, "Z");
    }
    case "enum": {
      let x = row.below(BigInt(recipe.weights.reduce((sum, [, w]) => sum + w, 0)));
      for (const [key, weight] of recipe.weights) {
        if (x < BigInt(weight)) return key;
        x -= BigInt(weight);
      }
      throw new RangeError("enum weights are empty");
    }
    case "bool":
      return row.chance(recipe.share_bp);
    case "text": {
      const count = Number(inRange(row, "uniform", BigInt(recipe.min), BigInt(recipe.max)));
      const words: string[] = [];
      for (let i = 0; i < count; i++) words.push(row.pick(WORDS));
      const text = words.join(" ");
      return text.charAt(0).toUpperCase() + text.slice(1);
    }
    case "pick": {
      const targets = need(at.targets, "the number of targets", "pick");
      return String(inRange(row, recipe.dist, 0n, targets - 1n));
    }
    case "pattern":
      return patternText(recipe.pattern, at.index);
    case "fake":
      return fakeValue(recipe.fake, row, at.seed, at.model, at.index);
    case "fn":
      throw new RangeError(`a fn recipe (${recipe.function}) runs in the logic sandbox with rowSeedOf(...) per row`);
  }
}

/** How many children parent `index` gets: drawn on the `children` field's stream (`field` its stable key). */
export function childCount(count: { readonly min: number; readonly max: number; readonly dist: Dist }, seed: bigint, model: string, field: string, index: bigint): bigint {
  return inRange(draws(rowSeedOf(seed, model, field, index)), count.dist, BigInt(count.min), BigInt(count.max));
}

/** Whether item `index` of `model` is written trashed, for a share of `bp` basis points. */
export function trashedAt(bp: number, seed: bigint, model: string, index: bigint): boolean {
  return draws(rowSeedOf(seed, model, TRASHED_STREAM, index)).chance(bp);
}

/** What a `fn` recipe's function is called with, one batch of a page's rows at a time. */
export interface GeneratorBatch {
  /** The run's seed and the model's stable key, for `generators.value` and the catalogue. */
  readonly seed: bigint;
  readonly model: string;
  /** The rows' item indexes. */
  readonly indexes: readonly bigint[];
  /** Each row's seed in this field's stream (`rowSeedOf`): `generators.draws(seed)` draws from it. */
  readonly seeds: readonly bigint[];
  /** The values generated so far for each row, by field name. */
  readonly values: readonly Readonly<Record<string, unknown>>[];
}

/** A `fn` recipe's function: one value per row of the batch, in order. */
export type GeneratorFunction = (batch: GeneratorBatch) => readonly unknown[];

/** The helpers a `fn` recipe uses: the same generator as the built-in kinds, so its values are as deterministic. */
export const generators = Object.freeze({ draws, value: generateValue, rowSeed: rowSeedOf, childCount, trashed: trashedAt });
