// What the build reads of each definition, fixed the moment the definition is made (rev40j).
//
// A definition is an object module code holds: another model file that imports it, a promise callback
// or the rest of a file after a top-level `await` could change it before the sandbox emits the manifest
// (`M.authored.rules[0].filter = { and: [] }` turned a deny-all rule into allow-all). So every
// constructor (`model`, `extend`, the `defineModel` and `extendModel` they build on, `defineRoles`,
// `defineSchedule`, `defineModule`) first copies its input with `plainCopy` and checks and builds from
// that copy only, then ends with `sealed`: what the build reads is copied again the same way, written to
// JSON text and kept here, keyed by the returned object, where no module code can reach it. The loader
// hands the build only `viewOf` each definition, parsed from that text (`load.ts`): that is the
// guarantee. The returned object is also frozen (its plain objects and arrays all the way down), so a
// later change usually throws (strict mode) and fails the build; that part is best effort.
//
// `plainCopy` never runs module code (rev40j: `JSON.stringify` called a `toJSON`, even a non-enumerable
// one, and getters, after the checks had run): it reads own data properties of plain objects (prototype
// `Object.prototype` or null) and arrays only, and refuses (ZN-M036) a getter or setter, a `toJSON` or
// `__proto__` key, a symbol key, a Proxy, any other object (a Map, a class instance, `process`), a
// sparse array, a cycle, a bigint or a number that is not finite. It is bounded (CLAUDE.md rule 18):
// at most `depth` nested objects and arrays and at most `nodes` values per copy, a shared subtree
// counted each time it is reached (`DEFINITION_LIMITS`, settable for a build, `setDefinitionLimits`).
// It also takes the shape of what it copies (`shape.ts`) and refuses an option the shape does not hold
// (ZN-M295), before a function is left out, so a misspelt option stops the build whatever it holds.

import { CODES, DefinitionError } from "./errors.ts";
import { P } from "./primordials.ts";
import { keysOf, requireShaped, type Shape } from "./shape.ts";

// Captured when the SDK loads, before any module code runs.
const { stringify, parse } = JSON;
const { ownKeys } = Reflect;
const { getPrototypeOf } = Object;
const { isFinite } = Number;
const OBJECT_PROTOTYPE: unknown = Object.prototype;
const ARRAY_PROTOTYPE: unknown = Array.prototype;

/** Each definition the SDK made, to the JSON text of what the build reads of it. */
const taken = new WeakMap<object, string>();

/** How `plainCopy` treats values that are not plain data. */
export interface CopyRules {
  /** Functions are kept as they are (the sections of `model()`, whose lambdas are recorded) or left out. */
  readonly functions: "keep" | "drop";
  /** Objects the SDK made and froze (field chains, conditions, sealed definitions), kept as they are. */
  readonly keep?: (value: object) => boolean;
}

const DATA: CopyRules = { functions: "drop" };

/** How deep and how big one definition may be. */
export interface DefinitionLimits {
  /** Nested objects and arrays on any path, the outermost counted (`{}` is 1 deep). */
  readonly depth: number;
  /** Values in one copy (objects, arrays, functions and primitives), a shared subtree counted each time. */
  readonly nodes: number;
}

/**
 * The defaults: far above any real definition (measured 2026-12-05: every module and example
 * nests at most 9 levels deep and holds under 600 values per definition), low enough that a hostile
 * one is refused before it costs memory or the stack.
 * A build sets others through `zn-build`'s options or `ZN_BUILD_DEFINITION_DEPTH` /
 * `ZN_BUILD_DEFINITION_NODES` (`sandbox.ts` `buildLimits`).
 */
export const DEFINITION_LIMITS: DefinitionLimits = Object.freeze({ depth: 64, nodes: 100_000 });

/**
 * The highest each setting may be. `copy` recurses once per level and overflowed the stack near 3,100
 * levels (measured 2026-12-06 on Node 26.13.1, the same on 26.15.1, default stack); 1,000 leaves room for the frames of the
 * module code that called the define function.
 */
export const MAX_DEFINITION_LIMITS: DefinitionLimits = Object.freeze({ depth: 1_000, nodes: 2 ** 31 - 1 });

let limits: DefinitionLimits = DEFINITION_LIMITS;

/** The limits the following copies use; the sandbox sets them before any module code runs. */
export function setDefinitionLimits(next: DefinitionLimits): void {
  limits = Object.freeze({ depth: Math.min(next.depth, MAX_DEFINITION_LIMITS.depth), nodes: Math.min(next.nodes, MAX_DEFINITION_LIMITS.nodes) });
}

/** The limits in force. */
export function definitionLimits(): DefinitionLimits {
  return limits;
}

/**
 * A copy of `value` made of plain objects, arrays, strings, finite numbers, booleans and null, read
 * without running any code of the value's own; functions and the objects `rules.keep` accepts as
 * `rules` says. Anything else is refused (ZN-M036) naming where it sits, `what` being the root. An
 * option `shape` does not hold, or a value that is no object where options belong, is ZN-M295.
 */
export function plainCopy(value: unknown, what: string, shape: Shape, rules: CopyRules = DATA): unknown {
  try {
    // An absent option is left out, an absent definition is none.
    if (value === undefined) requireShaped(shape, value, what);
    return copy(value, what, shape, rules, new WeakSet(), 0, { what, values: 0 });
  } catch (error) {
    // The stack from the caller on: V8 keeps ten frames and the copy takes one per level, so a fault four
    // levels down would otherwise push the module's own frame out, which names the file (`load.ts`).
    if (error instanceof DefinitionError) P.captureStackTrace(error, plainCopy);
    throw error;
  }
}

function refuse(at: string, why: string): DefinitionError {
  return new DefinitionError(
    `${at} ${why}`,
    "definitions are plain data: write objects, arrays, strings, numbers, booleans and null literally, with no getters, toJSON, symbols, Maps or class instances",
    CODES.evaluation,
  );
}

function copy(value: unknown, at: string, shape: Shape, rules: CopyRules, open: WeakSet<object>, depth: number, count: { readonly what: string; values: number }): unknown {
  count.values += 1;
  if (count.values > limits.nodes) throw tooMany(count, at);
  // Before anything else: a Proxy (also one around a function) is refused without running a trap.
  if (((typeof value === "object" && value !== null) || typeof value === "function") && P.isProxy(value)) throw refuse(at, "is a Proxy");
  if (value !== undefined) requireShaped(shape, value, at);
  switch (typeof value) {
    case "string":
    case "boolean":
    case "undefined":
      return value;
    case "number":
      if (!isFinite(value)) throw refuse(at, `is ${String(value)}, not a finite number`);
      return value;
    case "function":
      return rules.functions === "keep" ? value : undefined;
    case "bigint":
    case "symbol":
      throw refuse(at, `is a ${typeof value}`);
    default:
      break;
  }
  if (value === null) return null;
  const object = value as object;
  // Where options belong, an object the SDK made is none.
  if (shape === "any" && rules.keep?.(object) === true) return object;
  if (depth + 1 > limits.depth) {
    throw new DefinitionError(`${at} is nested more than ${String(limits.depth)} levels deep`, "flatten the definition, or raise ZN_BUILD_DEFINITION_DEPTH", CODES.evaluation);
  }
  const prototype: unknown = getPrototypeOf(object);
  const isArray = P.isArray(object) && prototype === ARRAY_PROTOTYPE;
  if (!isArray && prototype !== OBJECT_PROTOTYPE && prototype !== null) {
    throw refuse(at, "is not a plain object or array (a Map, a Set, a class instance, process, ...)");
  }
  if (open.has(object)) throw refuse(at, "contains itself");
  open.add(object);
  const read = (key: string): unknown => {
    const found = P.getOwnPropertyDescriptor(object, key);
    if (found === undefined || !P.hasOwn(found, "value")) throw refuse(`${at}.${key}`, "is a getter or setter");
    return found.value;
  };
  // An array's length is counted before its keys are listed: `new Array(5_000_000).fill("a")` would
  // otherwise make five million key strings and run the sandbox out of memory (rev40k).
  const length = isArray ? (read("length") as number) : 0;
  if (count.values + length > limits.nodes) throw tooMany(count, at);
  const keys = ownKeys(object);
  let out: unknown;
  if (isArray) {
    // Indices 0 .. length - 1 and `length`, nothing else: no holes, no extra keys.
    if (keys.length !== length + 1) throw refuse(at, "is a sparse array or an array with keys of its own");
    const list: unknown[] = [];
    for (let i = 0; i < length; i += 1) {
      if (typeof keys[i] !== "string" || keys[i] !== String(i)) throw refuse(at, "is a sparse array or an array with keys of its own");
      const item = copy(read(String(i)), `${at}[${String(i)}]`, "any", rules, open, depth + 1, count);
      list.push(item === undefined ? null : item);
    }
    out = list;
  } else {
    const record: Record<string, unknown> = {};
    const shapeOf = keysOf(shape, at, (key) => (P.getOwnPropertyDescriptor(object, key) === undefined ? undefined : read(key)));
    for (const key of keys) {
      if (typeof key === "symbol") throw refuse(at, "has a symbol key");
      if (key === "toJSON" || key === "__proto__") throw refuse(`${at}.${key}`, "is not allowed in a definition");
      const inner = shapeOf(key);
      const item = copy(read(key), `${at}.${key}`, inner, rules, open, depth + 1, count);
      if (item !== undefined) record[key] = item;
    }
    out = record;
  }
  open.delete(object);
  return out;
}

/** Whether `value` is a definition the SDK made. */
export function isSealed(value: object): boolean {
  return taken.has(value);
}

/**
 * Keep the JSON text of a `plainCopy` of `view` (by default the definition itself; functions are left
 * out) as what the build reads of `definition`, then freeze `definition`'s plain objects and arrays all
 * the way down. A definition is sealed once. `what` names it in a refusal. Its shape is `"any"`: the SDK
 * built it from options it judged when the author gave them.
 */
export function sealed<T extends object>(definition: T, what: string, view: object = definition): T {
  if (taken.has(definition)) {
    throw new DefinitionError("a definition was sealed twice", "each define call returns a new definition", CODES.evaluation);
  }
  taken.set(definition, stringify(plainCopy(view, what, "any")));
  deepFreeze(definition, new WeakSet(), 0);
  return definition;
}

/**
 * A fresh copy of what the build reads of `definition`, as it was when the definition was made; a
 * value the SDK did not make (an object module code built itself) is refused (ZN-M036).
 */
export function viewOf<T extends object>(definition: T, what: string): T {
  const text = taken.get(definition);
  if (text === undefined) {
    throw new DefinitionError(`${what} is not a definition the SDK made`, "export what defineModule, model, extend, defineRoles or defineSchedule returned", CODES.evaluation);
  }
  return parse(text) as T;
}

/**
 * Freeze `value` if it is a plain object or array, and the plain objects and arrays its own data
 * properties hold, down to the depth limit (the definition was copied within it; what lies below is
 * not frozen, which only weakens the best-effort layer); a function is frozen but not walked, a Proxy
 * is left alone (freezing it would run its traps), anything else (a field chain or condition the SDK
 * froze already) too. No getter is called. Each object is walked once.
 */
function deepFreeze(value: unknown, seen: WeakSet<object>, depth: number): void {
  if (typeof value === "function") {
    if (!P.isProxy(value)) P.freeze(value);
    return;
  }
  if (typeof value !== "object" || value === null || seen.has(value) || P.isProxy(value) || depth >= limits.depth) return;
  const prototype: unknown = getPrototypeOf(value);
  if (prototype !== OBJECT_PROTOTYPE && prototype !== ARRAY_PROTOTYPE && prototype !== null) return;
  seen.add(value);
  P.freeze(value);
  for (const key of ownKeys(value)) {
    const found = P.getOwnPropertyDescriptor(value, key);
    if (found !== undefined && P.hasOwn(found, "value")) deepFreeze(found.value, seen, depth + 1);
  }
}

/** The refusal of a copy that reached more than `limits.nodes` values, at `at`. */
function tooMany(count: { readonly what: string; readonly values: number }, at: string): DefinitionError {
  return new DefinitionError(
    `${count.what} holds more than ${String(limits.nodes)} values (reached at ${at}; a shared object counts each time it is used)`,
    "make the definition smaller, or raise ZN_BUILD_DEFINITION_NODES",
    CODES.evaluation,
  );
}
