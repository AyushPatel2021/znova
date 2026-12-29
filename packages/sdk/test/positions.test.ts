// The source positions the check of the module files reads (`positions.ts`, in the parser child `shadow-parse.ts`)
// and how the build checks the parser's answer (`shadow.ts` `readPositions`): exact lines and columns in UTF-16
// code units through stripped types, comments and non-ASCII text; only the SDK's definers are recorded; spreads
// and computed keys record nothing below them.

import assert from "node:assert/strict";
import { test } from "node:test";

import { BUILD_BUG_FIX, DefinitionError } from "../src/errors.ts";
import { compactPositions, type Position } from "../src/positions.ts";
import { answerBytes, MAX_SHADOW_DEPTH, pathBudget, readPositions, readSources } from "../src/shadow.ts";

/** The positions the parser answers for one file `text` named `name`. */
async function positionsIn(name: string, text: string): Promise<readonly Position[]> {
  const read = await readSources(new Map([[name, text]]));
  assert.equal(read.found.get(name), undefined, "the file is clean");
  assert.equal(read.positions.lines.get(name)?.length, text.split("\n").length, "the build counts the file's lines");
  return read.positions.found.find(([file]) => file === name)?.[1] ?? [];
}

/** The 1-based line and UTF-16 column where `needle` starts in `text`, which holds it once. */
function where(text: string, needle: string): { readonly line: number; readonly column: number } {
  const at = text.indexOf(needle);
  assert.ok(at >= 0 && text.indexOf(needle, at + 1) < 0, `${needle} occurs once`);
  const before = text.slice(0, at);
  const line = before.split("\n").length;
  return { line, column: at - (before.lastIndexOf("\n") + 1) + 1 };
}

function pathsOf(positions: readonly Position[]): string[] {
  return positions.map((p) => p.path.join("."));
}

test("positions are the first character of each key: through stripped types, after comments, in UTF-16 code units", async () => {
  const text = [
    'import { f, model } from "@znova/sdk";',
    "",
    "const sizes: Map<string, number> = new Map();",
    'export const Item = model("shop:item", {',
    "  // the label comes first",
    '  label: "Item",',
    '  /* inline */ help: "Café 😀 sold" as string, display: "code",',
    "",
    '  fields: { code: f.string("Code"), weight: f.integer("Weight") },',
    "  checks: {",
    "    /** A size is positive. */",
    "    size_positive: { test(item: { size: number }) { return item.size > 0 || sizes.size > 0; }, message: \"Positive\" },",
    "  },",
    "});",
    "",
  ].join("\n");
  const positions = await positionsIn("models/item.ts", text);
  const expected = (path: string, needle: string): Position => ({ path: path.split("."), ...where(text, needle) });
  assert.deepEqual(positions, [
    expected("model.shop:item", '"shop:item"'),
    expected("model.shop:item.label", "label:"),
    // After a comment on the same line: the key, never the comment before it.
    expected("model.shop:item.help", "help:"),
    // After non-ASCII text and an astral character (two UTF-16 units) and a type assertion Node strips to spaces.
    expected("model.shop:item.display", "display:"),
    expected("model.shop:item.fields", "fields:"),
    expected("model.shop:item.fields.code", "code:"),
    expected("model.shop:item.fields.weight", "weight:"),
    expected("model.shop:item.checks", "checks:"),
    // After a doc comment on the line before: the key's own line.
    expected("model.shop:item.checks.size_positive", "size_positive:"),
    expected("model.shop:item.checks.size_positive.test", "test("),
    expected("model.shop:item.checks.size_positive.message", "message:"),
  ]);
  const display = positions.find((p) => p.path.at(-1) === "display");
  // The column counts UTF-16 units: "é" is one, "😀" two; in UTF-8 bytes it would be 5 more.
  assert.equal(display?.column, (text.split("\n")[6]?.indexOf("display") ?? -1) + 1);
});

test("only the SDK's definers are recorded: an alias and a namespace import count, a local function or another module's does not", async () => {
  const aliased = [
    'import { model as m, extend as grow } from "@znova/sdk";',
    'import * as sdk from "@znova/sdk";',
    'export const A = m("shop:a", { label: "A" });',
    'export const B = grow("contacts:contact", { fields: {} });',
    'export default sdk.defineRoles({ user: { label: "User" } });',
    "",
  ].join("\n");
  assert.deepEqual(pathsOf(await positionsIn("models/a.ts", aliased)), [
    "model.shop:a",
    "model.shop:a.label",
    "extend.contacts:contact",
    "extend.contacts:contact.fields",
    "roles",
    "roles.user",
    "roles.user.label",
  ]);
  const local = ["function model(id: string, sections: object): object {", "  return { id, sections };", "}", 'export const C = model("shop:c", { label: "C" });', ""].join("\n");
  assert.deepEqual(await positionsIn("models/c.ts", local), []);
  const elsewhere = ['import { model } from "./other.ts";', 'export const D = model("shop:d", { label: "D" });', ""].join("\n");
  assert.deepEqual(await positionsIn("models/d.ts", elsewhere), []);
  // An id that is not a string literal cannot be known without running the file: nothing is recorded.
  const named = ['import { model } from "@znova/sdk";', 'const id = "shop:e";', 'export const E = model(id, { label: "E" });', ""].join("\n");
  assert.deepEqual(await positionsIn("models/e.ts", named), []);
});

test("a spread or a computed key records nothing below it, and a value that is not an object literal records its key alone", async () => {
  const text = [
    'import { defineModule } from "@znova/sdk";',
    'const common = { label: "Shop", summary: "A shop" };',
    'const key = "framework";',
    'export default defineModule(({ ...common, [key]: "^0.1", name: "shop", "version": "0.1.0", depends: ["base"], 42: { deep: 1 } }));',
    "",
  ].join("\n");
  assert.deepEqual(pathsOf(await positionsIn("module.ts", text)), ["module", "module.name", "module.version", "module.depends", "module.42", "module.42.deep"]);
});

test("the parser's positions are checked: a malformed answer fails the build (ZN-M036), none is none", () => {
  const sources = new Map([
    ["module.ts", "a\nb\n"],
    ["models/a.ts", "x"],
  ]);
  const clean = new Map<string, undefined>([
    ["module.ts", undefined],
    ["models/a.ts", undefined],
  ]);
  const none = readPositions(undefined, sources, clean);
  assert.deepEqual(none.found, []);
  assert.deepEqual([...none.lines], [
    ["module.ts", [1, 1, 0]],
    ["models/a.ts", [1]],
  ]);
  const good = { path: ["module"], line: 1, column: 1 };
  // The compact form (#921): a table of [parent, segment] and [path, line, column] per position.
  const paths = [[-1, "module"]];
  const table = (files: unknown, table: unknown = paths): unknown => ({ paths: table, files });
  assert.deepEqual(readPositions(table([["module.ts", [[0, 1, 1]]]]), sources, clean).found, [["module.ts", [good]]]);
  const refused: readonly (readonly [string, unknown])[] = [
    ["the plain form of before", [["module.ts", [good]]]],
    ["no files", { paths }],
    ["files not a list", table({ "module.ts": [[0, 1, 1]] })],
    ["an entry is not a pair", table([["module.ts"]])],
    ["a file it was not sent", table([["roles.ts", [[0, 1, 1]]]])],
    ["a file listed twice", table([["module.ts", [[0, 1, 1]]], ["module.ts", [[0, 1, 1]]]])],
    ["positions not a list", table([["module.ts", [0, 1, 1]]])],
    ["a position that is not a triple", table([["module.ts", [[0, 1]]]])],
    ["a path past the table", table([["module.ts", [[1, 1, 1]]]])],
    ["a negative path", table([["module.ts", [[-1, 1, 1]]]])],
    ["a path entry that is not a pair", table([], [[-1]])],
    ["a parent not before its child", table([], [[0, "module"]])],
    ["a parent below -1", table([], [[-2, "module"]])],
    ["a segment that is not text", table([], [[-1, 1]])],
    ["line 0", table([["module.ts", [[0, 0, 1]]]])],
    ["a fractional column", table([["module.ts", [[0, 1, 1.5]]]])],
    ["a column past the safe integers", table([["module.ts", [[0, 1, 2 ** 53]]]])],
    ["a parent and segment twice", table([], [[-1, "module"], [-1, "module"]])],
    ["a chain deeper than the parser walks", table([["module.ts", [[MAX_SHADOW_DEPTH, 1, 1]]]], chain(MAX_SHADOW_DEPTH + 1))],
  ];
  for (const [what, raw] of refused) {
    assert.throws(() => readPositions(raw, sources, clean), /ZN-M036: .*answered malformed source positions/, what);
    // A malformed answer is a bug of the build: its fix says so, never the slow parser's "retry".
    assert.throws(() => readPositions(raw, sources, clean), (err: unknown) => err instanceof DefinitionError && err.fix === BUILD_BUG_FIX, what);
  }
  const found = new Map([
    ["module.ts", { at: 0, line: 1, what: "names __znX", fix: "rename it" }],
    ["models/a.ts", undefined],
  ]);
  assert.throws(() => readPositions(table([["module.ts", [[0, 1, 1]]]]), sources, found), /module\.ts has a finding/);
  // A chain as deep as the walk is read, and each path is built once and only when used, its segments counted: a
  // position on every link of it takes 1 + 2 + ... + 1000 = 500,500 segments, read at exactly that budget and refused
  // one below, coded as a bug of the build, never a heap gone.
  const deep = table([["module.ts", Array.from({ length: MAX_SHADOW_DEPTH }, (_, i) => [i, 1, 1])]], chain(MAX_SHADOW_DEPTH));
  const read = readPositions(deep, sources, clean, "", "", 500_500).found[0]?.[1] ?? [];
  assert.equal(read.length, MAX_SHADOW_DEPTH);
  assert.equal(read.at(-1)?.path.length, MAX_SHADOW_DEPTH);
  assert.deepEqual(read[2]?.path, ["", "", ""]);
  assert.throws(() => readPositions(deep, sources, clean, "", "", 500_499), (err: unknown) => err instanceof DefinitionError && err.code === "ZN-M036" && /more than 500499 segments/.test(err.message));
  // A position named twice builds its path once.
  const twice = table([["module.ts", [[MAX_SHADOW_DEPTH - 1, 1, 1], [MAX_SHADOW_DEPTH - 1, 2, 1]]]], chain(MAX_SHADOW_DEPTH));
  assert.equal(readPositions(twice, sources, clean, "", "", MAX_SHADOW_DEPTH).found[0]?.[1].length, 2);
  // The default budget is a third of the folder's answer bound.
  assert.equal(pathBudget(answerBytes(sources)), Math.floor(answerBytes(sources) / 3));
});

/** A path table of one chain `depth` long: each entry the child of the one before it, all with an empty segment. */
function chain(depth: number): unknown[] {
  return Array.from({ length: depth }, (_, i) => [i - 1, ""]);
}

test("a file the compute check refuses has no positions, and its clean neighbours keep theirs", async () => {
  const item = [
    'import { f, model } from "@znova/sdk";',
    'import { lookup } from "../lib/rates.server.ts";',
    'export const Item = model("crm:item", {',
    '  label: "Item",',
    '  help: "A thing sold",',
    '  fields: { price: f.decimal("Price", 12, 2).help("Price of one"), total: f.decimal("Total", 12, 2).help("Price with tax").computed() },',
    "  computes: { total: { uses: (i) => [i.price], get: (i) => lookup(i.price) } },",
    "});",
    "",
  ].join("\n");
  const rates = "export function lookup(value: unknown): unknown {\n  return value;\n}\n";
  const module = 'import { defineModule } from "@znova/sdk";\nexport default defineModule({ name: "crm", version: "0.1.0", framework: "^0.1", label: "CRM", summary: "Customers", depends: [] });\n';
  const read = await readSources(
    new Map([
      ["lib/rates.server.ts", rates],
      ["models/item.ts", item],
      ["module.ts", module],
    ]),
  );
  assert.equal(read.found.get("models/item.ts")?.code, "ZN-M051");
  assert.deepEqual(
    read.positions.found.map(([file]) => file),
    ["module.ts"],
  );
});

test("the build splits lines where the parser does: CR, LF, CRLF, U+2028 and U+2029, so every column lies on its line", async () => {
  const name = "module.ts";
  const text = [
    'import { defineModule } from "@znova/sdk";\r\n',
    '// a lone CR ends a line\r',
    'const note = "one\u2028two\u2029three";\n',
    "export default defineModule({\r\n",
    '  name: "crm",\r',
    '  label: "CRM",\n',
    "});\n",
  ].join("");
  const read = await readSources(new Map([[name, text]]));
  assert.equal(read.found.get(name), undefined, "the file is clean");
  const lines = text.split(/\r\n|[\r\n\u2028\u2029]/);
  assert.deepEqual(
    read.positions.lines.get(name),
    lines.map((line) => line.length),
  );
  const positions = read.positions.found.find(([file]) => file === name)?.[1] ?? [];
  assert.deepEqual(
    positions.map((p) => [p.path.join("."), p.line]),
    [
      ["module", 6],
      ["module.name", 7],
      ["module.label", 8],
    ],
  );
  for (const p of positions) {
    const width = read.positions.lines.get(name)?.[p.line - 1] ?? 0;
    assert.ok(p.column <= width, `${p.path.join(".")} lies on its line`);
    const key = p.path.at(-1) === "module" ? "{" : (p.path.at(-1) ?? "");
    assert.ok(lines[p.line - 1]?.slice(p.column - 1).startsWith(key), `${p.path.join(".")} points at ${key}`);
  }
});

test("the compact positions name each key path once and read back to the same positions", () => {
  const files: (readonly [string, readonly Position[]])[] = [
    [
      "models/a.ts",
      [
        { path: ["model", "crm:a"], line: 3, column: 22 },
        { path: ["model", "crm:a", "fields"], line: 4, column: 3 },
        { path: ["model", "crm:a", "fields", "name"], line: 5, column: 5 },
      ],
    ],
    ["models/b.ts", [{ path: ["model", "crm:a", "fields", "name"], line: 9, column: 1 }, { path: ["model", "crm:b"], line: 2, column: 1 }]],
  ];
  const compact = compactPositions(files);
  assert.deepEqual(compact.paths, [
    [-1, "model"],
    [0, "crm:a"],
    [1, "fields"],
    [2, "name"],
    [0, "crm:b"],
  ]);
  assert.deepEqual(compact.files, [
    ["models/a.ts", [[1, 3, 22], [2, 4, 3], [3, 5, 5]]],
    ["models/b.ts", [[3, 9, 1], [4, 2, 1]]],
  ]);
  const sources = new Map([
    ["models/a.ts", "\n".repeat(9)],
    ["models/b.ts", "\n".repeat(9)],
  ]);
  const clean = new Map<string, undefined>([...sources.keys()].map((name) => [name, undefined]));
  assert.deepEqual(readPositions(JSON.parse(JSON.stringify(compact)), sources, clean).found, files);
  assert.deepEqual(compactPositions([]), { paths: [], files: [] });
});
