// ZN-M111: a `get` compute that is only arithmetic on its `uses` is hinted to be a `formula`. The hint is an
// allowlist over the syntax tree (`src/arithmetic.ts`), conservative by design, and a warning only.

import assert from "node:assert/strict";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { build } from "../src/build.ts";
import { main } from "../src/cli/build.ts";
import { checkModuleFiles, readSources } from "../src/shadow.ts";
import { MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const HEAD = 'import { f, model } from "@znova/sdk";\nimport { add, div, mul, round, sub } from "@znova/sdk/decimal";\n';

/** A `model()` file whose computed `total` has `entry` as its compute (fields a, b, c, qty, price). */
const FILE = (entry: string, head = HEAD): string =>
  `${head}export const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: {\n    a: f.decimal("A", 12, 2).help("a"),\n    b: f.decimal("B", 12, 2).help("b"),\n    qty: f.int("Qty").help("q"),\n    total: f.decimal("Total", 12, 2).help("t").computed(),\n  },\n  computes: { total: ${entry} },\n});\n`;

/** The formulas hinted in each source (one per hint), in one parser run. */
async function hinted(sources: readonly string[]): Promise<string[][]> {
  const read = await readSources(new Map(sources.map((text, i) => [`f${i}.ts`, text])));
  return sources.map((_, i) => (read.hints.get(`f${i}.ts`) ?? []).map((h) => `${h.field}: ${h.formula}`));
}

test("a get that is only arithmetic on its uses is hinted, with the formula it would be", async () => {
  const cases: [string, string][] = [
    ["{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }", "total: (o) => o.a.plus(o.b)"],
    ["{ uses: (o) => [o.a, o.b], get: (o) => { return mul(o.a, o.b, 2); } }", "total: (o) => o.a.times(o.b, 2)"],
    ["{ uses: (o) => [o.a, o.b], get(r) { return round(mul(r.a, sub(r.b, '1'), 4, 'half_even'), 2); } }", 'total: (r) => r.a.times(r.b.minus("1"), 4, "half_even").round(2)'],
    ["{ uses: (o) => [o.a], get: function (o) { return div(o.a, '3', 2, 'down'); } }", 'total: (o) => o.a.div("3", 2, "down")'],
    ["{ uses: (o) => [o.a, o.qty], get: (o) => (o.qty + 1) * o.qty - 2 * o.qty }", "total: (o) => o.qty.plus(1).times(o.qty).minus(o.qty.times(2))"],
    ["{ uses: (o) => [o.a], get: (o) => add('0.5', o.a) }", 'total: (o) => o.a.plus("0.5")'],
    // Deeper uses paths are allowed beside the fields the expression reads.
    ["{ uses: (o) => [o.a, o.b, o.qty], get: (o) => sub(o.a, o.b) }", "total: (o) => o.a.minus(o.b)"],
  ];
  const found = await hinted(cases.map(([entry]) => FILE(entry)));
  assert.deepEqual(found, cases.map(([, formula]) => [formula]));
});

test("a get that is anything more than that arithmetic is not hinted", async () => {
  const entries = [
    // A call that is not a decimal helper, or a method call.
    "{ uses: (o) => [o.a], get: (o) => withTax(o.a) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, String(o.a)) }",
    "{ uses: (o) => [o.a], get: (o) => o.a.toFixed(2) }",
    // Statements: a loop, an if, a second statement, a declaration.
    "{ uses: (o) => [o.a], get: (o) => { let t = '0'; for (const x of [o.a]) t = add(t, x); return t; } }",
    "{ uses: (o) => [o.a], get: (o) => { if (o.a === null) return null; return add(o.a, o.a); } }",
    "{ uses: (o) => [o.a], get: (o) => { const x = add(o.a, o.a); return x; } }",
    "{ uses: (o) => [o.a], get: (o) => o.a === null ? null : add(o.a, o.a) }",
    "{ uses: (o) => [o.a, o.b], get: (o) => o.a ?? o.b }",
    // String work and templates.
    "{ uses: (o) => [o.a], get: (o) => `${o.a}0` }",
    "{ uses: (o) => [o.a], get: (o) => o.a + 'x' }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, 'abc') }",
    // A read outside uses, a ref read, a deeper path, a computed key, an unknown parameter.
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.a.b) }",
    "{ uses: (o) => [o.a.b], get: (o) => add(o.a.b, o.a.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o['a']) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, x.a) }",
    // A division operator has no equal formula; a literal on the left of a minus, two literals, a bare read.
    "{ uses: (o) => [o.qty], get: (o) => o.qty / 2 }",
    "{ uses: (o) => [o.qty], get: (o) => 1 - o.qty }",
    "{ uses: (o) => [o.qty], get: (o) => 1 + 2 }",
    "{ uses: (o) => [o.a], get: (o) => o.a }",
    // A scale or mode the formula cannot take.
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 256) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 2, 'bankers') }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, scale) }",
    "{ uses: (o) => [o.a], get: (o) => mul(o.a, o.a) }",
    // A field named like a member of a formula value (ZN-M093).
    "{ uses: (o) => [o.plus], get: (o) => add(o.plus, o.plus) }",
    // Another shape of entry: a formula, extra keys, a spread, a lambda that is async, with two parameters or a default.
    "{ formula: (o) => o.a.plus(o.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.a), extra: 1 }",
    "{ uses: (o) => [o.a], get: async (o) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: (o, c) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: (o = {}) => add(o.a, o.a) }",
    "{ uses: (o) => [...x], get: (o) => add(o.a, o.a) }",
    "{ uses: uses, get: (o) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: add2 }",
    // A parameter named like a helper.
    "{ uses: (add) => [add.a], get: (add) => add(add.a, add.a) }",
  ];
  const found = await hinted(entries.map((entry) => FILE(entry)));
  assert.deepEqual(found, entries.map(() => []));
});

test("the helpers count only as plain imports from @znova/sdk/decimal, and only inside model() or extend()", async () => {
  const entry = "{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }";
  const found = await hinted([
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport { add as plus } from "@znova/sdk/decimal";\nconst add = (a: string, b: string) => a + b;\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport { add } from "./mine.ts";\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport type { add } from "@znova/sdk/decimal";\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport * as d from "@znova/sdk/decimal";\n'),
    FILE(entry, 'import { f } from "@znova/sdk";\nimport { add } from "@znova/sdk/decimal";\nconst model = (id: string, x: unknown) => x;\n'),
    `${HEAD}const spec = { computes: { total: ${entry} } };\nexport default spec;\n`,
    FILE(entry).replace("model(", "other("),
  ]);
  assert.deepEqual(found, found.map(() => []));
  const [plain] = await hinted([FILE(entry)]);
  assert.deepEqual(plain, ["total: (o) => o.a.plus(o.b)"]);
});

test("a file with a ZN-M092 finding gets no hint, and the hint does not change what the check settles", async () => {
  await withScratch(async (dir) => {
    const text = FILE("{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }");
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/item.ts": text });
    const checked = await checkModuleFiles(root);
    assert.ok(checked.hashes.has("models/item.ts"));
    assert.equal(checked.warnings.length, 1);
    const shadowed = await readSources(new Map([["x.ts", `${text}\nconst today = 1;\n`]]));
    assert.ok(shadowed.found.get("x.ts") !== undefined);
    assert.equal(shadowed.hints.size, 0);
  });
});

test("the build reports the warning on stderr, and writes the same manifest and exits 0 as without it", async () => {
  await withScratch(async (dir) => {
    const arithmetic = "{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }";
    const plain = "{ uses: (o) => [o.a, o.b], get: (o) => withTax(o.a, o.b) }";
    const helpers = { "lib/tax.ts": "export function withTax(a: string | null, b: string | null): string | null {\n  return a ?? b;\n}\n" };
    const withTax = (text: string): string => text.replace(HEAD, `${HEAD}import { withTax } from "../lib/tax.ts";\n`);
    const flagged = writeModule(join(dir, "one", "crm"), { "module.ts": MODULE_TS("crm"), "models/item.ts": FILE(arithmetic) });
    const quiet = writeModule(join(dir, "two", "crm"), { "module.ts": MODULE_TS("crm"), "models/item.ts": withTax(FILE(plain)), ...helpers });
    const one = await build({ dir: flagged });
    const two = await build({ dir: quiet });
    assert.equal(two.warnings.length, 0);
    assert.equal(one.warnings.length, 1);
    assert.match(one.warnings[0] ?? "", /^ZN-M111: models\/item\.ts:\d+ warning: total is only arithmetic on its uses; write it as a formula so it runs in SQL.*total: \{ formula: \(o\) => o\.a\.plus\(o\.b\) \}/);
    // Same model, same manifest apart from the logic the other one carries.
    assert.deepEqual({ ...one.manifest, logic: undefined }, { ...two.manifest, logic: undefined });

    const err: string[] = [];
    const out: string[] = [];
    const realErr = process.stderr.write;
    const realOut = process.stdout.write;
    process.stderr.write = ((chunk: string) => (err.push(String(chunk)), true)) as typeof process.stderr.write;
    process.stdout.write = ((chunk: string) => (out.push(String(chunk)), true)) as typeof process.stdout.write;
    let code: number;
    try {
      code = await main([flagged, "--frozen"]);
    } finally {
      process.stderr.write = realErr;
      process.stdout.write = realOut;
    }
    assert.equal(code, 0);
    assert.match(err.join(""), /^zn-build: ZN-M111: models\/item\.ts:\d+ warning: total is only arithmetic/);
    assert.ok(!out.join("").includes("ZN-M111"));
  });
});
