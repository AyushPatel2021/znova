// `@znova/sdk` inside a logic bundle (decisions 4 "Module authoring"). Model files are bundled as they
// are, and their imports of `model`, `extend`, `f`, `me` and `today` bind to these stand-ins: `model`
// and `extend` keep each file's sections by model id for the generated glue (`glue.ts`), and the field
// chains and condition helpers only have to evaluate, since what they declare was recorded at build time.
//
// An SDK library (`libraries.ts`): inlined in its own scope, no imports but types.

/** The value bound in the bundle for each name a model file may import from `@znova/sdk`. */
export const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"] as const;

// ── Built-ins captured when the library loads ──
// The bundle opens with the SDK libraries, so these lines run before any module code. A model file's top
// level runs before the next file's `model()` and before every glue call, and could replace
// `Map.prototype.get` or `Object.freeze` by then; `model()`, `extend()` and `definition()` call only these
// (decisions 4 "Module code cannot replace what the bundle's libraries call", as in `records.ts`).
const { freeze, values } = Object;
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

const sections = new Map<string, unknown>();

function keep(id: string, def: unknown): void {
  if (mapHas(sections, id)) throw new ErrorOf(`${id} is defined twice in the bundle`);
  freezeSections(def);
  mapSet(sections, id, def);
}

/**
 * Freeze the definition, each of its sections and each entry of a section, so no file of the bundle swaps
 * an entry's function after `model()` kept it: the glue reads `get` when it calls, and the build proved
 * only the computes written in the definition pure (ZN-M051, `purity.ts`).
 */
function freezeSections(def: unknown): void {
  if (typeof def !== "object" || def === null) return;
  for (const section of values(def)) {
    if (typeof section !== "object" || section === null) continue;
    for (const entry of values(section)) if (typeof entry === "object" && entry !== null) freeze(entry);
    freeze(section);
  }
  freeze(def);
}

export function model(id: string, def: unknown): { readonly kind: "model"; readonly id: string; readonly def: unknown } {
  keep(id, def);
  return freeze({ kind: "model", id, def });
}

export function extend(target: string, def: unknown): { readonly kind: "extension"; readonly target: string; readonly def: unknown } {
  keep(target, def);
  return freeze({ kind: "extension", target, def });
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

export const me = freeze({ user: { $ctx: "user" }, company: { $ctx: "company" }, companies: { $ctx: "companies" }, tenant: { $ctx: "tenant" } });

const day = freeze({ $date: "today", plus: () => day, minus: () => day });

export function today(): typeof day {
  return day;
}

export function always(): { readonly and: readonly never[] } {
  return freeze({ and: [] });
}

export function never(): { readonly or: readonly never[] } {
  return freeze({ or: [] });
}
