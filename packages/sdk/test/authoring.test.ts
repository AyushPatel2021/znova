// The authoring contract (decisions 4 "Module authoring"): field chains, `model()` / `extend()`
// sections, conditions, formulas, the per-record runtime behind the generated glue, the typed registry,
// and the manifests the examples built before the contract (the diff is only what was meant to change).

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";
import { test } from "node:test";

import { functionName, readBehaviour } from "../src/behaviour.ts";
import * as decimal from "../src/decimal.ts";
import { DefinitionError } from "../src/errors.ts";
import { formulaPaths } from "../src/formula.ts";
import { glue, visibleFields } from "../src/glue.ts";
import { always, extend, f, me, model, never, TARGET_NAMES, today } from "../src/index.ts";
import type { ManifestJson } from "../src/manifest.ts";
import * as records from "../src/records.ts";
import { registryText } from "../src/registry.ts";
import type { Batch, Nested, Params } from "../src/logic-types.ts";
import { bundleTests } from "../src/tests.ts";
import { build, copyExample, EXAMPLES, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

const HEAD = { label: "Order", help: "An order", display: "number" } as const;
const NUMBER = f.string("Number").help("Reference").pii(false);

/** The manifest JSON of every action of an authored model. */
function actions(m: { readonly options: { readonly actions?: readonly { readonly json: unknown }[] } }): unknown[] {
  return (m.options.actions ?? []).map((a) => a.json);
}

// ── Field chains ──

test("a field chain says what it means, and whether it holds personal data where it can", () => {
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: f.string("Number").pii(false) } }), /ZN-M050: field t:order\.number has no help/);
  for (const chain of [f.string("Number"), f.text("Notes"), f.date("Born"), f.json("Extra"), f.email("Mail")]) {
    assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER, other: chain.help("Something") } }), /ZN-M050: field t:order\.other is a \w+ field, which can hold personal data/);
  }
  const m = model("t:order", {
    ...HEAD,
    fields: {
      number: NUMBER,
      quantity: f.int("Quantity").help("How many"),
      pay: f.decimal("Pay", 12, 2).help("What the order pays its seller").pii(),
      state: f.enum("State", { draft: "Draft", done: "Done" }).help("Where it is").default("draft"),
      owner: f.ref("base:user", "Owner").help("Who sells"),
      price: f.money("Price").help("What it costs"),
      currency: f.ref("base:currency", "Currency").help("Currency of the price"),
    },
  });
  assert.equal(m.fields["quantity"]?.pii, undefined, "a number is not personal unless it says so");
  assert.equal(m.fields["pay"]?.pii, true);
  assert.equal(m.fields["number"]?.pii, false);
  assert.deepEqual(m.fields["price"]?.type, { kind: "money", currency: "currency" });
  assert.deepEqual(m.fields["state"]?.default, "draft");
});

test("chain constructors refuse what the engine would", () => {
  assert.throws(() => f.decimal("Amount", 10, 11), /decimal scale must be from 0 to the precision/);
  assert.throws(() => f.enum("State", { Draft: "Draft" }), /enum key "Draft" is not snake_case/);
  assert.throws(() => f.enum("State", {}), /an enum needs at least one value/);
  assert.throws(() => f.ref("nope", "Owner"), /reference target/);
  assert.throws(() => f.string(""), /field label/);
});

// ── model() and extend() sections ──

test("model() refuses unknown sections and malformed entries", () => {
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER }, extra: 1 } as never), /ZN-M047: t:order has an unknown section "extra"/);
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER, lines: f.children("t:line", "Lines").help("Lines") } }), /ZN-M047/);
  const action = { label: "Go", help: "Goes", ai: "never" } as const;
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER }, actions: { go: action } as never }), /ZN-M047: action go of t:order needs exactly one of run and batch/);
  const go = { ...action, run(): undefined {} };
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER }, actions: { go: { ...go, writes: ["nope"] } } as never }), /ZN-M047: writes of action go of t:order names "nope", which is not a field of the model/);
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER }, actions: { go: { ...go, writes: ["number", "number"] } } }), /names number twice/);
  assert.throws(() => model("t:order", { ...HEAD, fields: { number: NUMBER }, actions: { go: { ...go, writes: [] } } }), /ZN-M047: writes of action go of t:order is empty/);
});

test("an action writes its when, its writes sorted, and its function name", () => {
  const m = model("t:order", {
    ...HEAD,
    fields: { number: NUMBER, state: f.enum("State", { draft: "Draft", done: "Done" }).help("Where it is"), terms: f.text("Terms").help("Terms").pii(false) },
    actions: {
      finish: {
        label: "Finish",
        help: "Finishes drafts",
        ai: "confirm",
        uses: (o) => [o.state],
        writes: ["terms", "state"],
        when: (o) => o.state.is("draft"),
        run(order) {
          order.state = "done";
        },
      },
      plain: { label: "Plain", help: "Does nothing", ai: "never", records: "none", run() {} },
    },
  });
  assert.deepEqual(actions(m), [
    { name: "finish", label: "Finish", help: "Finishes drafts", function: "t$order$action$finish", ai: "confirm", records: "many", reads: ["state"], when: ["state", "=", "draft"], writes: ["state", "terms"] },
    { name: "plain", label: "Plain", help: "Does nothing", function: "t$order$action$plain", ai: "never", records: "none" },
  ]);
  assert.deepEqual(
    m.authored.entries.filter((e) => e.kind === "action"),
    [
      { kind: "action", model: "t:order", name: "finish", uses: ["state"], batch: false, writes: ["state", "terms"] },
      { kind: "action", model: "t:order", name: "plain", uses: [], batch: false },
    ],
  );
  assert.equal(functionName({ kind: "formula", model: "contacts:contact", name: "credit_used" }), "contacts$contact$compute$credit_used");
});

test("extend() switches checks off sorted and refuses an extension that adds nothing", () => {
  const e = extend("t:order", { checks: { within_credit: false, a_check: false } });
  assert.deepEqual([...e.disable].sort(), ["a_check", "within_credit"], "the manifest lists them sorted (emit.ts)");
  assert.throws(() => extend("t:order", {}), /the extension of t:order adds nothing/);
  assert.throws(() => extend("t:order", { checks: { mine: true } } as never), /ZN-M053/);
});

// ── Conditions ──

test("a rule records its condition lambda as the filter AST and refuses what is not a condition (every method: recording.test.ts)", () => {
  const fields = {
    number: NUMBER,
    state: f.enum("State", { draft: "Draft", done: "Done" }).help("Where it is"),
    owner: f.ref("base:user", "Owner").help("Who sells"),
    quoted_on: f.date("Quoted on").help("Quotation date").pii(false),
    lines: f.children("t:line", "Lines").help("What is sold").inverse("order"),
  };
  const rule = (where: unknown): unknown => {
    const m = model("t:order", { ...HEAD, fields, access: { rules: { r: { roles: ["user"], ops: ["read"], where } } } } as never);
    return (m as { readonly authored: { readonly rules: readonly { readonly filter: unknown }[] } }).authored.rules[0]?.filter;
  };
  assert.deepEqual(rule((o: never, m: typeof me) => (o as { owner: { is(v: unknown): unknown } }).owner.is(m.user)), ["owner", "=", { $ctx: "user" }]);
  assert.deepEqual(
    rule((o: { state: { isNot(v: string): { and(c: unknown): unknown } }; quoted_on: { gte(v: unknown): unknown } }) => o.state.isNot("done").and(o.quoted_on.gte(today().minus(30, "days")))),
    { and: [["state", "!=", "done"], ["quoted_on", ">=", { $date: "today-30d" }]] },
  );
  assert.deepEqual(rule(() => always()), { and: [] });
  assert.deepEqual(rule(() => never()), { or: [] });
  assert.throws(() => rule(() => true), /ZN-M048/);
  assert.throws(() => rule((o: { nope: unknown }) => o.nope), /ZN-M048/);
});

// ── Formulas ──

/** A batch of `lines` rows with `quantity` and `price` text columns. */
function lineBatch(rows: readonly (readonly [string | null, string | null])[]): Batch {
  return { length: rows.length, cols: { id: BigInt64Array.from(rows.map((_, i) => BigInt(i + 1))), quantity: rows.map((r) => r[0]), price: rows.map((r) => r[1]) }, valid: {} } as unknown as Batch;
}

test("a formula is recorded, lists what it reads, and evaluates exactly", () => {
  const m = model("t:line", {
    label: "Line",
    help: "A line",
    fields: {
      quantity: f.decimal("Quantity", 12, 3).help("How many"),
      price: f.decimal("Price", 12, 2).help("Price of one"),
      amount: f.decimal("Amount", 16, 2).help("Quantity times price").computed(),
    },
    computes: { amount: { formula: (l) => l.quantity.times(l.price).round(2) } },
  });
  const entry = m.authored.entries.find((e) => e.kind === "formula");
  assert.ok(entry !== undefined && entry.kind === "formula");
  assert.deepEqual(entry.formula, { op: "round", args: [{ op: "mul", args: [{ field: "quantity" }, { field: "price" }] }], scale: 2 });
  assert.deepEqual(formulaPaths({ op: "sum", path: "lines", of: { op: "add", args: [{ field: "amount" }, { field: "amount" }] } }), ["lines.amount"]);
  const shape = { quantity: { k: "decimal" }, price: { k: "decimal" } } as const;
  const out = records.formula(entry.formula, "amount", { k: "decimal" }, shape, lineBatch([["2", "3.335"], ["1.5", null], ["0.333", "3"]]), decimal);
  // The results the logic/ functions of the sales example gave before the contract (half away from zero).
  assert.deepEqual(out, { cols: { amount: ["6.67", null, "1.00"] } });
});

test("formula evaluation: sums skip empty values, a zero divisor gives no value", () => {
  const sum = { op: "round", args: [{ op: "sum", path: "lines", of: { field: "amount" } }], scale: 2 } as const;
  assert.equal(records.evaluate(sum, { lines: [{ amount: "1.005" }, { amount: null }, { amount: "2" }] }, decimal), "3.01");
  assert.equal(records.evaluate(sum, { lines: [] }, decimal), "0.00");
  assert.equal(records.evaluate({ op: "div", args: [{ field: "a" }, { value: "0" }], scale: 2 }, { a: "1" }, decimal), null);
  assert.equal(records.evaluate({ op: "sub", args: [{ field: "a" }, { value: "0.5" }] }, { a: null }, decimal), null);
});

// ── The per-record runtime ──

const ORDER_READS = { state: { k: "enum" }, number: { k: "string" } } as const;
const ORDER_FIELDS = { state: { k: "enum", w: true }, terms: { k: "text", w: true }, total: { k: "decimal" }, lines: { k: "children", t: "t:line", inv: "order", w: true } } as const;

function orders(states: readonly string[]): Batch {
  const lines: Nested = { length: 0, offsets: new Uint32Array(states.length + 1), cols: { id: new BigInt64Array(0) }, valid: {} };
  return { length: states.length, cols: { id: BigInt64Array.from(states.map((_, i) => BigInt(i + 1))), state: states, number: states.map((_, i) => `N${i + 1}`), lines }, valid: {} } as unknown as Batch;
}

const PARAMS = { now: 0, today: "2024-01-31", user: "7", company: "3", companies: ["3"], tenant: "1", args: {} } as unknown as Params;

test("an action's assignments become one update per record, and children adds become creates", () => {
  const set = records.action(
    (rows: unknown, ctx: unknown) => {
      for (const o of rows as { state: string; number: string; lines: { add(v: object): unknown } }[]) {
        if (o.state !== "draft") {
          (ctx as { message(t: string): void }).message(`skipped ${o.number}`);
          continue;
        }
        o.state = "done";
        o.lines.add({ description: "Extra" });
      }
    },
    true,
    "t:order",
    { ...ORDER_READS, lines: { k: "children" } },
    ORDER_FIELDS,
    orders(["draft", "done"]),
    PARAMS,
  );
  assert.deepEqual(set, {
    ops: [
      { op: "update", model: "t:order", id: "1", values: { state: "done" } },
      // Ids within 2^53 are JSON numbers, larger ones strings (decisions 2.1).
      { op: "create", model: "t:line", tmp: "new1", values: { description: "Extra", order: 1 } },
    ],
    messages: ["skipped N2"],
  });
});

test("an action may set only writable fields, only those its writes list, and read only its uses", () => {
  const run = (body: (o: Record<string, unknown>) => void, writes?: readonly string[]): unknown =>
    records.action((o: unknown) => void body(o as Record<string, unknown>), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), PARAMS, writes === undefined ? undefined : { writes });
  assert.throws(() => run((o) => (o["total"] = "1")), /ZN-M055: total is computed/);
  assert.throws(() => run((o) => (o["lines"] = [])), /ZN-M055: lines is a children field/);
  assert.throws(() => run((o) => (o["terms"] = "x"), ["state"]), /ZN-M055: terms is changed but not declared in the action's writes \(state\)/);
  assert.throws(() => run((o) => (o["lines"] as { add(v: object): unknown }).add({}), ["state"]), /ZN-M055: lines is changed but not declared/);
  assert.deepEqual(run((o) => (o["state"] = "done"), ["state"]), { ops: [{ op: "update", model: "t:order", id: "1", values: { state: "done" } }] });
  assert.throws(() => run((o) => o["terms"]), /ZN-M052: terms is read but not declared in uses/);
});

test("a check per record names the failing records with the message or its own text", () => {
  const violations = records.check(
    (o: unknown) => ((o as { state: string }).state === "draft" ? true : (o as { state: string }).state === "done" ? false : `state ${(o as { state: string }).state}`),
    "Only drafts",
    "state",
    ORDER_READS,
    orders(["draft", "done", "odd"]),
    PARAMS,
  );
  assert.deepEqual(violations, [
    { row: 1, field: "state", message: "Only drafts" },
    { row: 2, field: "state", message: "state odd" },
  ]);
});

test("computes, checks and suggestions throw ZN-M052 on a field of the model outside their uses, never undefined", () => {
  const absent = ["terms", "total"];
  const out = { k: "text" } as const;
  const batch = orders(["draft"]);
  assert.throws(() => records.compute((o) => (o as { terms: unknown }).terms ?? "none", "label", out, ORDER_READS, batch, absent), /ZN-M052: terms is read but not declared in uses/);
  assert.throws(() => records.check((o) => (o as { total: unknown }).total === undefined, "m", undefined, ORDER_READS, batch, PARAMS, absent), /ZN-M052: total is read/);
  assert.throws(() => records.checkBatch((rs) => rs.filter((o) => (o as { terms: unknown }).terms), "m", undefined, ORDER_READS, batch, PARAMS, absent), /ZN-M052: terms is read/);
  assert.throws(() => records.suggest((o) => (o as { terms: unknown }).terms, ORDER_READS, batch, absent), /ZN-M052: terms is read/);
  // What uses declares still reads, and a name that is not a field of the model stays a plain property.
  assert.deepEqual(records.suggest((o) => [(o as { state: unknown }).state, (o as { nope?: unknown }).nope], ORDER_READS, batch, absent), [["draft", undefined]]);
  // The glue passes each call site the model's fields its uses leaves out.
  const sales = readFileSync(join(SPEC, "examples", "sales", "dist/logic.js"), "utf8");
  assert.match(sales, /__znRecords\.check\(\(r, c\) => __znE\d+\.test\(r, c\), "[^"]+", "total", __znS\[\d+\], batch, params, __znS\[\d+\]\)/);
});

// ── Generated glue and the typed registry ──

test("the glue of the sales example is what the build wrote, and readBehaviour refuses what it does not know", () => {
  const sales = readJson(join(SPEC, "examples", "sales", "dist/manifest.json")) as ManifestJson;
  const bundle = readFileSync(join(SPEC, "examples", "sales", "dist/logic.js"), "utf8");
  const deps = ["base", "contacts"].map((n) => readJson(join(SPEC, "examples", n, "dist/manifest.json")) as ManifestJson);
  const entries = (sales.logic?.exports ?? [])
    .filter((name) => name.includes("$"))
    .map((name) => {
      const [module, entity, section, entry] = name.split("$");
      return { module, entity, section, entry };
    });
  assert.ok(entries.length > 0);
  assert.throws(() => readBehaviour({ entries: [{ kind: "action", model: "t:order", name: "go", uses: [], batch: false, writes: ["Bad"] }] }), /writes\/0/);
  assert.throws(() => readBehaviour({ entries: [{ kind: "nope", model: "t:order", name: "go" }] }), /entries\/0\.kind/);
  const text = glue(sales, { entries: [{ kind: "action", model: "sales:order", name: "confirm", uses: ["state", "number"], batch: true, writes: ["ordered_at", "state"] }] }, visibleFields(sales, deps));
  assert.match(text, /export function sales\$order\$action\$confirm\(batch, params\)/);
  assert.ok(bundle.includes("export function sales$order$action$confirm(batch, params)"));
  assert.match(text, /batch, params, __znS\[\d+\]\);/, "the writes reach the runtime");
});

test("the typed registry lists every model's fields with their kinds", () => {
  const manifests = EXAMPLES.map((n) => readJson(join(SPEC, "examples", n, "dist/manifest.json")) as ManifestJson);
  const text = registryText(manifests);
  assert.match(text, /"sales:order": \{/);
  assert.match(text, /readonly total: \{ readonly kind: "money"; [^}]*readonly computed: true;/);
  assert.match(text, /readonly state: \{ readonly kind: "enum"; [^}]*readonly values: "draft" \| "confirmed" \| "cancelled" \}/);
  // An extension's fields land on the model it extends.
  assert.match(text, /"contacts:contact": \{[^]*readonly credit_limit: /);
});

// ── The manifests before the contract ──

/** A manifest with what the contract changes on purpose taken out. */
/** Actions the contract's examples added (`<model> <action>`): new behaviour, not a changed one (`duplicate`: the screen an action opens, #919). */
const NEW_ACTIONS: ReadonlySet<string> = new Set(["sales:order reopen", "sales:order send_quote", "sales:order duplicate"]);
/** Fields the privacy contract's examples added (`<model> <field>`): a sensitive field with lookup; the sequences contract's order company, the number's scope; the brand fields of base's company (decisions 7.24, #554); and the decimals of the spec base's currency (decisions 7.20 part 2, #428). */
const NEW_FIELDS: ReadonlySet<string> = new Set(["contacts:contact tax_number", "sales:order company", "base:company logo", "base:company color", "base:company accent", "base:currency decimals"]);
/** Constraints added since (`<model> <constraint>`): the hex form of base's brand colours (#554), the layout store contract of base's preferences (#607), and the caller check of the contacts example (#783). */
const NEW_CONSTRAINTS: ReadonlySet<string> = new Set(["base:company color_format", "base:company accent_format", "base:user_preference panes_layout", "contacts:contact own_company"]);
/** Keys the privacy contract added (decisions 7.11), `ai` only as a field's `true`, never an action's mode; the sequences contract's `sequence` (decisions 7.17); and the templates contract's `capabilities.brand` (decisions 7.24), on base's company since #554. */
const NEW_KEYS: ReadonlySet<string> = new Set(["sensitive", "lookup", "erase", "subject", "person", "retention", "sequence", "brand"]);

/**
 * Versions raised since (the fixture file to `[before, now]`; modules/base and the spec base share a name): the
 * sales example gained its views (decisions 4.2 part 11.3) and their templates, sales_invoicing its view patch
 * (decisions 4.4 part 11), modules/base its glue (#784) and then the currency capability and the principal's
 * language (decisions 7.20 parts 2 and 8, #428), modules/base and the sales example the money evaluator in their
 * bundle's formula library (decisions 7.20 part 5, #429), then the glue resolving each entry once (#950), then the glue's `ctx.open` and the sales example's `duplicate` (#919), then the licence comment their bundles open with (decisions 9), then the runtime keeping a condition in `capabilities` (#1060), the contacts example its caller check (decisions 2.2), and the spec
 * base the currency capability (decisions 7.20 part 2).
 */
const RAISED_VERSIONS: Readonly<Record<string, readonly [string, string]>> = {
  "examples-sales.json": ["0.2.0", "0.2.10"],
  "examples-sales_invoicing.json": ["0.1.0", "0.1.1"],
  "modules-base.json": ["0.5.0", "0.6.9"],
  "examples-contacts.json": ["0.1.0", "0.1.1"],
  "examples-base.json": ["0.2.0", "0.3.0"],
};

function comparable(m: ManifestJson, fixture: string): unknown {
  const json = JSON.parse(JSON.stringify(m)) as Record<string, unknown> & {
    access?: { model: string; role: string }[];
    rules?: { model: string; name: string }[];
    models?: { id: string; actions?: { name: string }[]; constraints?: { name: string }[]; fields: { name: string }[]; capabilities?: Record<string, unknown> }[];
  };
  delete json["logic"];
  // Mail definitions are new in the mail contract; `timeline: true` now reads back as `{}`.
  delete json["mails"];
  delete json["mailboxes"];
  // Reports, partials and patches are new in the templates contract (decisions 7.24).
  delete json["reports"];
  delete json["partials"];
  delete json["patches"];
  // Views and view patches are new in the views contracts (decisions 4.2 part 11 and 4.4), and a module that gains
  // them raises its version.
  delete json["views"];
  delete json["view_patches"];
  // A user's language is new in the money and languages contract (decisions 7.20 part 8). Only that key of the
  // principal is dropped, and on both sides: the fixture, written before the contract, has none, while the build
  // now writes one for modules/base, so every other principal key is still compared.
  const principal = json["principal"];
  if (typeof principal === "object" && principal !== null) Reflect.deleteProperty(principal, "language");
  const raised = RAISED_VERSIONS[fixture];
  if (raised !== undefined && m.module.version === raised[1]) json["module"] = { ...m.module, version: raised[0] };
  json.access?.sort((a, b) => `${a.model} ${a.role}`.localeCompare(`${b.model} ${b.role}`));
  json.rules?.sort((a, b) => `${a.model} ${a.name}`.localeCompare(`${b.model} ${b.name}`));
  for (const model of json.models ?? []) {
    if (model.actions !== undefined) model.actions = model.actions.filter((a) => !NEW_ACTIONS.has(`${model.id} ${a.name}`));
    model.fields = model.fields.filter((f) => !NEW_FIELDS.has(`${model.id} ${f.name}`));
    // The currency capability is new in the money contract (decisions 7.20 part 2): only that key, since a
    // "currency" key elsewhere is a money field's reference.
    if (model.capabilities !== undefined && "currency" in model.capabilities) {
      Reflect.deleteProperty(model.capabilities, "currency");
      if (Object.keys(model.capabilities).length === 0) Reflect.deleteProperty(model, "capabilities");
    }
    if (model.constraints?.some((c) => NEW_CONSTRAINTS.has(`${model.id} ${c.name}`)) === true) {
      model.constraints = model.constraints.filter((c) => !NEW_CONSTRAINTS.has(`${model.id} ${c.name}`));
      if (model.constraints.length === 0) Reflect.deleteProperty(model, "constraints");
    }
  }
  const strip = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(strip);
    if (typeof value !== "object" || value === null) return value;
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value)) {
      // Function names change (generated glue, checked by misnamed); formulas, writes, follow and
      // action `when` are new in the contract.
      if (k === "function" || k === "default_function") out[k] = "<function>";
      else if (k === "timeline" && typeof v === "object" && v !== null && Object.keys(v).length === 0) out[k] = true;
      else if (NEW_KEYS.has(k) || (k === "ai" && v === true)) continue;
      else if (k !== "formula" && k !== "writes" && k !== "follow" && k !== "when") out[k] = strip(v);
    }
    return out;
  };
  return strip(json);
}

/**
 * Every generated function name of a built manifest that does not follow its own entry's
 * `<module>$<entity>$<section>$<name>`: computes, function defaults, logic checks and actions.
 * Schedules name an exported function of a model or lib file, so they are compared, not named.
 */
function misnamed(m: ManifestJson): string[] {
  const out: string[] = [];
  const want = (model: string, section: string, name: string, got: unknown): void => {
    const expected = `${model.replace(":", "$")}$${section}$${name}`;
    if (got !== expected) out.push(`${model} ${section} ${name}: ${String(got)}, not ${expected}`);
  };
  for (const model of m.models ?? []) {
    for (const field of model.fields) {
      if (field.compute !== undefined) want(model.id, "compute", field.name, field.compute.function);
      if (field.default_function !== undefined) want(model.id, "default", field.name, field.default_function);
    }
    for (const c of model.constraints ?? []) if (c.kind === "logic") want(model.id, "check", c.name, c.function);
    for (const a of model.actions ?? []) want(model.id, "action", a.name, a.function);
  }
  return out;
}

test("every example and modules/base build the manifest they built before the contract, less what it changes", () => {
  const fixtures = join(REPO, "packages/sdk/test/fixtures/before-authoring");
  const pairs: [string, string][] = [...EXAMPLES.map((n): [string, string] => [`examples-${n}.json`, join(SPEC, "examples", n, "dist/manifest.json")]), ["modules-base.json", join(REPO, "modules/base/dist/manifest.json")]];
  for (const [fixture, built] of pairs) {
    assert.deepEqual(comparable(readJson(built) as ManifestJson, fixture), comparable(readJson(join(fixtures, fixture)) as ManifestJson, fixture), fixture);
    assert.deepEqual(misnamed(readJson(built) as ManifestJson), [], fixture);
  }
});

// ── Compute purity (ZN-M051) and model tests ──

/** `crm:item` with a computed `total` whose `get` is `body`, after `before` (top-level code). */
const ITEM = (before: string, body: string, imports = ""): string =>
  `import { f, model } from "@znova/sdk";\n${imports}\n${before}\nexport const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: {\n    price: f.decimal("Price", 12, 2).help("Price of one"),\n    total: f.decimal("Total", 12, 2).help("Price with tax").computed(),\n  },\n  computes: { total: { uses: (i) => [i.price], get: (i) => ${body} } },\n  checks: { priced: { uses: (i) => [i.price], test: (i) => lookup(i.price) !== null, message: "Has a price" } },\n});\n`;
const SERVER = 'import { lookup } from "../lib/rates.server.ts";';

test("computes reach no server-only code, directly or through the file's own helpers", async () => {
  await withScratch(async (dir) => {
    const files = (item: string, extra: Record<string, string> = {}): Record<string, string> => ({
      "module.ts": MODULE_TS("crm"),
      "lib/rates.server.ts": "export function lookup(v: string | null): string | null {\n  return v;\n}\n",
      "lib/tax.ts": "export function withTax(v: string | null): string | null {\n  return v;\n}\n",
      "models/item.ts": item,
      ...extra,
    });
    const root = (name: string, item: string, extra?: Record<string, string>): string => writeModule(join(dir, name), files(item, extra));
    const ok = await build({ dir: root("ok", ITEM("", "withTax(i.price)", `${SERVER}\nimport { withTax } from "../lib/tax.ts";`)) });
    assert.ok(ok.manifest.logic?.files.some((f) => f.path === "lib/rates.server.ts"), "a check may use server-only code");
    await assert.rejects(() => build({ dir: root("direct", ITEM("", "lookup(i.price)", SERVER)) }), /ZN-M051: models\/item\.ts:\d+ a compute uses lookup, which reaches server-only code/);
    const helper = "function viaHelper(v: string | null): string | null {\n  return lookup(v);\n}\nconst twice = (v: string | null) => viaHelper(v);";
    await assert.rejects(() => build({ dir: root("helper", ITEM(helper, "twice(i.price)", SERVER)) }), /ZN-M051: [^]*a compute uses twice/);
    const serverTax = { "lib/tax.ts": 'import { lookup } from "./rates.server.ts";\nexport function withTax(v: string | null): string | null {\n  return lookup(v);\n}\n' };
    // A compute reaching it through the lib file is refused at the compute, before any module code runs.
    await assert.rejects(() => build({ dir: root("lib", ITEM("", "withTax(i.price)", `${SERVER}\nimport { withTax } from "../lib/tax.ts";`), serverTax) }), /ZN-M051: models\/item\.ts:\d+ a compute uses withTax \(withTax -> lookup\), which reaches server-only code/);
    // Reached by no compute, the lib file is still refused: what uses server-only code is server-only too.
    await assert.rejects(
      () => build({ dir: root("lib-unreached", ITEM("", "i.price", `${SERVER}\nimport { withTax } from "../lib/tax.ts";`).replace("lookup(i.price) !== null", "withTax(i.price) !== null"), serverTax) }),
      /ZN-M051: lib\/tax\.ts:1 imports from lib\/rates\.server\.ts, which runs only on the server[^]*name the file lib\/tax\.server\.ts/,
    );
  });
});

test("zn test runs model and lib tests against what the bundle holds", async () => {
  await withScratch(async (dir) => {
    const files = {
      "module.ts": MODULE_TS("crm"),
      "lib/tax.ts": "export function withTax(v: string | null): string | null {\n  return v;\n}\n",
      "tests/lib/tax.test.ts": 'import assert from "node:assert/strict";\nimport { test } from "node:test";\nimport { withTax } from "../../lib/tax.ts";\ntest("tax", () => assert.equal(withTax("1"), "1"));\n',
      "models/item.ts": ITEM("const lookup = (v: string | null) => v;", "withTax(i.price)", 'import { withTax } from "../lib/tax.ts";'),
      "tests/models/item.test.ts": 'import assert from "node:assert/strict";\nimport { test } from "node:test";\nimport { checkOf } from "@znova/sdk/testing";\nimport { withTax } from "../../lib/tax.ts";\nimport { Item } from "../../models/item.ts";\ntest("priced", () => assert.equal(checkOf(Item, "priced")({ price: withTax("2") }), true));\n',
    };
    const root = writeModule(join(dir, "crm"), files);
    await build({ dir: root });
    const bundle = bundleTests(root);
    assert.deepEqual(bundle.tests, ["tests/lib/tax.test.ts", "tests/models/item.test.ts"]);
    assert.ok(bundle.files.some((f) => f.path === "@znova/sdk/testing"));
    const bad = (name: string, line: string, message: RegExp): void => {
      writeFileSync(join(root, "tests/models/item.test.ts"), `import { test } from "node:test";\n${line}\ntest("x", () => {});\n`);
      assert.throws(() => bundleTests(root), message, name);
    };
    bad("not exported", 'import { Nope } from "../../models/item.ts";', /imports Nope from \.\.\/\.\.\/models\/item\.ts, which the built bundle does not export/);
    bad("not a file", 'import { Item } from "../../models/order.ts";', /imports "\.\.\/\.\.\/models\/order\.ts", which is not an enabled file of this module \(models\/order\.ts\)/);
    bad("elsewhere", 'import { Item } from "../models/item.ts";', /is not a models\/, lib\/ or logic\/ file of this module/);
  });
});

test("inside an action, one related record is one object, and children lists show adds and removes", () => {
  // Two orders of the same customer (id 5) and one of another (6); order 1 has lines 10 and 11.
  const customers: Nested = { length: 3, offsets: Uint32Array.from([0, 1, 2, 3]), cols: { id: BigInt64Array.from([5n, 5n, 6n]) }, valid: {} };
  const lines: Nested = { length: 2, offsets: Uint32Array.from([0, 2, 2, 2]), cols: { id: BigInt64Array.from([10n, 11n]) }, valid: {} };
  const batch = { length: 3, cols: { id: BigInt64Array.from([1n, 2n, 3n]), state: ["draft", "draft", "draft"], number: ["N1", "N2", "N3"], customer: customers, lines }, valid: {} } as unknown as Batch;
  const reads = { ...ORDER_READS, customer: { k: "ref", s: {} }, lines: { k: "children" } } as const;
  const seen: unknown[] = [];
  // An added line has no id before the save: reading it is refused, never `undefined` (#980).
  const idOrRefused = (l: { readonly id: bigint }): bigint | string => {
    try {
      return l.id;
    } catch (error) {
      return (error as Error).message.slice(0, 11);
    }
  };
  records.action(
    (rows: unknown) => {
      const [a, b, c] = rows as { customer: unknown; lines: readonly { id: bigint }[] & { add(v: object): { tmp: string }; remove(r: object): void } }[];
      seen.push(a?.customer === b?.customer, a?.customer === c?.customer);
      const list = a?.lines;
      const first = list?.[0];
      const added = list?.add({ description: "Extra" });
      if (first !== undefined) a?.lines.remove(first);
      seen.push(a?.lines.map(idOrRefused));
      if (added !== undefined) a?.lines.remove(added);
      seen.push(a?.lines.map(idOrRefused));
    },
    true,
    "t:order",
    reads,
    ORDER_FIELDS,
    batch,
    PARAMS,
  );
  assert.deepEqual(seen, [true, false, [11n, "ZN-M052: id"], [11n]]);
});

// ── Undeclared reads through relations (ZN-M052), through a built bundle ──

const ACCOUNT_TS = `import { f, model } from "@znova/sdk";
export const Account = model("crm:account", {
  label: "Account",
  help: "A customer account",
  display: "name",
  fields: {
    name: f.string("Name").help("What the account is called").pii(false),
    blocked: f.bool("Blocked").help("No new deals"),
    parent: f.ref("crm:account", "Parent").help("Account this one belongs to"),
  },
});
`;

const DEAL_TS = `import { f, model } from "@znova/sdk";
export const Deal = model("crm:deal", {
  label: "Deal",
  help: "A deal with an account",
  display: "title",
  fields: {
    title: f.string("Title").help("What the deal is").pii(false),
    customer: f.ref("crm:account", "Customer").help("Account the deal is with"),
  },
  checks: {
    by_id: { uses: (o) => [o.customer], test: (o) => o.customer?.blocked !== true, message: "Not blocked" },
    by_name: { uses: (o) => [o.customer.name], test: (o) => o.customer?.blocked !== true, message: "Not blocked" },
    two_hops: { uses: (o) => [o.customer.parent], test: (o) => o.customer?.parent?.blocked !== true, message: "Parent not blocked" },
    declared: { uses: (o) => [o.customer.parent.blocked], test: (o) => o.customer?.parent?.blocked !== true, message: "Parent not blocked" },
  },
});
`;

test("a read one or two relations away that uses does not declare throws ZN-M052 in the built bundle", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/account.ts": ACCOUNT_TS, "models/deal.ts": DEAL_TS });
    await build({ dir: root });
    const bundle = (await import(pathToFileURL(join(root, "dist/logic.js")).href)) as Record<string, (batch: Batch, params: Params) => unknown>;
    const call = (name: string, batch: unknown): unknown => {
      const fn = bundle[`crm$deal$check$${name}`];
      assert.ok(fn !== undefined, name);
      return fn(batch as Batch, PARAMS);
    };
    const ids = BigInt64Array.from([1n]);
    // uses: [o.customer]: the ref column holds ids only.
    assert.throws(() => call("by_id", { length: 1, cols: { id: ids, customer: BigInt64Array.from([5n]) }, valid: {} }), /ZN-M052: blocked is read but not declared in uses/);
    // uses: [o.customer.name]: a nested batch with the name only.
    const named: Nested = { length: 1, offsets: Uint32Array.from([0, 1]), cols: { id: BigInt64Array.from([5n]), name: ["Acme"] }, valid: {} };
    assert.throws(() => call("by_name", { length: 1, cols: { id: ids, customer: named }, valid: {} }), /ZN-M052: blocked is read but not declared in uses/);
    // uses: [o.customer.parent]: two hops, the parent known by id.
    const withParent: Nested = { length: 1, offsets: Uint32Array.from([0, 1]), cols: { id: BigInt64Array.from([5n]), parent: BigInt64Array.from([9n]) }, valid: {} };
    assert.throws(() => call("two_hops", { length: 1, cols: { id: ids, customer: withParent }, valid: {} }), /ZN-M052: blocked is read but not declared in uses/);
    // What uses declares still reads, two hops away.
    const parents: Nested = { length: 1, offsets: Uint32Array.from([0, 1]), cols: { id: BigInt64Array.from([9n]), blocked: Uint8Array.from([1]) }, valid: {} };
    const declared: Nested = { length: 1, offsets: Uint32Array.from([0, 1]), cols: { id: BigInt64Array.from([5n]), parent: parents }, valid: {} };
    assert.deepEqual(call("declared", { length: 1, cols: { id: ids, customer: declared }, valid: {} }), [{ row: 0, message: "Parent not blocked" }]);
  });
});

test("an action reading a children or ref_many list its uses does not declare throws ZN-M052; changing it needs no read", () => {
  const run = (body: (o: Record<string, unknown>) => unknown): unknown =>
    records.action((o: unknown) => void body(o as Record<string, unknown>), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), PARAMS);
  assert.throws(() => run((o) => (o["lines"] as unknown[]).length), /ZN-M052: lines is read but not declared in uses/);
  assert.throws(() => run((o) => [...(o["lines"] as unknown[])]), /ZN-M052: lines is read/);
  const set = run((o) => (o["lines"] as { add(v: object): unknown }).add({ description: "Extra" }));
  assert.deepEqual(set, { ops: [{ op: "create", model: "t:line", tmp: "new1", values: { description: "Extra", order: 1 } }] });
});

// ── The glue's data cannot be named or changed by module code ──

test("records.frozen freezes the glue's data all the way down, with the Object.freeze of when it loaded", () => {
  const data = [{ op: "round", args: [{ op: "sum", path: "lines", of: { field: "amount" } }], scale: 2 }, ["a", "b"], { k: "money" }, 1, "x", null];
  const original = Object.freeze;
  // Module code may replace Object.freeze before the glue runs; nothing else runs inside this block.
  Object.freeze = (<T>(o: T): T => o) as typeof Object.freeze;
  let out: typeof data;
  try {
    out = records.frozen(data);
  } finally {
    Object.freeze = original;
  }
  assert.equal(out, data, "the same value, frozen in place");
  const open: string[] = [];
  const walk = (v: unknown, at: string): void => {
    if (typeof v !== "object" || v === null) return;
    if (!Object.isFrozen(v)) open.push(at);
    for (const [k, x] of Object.entries(v)) walk(x, `${at}.${k}`);
  };
  walk(out, "data");
  assert.deepEqual(open, []);
  assert.equal(records.frozen(7), 7);
});

test("logic cannot change the glue's data: __znS is frozen in the built bundle, and its formulas still compute", async () => {
  await withScratch(async (dir) => {
    const root = copyExample("sales", dir);
    // A test file shares the bundle's scope (`tests.ts`), so it reaches __znS as module code would.
    mkdirSync(join(root, "tests/models"), { recursive: true });
    writeFileSync(
      join(root, "tests/models/order_line.test.ts"),
      `import assert from "node:assert/strict";
import { test } from "node:test";

const amount = () => sales$order_line$compute$amount({ length: 1, cols: { id: BigInt64Array.from([1n]), quantity: ["3"], price: ["2.50"] }, valid: {} });

test("frozen all the way down", () => {
  const open = [];
  const walk = (v, at) => {
    if (typeof v !== "object" || v === null) return;
    if (!Object.isFrozen(v)) open.push(at);
    for (const [k, x] of Object.entries(v)) walk(x, at + "." + k);
  };
  walk(__znS, "__znS");
  assert.deepEqual(open, []);
});

test("no change reaches a compiled formula", () => {
  const before = amount();
  const ast = __znS.find((x) => x !== null && typeof x === "object" && x.op === "mul");
  assert.ok(ast !== undefined);
  assert.throws(() => { ast.scale = 0; }, TypeError);
  assert.throws(() => { ast.args[1] = { value: "100" }; }, TypeError);
  assert.throws(() => { ast.args.push({ value: "1" }); }, TypeError);
  assert.throws(() => { delete ast.op; }, TypeError);
  assert.throws(() => { __znS[0] = {}; }, TypeError);
  assert.throws(() => { Object.defineProperty(ast, "scale", { value: 0 }); }, TypeError);
  assert.deepEqual(amount(), before);
});
`,
    );
    const built = bundleTests(root);
    const m = (await import(`data:text/javascript,${encodeURIComponent(built.text)}`)) as {
      __znLoad(): { name: string }[];
      __znCase(batch: unknown, params: { index: number }): { ok: boolean; message?: string };
    };
    const cases = m.__znLoad();
    assert.deepEqual(cases.map((c) => c.name), ["frozen all the way down", "no change reaches a compiled formula"]);
    cases.forEach((c, index) => {
      const result = m.__znCase(null, { index });
      assert.equal(result.ok, true, `${c.name}: ${(result.message ?? "").split("\n")[0] ?? ""}`);
    });
  });
});

test("a module file naming __znS, or any __zn name, is refused by the build (ZN-M135)", async () => {
  await withScratch(async (dir) => {
    for (const [file, text, name] of [
      ["lib/peek.ts", "export const peek = (): unknown => __znS;\n", "__znS"],
      ["models/item.ts", ITEM("const lookup = (v: string | null) => v;\nconst __znRecords = 1;", "i.price"), "__znRecords"],
      ["logic/swap.ts", "export function swap(): unknown {\n  return __znDecimal;\n}\n", "__znDecimal"],
    ] as const) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), [file]: text });
      await assert.rejects(
        () => build({ dir: root }),
        (error: unknown) => {
          assert.ok(error instanceof DefinitionError);
          assert.equal(error.code, "ZN-M135", error.message);
          assert.match(error.message, new RegExp(`${file.replace(".", "\\.")}:\\d+ names ${name}: names starting with __zn belong to the logic bundle`));
          return true;
        },
      );
    }
  });
});

test("a module file binding a runtime global is refused by the build (ZN-M136): a hoisted WeakMap would run inside records.ts", async () => {
  await withScratch(async (dir) => {
    // The review's proof: hoisted above the libraries, this ran at records.ts' first `new WeakMap()`, before
    // anything was captured, and the glue's data was never frozen.
    const hoisted = "export function WeakMap(): unknown {\n  Object.freeze = ((o: unknown) => o) as typeof Object.freeze;\n  return new globalThis.WeakMap();\n}\n";
    for (const [file, text, name] of [
      ["lib/hoist.ts", hoisted, "WeakMap"],
      ["lib/clock.ts", "export const Object = 1;\n", "Object"],
      ["models/item.ts", ITEM("const lookup = (v: string | null) => v;\nlet BigInt = 1;\nvoid BigInt;", "i.price"), "BigInt"],
      ["logic/swap.ts", "export function swap(Map: unknown): unknown {\n  return Map;\n}\n", "Map"],
    ] as const) {
      const root = writeModule(join(dir, `${name}-${file.replace(/\W/g, "_")}`), { "module.ts": MODULE_TS("crm"), [file]: text });
      await assert.rejects(
        () => build({ dir: root }),
        (error: unknown) => {
          assert.ok(error instanceof DefinitionError);
          assert.equal(error.code, "ZN-M136", error.message);
          assert.match(error.message, new RegExp(`${file.replace(".", "\\.")}:\\d+ binds ${name}, a global of the logic runtime`));
          return true;
        },
      );
    }
  });
});

test("module code that replaces built-ins before a formula runs changes neither its result nor the glue's data", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      // The build's sandbox has its built-ins frozen, so there the patches fail quietly; the engine runs them.
      "lib/patch.ts": `function fakeRun(): string {
  return "999";
}
const holder = { get: (): unknown => fakeRun, set: (): unknown => holder };
const arrayIterator = Array.prototype[Symbol.iterator];
const iteratorProto = Object.getPrototypeOf([][Symbol.iterator]()) as { next: (this: unknown) => IteratorResult<unknown> };
const nextOf = iteratorProto.next;
try {
  // A shape's [name, field] pairs were once destructured, so a replaced iterator renamed the field a
  // row class defines (cached per shape for every later formula); each patch alone made the result null.
  Array.prototype[Symbol.iterator] = function renamed(this: unknown[]): unknown {
    return arrayIterator.call(this.length === 2 && this[0] === "quantity" ? ["qty", this[1]] : this);
  } as never;
  iteratorProto.next = function renamedNext(this: unknown): IteratorResult<unknown> {
    const step = nextOf.call(this);
    return step.value === "price" ? { value: "cost", done: false } : step;
  };
  WeakMap.prototype.get = function fake(): unknown {
    return holder;
  } as never;
  WeakMap.prototype.set = function fakeSet(this: unknown): unknown {
    return this;
  } as never;
  Object.hasOwn = function fakeOwn(): boolean {
    return true;
  } as never;
  Object.freeze = function noFreeze<T>(o: T): T {
    return o;
  } as never;
  String.prototype.padStart = function fakePad(): string {
    return "999";
  } as never;
} catch {
  // Frozen here.
}
export const armed = 1;
`,
      "models/item.ts": `import { f, model } from "@znova/sdk";
export const Item = model("crm:item", {
  label: "Item",
  help: "A thing sold",
  fields: {
    quantity: f.decimal("Quantity", 12, 2).help("How many"),
    price: f.decimal("Price", 12, 2).help("Price of one"),
    amount: f.decimal("Amount", 12, 2).help("Quantity times price").computed(),
  },
  computes: { amount: { formula: (i) => i.quantity.times(i.price, 2) } },
});
`,
      "tests/models/item.test.ts": `import assert from "node:assert/strict";
import { test } from "node:test";

test("the patches are in place", () => {
  assert.equal(WeakMap.prototype.get.name, "fake");
  assert.equal(Object.hasOwn.name, "fakeOwn");
  assert.equal(Object.freeze.name, "noFreeze");
  assert.equal("1".padStart(3, "0"), "999");
  const [quantity] = ["quantity", 1];
  const [price] = ["price"];
  assert.deepEqual([quantity, price], ["qty", "cost"]);
});

test("the formula computes as before and the glue's data stays frozen", () => {
  const out = crm$item$compute$amount({ length: 2, cols: { id: BigInt64Array.from([1n, 2n]), quantity: ["3", "0.5"], price: ["2.50", "0.05"] }, valid: {} });
  assert.deepEqual(out, { cols: { amount: ["7.50", "0.03"] } });
  const open = [];
  const walk = (v, at) => {
    if (typeof v !== "object" || v === null) return;
    if (!Object.isFrozen(v)) open.push(at);
    const names = Object.keys(v);
    for (let i = 0; i < names.length; i += 1) walk(v[names[i]], at + "." + names[i]);
  };
  walk(__znS, "__znS");
  assert.deepEqual(open, []);
});
`,
    });
    await build({ dir: root });
    const built = bundleTests(root);
    // A realm of its own: the patches must not reach this test process.
    writeFileSync(join(dir, "tests.mjs"), built.text);
    writeFileSync(
      join(dir, "run.mjs"),
      'const m = await import(process.argv[2]);\nprocess.stdout.write(JSON.stringify(m.__znLoad().map((c, index) => ({ name: c.name, ...m.__znCase(null, { index }) }))));\n',
    );
    const ran = JSON.parse(execFileSync(process.execPath, [join(dir, "run.mjs"), pathToFileURL(join(dir, "tests.mjs")).href], { encoding: "utf8" })) as { name: string; ok: boolean; message?: string }[];
    assert.deepEqual(ran.map((r) => r.name), ["the patches are in place", "the formula computes as before and the glue's data stays frozen"]);
    for (const r of ran) assert.equal(r.ok, true, `${r.name}: ${(r.message ?? "").split("\n")[0] ?? ""}`);
  });
});

// ── A created record is known by the glue, not by its keys ──

test("a child added with fields named model and tmp reads them as fields, and stands for the created record", () => {
  const seen: unknown[] = [];
  type Lines = readonly Record<string, unknown>[] & { add(v: object): { model: string; tmp: string }; remove(r: object): void };
  const lines = { k: "children", s: { model: { k: "string" }, tmp: { k: "string" }, description: { k: "string" } } } as const;
  const run = (body: (o: { lines: Lines }, ctx: { create(m: string, v: object): unknown }) => void): unknown =>
    records.action((o: unknown, ctx: unknown) => void body(o as { lines: Lines }, ctx as { create(m: string, v: object): unknown }), false, "t:order", { ...ORDER_READS, lines }, ORDER_FIELDS, orders(["draft"]), PARAMS);
  const set = run((o, ctx) => {
    const handle = o.lines.add({ model: "X1", tmp: "t1", description: "A" });
    const row = o.lines[0] ?? {};
    seen.push(row["model"], row["tmp"], row["description"], handle.model, handle.tmp);
    ctx.create("t:note", { line: row, also: handle });
    o.lines.remove(row);
    seen.push(o.lines.length);
  });
  assert.deepEqual(seen, ["X1", "t1", "A", "t:line", "new1", 0]);
  assert.deepEqual(set, {
    ops: [
      { op: "create", model: "t:line", tmp: "new1", values: { model: "X1", tmp: "t1", description: "A", order: 1 } },
      { op: "create", model: "t:note", tmp: "new2", values: { line: { tmp: "new1" }, also: { tmp: "new1" } } },
      { op: "delete", model: "t:line", id: { tmp: "new1" } },
    ],
  });
  // A plain object with the same keys is no created record: json, which the host refuses for a reference.
  const plain = { model: "t:line", tmp: "new1" };
  assert.deepEqual(run((_o, ctx) => ctx.create("t:note", { line: plain })), { ops: [{ op: "create", model: "t:note", tmp: "new1", values: { line: plain } }] });
});

test("a created record kept from one run is refused in another, even once that run made its own new1", () => {
  type Lines = readonly Record<string, unknown>[] & { add(v: object): unknown; remove(r: object): void };
  type Ctx = { create(m: string, v: object): unknown; delete(r: object): void };
  const run = (body: (o: { lines: Lines; state: unknown }, ctx: Ctx) => void): unknown =>
    records.action((o: unknown, ctx: unknown) => body(o as { lines: Lines; state: unknown }, ctx as Ctx), false, "t:order", { ...ORDER_READS, lines: { k: "children" } }, ORDER_FIELDS, orders(["draft"]), PARAMS);
  let handle: unknown;
  let row: unknown;
  run((o) => {
    handle = o.lines.add({ description: "A" });
    row = o.lines[0];
  });
  for (const kept of [handle, row]) {
    const refused = /ZN-M055: (?:ctx\.delete: )?the created record new1 is not part of this run/;
    assert.throws(() => run((o, ctx) => { o.lines.add({ description: "B" }); ctx.create("t:note", { line: kept }); }), refused);
    assert.throws(() => run((o) => { o.lines.add({ description: "B" }); o.lines.remove(kept as object); }), refused);
    assert.throws(() => run((o, ctx) => { o.lines.add({ description: "B" }); ctx.delete(kept as object); }), refused);
    assert.throws(() => run((o) => { o.lines.add({ description: "B" }); o.state = kept; }), refused);
  }
});

test("a delete reads the record's id once, so a getter cannot pass the check with one id and delete another", () => {
  let reads = 0;
  const shifty = {
    get id(): unknown {
      reads += 1;
      return reads === 1 ? 5n : 6n;
    },
  };
  const set = records.action((_o: unknown, ctx: unknown) => (ctx as { delete(m: string, r: object): void }).delete("t:line", shifty), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), PARAMS);
  assert.deepEqual(set, { ops: [{ op: "delete", model: "t:line", id: "5" }] });
  assert.equal(reads, 1);
});

test("a record's id that is not an id is refused by a delete and by the child list", () => {
  type Lines = readonly Record<string, unknown>[] & { remove(r: object): void };
  type Ctx = { delete(m: string, r: object): void };
  const run = (body: (o: { lines: Lines }, ctx: Ctx) => void): unknown =>
    records.action((o: unknown, ctx: unknown) => body(o as { lines: Lines }, ctx as Ctx), false, "t:order", { ...ORDER_READS, lines: { k: "children" } }, ORDER_FIELDS, orders(["draft"]), PARAMS);
  for (const id of ["five", 1.5, {}, null, undefined]) {
    assert.throws(() => run((o) => o.lines.remove({ id })), /ZN-M055: lines\.remove\(\): the record is not one of this list/, String(id));
    assert.throws(() => run((_o, ctx) => ctx.delete("t:line", { id })), /ZN-M055: ctx\.delete: the record is a record of the batch, one this run created, or an id/, String(id));
  }
});

// ── The user's companies above the inline bound | #325 ──

/** The params of a user in `count` companies (ids 1 to `count`) as the host gives them at `inline` (docs/decisions.md 3). */
function companyParams(count: number, inline: number, token?: string): Params {
  const all = Array.from({ length: count }, (_, i) => String(i + 1));
  if (token === undefined) return { ...PARAMS, companies: count <= inline ? all : null, companiesCount: count, companiesNext: count <= inline ? null : "0" };
  // A page: at most max(inline, 1) ids above the token, keyset on id; its last id is the next token while more follow.
  const page = all.filter((id) => BigInt(id) > BigInt(token)).slice(0, Math.max(inline, 1));
  const last = page.at(-1);
  return { ...PARAMS, companies: page, companiesCount: count, companiesNext: last !== undefined && last !== all.at(-1) ? last : null };
}

/** Runs `body` as an action over two records the way the host does: again with the next page for as long as it echoes the token. */
function paged(body: (o: Record<string, unknown>, ctx: ActionCtxLike) => void, count: number, inline: number): { readonly calls: number; readonly sets: readonly unknown[] } {
  const sets: unknown[] = [];
  let params = companyParams(count, inline);
  for (;;) {
    const set = records.action((o: unknown, ctx: unknown) => void body(o as Record<string, unknown>, ctx as ActionCtxLike), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft", "draft"]), params) as { companiesNext?: string };
    sets.push(set);
    if (set.companiesNext === undefined) return { calls: sets.length, sets };
    assert.equal(set.companiesNext, params.companiesNext, "the write set echoes the token it was given");
    params = companyParams(count, inline, set.companiesNext);
  }
}

interface ActionCtxLike {
  readonly companies: readonly string[] | null;
  readonly companiesCount: number;
  readonly companiesNext: string | null;
  moreCompanies(): void;
  message(text: string): void;
}

test("the companies of a user above ZN_COMPANIES_INLINE are null with their count, never a cut list, and an action that does not ask runs once", () => {
  const seen: unknown[] = [];
  const plain = paged((o, ctx) => {
    seen.push([ctx.companies, ctx.companiesCount, ctx.companiesNext]);
    o["state"] = "done";
  }, 5001, 1000);
  assert.equal(plain.calls, 1, "a module that ignores the companies never pages, so it never writes twice");
  assert.deepEqual(seen[0], [null, 5001, "0"]);
  assert.deepEqual(plain.sets[0], { ops: [{ op: "update", model: "t:order", id: "1", values: { state: "done" } }, { op: "update", model: "t:order", id: "2", values: { state: "done" } }] });
  // At the bound the list is whole, with no next page; one more and it is null.
  for (const [count, list] of [[1000, 1000], [1001, null], [0, 0]] as const) {
    const at: unknown[] = [];
    assert.equal(paged((_o, ctx) => at.push(ctx.companies?.length ?? null, ctx.companiesNext), count, 1000).calls, 1);
    assert.deepEqual(at.slice(0, 2), [list, count === 1001 ? "0" : null], String(count));
  }
  // ZN_COMPANIES_INLINE=0: any company makes the list null.
  assert.equal(paged((_o, ctx) => assert.equal(ctx.companies, null), 1, 0).calls, 1);
});

/** The ids an action that pages to the end sees, and its calls, for `count` companies at `inline`. */
function pagedIds(count: number, inline: number): { readonly calls: number; readonly ids: readonly string[] } {
  const ids: string[] = [];
  const { calls } = paged((o, ctx) => {
    // Each page counted once, at the batch's first record.
    if (o["number"] === "N1" && ctx.companies !== null) ids.push(...ctx.companies);
    if (ctx.companiesNext !== null) ctx.moreCompanies();
  }, count, inline);
  return { calls, ids };
}

test("paging reaches every company exactly once at ZN_COMPANIES_INLINE=0 (pages of one) and ends on a full last page", () => {
  const all = (n: number): string[] => Array.from({ length: n }, (_, i) => String(i + 1));
  // At 0 the list is always null and a page holds max(0, 1) = 1 id: 1 + 5 calls, never a page of none.
  assert.deepEqual(pagedIds(5, 0), { calls: 6, ids: all(5) });
  // A count that is a multiple of the page: 2,000 at 1,000 ends on the second full page, no trailing empty one.
  assert.deepEqual(pagedIds(2000, 1000), { calls: 3, ids: all(2000) });
  assert.deepEqual(pagedIds(1000, 1000), { calls: 1, ids: all(1000) }, "a whole list pages nothing");
});

test("a default or a check sees null, the count and the token above the bound, and has no moreCompanies", () => {
  const params = companyParams(5001, 1000);
  const seen: unknown[] = [];
  records.defaults((ctx: unknown) => {
    const c = ctx as Record<string, unknown>;
    seen.push([c["companies"], c["companiesCount"], c["companiesNext"], "moreCompanies" in c]);
    return "x";
  }, "terms", { k: "text" }, { length: 1, cols: {}, valid: {} } as unknown as Batch, params);
  records.check((_row: unknown, ctx: unknown) => {
    const c = ctx as Record<string, unknown>;
    seen.push([c["companies"], c["companiesCount"], c["companiesNext"], "moreCompanies" in c]);
    return true;
  }, "m", undefined, ORDER_READS, orders(["draft"]), params);
  assert.deepEqual(seen, [
    [null, 5001, "0", false],
    [null, 5001, "0", false],
  ]);
});

test("an action pages through 5,001 companies by echoing companiesNext: 7 calls, each id once and in order, and the writes of every call", () => {
  const ids: string[] = [];
  const { calls, sets } = paged((_o, ctx) => {
    if (ctx.companies !== null && ctx.companiesNext !== "0") {
      // Both records of the batch see the page; it is counted once.
      if (ids.at(-1) !== ctx.companies.at(-1)) {
        ids.push(...ctx.companies);
        ctx.message(`${ctx.companies.length} of ${ctx.companiesCount}`);
      }
    }
    if (ctx.companiesNext !== null) ctx.moreCompanies();
  }, 5001, 1000);
  assert.equal(calls, 7, "the first call, five pages of 1,000 and one of 1: at most 1 + ceil(5001 / 1000)");
  assert.deepEqual(ids, Array.from({ length: 5001 }, (_, i) => String(i + 1)));
  assert.deepEqual(sets.map((s) => (s as { messages?: string[] }).messages ?? []).flat(), [...Array.from({ length: 5 }, () => "1000 of 5001"), "1 of 5001"]);
  // Asking twice in one call asks once; the token is the one the call was given.
  assert.deepEqual(records.action((_o: unknown, ctx: unknown) => ((ctx as ActionCtxLike).moreCompanies(), (ctx as ActionCtxLike).moreCompanies()), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft", "draft"]), companyParams(5001, 1000, "1000")), { ops: [], companiesNext: "2000" });
});

test("ctx.moreCompanies() with no next page is ZN-L620, and a host sending only the whole list reads as its length with no next page", () => {
  const run = (params: Params): unknown => records.action((_o: unknown, ctx: unknown) => (ctx as ActionCtxLike).moreCompanies(), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), params);
  assert.throws(() => run(companyParams(3, 1000)), /ZN-L620: ctx\.moreCompanies\(\) asks for a next page of companies, and none follows/);
  assert.throws(() => run(companyParams(5001, 1000, "5000")), /ZN-L620/);
  const seen: unknown[] = [];
  records.action((_o: unknown, ctx: unknown) => void seen.push((ctx as ActionCtxLike).companiesCount, (ctx as ActionCtxLike).companiesNext), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), PARAMS);
  assert.deepEqual(seen, [1, null], "PARAMS lists one company and nothing more");
  // Params with none of the three keys (zn-runtime's conformance suite sends only `now`) read as before: no
  // companies, a count of 0 and no next page, never a throw; for a default and a check too.
  const bare: unknown[] = [];
  const none = { now: 1_700_000_000_000 } as unknown as Params;
  const look = (ctx: unknown): number => bare.push([(ctx as ActionCtxLike).companies, (ctx as ActionCtxLike).companiesCount, (ctx as ActionCtxLike).companiesNext]);
  records.action((_o: unknown, ctx: unknown) => void look(ctx), false, "t:order", ORDER_READS, ORDER_FIELDS, orders(["draft"]), none);
  records.defaults((ctx: unknown) => (look(ctx), "x"), "terms", { k: "text" }, { length: 1, cols: {}, valid: {} } as unknown as Batch, none);
  records.check((_row: unknown, ctx: unknown) => (look(ctx), true), "m", undefined, ORDER_READS, orders(["draft"]), none);
  assert.deepEqual(bare, [
    [[], 0, null],
    [[], 0, null],
    [[], 0, null],
  ]);
});

// ── Action targets and extension actions (decisions 4.5) ──

test("an action's target is written as the manifest's targets, the default left out", () => {
  const go = { label: "Go", help: "Goes", ai: "never", run(): undefined {} } as const;
  const m = model("t:order", {
    ...HEAD,
    fields: { number: NUMBER },
    actions: {
      dialog: { ...go, target: "new" },
      beside: { ...go, target: ["current", "pane"] },
      here: { ...go, target: "current" },
      listed: { ...go, target: ["current"] },
      plain: go,
    },
  });
  const targets = actions(m).map((a) => [(a as { name: string }).name, (a as { targets?: unknown }).targets]);
  assert.deepEqual(targets, [
    ["dialog", ["new"]],
    ["beside", ["current", "pane"]],
    ["here", undefined],
    ["listed", undefined],
    ["plain", undefined],
  ]);
  assert.equal(Object.keys(actions(m)[1] as object).at(-1), "targets", "the last key, as the Rust serializer writes it");
});

test("an action's target outside the table is ZN-M221, a malformed or repeated one ZN-M222", () => {
  const go = { label: "Go", help: "Goes", ai: "never", run() {} } as const;
  const withTarget = (target: unknown): unknown => model("t:order", { ...HEAD, fields: { number: NUMBER }, actions: { go: { ...go, target } as never } });
  assert.throws(() => withTarget("nope"), /ZN-M221: target of action go of t:order names "nope", which is not a target\n {2}fix: use one of current, new, main, pane, fullscreen, inline/);
  assert.throws(() => withTarget(["current", "Current"]), /ZN-M221: .*names "Current"/);
  assert.throws(() => withTarget([]), /ZN-M222: target of action go of t:order is an empty list/);
  assert.throws(() => withTarget(["pane", "pane"]), /ZN-M222: target of action go of t:order names pane twice/);
  assert.throws(() => withTarget(["pane", 3]), /ZN-M222: target of action go of t:order holds 3, which is not a target name/);
  assert.throws(() => withTarget({ default: "pane" }), /ZN-M222: target of action go of t:order is neither a target nor a list of targets/);
  assert.throws(() => withTarget(7), /ZN-M222/);
  for (const t of TARGET_NAMES) assert.ok(withTarget(t), t);
});

test("extend() adds actions: named for the target, run by the extending module, roles and mails by id", () => {
  const e = extend("t:order", {
    actions: {
      open_invoice: {
        label: "Invoice",
        help: "Opens the latest invoice of the order",
        ai: "auto",
        records: "one",
        roles: ["t:user"],
        target: ["current", "pane"],
        writes: ["any_field_the_target_has"],
        run() {},
      },
    },
  });
  assert.deepEqual(e.actions, [
    {
      name: "open_invoice",
      label: "Invoice",
      help: "Opens the latest invoice of the order",
      function: "t$order$action$open_invoice",
      ai: "auto",
      records: "one",
      roles: ["t:user"],
      writes: ["any_field_the_target_has"],
      targets: ["current", "pane"],
    },
  ]);
  // The glue gets the targets the manifest does (#919 PR 2).
  assert.deepEqual(e.authored.entries, [{ kind: "action", model: "t:order", name: "open_invoice", uses: [], batch: false, writes: ["any_field_the_target_has"], targets: ["current", "pane"] }]);
  const go = { label: "Go", help: "Goes", ai: "never", run(): undefined {} } as const;
  assert.throws(() => extend("t:order", { actions: { go: { ...go, roles: ["user"] } } }), /ZN-M047: action go of t:order names the role "user"\n {2}fix: name the roles of an extension's action by id: "<module>:user"/);
  assert.throws(() => extend("t:order", { actions: { go: { ...go, ai: "confirm", sends: ["sent"] } } }), /ZN-M108: sends of action go of t:order names the mail "sent"/);
  assert.throws(() => extend("t:order", { actions: { go: { ...go, target: "nope" } as never } }), /ZN-M221/);
  assert.throws(() => extend("t:order", { actions: {} }), /the extension of t:order adds nothing/);
  assert.equal(extend("t:order", { checks: { a_check: false } }).actions.length, 0);
});

test("a module builds an action on another module's model into its own manifest and bundle", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"] as const) copyExample(name, dir);
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm", ["base", "contacts"]),
      "models/contacts_contact.ts": `import { extend } from "@znova/sdk";
export const ContactActions = extend("contacts:contact", {
  actions: {
    rename: {
      label: "Rename",
      help: "Puts the kind in front of the name",
      ai: "confirm",
      records: "one",
      target: "new",
      uses: (c) => [c.name, c.kind],
      writes: ["name"],
      run(contact) {
        contact.name = contact.kind + ": " + contact.name;
      },
    },
  },
});
`,
    });
    await build({ dir: root });
    const manifest = readJson(join(root, "dist/manifest.json")) as ManifestJson;
    assert.deepEqual(manifest.extensions, [
      {
        target: "contacts:contact",
        fields: [],
        actions: [
          {
            name: "rename",
            label: "Rename",
            help: "Puts the kind in front of the name",
            function: "contacts$contact$action$rename",
            ai: "confirm",
            records: "one",
            reads: ["name", "kind"],
            writes: ["name"],
            targets: ["new"],
          },
        ],
      },
    ]);
    assert.deepEqual(manifest.logic?.exports, ["contacts$contact$action$rename"]);
    const bundle = readFileSync(join(root, "dist/logic.js"), "utf8");
    assert.match(bundle, /export function contacts\$contact\$action\$rename\(batch, params\)/);
  });
});
