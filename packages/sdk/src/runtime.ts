// `@znova/sdk` inside a logic bundle (decisions 4 "Module authoring"). Model files are bundled as they
// are, and their imports of `model`, `extend`, `f`, `me` and `today` bind to these stand-ins: `model`
// and `extend` keep each file's sections by model id for the generated glue (`glue.ts`), and the field
// chains and condition helpers only have to evaluate, since what they declare was recorded at build time.
//
// An SDK library (`libraries.ts`): inlined in its own scope, no imports but types and the hardener.

import type { ChainFields, ExtendSections, ModelSections } from "./define.ts";
import { hardener } from "./harden.ts";

/** The value bound in the bundle for each name a model file may import from `@znova/sdk`. */
export const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"] as const;

// ── Built-ins captured when the library loads ──
// The bundle opens with the SDK libraries, so these lines run before any module code. A model file's top
// level runs before the next file's `model()` and before every glue call, and could replace
// `Map.prototype.get` or `Object.freeze` by then; `model()`, `extend()` and `definition()` call only these
// (decisions 4 "Module code cannot replace what the bundle's libraries call", as in `records.ts`).
const { freeze, getOwnPropertyDescriptors, getPrototypeOf, hasOwn, keys } = Object;
const isArray = Array.isArray;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;
const functionPrototype = Function.prototype;
const ErrorOf = Error;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver, which looks nothing up when called (`records.ts` `uncurry`). */
function uncurry<T, A extends unknown[], R>(method: (this: T, ...args: A) => R): (self: T, ...args: A) => R {
  return bindOf.call(callOf, method) as (self: T, ...args: A) => R;
}
const mapGet = uncurry(Map.prototype.get) as <K, V>(map: Map<K, V>, key: K) => V | undefined;
const mapSet = uncurry(Map.prototype.set) as <K, V>(map: Map<K, V>, key: K, value: V) => Map<K, V>;
const mapHas = uncurry(Map.prototype.has) as <K, V>(map: Map<K, V>, key: K) => boolean;
/**
 * Freezes all the way down every value this file hands to module code (`harden.ts`), with the brand checks on
 * every object: each graph here is made once per load (round 4 of the review of #119).
 */
const harden = hardener(true);

/** The sections of each of `S` with an entry that is itself a function, as their types have it. */
type HoldsFunction<S> = S extends unknown ? {
  [K in keyof S]-?: NonNullable<S[K]> extends infer V ? (V extends object ? (Extract<V[keyof V], (...args: never[]) => unknown> extends never ? never : K) : never) : never;
}[keyof S] : never;

/**
 * The sections whose entries may be functions: the builder callbacks the build has evaluated, which nothing
 * in the bundle calls. The types of `model()` and `extend()` say which they are, so a section that gains or
 * loses one does not compile until this table says the same (#1060).
 */
const HOLDS_FUNCTION = freeze<{ [K in HoldsFunction<ModelSections<ChainFields> | ExtendSections<ChainFields, string>>]: true }>({ capabilities: true });

const sections = new Map<string, unknown>();

function keep(id: string, def: unknown): void {
  if (mapHas(sections, id)) throw new ErrorOf(`${id} is defined twice in the bundle`);
  freezeSections(def);
  mapSet(sections, id, def);
}

/**
 * Refuse a definition, section or entry that is not plain data, then harden the definition (`harden.ts`:
 * everything it holds, entry functions included, frozen all the way down), so no file of the bundle swaps
 * an entry's function after `model()` kept it, or stores on one: the glue reads `get` when it calls, and the build
 * proved only the computes written in the definition pure (ZN-M051, `purity.ts`). Plain data is an object
 * literal or an array (its prototype `Object.prototype`, `null` or, for an array, `Array.prototype`) whose
 * own properties are values, not getters or setters, read from their descriptors so no getter runs: an
 * inherited section or entry, a getter that answers differently later, or a function holding them would
 * each let a file change what the glue reads after the freeze. An entry may be a function only in a section of
 * {@link HOLDS_FUNCTION}, and then a plain one: it inherits from `Function.prototype` and has no getter or setter.
 */
function freezeSections(def: unknown): void {
  if (typeof def !== "object" || def === null || isArray(def)) throw new ErrorOf("a definition is not an object literal");
  for (const { name, value: section } of plainValues(def, "a definition")) {
    if (typeof section === "function") throw new ErrorOf("a section of a definition is a function, not plain data");
    if (typeof section !== "object" || section === null) continue;
    for (const { value: entry } of plainValues(section, "a section of a definition")) {
      if (typeof entry === "function") {
        if (!hasOwn(HOLDS_FUNCTION, name)) throw new ErrorOf("an entry of a section is a function, not plain data");
        plainValues(entry, "a function of a section");
        continue;
      }
      if (typeof entry !== "object" || entry === null) continue;
      plainValues(entry, "an entry of a section");
    }
  }
  harden(def);
}

/**
 * The own values of `value` (`what` in an error) with their names, when it is plain data (see {@link freezeSections})
 * or, for a function, a plain function; throws otherwise.
 */
function plainValues(value: object, what: string): { readonly name: string; readonly value: unknown }[] {
  const prototype: unknown = getPrototypeOf(value);
  if (typeof value === "function") {
    if (prototype !== functionPrototype) throw new ErrorOf(`${what} inherits from something other than a plain function`);
  } else if (prototype !== null && prototype !== objectPrototype && !(prototype === arrayPrototype && isArray(value))) {
    throw new ErrorOf(`${what} inherits from something other than a plain object`);
  }
  const out: { readonly name: string; readonly value: unknown }[] = [];
  const descriptors: Readonly<Record<string, PropertyDescriptor>> = getOwnPropertyDescriptors(value);
  for (const name of keys(descriptors)) {
    const descriptor = descriptors[name];
    if (descriptor === undefined) continue;
    if (hasOwn(descriptor, "get") || hasOwn(descriptor, "set")) throw new ErrorOf(`${what} has a getter or a setter, not plain data`);
    out.push({ name, value: descriptor.value });
  }
  return out;
}

export function model(id: string, def: unknown): { readonly kind: "model"; readonly id: string; readonly def: unknown } {
  keep(id, def);
  return harden({ kind: "model", id, def });
}

export function extend(target: string, def: unknown): { readonly kind: "extension"; readonly target: string; readonly def: unknown } {
  keep(target, def);
  return harden({ kind: "extension", target, def });
}

/** The sections of the model file of `id` (a model or an extension of this module). */
export function definition(id: string): Readonly<Record<string, Readonly<Record<string, Readonly<Record<string, unknown>>>>>> {
  const def = mapGet(sections, id);
  if (def === undefined) throw new ErrorOf(`the bundle has no model file for ${id}`);
  return def as Readonly<Record<string, Readonly<Record<string, Readonly<Record<string, unknown>>>>>>;
}

/** Every field chain method returns the chain again. */
// Handlers without a prototype: every trap they leave out would be read from Object.prototype.
const chain: object = new Proxy(freeze({}), { __proto__: null, get: () => () => chain } as ProxyHandler<object>);

export const f: object = new Proxy(freeze({}), { __proto__: null, get: () => () => chain } as ProxyHandler<object>);

export const me = harden({ user: { $ctx: "user" }, company: { $ctx: "company" }, companies: { $ctx: "companies" }, tenant: { $ctx: "tenant" } });

// Hardened with its methods: a frozen object whose `plus` is an open function would let a model file
// store on `today().plus` what a compute then reads (review of #119, round 3).
const day = harden({ $date: "today", plus: () => day, minus: () => day });

export function today(): typeof day {
  return day;
}

/** One frozen value each, made once: a call is no work. */
const ALWAYS = harden({ and: [] as never[] });
const NEVER = harden({ or: [] as never[] });

export function always(): { readonly and: readonly never[] } {
  return ALWAYS;
}

export function never(): { readonly or: readonly never[] } {
  return NEVER;
}

// ── Entries resolved once | #950 ──

/**
 * The entry `name` of `section` in the model file of `id`, holding the function `call` (`get`, `test`, `batch`,
 * `run`). The glue resolves each entry once, at the bundle's top level (`glue.ts`), so a file that keeps a
 * definition other than the one the build recorded fails the bundle's one evaluation (ZN-M040 at build, a load
 * error at run time) instead of the first record that reaches the entry.
 */
export function entry(id: string, section: string, name: string, call: string): Readonly<Record<string, unknown>> {
  const kept: Readonly<Record<string, unknown>> = definition(id);
  const list = hasOwn(kept, section) ? kept[section] : undefined;
  const found = typeof list === "object" && list !== null && hasOwn(list, name) ? (list as Readonly<Record<string, unknown>>)[name] : undefined;
  if (typeof found !== "object" || found === null || !hasOwn(found, call) || typeof (found as Readonly<Record<string, unknown>>)[call] !== "function") {
    throw new ErrorOf(`the model file of ${id} keeps no ${section}.${name} with a function ${call}, though the build recorded one: a definition must come out the same each time its file runs`);
  }
  return found as Readonly<Record<string, unknown>>;
}
