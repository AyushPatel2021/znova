// `@znova/sdk/testing`: helpers for model tests (`models/<model>.test.ts`, decisions 4 "Module
// authoring"). They reach a section of an authored model by name, so a test calls exactly the function
// the bundle runs, and they track what it reads: a field the section's `uses` does not declare fails
// the test (ZN-M052), because the runtime prefetches only what `uses` declares.
//
//   import { checkOf } from "@znova/sdk/testing";
//   import { Currency } from "./currency.ts";
//   const codeFormat = checkOf(Currency, "code_format");
//   assert.equal(codeFormat({ code: "EUR" }), true);
//
// Erasable TypeScript with no imports: `zn test` inlines it in the engine like `@znova/sdk/decimal`, and
// Node.js runs the same file for `pnpm test`.

/** What the helpers read of an authored model: its sections as written. */
interface Authored {
  readonly id: string;
  readonly def: object;
}

/** A section function taking a record. */
type RecordFn = (row: object, ctx: object) => unknown;

const UNDECLARED = "ZN-M052";

/** A call context for tests: tenant 1, user 1 in company 1, the Unix epoch in UTC; `over` replaces parts. */
export function ctxOf(over: object = {}): object {
  return Object.freeze({ now: 0, today: 0, tz: "UTC", user: "1", company: "1", companies: ["1"], ...over });
}

/** The entry `name` of section `section` of `model`, or a clear error. */
function entryOf(model: Authored, section: string, name: string): Record<string, unknown> {
  const sections = model.def as Record<string, unknown>;
  const entries = sections[section] as Record<string, unknown> | undefined;
  const entry = entries?.[name];
  if (typeof entry !== "object" || entry === null) {
    const known = entries === undefined ? "none" : Object.keys(entries).join(", ");
    throw new Error(`${model.id} has no ${section}.${name} (it has: ${known})`);
  }
  return entry as Record<string, unknown>;
}

/** The top-level fields a `uses` lambda names (`(o) => [o.total, o.lines.amount]` names total, lines). */
function usedNames(uses: unknown): Set<string> {
  const names = new Set<string>();
  if (typeof uses !== "function") return names;
  const node = (): object =>
    new Proxy(
      {},
      {
        get: (_t, key) => (typeof key === "string" ? node() : undefined),
      },
    );
  const root = new Proxy(
    {},
    {
      get: (_t, key) => {
        if (typeof key === "string") names.add(key);
        return node();
      },
    },
  );
  (uses as (r: object) => unknown)(root);
  return names;
}

/** `row` as the section sees it: reading a field `uses` does not name throws ZN-M052. */
function tracked(row: object, allowed: ReadonlySet<string>, what: string): object {
  return new Proxy(row, {
    get(target, key, receiver) {
      if (typeof key === "string" && key !== "id" && !allowed.has(key) && key in target) {
        throw new Error(`${UNDECLARED}: ${what} reads ${key}, which its uses does not declare`);
      }
      return Reflect.get(target, key, receiver) as unknown;
    },
  });
}

/** A section entry's function `fn`, called on a tracked record. */
function recordFn(model: Authored, section: string, name: string, fn: string): RecordFn {
  const entry = entryOf(model, section, name);
  const call = entry[fn];
  if (typeof call !== "function") throw new Error(`${model.id} ${section}.${name} has no ${fn} function`);
  const allowed = usedNames(entry["uses"]);
  const what = `${section}.${name} of ${model.id}`;
  return (row, ctx) => (call as RecordFn).call(entry, tracked(row, allowed, what), ctx);
}

/** `checks.<name>.test` of `model`: `true` passes, `false` or a message fails. */
export function checkOf(model: Authored, name: string): (row: object, ctx?: object) => unknown {
  const test = recordFn(model, "checks", name, "test");
  return (row, ctx = ctxOf()) => test(row, ctx);
}

/** `computes.<name>.get` of `model`: the value for one record. */
export function computeOf(model: Authored, name: string): (row: object) => unknown {
  const get = recordFn(model, "computes", name, "get");
  return (row) => get(row, ctxOf());
}

/** `defaults.<name>.get` of `model`: the value a new record gets in `ctx`. */
export function defaultOf(model: Authored, name: string): (ctx?: object) => unknown {
  const entry = entryOf(model, "defaults", name);
  const get = entry["get"];
  if (typeof get !== "function") throw new Error(`${model.id} defaults.${name} has no get function`);
  return (ctx = ctxOf()) => (get as (c: object) => unknown).call(entry, ctx);
}
