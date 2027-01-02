// What a definition's option objects may hold (decisions 4 "A misspelt option stops the build", #1095). A shape
// says it for one value: `plainCopy` (`snapshot.ts`) walks it beside the value it copies and refuses any other key
// with ZN-M295, so a misspelt option stops the build instead of being dropped. The shapes of the authoring
// contract, typed from its interfaces, are in `shapes.ts`.
//
// Only own keys are judged, before their values are copied, so a key that holds a function or `undefined` is
// refused too. The names an author gives (fields, checks, roles) are never judged.

import { CODES, DefinitionError } from "./errors.ts";
import { P } from "./primordials.ts";

/** The options of a closed object, each with the shape of its value. */
export type Keys = { readonly [key: string]: Shape };

/** What a place takes besides an object of options (`timeline: true`, `assign: "create"`). */
type Or = "boolean" | "string";

/** An object of options: these keys and no other. */
export interface ClosedShape {
  readonly keys: Keys;
  readonly or?: Or;
}

/** An object with the author's own names, each holding a value of one shape. */
export interface EachShape {
  readonly each: Shape;
}

/** An object of options in one of several forms, each named by the option only it has (`unique`, `where`, ...). */
export interface FormsShape {
  readonly forms: { readonly [form: string]: Keys };
  /** The options of every form together. */
  readonly all: Keys;
}

/** An object of options whose option `tag` says which others it takes (the `kind` of a recipe). */
export interface TaggedShape {
  readonly tag: string;
  readonly of: { readonly [value: string]: Keys };
}

/** What a value may hold: `"any"` is a value that is no object of options, which the definition's own checks read. */
export type Shape = "any" | ClosedShape | EachShape | FormsShape | TaggedShape;

/** The value of an own key of the object being judged, read without running its code; `undefined` when absent. */
type Read = (key: string) => unknown;

/** Refuses `value` at `at` unless it is the kind of value `shape` is for; what its keys may be is `keysOf`'s. */
export function requireShaped(shape: Shape, value: unknown, at: string): void {
  if (shape === "any") return;
  if (typeof value === "object" && value !== null && !P.isArray(value)) return;
  if ("keys" in shape && shape.or !== undefined && typeof value === shape.or) return;
  const or = "keys" in shape && shape.or !== undefined ? `, or a ${shape.or}` : "";
  const fix = "each" in shape ? "write an object with one entry per name" : `write an object with ${names(optionsOf(shape))}${or}`;
  throw new DefinitionError(`${at} is ${shown(value)}, not an object ${"each" in shape ? "with one entry per name" : "of options"}`, fix, CODES.unknownOption);
}

/** The shape of each own key's value of the object at `at`; the answer refuses a key the shape does not hold. */
export function keysOf(shape: Shape, at: string, read: Read): (key: string) => Shape {
  if (shape === "any") return () => "any";
  if ("each" in shape) return () => shape.each;
  if ("keys" in shape) return (key) => option(shape.keys, key) ?? refuse(at, key, shape.keys, "");
  if ("forms" in shape) {
    const given = P.keys(shape.forms).filter((form) => read(form) !== undefined);
    const form = given.length === 1 ? given[0] : undefined;
    const keys = form === undefined ? undefined : shape.forms[form];
    // No form, or two: the definition's own check says so. A key of no form at all is refused all the same.
    if (keys === undefined) return (key) => option(shape.all, key) ?? refuse(at, key, shape.all, "");
    return (key) => {
      const own = option(keys, key);
      if (own !== undefined) return own;
      const elsewhere = option(shape.all, key) !== undefined;
      // An option of another form holding `undefined` is left out, like any other.
      if (elsewhere && read(key) === undefined) return "any";
      return refuse(at, key, keys, elsewhere ? ` beside ${String(form)}` : "");
    };
  }
  const tag = read(shape.tag);
  // An unknown tag is the definition's own check's to refuse.
  const keys = typeof tag === "string" && P.hasOwn(shape.of, tag) ? shape.of[tag] : undefined;
  return keys === undefined ? () => "any" : (key) => option(keys, key) ?? refuse(at, key, keys, ` of ${shape.tag} ${String(tag)}`);
}

/** The shape of option `key`, or `undefined` when `keys` has no such option (`constructor` is none). */
function option(keys: Keys, key: string): Shape | undefined {
  return P.hasOwn(keys, key) ? keys[key] : undefined;
}

function optionsOf(shape: ClosedShape | FormsShape | TaggedShape): Keys {
  return "keys" in shape ? shape.keys : "forms" in shape ? shape.all : { [shape.tag]: "any" };
}

function names(keys: Keys): string {
  return P.keys(keys).join(", ");
}

function refuse(at: string, key: string, keys: Keys, where: string): never {
  const near = nearest(key, P.keys(keys));
  throw new DefinitionError(`${at} has an unknown option ${JSON.stringify(key)}${where}`, `${near === undefined ? "" : `did you mean ${near}? `}use ${names(keys)}`, CODES.unknownOption);
}

function shown(value: unknown): string {
  if (typeof value === "string") return JSON.stringify(value);
  if (P.isArray(value)) return "a list";
  return typeof value === "function" || typeof value === "symbol" || typeof value === "bigint" ? `a ${typeof value}` : String(value);
}

// ── The option a misspelt key means ──

/** Keys shorter than this have a near name only when two letters are swapped: every two-letter key is near another. */
const SHORT = 4;

/**
 * The known key `key` most likely means, if any: the fewest letters to change, add, drop or swap with a
 * neighbour, at most a third of the key. Case, `_` and `-` do not count, so `immutable_when` is `immutableWhen`.
 */
export function nearest(key: string, known: readonly string[]): string | undefined {
  const plain = plainKey(key);
  const most = Math.floor(plain.length / 3);
  let best: string | undefined;
  let fewest = Number.POSITIVE_INFINITY;
  for (const name of known) {
    const other = plainKey(name);
    // Checked first, so a key of any length costs no more than the known names.
    const swap = plain.length < SHORT && plain.length === other.length;
    if (Math.abs(other.length - plain.length) > most && !swap) continue;
    const d = distance(plain, other);
    if (plain.length < SHORT ? d === 0 || (d === 1 && sorted(plain) === sorted(other)) : d <= most) {
      if (d < fewest) [best, fewest] = [name, d];
    }
  }
  return best;
}

function plainKey(key: string): string {
  return key.replaceAll(/[_-]/g, "").toLowerCase();
}

function sorted(text: string): string {
  return text.split("").sort().join("");
}

/** The edit distance of two short texts, a swap of two neighbours counted as one edit. */
function distance(a: string, b: string): number {
  let before: number[] = [];
  let last = Array.from({ length: b.length + 1 }, (_, j) => j);
  for (let i = 1; i <= a.length; i += 1) {
    const row = [i];
    for (let j = 1; j <= b.length; j += 1) {
      const same = a[i - 1] === b[j - 1];
      let d = Math.min((last[j] ?? 0) + 1, (row[j - 1] ?? 0) + 1, (last[j - 1] ?? 0) + (same ? 0 : 1));
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) d = Math.min(d, (before[j - 2] ?? 0) + 1);
      row.push(d);
    }
    [before, last] = [last, row];
  }
  return last[b.length] ?? 0;
}
