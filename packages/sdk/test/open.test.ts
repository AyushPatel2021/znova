// The screen an action opens (#919 PR 2; decisions 2.2 and 4.5): `ctx.open(where)` writes the write set's
// `open` with the action's declared targets, which the glue passes in one frozen options object; the glue
// refuses inside the logic engine what it can judge (ZN-L633), and the host checks the rest.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { readBehaviour } from "../src/behaviour.ts";
import { glue, visibleFields } from "../src/glue.ts";
import type { Batch, Params } from "../src/logic-types.ts";
import type { ManifestJson } from "../src/manifest.ts";
import * as records from "../src/records.ts";
import { build, MODULE_TS, readJson, withScratch, writeModule } from "./helpers.ts";

const READS = { state: { k: "enum" }, customer: { k: "ref" } } as const;
const FIELDS = { state: { k: "enum", w: true } } as const;
const PARAMS = { now: 0, today: "2024-01-31", user: "7", company: "3", companies: ["3"], tenant: "1", args: {} } as unknown as Params;
/** Orders 4 and 5, of customers 8 and 9. */
const TWO = { length: 2, cols: { id: BigInt64Array.from([4n, 5n]), state: ["draft", "draft"], customer: BigInt64Array.from([8n, 9n]) }, valid: {} } as unknown as Batch;

interface Order {
  readonly id: bigint;
  readonly customer: { readonly id: bigint };
}

interface Ctx {
  open(where: unknown): void;
  create(model: string, values: object): unknown;
}

/** Runs one batch action over orders 4 and 5 of `t:order`, whose targets are `targets` (left out: none declared). */
function run(body: (orders: readonly Order[], ctx: Ctx) => void, targets?: readonly string[]): unknown {
  return records.action((rs: unknown, c: unknown) => body(rs as Order[], c as Ctx), true, "t:order", READS, FIELDS, TWO, PARAMS, targets === undefined ? undefined : { targets });
}

test("ctx.open writes open: the model always, a record's id, a created record's label, a filter, a view and a target", () => {
  const BESIDE = ["current", "pane"];
  assert.deepEqual(run((os, ctx) => ctx.open({ record: os[1] }), BESIDE), { ops: [], open: { model: "t:order", id: 5 } });
  // An id, a view and a declared target; the default model is the action's own.
  assert.deepEqual(run((_, ctx) => ctx.open({ record: 9_007_199_254_740_993n, view: "t:order_form", target: "pane" }), BESIDE), {
    ops: [],
    open: { model: "t:order", id: "9007199254740993", view: "t:order_form", target: "pane" },
  });
  // A record this run created opens under its own model, as its tmp label.
  assert.deepEqual(run((_, ctx) => ctx.open({ record: ctx.create("t:invoice", {}) })), {
    ops: [{ op: "create", model: "t:invoice", tmp: "new1", values: {} }],
    open: { model: "t:invoice", id: { tmp: "new1" } },
  });
  assert.deepEqual(run((_, ctx) => ctx.open({ model: "t:invoice", record: ctx.create("t:invoice", {}) })), {
    ops: [{ op: "create", model: "t:invoice", tmp: "new1", values: {} }],
    open: { model: "t:invoice", id: { tmp: "new1" } },
  });
  // Another model's list under a filter, copied as given; the list alone; a key left undefined counts as left out.
  const filter = { and: [["state", "in", ["draft", "sent"]], { not: ["customer.name", "starts_with", "A"] }, ["total", ">=", 10.5]] };
  assert.deepEqual(run((_, ctx) => ctx.open({ model: "t:invoice", filter })), { ops: [], open: { model: "t:invoice", filter } });
  assert.deepEqual(run((_, ctx) => ctx.open({ record: undefined, filter: ["state", "=", null] })), { ops: [], open: { model: "t:order", filter: ["state", "=", null] } });
  assert.deepEqual(run((_, ctx) => ctx.open({})), { ops: [], open: { model: "t:order" } });
  assert.deepEqual(run((_, ctx) => ctx.open({ target: "current" })), { ops: [], open: { model: "t:order", target: "current" } }, "an action declaring none allows current");
  // The copy is what was checked: changing the filter after the call changes nothing.
  const later: unknown[] = ["state", "=", "draft"];
  const set = run((_, ctx) => {
    ctx.open({ filter: later });
    later[2] = "sent";
  }) as { open: { filter: unknown } };
  assert.deepEqual(set.open.filter, ["state", "=", "draft"]);
  // No open, no key.
  assert.deepEqual(run(() => {}), { ops: [] });
});

test("ctx.open refuses a second call, an undeclared target, a record with a filter and a filter that is not JSON data (ZN-L633)", () => {
  const refused = (body: (orders: readonly Order[], ctx: Ctx) => void, message: RegExp, targets?: readonly string[]): void => {
    assert.throws(() => run(body, targets), (error: unknown) => {
      assert.ok(error instanceof Error);
      assert.match(error.message, /^ZN-L633: ctx\.open: /);
      assert.match(error.message, message);
      return true;
    });
  };
  // 1. One screen per run, also over several records of a per-record run.
  refused((os, ctx) => {
    ctx.open({ record: os[0] });
    ctx.open({ record: os[1] });
  }, /a run opens one screen, and this one already did \(a run over several records opens one: open it from batch\)/);
  const perRecord = (o: unknown, c: unknown): void => (c as Ctx).open({ record: o });
  assert.throws(() => records.action(perRecord, false, "t:order", READS, FIELDS, TWO, PARAMS), /^Error: ZN-L633: ctx\.open: a run opens one screen/);
  // 2. A target outside the declared list, an unknown word included; none declared allows only current.
  refused((_, ctx) => ctx.open({ target: "new" }), /target "new" is not one of the action's targets \(current, pane\)/, ["current", "pane"]);
  refused((_, ctx) => ctx.open({ target: "Pane" }), /target "Pane" is not one of the action's targets \(current, pane\)/, ["current", "pane"]);
  refused((_, ctx) => ctx.open({ target: "pane" }), /target "pane" is not one of the action's targets \(current\)/);
  refused((_, ctx) => ctx.open({ target: "current" }), /target "current" is not one of the action's targets \(new\)/, ["new"]);
  // 3. A record and a filter together.
  refused((os, ctx) => ctx.open({ record: os[0], filter: ["state", "=", "draft"] }), /give a record or a filter, not both/);
  // 4. A filter that is not plain JSON data, named by its place and never by its value.
  const loop: unknown[] = ["state", "="];
  loop[2] = loop;
  const notJson: readonly [unknown, RegExp][] = [
    [["customer", "=", 4n], /filter\/2 is a bigint, which JSON cannot hold: write an id as a number or as its decimal text/],
    [["total", ">", Number.POSITIVE_INFINITY], /filter\/2 is Infinity, which JSON cannot hold/],
    [["total", ">", undefined], /filter\/2 is undefined, not JSON data/],
    [{ and: [() => true] }, /filter\.and\/0 is a function, not JSON data/],
    [["placed", ">", new Date(0)], /filter\/2 is not a plain object/],
    // A key is shown only when it is a plain name: any other may be a record's own text.
    [{ "ann@example.com": 1n }, /filter\.\* is a bigint/],
    [{ and: [], [Symbol("hidden")]: 1 }, /filter has a symbol key, not JSON data/],
    [loop, /filter\/2 holds itself/],
    ["state = draft", /filter is the filter JSON: an object, or a \[path, op, value\] list/],
  ];
  for (const [filter, message] of notJson) refused((_, ctx) => ctx.open({ filter }), message);
  // The rest of a malformed call.
  refused((_, ctx) => ctx.open("t:order"), /give an object: \{ model\?, record\? or filter\?, view\?, target\? \}/);
  refused((_, ctx) => ctx.open({ model: 3 }), /model is a string/);
  // A blank name is refused here, never left for the host to refuse as a broken contract (ZN-L604).
  for (const key of ["model", "view", "target"]) {
    for (const blank of ["", " ", "\t\n", "\u00a0\u0085\u3000"]) {
      refused((_, ctx) => ctx.open({ [key]: blank }), new RegExp(`${key} is blank: give its name, or leave the key out`));
      refused((_, ctx) => ctx.open({ record: 4n, [key]: blank }), new RegExp(`${key} is blank`));
    }
  }
  refused((_, ctx) => ctx.open({ screen: "x" }), /unknown key "screen": use model, record, filter, view or target/);
  refused((_, ctx) => ctx.open({ record: 4 }), /the record is a record of the batch, one this run created, or an id \(bigint\)/);
  refused((_, ctx) => ctx.open({ model: "t:order", record: ctx.create("t:invoice", {}) }), /the created record new1 is a t:invoice, not a t:order/);
});

test("the glue passes writes, sends and targets as one options object, only the keys declared", () => {
  const order = { id: "t:order", label: "Order", help: "h", fields: [{ name: "state", label: "State", help: "h", type: { kind: "string", max: 10 } }] };
  const manifest = { module: { name: "t" }, models: [order] } as unknown as ManifestJson;
  const visible = visibleFields(manifest, []);
  const text = (extra: object): string => glue(manifest, { entries: [{ kind: "action", model: "t:order", name: "go", uses: [], batch: false, ...extra }] }, visible);
  const options = (glued: string): unknown => {
    const data = JSON.parse(JSON.parse(/__znRecords\.frozenJson\((".*")\);/.exec(glued)?.[1] ?? '""') as string) as unknown[];
    const at = /batch, params, __znS\[(\d+)\]\);/.exec(glued)?.[1];
    return at === undefined ? undefined : data[Number(at)];
  };
  assert.equal(options(text({})), undefined, "nothing declared, no options");
  assert.match(text({}), /, batch, params\);/);
  assert.deepEqual(options(text({ targets: ["current", "pane"] })), { targets: ["current", "pane"] });
  assert.deepEqual(options(text({ writes: ["state"], sends: ["t:sent"], targets: ["new"] })), { writes: ["state"], sends: ["t:sent"], targets: ["new"] });
  assert.deepEqual(options(text({ sends: ["t:sent"] })), { sends: ["t:sent"] });
});

test("readBehaviour reads an action's targets: names of the table, at least one, each once", () => {
  const entry = { kind: "action", model: "t:order", name: "go", uses: [], batch: false };
  assert.deepEqual(readBehaviour({ entries: [{ ...entry, targets: ["current", "pane"] }] }).entries[0], { ...entry, targets: ["current", "pane"] });
  assert.deepEqual(readBehaviour({ entries: [entry] }).entries[0], entry);
  const cases: readonly [unknown, RegExp][] = [
    [[], /entries\/0\.targets\n/],
    ["pane", /entries\/0\.targets\n/],
    [["pane", "pane"], /entries\/0\.targets\/1\n/],
    [["Current"], /entries\/0\.targets\/0\n/],
    [["current", 3], /entries\/0\.targets\/1\n/],
  ];
  for (const [targets, message] of cases) assert.throws(() => readBehaviour({ entries: [{ ...entry, targets }] }), message, JSON.stringify(targets));
  // Another entry kind takes no targets.
  assert.throws(() => readBehaviour({ entries: [{ kind: "default", model: "t:order", name: "state", targets: ["new"] }] }), /entries\/0 has unknown key targets/);
});

test("a built bundle's action opens the screen its target list allows, and refuses another target inside the engine", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": `import { f, model } from "@znova/sdk";
export const Lead = model("crm:lead", {
  label: "Lead",
  help: "A possible sale",
  fields: { title: f.string("Title").help("What it is about").pii(false) },
  actions: {
    copy: {
      label: "Copy",
      help: "Makes a copy and opens it",
      ai: "confirm",
      records: "one",
      target: ["current", "new"],
      uses: (l) => [l.title],
      batch(leads, ctx) {
        const lead = leads[0];
        if (lead === undefined) return;
        const made = ctx.create("crm:lead", { title: lead.title + " (copy)" });
        ctx.open(ctx.args.where === "pane" ? { record: made, target: "pane" } : { record: made, target: "new" });
      },
      params: { where: f.string("Where").help("Where it opens").pii(false) },
    },
    list: {
      label: "List",
      help: "Opens the leads with the same title",
      ai: "auto",
      records: "one",
      uses: (l) => [l.title],
      run(lead, ctx) {
        ctx.open({ filter: ["title", "=", lead.title ?? ""] });
      },
    },
  },
});
`,
    });
    await build({ dir: root });
    const manifest = readJson(join(root, "dist/manifest.json")) as ManifestJson;
    const actions = manifest.models?.[0]?.actions ?? [];
    assert.deepEqual(actions.map((a) => [a.name, a.targets]), [["copy", ["current", "new"]], ["list", undefined]]);
    const text = readFileSync(join(root, "dist/logic.js"), "utf8");
    const bundle = (await import(`data:text/javascript,${encodeURIComponent(text)}`)) as Record<string, (batch: Batch, params: Params) => unknown>;
    const one = { length: 1, cols: { id: BigInt64Array.from([7n]), title: ["Roof"] }, valid: {} } as unknown as Batch;
    const params = (where: string): Params => ({ ...PARAMS, args: { where } }) as unknown as Params;
    assert.deepEqual(bundle["crm$lead$action$copy"]?.(one, params("new")), {
      ops: [{ op: "create", model: "crm:lead", tmp: "new1", values: { title: "Roof (copy)" } }],
      open: { model: "crm:lead", id: { tmp: "new1" }, target: "new" },
    });
    assert.throws(() => bundle["crm$lead$action$copy"]?.(one, params("pane")), /^Error: ZN-L633: ctx\.open: target "pane" is not one of the action's targets \(current, new\)/);
    assert.deepEqual(bundle["crm$lead$action$list"]?.(one, PARAMS), { ops: [], open: { model: "crm:lead", filter: ["title", "=", "Roof"] } });
  });
});

test("a record opens under its own model: a batch record or a created one under theirs, any other only under the model named (ZN-L633)", () => {
  const refused = (body: (orders: readonly Order[], ctx: Ctx) => void, message: RegExp): void =>
    assert.throws(() => run(body), (error: unknown) => error instanceof Error && error.message.startsWith("ZN-L633: ctx.open: ") && message.test(error.message));
  const NAME = /the record is not one of the batch or one this run created, so name its model: \{ model, record \}/;
  // A related record carries only its id: opening it under the action's model would open another order.
  refused((os, ctx) => ctx.open({ record: os[0]?.customer }), NAME);
  assert.deepEqual(run((os, ctx) => ctx.open({ model: "t:contact", record: os[0]?.customer })), { ops: [], open: { model: "t:contact", id: 8 } });
  // Any other object with an id, and a record of another run's batch, alike.
  refused((_, ctx) => ctx.open({ record: { id: 4n } }), NAME);
  assert.deepEqual(run((_, ctx) => ctx.open({ model: "t:line", record: { id: 4n } })), { ops: [], open: { model: "t:line", id: 4 } });
  let kept: Order | undefined;
  run((os) => {
    kept = os[0];
  });
  refused((_, ctx) => ctx.open({ record: kept }), NAME);
  // A record of this run's batch is of the action's model; naming another is refused, naming it is the same.
  refused((os, ctx) => ctx.open({ model: "t:invoice", record: os[0] }), /a record of the batch is a t:order, not a t:invoice/);
  refused((os, ctx) => ctx.open({ model: "SO-0001", record: os[0] }), /a record of the batch is a t:order, not of the model named$/);
  assert.deepEqual(run((os, ctx) => ctx.open({ model: "t:order", record: os[0] })), { ops: [], open: { model: "t:order", id: 4 } });
  // An id opens under the model named, else the action's.
  assert.deepEqual(run((_, ctx) => ctx.open({ model: "t:contact", record: 8n })), { ops: [], open: { model: "t:contact", id: 8 } });
});

test("a filter nests at most MAX_OPEN_FILTER_DEPTH levels, what the host's write set parse reads (ZN-L633 past it)", () => {
  assert.equal(records.MAX_OPEN_FILTER_DEPTH, 125);
  const nested = (levels: number): unknown => {
    let filter: unknown = ["state", "=", "draft"];
    for (let i = 1; i < levels; i += 1) filter = { not: filter };
    return filter;
  };
  const deepest = nested(records.MAX_OPEN_FILTER_DEPTH);
  assert.deepEqual(run((_, ctx) => ctx.open({ filter: deepest })), { ops: [], open: { model: "t:order", filter: deepest } });
  // The write set the host parses: its root and open, then the filter's levels, within serde_json's 127.
  const text = JSON.stringify(run((_, ctx) => ctx.open({ filter: deepest })));
  let depth = 0;
  let most = 0;
  for (const c of text) {
    if (c === "{" || c === "[") most = Math.max(most, (depth += 1));
    else if (c === "}" || c === "]") depth -= 1;
  }
  assert.equal(most, 127);
  assert.throws(() => run((_, ctx) => ctx.open({ filter: nested(records.MAX_OPEN_FILTER_DEPTH + 1) })), /^Error: ZN-L633: ctx\.open: filter(\.not)+ nests a list or an object deeper than 125 levels, past what the host reads/);
});
