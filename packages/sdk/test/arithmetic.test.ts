// ZN-M111: a `get` compute that is only decimal arithmetic on its `uses` is hinted to be a `formula`. The
// hint is an allowlist over the syntax tree (`src/arithmetic.ts`), confirmed against the manifest,
// conservative by design, bounded, and a warning only.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { type ArithmeticHint, arithmeticWarnings, MAX_HINT_DEPTH, MAX_HINT_FORMULA_CHARS, MAX_HINTS, resultScale } from "../src/arithmetic.ts";
import { main, warningText } from "../src/cli/build.ts";
import type { BuildWarning } from "../src/errors.ts";
import type { FormulaJson } from "../src/formula.ts";
import type { FieldJson, ManifestJson } from "../src/manifest.ts";
import { checkModuleFiles, readFolders, readSources } from "../src/shadow.ts";
import { build, MODULE_TS, REPO, withScratch, writeModule } from "./helpers.ts";

const HEAD = 'import { f, model } from "@znova/sdk";\nimport { add, div, mul, round, sub } from "@znova/sdk/decimal";\n';

/** A `model()` file whose computed `total` has `entry` as its compute; the `get` is on line 13. */
const FILE = (entry: string, head = HEAD): string =>
  `${head}export const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: {\n    a: f.decimal("A", 12, 2).help("a"),\n    b: f.decimal("B", 12, 2).help("b"),\n    c: f.decimal("C", 12, 4).help("c"),\n    qty: f.int("Qty").help("q"),\n    total: f.decimal("Total", 12, 2).help("t").computed(),\n  },\n  computes: { total: ${entry} },\n});\n`;

const fixture = (name: string): string => new URL(`./fixtures/shadow/${name}.ts`, import.meta.url).pathname;

/** The hints of each source, in one parser run. */
async function hintsOf(sources: readonly string[]): Promise<ArithmeticHint[][]> {
  const read = await readSources(new Map(sources.map((text, i) => [`f${i}.ts`, text])));
  return sources.map((_, i) => read.hints.hints.filter((h) => h.file === `f${i}.ts`));
}

/** The formulas hinted in each source (`field: formula`), in one parser run. */
async function hinted(sources: readonly string[]): Promise<string[][]> {
  return (await hintsOf(sources)).map((hints) => hints.map((h) => `${h.field}: ${h.formula}`));
}

test("a get that is only decimal helpers on its uses is hinted, with the formula, the model and the fields it reads", async () => {
  const cases: [string, string, string[]][] = [
    ["{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }", "(o) => o.a.plus(o.b)", ["a", "b"]],
    ["{ uses: (o) => [o.a, o.b], get: (o) => { return mul(o.a, o.b, 2); } }", "(o) => o.a.times(o.b, 2)", ["a", "b"]],
    ["{ uses: (o) => [o.a, o.b], get(r) { return round(mul(r.a, sub(r.b, '1'), 4, 'half_even'), 2); } }", '(r) => r.a.times(r.b.minus("1"), 4, "half_even").round(2)', ["a", "b"]],
    ["{ uses: (o) => [o.a], get: function (o) { return div(o.a, '3', 2, 'down'); } }", '(o) => o.a.div("3", 2, "down")', ["a"]],
    ["{ uses: (o) => [o.a], get: (o) => add('0.5', o.a) }", '(o) => o.a.plus("0.5")', ["a"]],
    ["{ uses: (o) => [o.a, o.b], get: (o) => (add((o.b), o.a)) }", "(o) => o.b.plus(o.a)", ["b", "a"]],
    // A deeper uses path is allowed beside the fields the expression reads.
    ["{ uses: (o) => [o.a, o.b, o.p.rate], get: (o) => sub(o.a, o.b) }", "(o) => o.a.minus(o.b)", ["a", "b"]],
  ];
  const found = await hintsOf(cases.map(([entry]) => FILE(entry)));
  assert.deepEqual(
    found,
    cases.map(([, formula, reads], i) => [{ file: `f${i}.ts`, line: 13, model: "crm:item", field: "total", formula, reads }]),
  );
});

test("a get that is anything more than decimal helpers is not hinted: operators, number operands, calls, statements, strings", async () => {
  const entries = [
    // Operators: in a get a decimal is a string and an int a bigint, so none of these equals a formula.
    "{ uses: (o) => [o.a, o.b], get: (o) => o.a + o.b }",
    "{ uses: (o) => [o.a], get: (o) => o.a + '1' }",
    "{ uses: (o) => [o.qty], get: (o) => o.qty * 2 }",
    "{ uses: (o) => [o.qty], get: (o) => o.qty + 1 }",
    "{ uses: (o) => [o.a, o.b], get: (o) => o.a - o.b }",
    "{ uses: (o) => [o.qty], get: (o) => o.qty / 2 }",
    "{ uses: (o) => [o.a], get: (o) => -o.a }",
    "{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.a + o.b) }",
    // A number literal only as the scale: the helpers parse decimal strings and refuse a number.
    "{ uses: (o) => [o.a], get: (o) => add(o.a, 1) }",
    "{ uses: (o) => [o.a], get: (o) => mul(o.a, 2, 2) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 2.5) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, -1) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, '2') }",
    // A literal where a formula needs a field, two literals, a bare read or literal.
    "{ uses: (o) => [o.a], get: (o) => round('1.5', 2) }",
    "{ uses: (o) => [o.a], get: (o) => sub('1', o.a) }",
    "{ uses: (o) => [o.a], get: (o) => add('1', '2') }",
    "{ uses: (o) => [o.a], get: (o) => mul('2', o.a, 2) }",
    "{ uses: (o) => [o.a], get: (o) => o.a }",
    "{ uses: (o) => [o.a], get: (o) => '1' }",
    // A call that is not a decimal helper, a method call, an optional call, a spread.
    "{ uses: (o) => [o.a], get: (o) => withTax(o.a) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, String(o.a)) }",
    "{ uses: (o) => [o.a], get: (o) => o.a.toFixed(2) }",
    "{ uses: (o) => [o.a, o.b], get: (o) => add?.(o.a, o.b) }",
    "{ uses: (o) => [o.a, o.b], get: (o) => add(...[o.a, o.b]) }",
    // Statements: a loop, an if, a second statement, a declaration, conditions.
    "{ uses: (o) => [o.a], get: (o) => { let t = '0'; for (const x of [o.a]) t = add(t, x); return t; } }",
    "{ uses: (o) => [o.a], get: (o) => { if (o.a === null) return null; return add(o.a, o.a); } }",
    "{ uses: (o) => [o.a], get: (o) => { const x = add(o.a, o.a); return x; } }",
    "{ uses: (o) => [o.a], get: (o) => o.a === null ? null : add(o.a, o.a) }",
    "{ uses: (o) => [o.a, o.b], get: (o) => o.a ?? o.b }",
    // String work and templates.
    "{ uses: (o) => [o.a], get: (o) => `${o.a}0` }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, 'abc') }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, `1`) }",
    // A read outside uses, a ref read, a deeper path, a computed key, an optional read, another root.
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.a.b) }",
    "{ uses: (o) => [o.a.b], get: (o) => add(o.a.b, o.a.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o['a']) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o?.a) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, x.a) }",
    // A scale or mode the formula cannot take, a missing scale, too many arguments.
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 256) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 2, 'bankers') }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, scale) }",
    "{ uses: (o) => [o.a], get: (o) => mul(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: (o) => round(o.a, 2, 'down', 1) }",
    "{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b, o.a) }",
    // A field named like a member of a formula value (ZN-M093), or not snake_case.
    "{ uses: (o) => [o.plus], get: (o) => add(o.plus, o.plus) }",
    "{ uses: (o) => [o.Amount], get: (o) => add(o.Amount, o.Amount) }",
    // Another shape of entry: a formula, extra keys, a spread, a lambda that is async, with two parameters or a default.
    "{ formula: (o) => o.a.plus(o.b) }",
    "{ uses: (o) => [o.a], get: (o) => add(o.a, o.a), extra: 1 }",
    "{ uses: (o) => [o.a], get: async (o) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: (o, c) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: (o = {}) => add(o.a, o.a) }",
    "{ uses: (o) => [...x], get: (o) => add(o.a, o.a) }",
    "{ uses: uses, get: (o) => add(o.a, o.a) }",
    "{ uses: (o) => [o.a], get: add2 }",
    // A parameter named like a helper, or not plain ASCII.
    "{ uses: (add) => [add.a], get: (add) => add(add.a, add.a) }",
    "{ uses: (o) => [o.a], get: (é) => add(é.a, é.a) }",
  ];
  const found = await hinted(entries.map((entry) => FILE(entry)));
  assert.deepEqual(found, entries.map(() => []));
});

test("only a top-level export const of model() or extend() is read, with the helpers as plain imports: no other scope can rebind them", async () => {
  const entry = "{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }";
  const body = `model("crm:item", { computes: { total: ${entry} } })`;
  const found = await hinted([
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport { add as plus } from "@znova/sdk/decimal";\nconst add = (a: string, b: string) => a + b;\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport { add } from "./mine.ts";\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport type { add } from "@znova/sdk/decimal";\n'),
    FILE(entry, 'import { f, model } from "@znova/sdk";\nimport * as d from "@znova/sdk/decimal";\n'),
    FILE(entry, 'import { f } from "@znova/sdk";\nimport { add } from "@znova/sdk/decimal";\nconst model = (id: string, x: unknown) => x;\n'),
    `${HEAD}const spec = { computes: { total: ${entry} } };\nexport default spec;\n`,
    FILE(entry).replace("model(", "other("),
    // An enclosing scope that binds a helper or the builder.
    `${HEAD}export function mk(add: unknown) {\n  return ${body};\n}\n`,
    `${HEAD}function mk(model: (id: string, x: unknown) => unknown) {\n  return ${body};\n}\nexport const Item = mk((id, x) => x);\n`,
    `${HEAD}export const Item = ((add) => ${body})((a: string) => a);\n`,
    // Not an exported const, or the id is not a literal model id.
    FILE(entry).replace("export const Item", "const Item"),
    FILE(entry).replace("export const Item", "export let Item"),
    FILE(entry).replace('model("crm:item"', "model(ID"),
    FILE(entry).replace('model("crm:item"', 'model("Item"'),
  ]);
  assert.deepEqual(found, found.map(() => []));
  const [plain, extension] = await hinted([FILE(entry), `${HEAD.replace("model", "extend")}export const More = extend("crm:item", { computes: { total: ${entry} } });\n`]);
  assert.deepEqual(plain, ["total: (o) => o.a.plus(o.b)"]);
  assert.deepEqual(extension, ["total: (o) => o.a.plus(o.b)"]);
});

test("MAX_HINT_DEPTH bounds the expression and the uses path: at the limit hinted, one past it not", async () => {
  assert.equal(MAX_HINT_DEPTH, 32);
  // k nested adds put the innermost field reads at depth k + 1 (the returned expression is depth 1).
  const nested = (k: number): string => `{ uses: (o) => [o.a, o.b], get: (o) => ${"add(".repeat(k)}o.a${", o.b)".repeat(k)} }`;
  // A uses path of n hops beside the fields read.
  const path = (n: number): string => `{ uses: (o) => [o.a, o.b, o${".x".repeat(n)}], get: (o) => add(o.a, o.b) }`;
  const [atLimit, past, pathAtLimit, pathPast] = await hinted([FILE(nested(MAX_HINT_DEPTH - 1)), FILE(nested(MAX_HINT_DEPTH)), FILE(path(MAX_HINT_DEPTH)), FILE(path(MAX_HINT_DEPTH + 1))]);
  assert.deepEqual(atLimit, [`total: (o) => o.a${".plus(o.b)".repeat(MAX_HINT_DEPTH - 1)}`]);
  assert.deepEqual(past, []);
  assert.deepEqual(pathAtLimit, ["total: (o) => o.a.plus(o.b)"]);
  assert.deepEqual(pathPast, []);
});

test("MAX_HINT_FORMULA_CHARS and MAX_HINTS bound what the parser answers: at the limit kept, past it not (counted in more)", async () => {
  assert.equal(MAX_HINT_FORMULA_CHARS, 500);
  assert.equal(MAX_HINTS, 50);
  // `(o) => o.<x>.plus(o.<y>)` is 18 characters besides the two names.
  const long = (x: number, y: number): string => {
    const [p, q] = [`a${"x".repeat(x - 1)}`, `b${"y".repeat(y - 1)}`];
    return `{ uses: (o) => [o.${p}, o.${q}], get: (o) => add(o.${p}, o.${q}) }`;
  };
  const [atLimit, past] = await hintsOf([FILE(long(241, 241)), FILE(long(241, 242))]);
  assert.equal(atLimit?.[0]?.formula.length, MAX_HINT_FORMULA_CHARS);
  assert.deepEqual(past, []);

  const computes = (n: number, from = 0): string =>
    `${HEAD}export const Item = model("crm:item", {\n  computes: {\n${Array.from({ length: n }, (_, i) => `    t${i + from}: { uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) },\n`).join("")}  },\n});\n`;
  const exactly = await readSources(new Map([["a.ts", computes(MAX_HINTS)]]));
  assert.equal(exactly.hints.hints.length, MAX_HINTS);
  assert.equal(exactly.hints.more, 0);
  const oneMore = await readSources(new Map([["a.ts", computes(MAX_HINTS + 1)]]));
  assert.equal(oneMore.hints.hints.length, MAX_HINTS);
  assert.equal(oneMore.hints.more, 1);
  // The bound is per folder, over its files; lines are each get's own.
  const two = await readSources(new Map([["a.ts", computes(30)], ["b.ts", computes(30, 30)]]));
  assert.deepEqual(
    two.hints.hints.map((h) => `${h.file}:${h.line}:${h.field}`),
    [...Array.from({ length: 30 }, (_, i) => `a.ts:${i + 5}:t${i}`), ...Array.from({ length: 20 }, (_, i) => `b.ts:${i + 5}:t${i + 30}`)],
  );
  assert.equal(two.hints.more, 10);
});

test("a file with forty times the hint cap of hinted computes: the parser answers MAX_HINTS, counts the rest, lines found by a table", () => {
  // Forty times MAX_HINTS crosses the cap as surely as 60,000 did, which took 16 to 29 s of the parser's 30 s
  // (SHADOW_TIMEOUT_MS) and failed under load with ZN-M036. The parser's own answer is read: the parent caps the
  // hints again (`shadow.ts`, tested above at MAX_HINTS + 1), so only the raw answer shows that the parser lists
  // MAX_HINTS and counts the rest instead of one hint per compute (which at 60,000 failed only by passing
  // SHADOW_OUTPUT_BYTES).
  const n = 40 * MAX_HINTS;
  const text = `${HEAD}export const Item = model("crm:item", {\n  computes: {\n${Array.from({ length: n }, (_, i) => `    t${i}: { uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) },\n`).join("")}  },\n});\n`;
  const parser = new URL("../src/shadow-parse.ts", import.meta.url).pathname;
  const raw = JSON.parse(execFileSync(process.execPath, ["--disable-warning=ExperimentalWarning", parser], { input: JSON.stringify({ files: [["big.ts", text]] }), encoding: "utf8", env: {}, timeout: 30_000 })) as {
    found: [string, unknown][];
    hints: [string, { line: number }[]][];
    more: number;
  };
  assert.deepEqual(raw.found, [["big.ts", null]]);
  const hints = raw.hints.flatMap(([, list]) => list);
  assert.equal(hints.length, MAX_HINTS);
  assert.equal(raw.more, n - MAX_HINTS);
  assert.equal(hints.at(-1)?.line, MAX_HINTS + 4);
});

test("a malformed hint list from the parser is no hint, never a crash; a well-formed one is read", async () => {
  const good = { line: 3, model: "crm:item", field: "total", formula: "(o) => o.a.plus(o.b)", reads: ["a", "b"] };
  const answer = (hints: unknown, more?: unknown, found: unknown = [["a.ts", null]]): string => JSON.stringify({ found, hints, ...(more === undefined ? {} : { more }) });
  const read = (text: string): ReturnType<typeof readSources> => readSources(new Map([["a.ts", text]]), { parser: fixture("echo") });
  const bad: unknown[] = [
    [null],
    "x",
    {},
    [["a.ts", [null]]],
    [["a.ts", good]],
    [["a.ts", [good], "extra"]],
    [["a.ts"]],
    [[1, [good]]],
    [["b.ts", [good]]],
    [["a.ts", [{ ...good, line: 0 }, { ...good, line: 1.5 }, { ...good, line: "3" }, { ...good, line: Number.MAX_VALUE }]]],
    [["a.ts", [{ ...good, field: "Bad-Name" }, { ...good, field: "total\u001b[31m" }, { ...good, field: 7 }]]],
    [["a.ts", [{ ...good, model: "nope" }, { ...good, model: null }]]],
    [["a.ts", [{ ...good, formula: "x".repeat(MAX_HINT_FORMULA_CHARS + 1) }, { ...good, formula: 7 }]]],
    [["a.ts", [{ ...good, reads: "a" }, { ...good, reads: [1] }, { ...good, reads: ["A"] }]]],
    [["a.ts", [[good]]]],
  ];
  for (const hints of bad) {
    const got = await read(answer(hints));
    assert.deepEqual(got.hints, { hints: [], more: 0 }, JSON.stringify(hints));
  }
  // A file with a finding gets no hint even when the parser lists one.
  const shadowed = await read(answer([["a.ts", [good]]], undefined, [["a.ts", { at: 0, line: 1, what: "x", fix: "y" }]]));
  assert.deepEqual(shadowed.hints.hints, []);
  // `more` only as a whole number above zero.
  for (const more of [-1, "5", 1.5, null]) assert.equal((await read(answer([], more))).hints.more, 0);
  assert.equal((await read(answer([], 7))).hints.more, 7);
  // The happy path: a well-formed hint is read, and the cap holds whatever the parser sends.
  assert.deepEqual((await read(answer([["a.ts", [good]]]))).hints, { hints: [{ ...good, file: "a.ts" }], more: 0 });
  const many = await read(answer([["a.ts", Array.from({ length: MAX_HINTS + 10 }, () => good)]], 2));
  assert.equal(many.hints.hints.length, MAX_HINTS);
  assert.equal(many.hints.more, 12);
});

test("the manifest confirms a hint: decimal or money fields, columns only, a formula that records, reads the same fields and fits the scale", () => {
  const decimal = (name: string, scale = 2, compute?: FieldJson["compute"]): FieldJson => ({
    name,
    stable_id: 1,
    label: name,
    help: name,
    type: { kind: "decimal", precision: 12, scale },
    ...(compute === undefined ? {} : { compute }),
  });
  const get = { function: "f", depends: [] };
  const other = (name: string, kind: "int" | "string" | "money"): FieldJson => ({
    name,
    stable_id: 1,
    label: name,
    help: name,
    type: kind === "money" ? { kind, currency: "currency" } : { kind },
    ...(name.startsWith("t") ? { compute: get } : {}),
  });
  const fields: FieldJson[] = [
    decimal("a"),
    decimal("b"),
    decimal("c", 4),
    other("qty", "int"),
    other("name", "string"),
    other("m", "money"),
    decimal("f", 2, { function: "f", depends: ["a"], formula: { field: "a" } }),
    decimal("g", 2, get),
    decimal("s", 2, { ...get, store: true }),
    decimal("t", 2, get),
    decimal("t4", 4, get),
    other("tm", "money"),
    other("ti", "int"),
    decimal("plain"),
  ];
  const manifest = { models: [{ id: "crm:item", fields }], extensions: [{ target: "base:thing", fields: [decimal("x"), decimal("tx", 2, get)] }] } as unknown as ManifestJson;
  const hint = (field: string, formula: string, reads: readonly string[], model = "crm:item"): ArithmeticHint & { readonly file: string } => ({ file: "models/item.ts", line: 7, model, field, formula, reads });
  const cases: [ArithmeticHint & { readonly file: string }, boolean][] = [
    [hint("t", "(o) => o.a.plus(o.b)", ["a", "b"]), true],
    [hint("t", "(o) => o.a.plus(o.s)", ["a", "s"]), true],
    [hint("t", "(o) => o.a.times(o.c, 2)", ["a", "c"]), true],
    [hint("t", "(o) => o.a.plus(o.c).round(2)", ["a", "c"]), true],
    [hint("t", '(o) => o.a.div("3", 2, "down")', ["a"]), true],
    [hint("t4", "(o) => o.a.plus(o.c)", ["a", "c"]), true],
    [hint("tm", "(o) => o.a.plus(o.b).round(0)", ["a", "b"]), true],
    [hint("tm", '(o) => o.a.plus(o.b).round("currency")', ["a", "b"]), true],
    [hint("t", "(o) => o.m.plus(o.a).round(2)", ["m", "a"]), true],
    [hint("tx", "(o) => o.x.plus(o.x)", ["x"], "base:thing"), true],
    // A scale-4 and a scale-2 field into a scale-2 total: zn check refuses that formula (ZN-E270).
    [hint("t", "(o) => o.a.plus(o.c)", ["a", "c"]), false],
    [hint("t", '(o) => o.a.plus("0.001")', ["a"]), false],
    // A fixed number of decimals into money: a currency with fewer refuses the value (ZN-E471).
    [hint("tm", "(o) => o.a.plus(o.b)", ["a", "b"]), false],
    [hint("tm", "(o) => o.a.plus(o.c).round(2)", ["a", "c"]), false],
    // A money operand without a cut has no known scale.
    [hint("tm", "(o) => o.m.plus(o.a)", ["m", "a"]), false],
    [hint("t", "(o) => o.m.plus(o.a)", ["m", "a"]), false],
    // An int is a bigint and a string is text in a get: the helpers refuse both.
    [hint("t", '(o) => o.qty.plus("1")', ["qty"]), false],
    [hint("t", "(o) => o.name.plus(o.name)", ["name"]), false],
    [hint("ti", "(o) => o.a.plus(o.b)", ["a", "b"]), false],
    // A formula read, a compute logic runs on read, the field itself, a field with no compute as target.
    [hint("t", "(o) => o.f.plus(o.a)", ["f", "a"]), false],
    [hint("t", "(o) => o.g.plus(o.a)", ["g", "a"]), false],
    [hint("t", "(o) => o.t.plus(o.a)", ["t", "a"]), false],
    [hint("plain", "(o) => o.a.plus(o.b)", ["a", "b"]), false],
    // Unknown model, unknown field, an owner's field through an extension.
    [hint("t", "(o) => o.a.plus(o.b)", ["a", "b"], "crm:other"), false],
    [hint("t", "(o) => o.a.plus(o.zz)", ["a", "zz"]), false],
    [hint("tx", "(o) => o.x.plus(o.a)", ["x", "a"], "base:thing"), false],
    // Reads that are not what the formula reads, a formula that does not record, too many literals.
    [hint("t", "(o) => o.a.plus(o.b)", ["a"]), false],
    [hint("t", "(o) => o.a.plus(o.b)", ["a", "b", "c"]), false],
    [hint("t", "(o) => o.a + o.b", ["a", "b"]), false],
    [hint("t", "(o) => o.a.plus(o.b).nope()", ["a", "b"]), false],
    [hint("t", "(o) => withTax(o.a)", ["a"]), false],
    [hint("t", `(o) => o.a${'.plus("1")'.repeat(33)}`, ["a"]), false],
    [hint("t", `(o) => o.a${'.plus("1")'.repeat(32)}`, ["a"]), true],
  ];
  for (const [h, kept] of cases) {
    const warnings = arithmeticWarnings(manifest, { hints: [h], more: 0 });
    assert.equal(warnings.length, kept ? 1 : 0, `${h.field}: ${h.formula}`);
  }
  const both = arithmeticWarnings(manifest, { hints: [hint("t", "(o) => o.a.plus(o.b)", ["a", "b"])], more: 3 });
  assert.equal(both.length, 2);
  const [warning, note] = both as [BuildWarning, BuildWarning];
  assert.deepEqual(warning, {
    code: "ZN-M111",
    file: "models/item.ts",
    line: 7,
    message: "t is only arithmetic on its uses; write it as a formula so it runs in SQL, not in the sandbox: t: { formula: (o) => o.a.plus(o.b) } (the get fails on an empty operand or a zero divisor, where the formula gives an empty value)",
  });
  assert.deepEqual(note, { code: "ZN-M111", message: `3 more get computes may be only arithmetic; the build reads at most ${MAX_HINTS} per module folder` });
  assert.equal(warningText(warning), `ZN-M111: models/item.ts:7 warning: ${warning.message}`);
  assert.equal(warningText(note), `ZN-M111: warning: ${note.message}`);
});

test("a file with a ZN-M092 finding gets no hint, and the hint does not change what the check settles", async () => {
  await withScratch(async (dir) => {
    const text = FILE("{ uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) }");
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/item.ts": text });
    const checked = await checkModuleFiles(root);
    assert.ok(checked.hashes.has("models/item.ts"));
    assert.deepEqual(
      checked.hints.hints.map((h) => `${h.file}:${h.line}`),
      ["models/item.ts:13"],
    );
    const shadowed = await readSources(new Map([["x.ts", `${text}\nconst today = 1;\n`]]));
    assert.ok(shadowed.found.get("x.ts") !== undefined);
    assert.deepEqual(shadowed.hints, { hints: [], more: 0 });
  });
});

/** `main(argv, bounds)` with stdout and stderr captured, without the build cache (every module is built). */
async function run(argv: readonly string[], given: { readonly parser?: string } = {}): Promise<{ code: number; out: string; err: string }> {
  const bounds = { ...given, env: { ...process.env, ZN_BUILD_CACHE: "off" } };
  const err: string[] = [];
  const out: string[] = [];
  const code = await main(argv, { ...bounds, out: (text) => out.push(text), err: (text) => err.push(text) });
  return { code, out: out.join(""), err: err.join("") };
}

test("the build confirms hints against the manifest, prints them on stderr, and writes the same bytes and exit status as without them", async () => {
  await withScratch(async (dir) => {
    const text = `${HEAD}export const Item = model("crm:item", {
  label: "Item",
  help: "A thing sold",
  fields: {
    a: f.decimal("A", 12, 2).help("a"),
    b: f.decimal("B", 12, 2).help("b"),
    c: f.decimal("C", 12, 4).help("c"),
    qty: f.int("Qty").help("q"),
    name: f.string("Name").help("n").pii(false),
    ok: f.decimal("Ok", 12, 2).help("t").computed(),
    wide: f.decimal("Wide", 12, 2).help("t").computed(),
    cut: f.decimal("Cut", 12, 2).help("t").computed(),
    four: f.decimal("Four", 12, 4).help("t").computed(),
    count: f.decimal("Count", 12, 2).help("t").computed(),
    whole: f.int("Whole").help("t").computed(),
  },
  computes: {
    ok: { uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) },
    wide: { uses: (o) => [o.a, o.c], get: (o) => add(o.a, o.c) },
    cut: { uses: (o) => [o.a, o.c], get: (o) => round(add(o.a, o.c), 2) },
    four: { uses: (o) => [o.a, o.c], get: (o) => add(o.a, o.c) },
    count: { uses: (o) => [o.qty], get: (o) => add(o.qty, "1") },
    whole: { uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) },
  },
});
`;
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/item.ts": text });
    // Without hints (a parser that gives none) first: it writes the lockfile, so the rest run --frozen.
    const quiet = await build({ dir: root, parser: fixture("quiet") });
    assert.deepEqual(quiet.warnings, []);
    const manifest = readFileSync(join(root, "dist", "manifest.json"));
    const lock = readFileSync(join(root, "schema.lock.json"));

    const flagged = await run([root, "--frozen"]);
    const lineOf = (field: string): number => text.slice(0, text.indexOf(`    ${field}: { uses`)).split("\n").length;
    assert.equal(flagged.code, 0);
    assert.equal(
      flagged.err,
      ["ok: (o) => o.a.plus(o.b)", "cut: (o) => o.a.plus(o.c).round(2)", "four: (o) => o.a.plus(o.c)"]
        .map((f) => {
          const field = f.slice(0, f.indexOf(":"));
          return `zn-build: ZN-M111: models/item.ts:${lineOf(field)} warning: ${field} is only arithmetic on its uses; write it as a formula so it runs in SQL, not in the sandbox: ${field}: { formula: ${f.slice(field.length + 2)} } (the get fails on an empty operand or a zero divisor, where the formula gives an empty value)\n`;
        })
        .join(""),
    );
    assert.ok(!flagged.out.includes("ZN-M111"));
    assert.deepEqual(readFileSync(join(root, "dist", "manifest.json")), manifest, "the same manifest bytes with and without hints");
    assert.deepEqual(readFileSync(join(root, "schema.lock.json")), lock);

    const silent = await run([root, "--frozen"], { parser: fixture("quiet") });
    assert.equal(silent.code, flagged.code);
    assert.equal(silent.err, "");
    assert.deepEqual(readFileSync(join(root, "dist", "manifest.json")), manifest);
  });
});

test("resultScale gives every formula vector's own result scale, as zn check works it out (a drift from zn-engine Formula::scale fails here)", () => {
  // Each case's expect is its value at the formula's own result scale (tools/formula_vectors.py), and its
  // target passes ZN-E270: a known scale, at most s for decimal(p,s). The one value with fewer decimals
  // is a sum over no rows ("0"), so a formula with a sum gives at most its scale.
  const vectors = JSON.parse(readFileSync(join(REPO, "spec", "vectors", "formula.json"), "utf8")) as {
    readonly formulas: readonly {
      readonly formula: FormulaJson;
      readonly inputs: Readonly<Record<string, { readonly kind: string; readonly scale?: number }>>;
      readonly field: { readonly kind: string; readonly scale?: number };
      readonly expect: string | null;
    }[];
  };
  let compared = 0;
  for (const [i, c] of vectors.formulas.entries()) {
    const scale = resultScale(c.formula, (path) => {
      const input = c.inputs[path];
      return input?.kind === "int" ? 0 : input?.kind === "decimal" ? input.scale : undefined;
    });
    assert.ok(typeof scale === "number", `case ${i}: the result scale is known digits`);
    if (c.field.kind === "decimal") assert.ok(scale <= (c.field.scale ?? -1), `case ${i}: fits decimal(p,${String(c.field.scale)})`);
    if (c.expect === null || c.expect === "overflow") continue;
    const dot = c.expect.indexOf(".");
    const decimals = dot < 0 ? 0 : c.expect.length - dot - 1;
    const what = `case ${i}: ${JSON.stringify(c.formula)} gives ${c.expect}, static scale ${scale}`;
    if (JSON.stringify(c.formula).includes('"op":"sum"')) assert.ok(decimals <= scale, what);
    else assert.equal(decimals, scale, what);
    compared += 1;
  }
  assert.ok(compared > 250, `${compared} cases compared`);
});

test("the hint cap is per folder when one parser reads many folders", async () => {
  const computes = (n: number): string =>
    `${HEAD}export const Item = model("crm:item", {\n  computes: {\n${Array.from({ length: n }, (_, i) => `    t${i}: { uses: (o) => [o.a, o.b], get: (o) => add(o.a, o.b) },\n`).join("")}  },\n});\n`;
  const [full, small] = await readFolders([new Map([["a.ts", computes(MAX_HINTS + 10)]]), new Map([["a.ts", computes(3)]])]);
  assert.equal(full?.hints.hints.length, MAX_HINTS);
  assert.equal(full?.hints.more, 10);
  assert.deepEqual(
    small?.hints.hints.map((h) => `${h.file}:${h.line}:${h.field}`),
    ["a.ts:5:t0", "a.ts:6:t1", "a.ts:7:t2"],
  );
  assert.equal(small?.hints.more, 0);
});

test("resultScale gives every currency vector a scale its target takes: the currency's or 0 into money, digits within the scale into a decimal", () => {
  const vectors = JSON.parse(readFileSync(join(REPO, "spec", "vectors", "formula.json"), "utf8")) as {
    readonly currency: readonly {
      readonly formula: FormulaJson;
      readonly inputs: Readonly<Record<string, { readonly kind: string; readonly scale?: number }>>;
      readonly field: { readonly kind: string; readonly scale?: number };
    }[];
  };
  for (const [i, c] of vectors.currency.entries()) {
    // The record's own money is in the target's currency; a child's money is not known statically.
    const scale = resultScale(c.formula, (path) => {
      const input = c.inputs[path];
      if (input?.kind === "money") return path.includes(".") ? undefined : "currency";
      return input?.kind === "int" ? 0 : input?.kind === "decimal" ? input.scale : undefined;
    });
    if (c.field.kind === "money") assert.ok(scale === "currency" || scale === 0, `case ${i}: ${JSON.stringify(c.formula)} has scale ${String(scale)}`);
    else assert.ok(typeof scale === "number" && scale <= (c.field.scale ?? -1), `case ${i}: ${JSON.stringify(c.formula)} has scale ${String(scale)}`);
  }
  assert.ok(vectors.currency.length >= 450);
});
