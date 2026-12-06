// `@znova/sdk` inside a logic bundle (decisions 4 "Module authoring"). Model files are bundled as they
// are, and their imports of `model`, `extend`, `f`, `me` and `today` bind to these stand-ins: `model`
// and `extend` keep each file's sections by model id for the generated glue (`glue.ts`), and the field
// chains and condition helpers only have to evaluate, since what they declare was recorded at build time.
//
// An SDK library (`libraries.ts`): inlined in its own scope, no imports but types.

/** The value bound in the bundle for each name a model file may import from `@znova/sdk`. */
export const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"] as const;

const sections = new Map<string, unknown>();

function keep(id: string, def: unknown): void {
  if (sections.has(id)) throw new Error(`${id} is defined twice in the bundle`);
  sections.set(id, def);
}

export function model(id: string, def: unknown): { readonly kind: "model"; readonly id: string; readonly def: unknown } {
  keep(id, def);
  return Object.freeze({ kind: "model", id, def });
}

export function extend(target: string, def: unknown): { readonly kind: "extension"; readonly target: string; readonly def: unknown } {
  keep(target, def);
  return Object.freeze({ kind: "extension", target, def });
}

/** The sections of the model file of `id` (a model or an extension of this module). */
export function definition(id: string): Readonly<Record<string, Readonly<Record<string, Readonly<Record<string, unknown>>>>>> {
  const def = sections.get(id);
  if (def === undefined) throw new Error(`the bundle has no model file for ${id}`);
  return def as Readonly<Record<string, Readonly<Record<string, Readonly<Record<string, unknown>>>>>>;
}

/** Every field chain method returns the chain again. */
const chain: object = new Proxy(Object.freeze({}), { get: () => () => chain });

export const f: object = new Proxy(Object.freeze({}), { get: () => () => chain });

export const me = Object.freeze({ user: { $ctx: "user" }, company: { $ctx: "company" }, companies: { $ctx: "companies" }, tenant: { $ctx: "tenant" } });

const day = Object.freeze({ $date: "today", plus: () => day, minus: () => day });

export function today(): typeof day {
  return day;
}

export function always(): { readonly and: readonly never[] } {
  return Object.freeze({ and: [] });
}

export function never(): { readonly or: readonly never[] } {
  return Object.freeze({ or: [] });
}
