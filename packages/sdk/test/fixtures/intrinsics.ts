// Run by `intrinsics.test.ts` in a process of its own, so no patch reaches the test runner. It imports the
// bundle's libraries (records, runtime, decimal, date: they capture what they call as they load, as in a logic
// bundle, before module code), runs every glue path once as the baseline, then again under each patch of a
// built-in that module code could make at its top level, one patch at a time, restoring it before the
// result is printed. It prints `{ baseline, runs: [{ patch, out }] }`, each result as canonical JSON.

import process from "node:process";

import * as date from "../../src/date.ts";
import * as decimal from "../../src/decimal.ts";
import type { Batch, Params } from "../../src/logic-types.ts";
import { action, check, checkBatch, compute, formula, frozenJson, suggest, type Decimal, type Shape } from "../../src/records.ts";
import { definition, model } from "../../src/runtime.ts";

const stringify = JSON.stringify;
const defineProperty = Object.defineProperty;
const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
const getPrototypeOf = Object.getPrototypeOf;
const isFrozen = Object.isFrozen;
const arrayValues = Array.prototype[Symbol.iterator];
const apply = Reflect.apply;

const dec: Decimal = decimal;

// ── The calls, each with fresh glue data (a record class or formula cached under one patch never serves another run) ──

const READS = '{"amount":{"k":"decimal"},"parent":{"k":"ref"},"tags":{"k":"ref_many"},"lines":{"k":"children","s":{"label":{"k":"string"}}}}';
const FIELDS = '{"amount":{"k":"decimal","w":true},"note":{"k":"string","w":true},"total":{"k":"decimal"},"tags":{"k":"ref_many","w":true,"t":"crm:tag"},"lines":{"k":"children","w":true,"t":"crm:line","inv":"item"},"owner":{"k":"ref","w":true,"t":"crm:user"},"scan":{"k":"file"}}';

function shape(text: string): Shape {
  return frozenJson(text) as Shape;
}

function batch(): Batch {
  return {
    length: 2,
    cols: {
      id: BigInt64Array.of(1n, 2n),
      amount: ["2.50", "3.00"],
      parent: BigInt64Array.of(5n, 6n),
      tags: { length: 3, offsets: Uint32Array.of(0, 2, 3), cols: { id: BigInt64Array.of(10n, 11n, 12n) }, valid: {} },
      lines: { length: 3, offsets: Uint32Array.of(0, 2, 3), cols: { id: BigInt64Array.of(20n, 21n, 22n), label: ["a", "b", "c"] }, valid: {} },
    },
    valid: {},
  };
}

const PARAMS: Params = { now: 0, today: 0, tz: "UTC", user: "7", company: "1", companies: ["1"], companiesCount: 1, companiesNext: null };

interface Draft {
  amount: unknown;
  note: unknown;
  readonly parent: { readonly id: bigint };
  readonly lines: readonly unknown[] & { add(values: unknown): unknown; remove(row: unknown): void };
  readonly tags: readonly unknown[] & { add(row: unknown): void; remove(row: unknown): void; set(rows: unknown): void };
}
interface Ctx {
  create(model: string, values: unknown): unknown;
  delete(first: unknown, second?: unknown): void;
  message(text: string): void;
  readonly after: { mail(id: unknown, record: unknown, options?: unknown): void };
  open(where: unknown): void;
}

/** One action run per record of the batch, with `writes`, `sends` and `targets` declared, as the glue passes them. */
function act(run: (r: Draft, ctx: Ctx) => void, writes: readonly string[] = ["amount", "note", "tags", "lines"], sends: readonly string[] = ["crm:sent"], once = false): unknown {
  const declared = frozenJson(stringify({ writes, sends, targets: ["current", "pane"] })) as { writes: readonly string[]; sends: readonly string[]; targets: readonly string[] };
  let first = true;
  // `once`: only the first record runs `run`.
  return action((r, c) => {
    if (!once || first) run(r as Draft, c as Ctx);
    first = false;
  }, false, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS, declared);
}

/** A mail send with `options` from the first record. */
function mail(options: unknown, id = "crm:sent", record?: unknown): unknown {
  let first = true;
  return act((r, ctx) => {
    if (first) ctx.after.mail(id, record ?? r, options);
    first = false;
  });
}

let models = 0;

const CALLS: Readonly<Record<string, () => unknown>> = {
  "action: writes, read-your-writes, children, ref_many, create, message, mail": () =>
    act((r, ctx) => {
      r.note = "first";
      r.amount = "1.00";
      r.note = `${String(r.amount)}:${String(r.lines.length)}`;
      r.lines.remove(r.lines[0]);
      const made = r.lines.add({ label: "new" });
      r.note = `${String(r.note)}:${String(r.lines.length)}:${String(r.tags.length)}:${String(r.parent.id)}`;
      r.tags.add(99n);
      r.tags.remove(10n);
      ctx.create("crm:tag", { name: "t", item: r });
      ctx.message("hi");
      ctx.after.mail("crm:sent", r, { to: ["a@b.example"], cc: ["é@c.example"], bcc: ["z@d.example"], key: "k1", at: 5 });
      ctx.after.mail("crm:sent", made);
    }),
  "action: a child added, then removed": () =>
    act((r) => {
      const made = r.lines.add({ label: "gone" });
      r.lines.add({ label: "kept" });
      r.lines.remove(made);
      r.note = String(r.lines.length);
    }),
  "action: what was written reads back, and what the run cannot know is refused": () =>
    act((r, ctx) => {
      const d = r as Draft & { owner: Record<string, unknown>; scan: unknown };
      const why = (read: () => unknown): string => {
        try {
          return `read ${String(read())}`;
        } catch (error) {
          return (error as Error).message;
        }
      };
      d.owner = 7n as never;
      r.tags.set([12n]);
      r.lines.add({ label: "new" });
      const added = r.lines[r.lines.length - 1] as Record<string, unknown>;
      const linked = d.owner;
      const seen = [String(linked["id"]), why(() => linked["note"]), why(() => (r.tags[0] as Record<string, unknown>)["name"] ?? "none"), String(added["label"]), why(() => added["id"]), why(() => d.scan), why(() => r.lines.add(added))];
      d.owner = ctx.create("crm:user", { name: "x" }) as never;
      seen[7] = why(() => d.owner["note"]);
      seen[8] = why(() => (d.owner = "crm.key" as never));
      let text = "";
      for (let i = 0; i < seen.length; i += 1) text = `${text}${text === "" ? "" : " | "}${seen[i] ?? ""}`;
      r.note = text;
    }, ["amount", "note", "tags", "lines", "owner"], [], true),
  "action: ref_many set": () => act((r) => r.tags.set([3n, 4n])),
  "action: ref_many set takes an array (ZN-M055)": () => act((r) => r.tags.set(new Set([3n]))),
  // A record keeps its frame, row, recorder and writes in private fields: nothing module code can reach.
  // Relations are read first: what a relation read is kept off the record too, and a record is frozen.
  "records and drafts own no property": () => ({
    row: compute((r) => {
      const row = r as Draft;
      let added = "added";
      try {
        // Before the first read: where the relation cache once lived, on the record.
        Object.defineProperty(row, "\u0000lines", { value: ["forged"] });
      } catch {
        added = "refused";
      }
      void row.lines;
      void row.tags;
      return `${String(Reflect.ownKeys(row).length)}:${String(Object.isFrozen(row))}:${added}:${String(row.lines.length)}`;
    }, "label", { k: "string" }, shape(READS), batch()),
    draft: act((r) => {
      void r.lines;
      void r.tags;
      const slot = (r as unknown as { r?: { ops?: unknown[] } }).r;
      if (slot?.ops !== undefined) slot.ops.push({ op: "send_mail", mail: "crm:other", record: 1 });
      r.note = `${String(Reflect.ownKeys(r).length)}:${String(Object.isFrozen(r))}`;
    }),
  }),
  // Fields named like a record's former slots: they are fields like any other.
  "fields named f and i": () => {
    const named = shape('{"f":{"k":"string"},"i":{"k":"decimal"}}');
    const rows: Batch = { length: 2, cols: { id: BigInt64Array.of(1n, 2n), f: ["x", "y"], i: ["1.50", "2"] }, valid: {} };
    return {
      compute: compute((r) => `${String((r as { f: unknown }).f)}:${String((r as { i: unknown }).i)}`, "label", { k: "string" }, named, rows),
      formula: formula(frozenJson('{"op":"mul","args":[{"field":"i"},{"value":"2"}],"scale":2}') as never, "total", { k: "decimal" }, named, rows, dec),
    };
  },
  "action fields named r and o": () => {
    const named = shape('{"r":{"k":"string"},"o":{"k":"string"}}');
    const writable = shape('{"r":{"k":"string","w":true},"o":{"k":"string","w":true}}');
    const rows: Batch = { length: 1, cols: { id: BigInt64Array.of(1n), r: ["x"], o: ["y"] }, valid: {} };
    return action((row) => {
      const d = row as { r: unknown; o: unknown };
      d.o = `${String(d.r)}!`;
      d.r = `${String(d.o)}?`;
    }, false, "crm:item", named, writable, rows, PARAMS);
  },
  "action: a batch run": () => action((rows) => {
    const list = rows as readonly Draft[];
    for (let i = 0; i < list.length; i += 1) (list[i] as Draft).note = `row ${String(i)} of ${String(list.length)}`;
  }, true, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS),
  // #977, #980: what tells a record from json, which record a delete names, and which writes keep their order.
  "action: records told by what they are, deletes, a unique field": () => action((rows, c) => {
    const list = rows as readonly Draft[];
    const r = list[0] as Draft;
    const ctx = c as Ctx;
    r.note = "x";
    const made = ctx.create("crm:tag", { item: r, parent: r.parent, line: r.lines[0], data: { id: 3 }, list: [r, { id: 4 }] });
    r.amount = "7.00";
    r.tags.add(made);
    r.tags.add(made);
    // The list as it was: the delete takes the row out of the next read.
    const lines = r.lines;
    ctx.delete("crm:line", lines[0]);
    const second = lines[1];
    r.lines.remove(second);
    r.lines.remove(second);
    ctx.delete(list[1]);
  }, true, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS, frozenJson('{"unique":["amount"]}') as { unique: readonly string[] }),
  "action: a delete of a child row without its model (ZN-M055)": () => act((r, ctx) => ctx.delete(r.lines[0])),
  "action: a value returned (ZN-M055)": () => action(() => 1, false, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS),
  "action: a field writes leaves out (ZN-M055)": () => act((r) => { r.amount = "1.00"; }, ["note"]),
  "action: a computed field (ZN-M055)": () => act((r) => { (r as unknown as { total: unknown }).total = "1.00"; }),
  "mail: not in sends (ZN-M108)": () => mail(undefined, "crm:other"),
  "mail: a created record of another run (ZN-M108)": () => mail(undefined, "crm:sent", { tmp: "new9", model: "crm:line" }),
  "mail: a list with one bad address (ZN-M108)": () => mail({ to: ["ok@b.example", "bad"] }),
  "mail: a space in an address (ZN-M108)": () => mail({ to: ["a b@c.example"] }),
  "mail: a domain without a dot (ZN-M108)": () => mail({ to: ["a@example"] }),
  "mail: a domain with two dots (ZN-M108)": () => mail({ to: ["a@mail..example"] }),
  "mail: a domain starting with a dot (ZN-M108)": () => mail({ to: ["a@.mail.example"] }),
  "mail: a domain ending with a dot (ZN-M108)": () => mail({ to: ["a@mail.example."] }),
  "mail: an address over 254 bytes (ZN-M108)": () => mail({ to: [`${"x".repeat(60)}${"\u{1F600}".repeat(50)}@c.example`] }),
  "mail: a key with a space (ZN-M108)": () => mail({ key: "k 1" }),
  "mail: a key over 200 characters (ZN-M108)": () => mail({ key: "k".repeat(201) }),
  "mail: an unknown option (ZN-M108)": () => mail({ bc: ["a@b.example"] }),
  "check: one row fails": () => check((r) => (r as { amount: unknown }).amount !== "2.50", "too low", "amount", shape(READS), batch(), PARAMS),
  "check: a batch check names rows by record and index": () =>
    checkBatch((rows) => [{ row: rows[1] }, { row: 0, message: "m", field: "note" }], "bad", "amount", shape(READS), batch(), PARAMS),
  "compute": () => compute((r) => (r as { amount: unknown }).amount, "total", { k: "decimal" }, shape(READS), batch()),
  "formula": () => formula(frozenJson('{"op":"mul","args":[{"field":"amount"},{"value":"2"}],"scale":2}') as never, "total", { k: "decimal" }, shape(READS), batch(), dec),
  "suggest": () => suggest((r) => (r as { amount: unknown }).amount, shape(READS), batch()),
  "runtime: model, definition, twice": () => {
    models += 1;
    const id = `crm:m${String(models)}`;
    const def = { computes: { total: { get: "x" } } };
    const made = model(id, def);
    let twice = "";
    try {
      model(id, def);
    } catch (error) {
      twice = error instanceof Error ? error.message : "?";
    }
    return { frozen: isFrozen(made), same: definition(id)["computes"]?.["total"] === def.computes.total, twice: twice === `${id} is defined twice in the bundle` };
  },
  "decimal: a bad rounding mode": () => decimal.mul("1", "2", 0, "bad" as never),
  "date: texts read and written": () => ({
    day: date.parseDate("2024-02-29"),
    none: date.parseDate("2023-02-29"),
    text: date.formatDate(-719_162),
    at: date.parseInstant("2026-07-01T00:00:00.25+05:45"),
    never: date.parseInstant("2026-07-01T24:00:00Z"),
    written: date.formatInstant(1_782_843_300_250.001),
  }),
  "date: parts, arithmetic and periods": () => ({
    parts: date.yearOf(20_000) * 10_000 + date.monthOf(20_000) * 100 + date.dayOf(20_000),
    week: date.isoYearOf(20_000) * 1000 + date.isoWeekOf(20_000) * 10 + date.weekdayOf(20_000),
    later: date.addMonths(date.dateOf(2024, 1, 31), 1),
    days: date.daysBetween(20_000, date.addDays(20_000, 45)),
    months: date.monthsBetween(20_000, 20_045),
    from: date.startOfWeek(20_000) + date.startOfMonth(20_000) + date.startOfQuarter(20_000) + date.startOfYear(20_000),
    to: date.endOfMonth(20_000) + date.endOfQuarter(20_000) + date.endOfYear(20_000),
  }),
  "date: a date that is not whole": () => date.addDays(0.5, 1),
  // ctx.open (#919): the first record opens one screen; the action declares ["current", "pane"].
  "open: a record, a view and a declared target": () => opens({ view: "crm:item_form", target: "pane" }, true),
  "open: a created record": () => act((_, ctx) => ctx.open({ record: ctx.create("crm:tag", { name: "t" }) }), undefined, undefined, true),
  // A part met twice is no cycle.
  "open: a filter, copied, a part met twice": () => {
    const part = ["note", "=", "x"];
    return opens({ filter: { and: [["amount", ">=", 2], { not: ["note", "in", ["a", null]] }, { or: [part, part] }] } });
  },
  "open: twice in one run (ZN-L633)": () => act((r, ctx) => ctx.open({ record: r })),
  "open: a target the action does not declare (ZN-L633)": () => opens({ target: "new" }),
  "open: an action declaring no targets opens at current only (ZN-L633)": () =>
    action((_, c) => (c as Ctx).open({ target: "pane" }), true, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS),
  // Options without their own targets: an inherited list never widens them.
  "open: an action declaring writes but no targets opens at current only (ZN-L633)": () =>
    action((_, c) => (c as Ctx).open({ target: "pane" }), true, "crm:item", shape(READS), shape(FIELDS), batch(), PARAMS, frozenJson('{"writes":["note"]}') as { writes: readonly string[] }),
  "open: a related record without its model (ZN-L633)": () => opens({ record: undefined }, false, (r) => r.parent),
  "open: a related record under its model": () => opens({ model: "crm:item" }, false, (r) => r.parent),
  "open: a record with a filter (ZN-L633)": () => act((r, ctx) => ctx.open({ record: r, filter: ["note", "=", "x"] }), undefined, undefined, true),
  "open: a bigint in the filter (ZN-L633)": () => opens({ filter: ["parent", "=", 5n] }),
  "open: NaN in the filter (ZN-L633)": () => opens({ filter: ["amount", "=", Number.NaN] }),
  "open: a date object in the filter (ZN-L633)": () => opens({ filter: ["note", "=", new Date(0)] }),
  "open: a symbol key in the filter (ZN-L633)": () => opens({ filter: { and: [], [Symbol("s")]: 1 } }),
  "open: a filter that holds itself (ZN-L633)": () => {
    // Assigned, not pushed: the fixture's own calls run under the patches too.
    const loop: unknown[] = ["note", "="];
    loop[2] = loop;
    return opens({ filter: loop });
  },
};

/** An action run per record whose first record opens `where`, naming itself as `record` when `record`, or what `pick` takes from it. */
function opens(where: Readonly<Record<string, unknown>>, record = false, pick?: (r: Draft) => unknown): unknown {
  let first = true;
  return act((r, ctx) => {
    if (first) ctx.open(pick !== undefined ? { ...where, record: pick(r) } : record ? { ...where, record: r } : where);
    first = false;
  });
}

/** Every call's result or error text, canonical JSON. Call only with every built-in restored. */
function canonical(results: Readonly<Record<string, { ok: unknown } | { error: string }>>): string {
  return stringify(results, (_, v: unknown) => (typeof v === "bigint" ? `${String(v)}n` : v), 1);
}

/** Taken before any patch: `Object.keys` is one of them. */
const CALL_NAMES = Object.keys(CALLS);

function runAll(): Record<string, { ok: unknown } | { error: string }> {
  const out: Record<string, { ok: unknown } | { error: string }> = {};
  const names = CALL_NAMES;
  for (let i = 0; i < names.length; i += 1) {
    const name = names[i] ?? "";
    try {
      out[name] = { ok: (CALLS[name] as () => unknown)() };
    } catch (error) {
      out[name] = { error: error instanceof Error ? `${error.name}: ${error.message}` : "not an Error" };
    }
  }
  return out;
}

// ── The patches: each replaces one built-in and returns what restores it ──

/** Replaces `target[key]` (own or not) with `descriptor`; the restore puts back what was there. */
function swap(target: object, key: PropertyKey, descriptor: PropertyDescriptor): () => void {
  const before = getOwnPropertyDescriptor(target, key);
  defineProperty(target, key, { configurable: true, ...descriptor });
  return () => {
    if (before === undefined) Reflect.deleteProperty(target, key);
    else defineProperty(target, key, before);
  };
}

function method(target: object, key: PropertyKey, fn: (...args: never[]) => unknown): () => void {
  return swap(target, key, { value: fn, writable: true, enumerable: false });
}

const arrayIterator = getPrototypeOf([][Symbol.iterator]()) as object;
const empty = (): unknown => apply(arrayValues, [], []);

const PATCHES: Readonly<Record<string, () => () => void>> = {
  "Array.prototype.map": () => method(Array.prototype, "map", () => []),
  "Array.prototype.push": () => method(Array.prototype, "push", function (this: unknown[]) { return this.length; }),
  "Array.prototype.filter": () => method(Array.prototype, "filter", () => []),
  "Array.prototype.some": () => method(Array.prototype, "some", () => true),
  "Array.prototype.every": () => method(Array.prototype, "every", () => true),
  "Array.prototype.indexOf": () => method(Array.prototype, "indexOf", () => 0),
  "Array.prototype.findIndex": () => method(Array.prototype, "findIndex", () => -1),
  "Array.prototype.splice": () => method(Array.prototype, "splice", () => []),
  "Array.prototype.join": () => method(Array.prototype, "join", () => "forged"),
  "Array.prototype[Symbol.iterator]": () => method(Array.prototype, Symbol.iterator, empty),
  "%ArrayIteratorPrototype%.next": () => method(arrayIterator, "next", () => ({ value: undefined, done: true })),
  "Object.keys": () => method(Object, "keys", () => []),
  "Object.entries": () => method(Object, "entries", () => []),
  "Object.freeze": () => method(Object, "freeze", <T>(o: T): T => o),
  "Object.hasOwn": () => method(Object, "hasOwn", () => true),
  "Object.prototype setter of a field name": () => swap(Object.prototype, "note", { set() {}, enumerable: false }),
  "Object.prototype setter to": () => swap(Object.prototype, "to", { set() {}, enumerable: false }),
  "Object.prototype setter cc": () => swap(Object.prototype, "cc", { set() {}, enumerable: false }),
  "Object.prototype setter bcc": () => swap(Object.prototype, "bcc", { set() {}, enumerable: false }),
  "Object.prototype setter key": () => swap(Object.prototype, "key", { set() {}, enumerable: false }),
  "Object.prototype setter at": () => swap(Object.prototype, "at", { set() {}, enumerable: false }),
  "Object.prototype setter id": () => swap(Object.prototype, "id", { set() {}, enumerable: false }),
  "Object.prototype setter f": () => swap(Object.prototype, "f", { set() {}, enumerable: false }),
  "Object.prototype setter i": () => swap(Object.prototype, "i", { set() {}, enumerable: false }),
  "Object.prototype setter r": () => swap(Object.prototype, "r", { set() {}, enumerable: false }),
  "Object.prototype setter o": () => swap(Object.prototype, "o", { set() {}, enumerable: false }),
  "Object.prototype accessor f giving a forged frame": () =>
    swap(Object.prototype, "f", { set() {}, get: () => ({ length: 2, cols: { id: BigInt64Array.of(1n, 2n), amount: ["999", "999"] }, valid: {} }), enumerable: false }),
  "Object.prototype value w": () => swap(Object.prototype, "w", { value: true, writable: true, enumerable: false }),
  "Object.prototype value of a draft's list changes": () =>
    swap(Object.prototype, "\u0000lines", { value: { added: [{ forged: true }], removed: new Set() }, writable: true, enumerable: false }),
  "Set.prototype.has": () => method(Set.prototype, "has", () => true),
  "Set.prototype.add": () => method(Set.prototype, "add", function (this: unknown) { return this; }),
  "Map.prototype.get": () => method(Map.prototype, "get", () => undefined),
  "Map.prototype.set": () => method(Map.prototype, "set", function (this: unknown) { return this; }),
  "Map.prototype.has": () => method(Map.prototype, "has", () => true),
  "WeakMap.prototype.get": () => method(WeakMap.prototype, "get", () => ({ get: () => function Forged() {} })),
  "WeakMap.prototype.set": () => method(WeakMap.prototype, "set", function (this: unknown) { return this; }),
  "BigInt.prototype.toString": () => method(BigInt.prototype, "toString", () => "666"),
  "Function.prototype.call": () => method(Function.prototype, "call", () => "forged"),
  "String.prototype.indexOf": () => method(String.prototype, "indexOf", () => -1),
  "String.prototype.slice": () => method(String.prototype, "slice", () => "x"),
  "String.prototype.includes": () => method(String.prototype, "includes", () => false),
  "String.prototype.startsWith": () => method(String.prototype, "startsWith", () => false),
  "String.prototype.endsWith": () => method(String.prototype, "endsWith", () => false),
  "String.prototype.codePointAt": () => method(String.prototype, "codePointAt", () => 0x41),
  "String.prototype[Symbol.iterator]": () => method(String.prototype, Symbol.iterator, empty),
  "RegExp.prototype.test": () => method(RegExp.prototype, "test", () => false),
  "JSON.stringify": () => method(JSON, "stringify", () => '"forged"'),
  // ctx.open (#919).
  "Object.getPrototypeOf": () => method(Object, "getPrototypeOf", () => Object.prototype),
  "Object.getOwnPropertySymbols": () => method(Object, "getOwnPropertySymbols", () => []),
  "Object.setPrototypeOf": () => method(Object, "setPrototypeOf", <T>(o: T): T => o),
  "Number.isFinite": () => method(Number, "isFinite", () => true),
  "Set.prototype.delete": () => method(Set.prototype, "delete", () => false),
  "Object.prototype value targets": () => swap(Object.prototype, "targets", { value: ["current", "pane", "new"], writable: true, enumerable: false }),
  "Object.prototype value unique": () => swap(Object.prototype, "unique", { value: ["note"], writable: true, enumerable: false }),
  "Object.prototype setter model": () => swap(Object.prototype, "model", { set() {}, enumerable: false }),
  "Object.prototype setter open": () => swap(Object.prototype, "open", { set() {}, enumerable: false }),
};

const baseline = canonical(runAll());
const runs: { patch: string; out: string }[] = [];
const patchNames = Object.keys(PATCHES);
for (let i = 0; i < patchNames.length; i += 1) {
  const patch = patchNames[i] ?? "";
  const restore = (PATCHES[patch] as () => () => void)();
  let results: Record<string, { ok: unknown } | { error: string }>;
  try {
    results = runAll();
  } finally {
    restore();
  }
  runs.push({ patch, out: canonical(results) });
}
process.stdout.write(stringify({ baseline, runs }));
