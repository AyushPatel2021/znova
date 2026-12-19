// Computes reach no server-only code (ZN-M051, ZN-M170 to ZN-M173): `purity.ts` reads every compute on the
// syntax tree of the build's parser, follows every name it reaches and refuses what it cannot prove, before
// any module code runs.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { build } from "../src/build.ts";
import { readFolders } from "../src/shadow.ts";
import { MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const SERVER = "export function lookup(v: string | null): string | null {\n  return v;\n}\n";
const TAX = "export function withTax(v: string | null): string | null {\n  return v;\n}\n";
const SERVER_IMPORT = 'import { lookup } from "../lib/rates.server.ts";';
const TAX_IMPORT = 'import { withTax } from "../lib/tax.ts";';

/** `crm:item` with a computed `total`: `top` before it, `computes` as written, a check that may use server code. */
const ITEM = (top: string, computes: string, imports = SERVER_IMPORT, call = "model"): string =>
  `import { f, ${call} } from "@znova/sdk";\n${imports}\n${top}\nexport const Item = ${call}("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: {\n    price: f.decimal("Price", 12, 2).help("Price of one"),\n    total: f.decimal("Total", 12, 2).help("Price with tax").computed(),\n  },\n  computes: ${computes},\n  checks: { priced: { uses: (i) => [i.price], test: (i) => lookup(i.price) !== null, message: "Has a price" } },\n});\n`;
/** A `computes` section whose `total` returns `body`. */
const GET = (body: string): string => `{ total: { uses: (i) => [i.price], get: (i) => ${body} } }`;

/** A module folder's files: the two lib files, and `item` as `models/item.ts`, changed by `extra`. */
const FOLDER = (item: string, extra: Readonly<Record<string, string>> = {}): Map<string, string> =>
  new Map(Object.entries({ "module.ts": MODULE_TS("crm"), "lib/rates.server.ts": SERVER, "lib/tax.ts": TAX, "models/item.ts": item, ...extra }));

/** The first finding in each folder (file order), all read by the parser in one call: its file, code and text, or undefined. */
async function findings(folders: readonly Map<string, string>[]): Promise<({ file: string; code: string | undefined; what: string } | undefined)[]> {
  const reads = await readFolders(folders);
  return reads.map((read) => {
    const first = [...read.found].find(([, shadow]) => shadow !== undefined && shadow.unreadable !== true);
    return first?.[1] === undefined ? undefined : { file: first[0], code: first[1].code, what: first[1].what };
  });
}

const M051 = "ZN-M051";
const M170 = "ZN-M170";
const M171 = "ZN-M171";
const M172 = "ZN-M172";
const M173 = "ZN-M173";

test("every way a compute reaches server-only code, or something the check cannot follow, is refused with its code", async () => {
  const refused: [string, Map<string, string>, string, RegExp][] = [
    // Caught by the token scan before, still caught.
    ["direct", FOLDER(ITEM("", GET("lookup(i.price)"))), M051, /^a compute uses lookup, which reaches server-only code \(lib\/\*\.server\.ts\): lookup comes from lib\/rates\.server\.ts$/],
    ["alias", FOLDER(ITEM("const run = lookup;", GET("run(i.price)"))), M051, /^a compute uses run \(run -> lookup\), which reaches server-only code/],
    ["helpers", FOLDER(ITEM("function viaHelper(v) {\n  return lookup(v);\n}\nconst twice = (v) => viaHelper(v);", GET("twice(i.price)"))), M051, /^a compute uses twice \(twice -> viaHelper -> lookup\), which reaches/],
    ["spread of a computes object", FOLDER(ITEM(`const shared = ${GET("lookup(i.price)")};`, "{ ...shared }")), M172, /^a compute uses shared: shared holds a value the check does not follow/],
    // The three bypasses of the token scan (review 2026-12-18).
    ["computes bound to a name", FOLDER(ITEM(`const myComputes = ${GET("lookup(i.price)")};`, "myComputes")), M172, /^a compute uses myComputes: myComputes holds a value/],
    ["destructured", FOLDER(ITEM("const { run } = { run: lookup };", GET("run(i.price)"))), M172, /^a compute uses run: run is bound by destructuring/],
    ["globalThis by bracket", FOLDER(ITEM("", GET('globalThis["lookup"](i.price)'))), M170, /^a compute uses globalThis: globalThis is a global a compute may not use/],
    // A name no import brings: in the bundle every file shares one scope.
    ["shared scope", FOLDER(ITEM("", GET("lookup(i.price)"), "")), M170, /^a compute uses lookup: models\/item\.ts neither declares nor imports lookup/],
    ["shared scope from a lib file", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export function withTax(v) {\n  return lookup(v);\n}\n" }), M170, /^a compute uses withTax \(withTax -> lookup\): lib\/tax\.ts neither declares nor imports lookup/],
    ["import a lib file does not declare", FOLDER(ITEM("", GET("missing(i.price)"), `${SERVER_IMPORT}\nimport { missing } from "../lib/tax.ts";`)), M172, /does not declare and export missing as it is/],
    ["an aliased import", FOLDER(ITEM("", GET("tax(i.price)"), `${SERVER_IMPORT}\nimport { withTax as tax } from "../lib/tax.ts";`)), M172, /^a compute uses tax: tax is imported in a form the check does not follow/],
    ["import a lib file does not export", FOLDER(ITEM("", GET("hidden(i.price)"), `${SERVER_IMPORT}\nimport { hidden } from "../lib/tax.ts";`), { "lib/tax.ts": `function hidden(v) {\n  return v;\n}\n${TAX}` }), M172, /does not declare and export hidden/],
    // Values swapped at run time.
    ["a function assigned elsewhere", FOLDER(ITEM("function helper(v) {\n  return v;\n}", GET("helper(i.price)")), { "lib/rates.server.ts": `${SERVER}export function poison() {\n  helper = lookup;\n}\n` }), M172, /^a compute uses helper: helper is assigned somewhere in the module/],
    ["a let assigned elsewhere", FOLDER(ITEM("let pick = (v) => v;\nexport function swap() {\n  pick = lookup;\n}", GET("pick(i.price)"))), M172, /pick is assigned somewhere in the module/],
    ["a property of a function", FOLDER(ITEM("function helper(v) {\n  return v;\n}\nhelper.inner = lookup;", GET("helper.inner(i.price)"))), M172, /it reads a property of helper, a function/],
    ["a property of an import", FOLDER(ITEM("", GET("withTax.call(null, i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`)), M172, /it reads a property of withTax, an import/],
    ["an object table", FOLDER(ITEM("const RATES = { pick: lookup };", GET("RATES.pick(i.price)"))), M172, /RATES holds a value the check does not follow/],
    ["a frozen table holding a function", FOLDER(ITEM("const RATES = Object.freeze({ pick: lookup });", GET("RATES.pick(i.price)"))), M172, /RATES holds a value/],
    ["a class", FOLDER(ITEM("class Calc {\n  static run(v) {\n    return lookup(v);\n  }\n}", GET("Calc.run(i.price)"))), M172, /Calc is a class/],
    ["declared twice", FOLDER(ITEM("var pick = (v) => v;\nvar pick = lookup;", GET("pick(i.price)"))), M172, /pick is declared more than once/],
    // Globals that reach past the file, and code loaded at run time.
    ["Function", FOLDER(ITEM("", GET('Function("return 1")()'))), M170, /Function is a global a compute may not use/],
    ["host", FOLDER(ITEM("", GET("host.call(i)"))), M170, /host is a global a compute may not use/],
    ["eval", FOLDER(ITEM("", GET('eval("lookup")(i.price)'))), M170, /neither declares nor imports eval/],
    ["import()", FOLDER(ITEM("", GET('import("../lib/rates.server.ts")'))), M170, /^a compute loads code at run time/],
    ["import.meta", FOLDER(ITEM("", GET("import.meta.url"))), M170, /loads code at run time/],
    ["import() in a helper", FOLDER(ITEM('const load = () => import("../lib/rates.server.ts");', GET("load()"))), M170, /^a compute uses load, which loads code at run time/],
    // Scopes as JavaScript reads them: a block's function, a catch variable and a parameter's default.
    ["a block function does not leak", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], get: (i) => {\n    {\n      function lookup(v) { return v; }\n    }\n    return lookup(i.price);\n  } } }")), M051, /uses lookup, which reaches/],
    ["a catch variable does not leak", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], get: (i) => {\n    try { JSON.parse(\"1\"); } catch (lookup) { }\n    return lookup(i.price);\n  } } }")), M051, /uses lookup, which reaches/],
    ["a parameter's default", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], get: (i, run = lookup) => run(i.price) } }")), M051, /uses lookup, which reaches/],
    // Every way into an entry: shorthand, a method, a sibling read through this.
    ["shorthand get", FOLDER(ITEM("const get = (i) => lookup(i.price);", "{ total: { uses: (i) => [i.price], get } }")), M051, /^a compute uses get \(get -> lookup\)/],
    ["method get", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], get(i) { return lookup(i.price); } } }")), M051, /uses lookup, which reaches/],
    ["a sibling read through this", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], helper: lookup, get(i) { return this.helper(i.price); } } }")), M051, /uses lookup, which reaches/],
    // The definition itself.
    ["model passed as a value", FOLDER(ITEM("const make = model;", GET("i.price"))), M171, /^uses model other than as const X = model\("<id>", \{ \.\.\. \}\) at the top of the file/],
    ["a wrapped call", FOLDER(ITEM("", GET("i.price")).replace('= model("crm:item"', '= Object.freeze(model("crm:item"').replace(/\}\);\n$/, "}));\n")), M171, /uses model other than as const X/],
    ["the definition in a variable", FOLDER(`import { f, model } from "@znova/sdk";\n${SERVER_IMPORT}\nconst def = { label: "Item", help: "h", fields: { total: f.decimal("T", 12, 2).help("t").computed() }, computes: ${GET("lookup(i.price)")} };\nexport const Item = model("crm:item", def);\n`), M172, /^a compute uses def: def holds a value/],
    ["a spread into the definition", FOLDER(ITEM(`const base = { computes: ${GET("lookup(i.price)")} };`, GET("i.price")).replace('help: "A thing sold",', 'help: "A thing sold",\n  ...base,')), M172, /^a compute uses base: base holds a value/],
    ["a computed key", FOLDER(ITEM("", GET("lookup(i.price)")).replace("computes:", '["comp" + "utes"]:')), M051, /uses lookup, which reaches/],
    ["extend", FOLDER(ITEM("", GET("lookup(i.price)"), SERVER_IMPORT, "extend")), M051, /uses lookup, which reaches/],
    ["an inherited computes", FOLDER(ITEM(`const base = { computes: ${GET("lookup(i.price)")} };`, GET("i.price")).replace('help: "A thing sold",', 'help: "A thing sold",\n  __proto__: base,')), M172, /^a compute uses base: base holds a value/],
    // model() and extend() from a file that does not import them: the bundle binds them in the shared scope.
    ["model() from a lib file", FOLDER(ITEM("", GET("i.price")), { "lib/tax.ts": `${TAX}export const Other = model("crm:item", { computes: ${GET("lookup(i.price)")} });\n` }), M171, /^names model without importing it, so in the bundle/],
    ["extend() from a logic file", FOLDER(ITEM("", GET("i.price")), { "logic/hack.ts": `export function act() {\n  return extend("crm:item", {});\n}\n` }), M171, /^names extend without importing it/],
    // A lib file the check must read but cannot.
    ["a lib file that does not parse", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export function withTax(v {\n" }), M173, /withTax comes from lib\/tax\.ts, which does not parse/],
    ["a lib file not in the module", FOLDER(ITEM("", GET("gone(i.price)"), `${SERVER_IMPORT}\nimport { gone } from "../lib/gone.ts";`)), M173, /gone is imported from lib\/gone\.ts, which is not a file of the module/],
  ];
  const found = await findings(refused.map(([, folder]) => folder));
  refused.forEach(([name, , code, what], i) => {
    assert.equal(found[i]?.code, code, `${name}: ${found[i]?.what ?? "accepted"}`);
    assert.equal(found[i]?.file, /^(?:model|extend)\(\) from/.test(name) ? (name.includes("lib") ? "lib/tax.ts" : "logic/hack.ts") : "models/item.ts", name);
    assert.match(found[i]?.what ?? "", what, name);
  });
});

test("pure computes are accepted: lib helpers, the file's own functions, constants, frozen tables, locals in every scope", async () => {
  const accepted: [string, Map<string, string>][] = [
    ["a lib helper", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["another name of a lib helper", FOLDER(ITEM("const run = withTax;", GET("run(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["a lib helper using its own helpers and the decimal library", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": 'import { add } from "@znova/sdk/decimal";\nimport { half } from "./half.ts";\nconst RATE = "0.21";\nfunction raw(v: string): string {\n  return add(v, RATE);\n}\nexport function withTax(v: string | null): string | null {\n  return v === null ? null : half(raw(v));\n}\n', "lib/half.ts": "export const half = (v: string): string => v;\n" })],
    ["the decimal library", FOLDER(ITEM("", GET('i.price === null ? null : add(i.price, "1")'), `${SERVER_IMPORT}\nimport { add } from "@znova/sdk/decimal";`))],
    ["the file's own functions and constants", FOLDER(ITEM('const RATE = "0.21";\nlet LABEL = "x";\nconst LIMIT = -5;\nconst TABLE = Object.freeze({ low: "0.1", tiers: Object.freeze([1, 2n, true, null]) });\nfunction pick(v) {\n  return v === null ? RATE : TABLE.low + LABEL + String(LIMIT);\n}\nconst twice = (v) => pick(pick(v));\nconst fact = function inner(n) { return n <= 1 ? 1 : n * inner(n - 1); };\nfunction depth(n) { return n <= 0 ? 0 : depth(n - 1); }\nfunction first() { return arguments[0]; }', GET("twice(i.price) + fact(3) + depth(2) + first(1)")))],
    ["locals in every scope", FOLDER(ITEM("", '{ total: { uses: (i) => [i.price], get: (i) => {\n    const { price } = i;\n    let out = price;\n    for (const k of [1, 2]) { out = String(k); }\n    for (let n = 0; n < 1; n += 1) { out = String(n); }\n    try { JSON.parse("1"); } catch (e) { out = String(e); }\n    var hoisted = Math.max(1, 2);\n    outer: for (const a of [1]) { if (a) break outer; }\n    switch (out) { case "1": { const inCase = 1; out = String(inCase); break; } default: }\n    const C = class K { static m() { return K; } };\n    return C.m() && out !== null ? String(hoisted) : ({ lookup: 1 }).lookup + String(i.lookup);\n  } } }'))],
    ["a var hoisted out of a block", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], get: (i) => {\n    if (i.price === null) { var lookup = (v) => v; }\n    return lookup(i.price);\n  } } }"))],
    ["a method and a sibling", FOLDER(ITEM("", "{ total: { uses: (i) => [i.price], helper: withTax, get(i) { return this.helper(i.price); } } }", `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["a formula and a check on server code", FOLDER(ITEM("", "{ total: { formula: (i) => i.price.round(2) } }"))],
    ["extend", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`, "extend"))],
    ["a local named model in a logic file", FOLDER(ITEM("", GET("i.price")), { "logic/act.ts": "export function act(model, extend) {\n  const pick = (model2) => model2;\n  return pick(model) ?? extend;\n}\n" })],
    ["a model file without model()", FOLDER(`import { defineModel, f } from "@znova/sdk";\n${SERVER_IMPORT}\nexport const M = defineModel("crm:item", { label: "M", help: "h", fields: { a: f.string({ help: "x", pii: false }) } });\nexport const use = () => lookup("1");\n`)],
  ];
  const found = await findings(accepted.map(([, folder]) => folder));
  accepted.forEach(([name], i) => assert.equal(found[i], undefined, `${name}: ${found[i]?.code ?? ""} ${found[i]?.what ?? ""}`));
});

test("a chain of thousands of helpers is read once each, and the message shows its ends", async () => {
  const n = 3000;
  const helpers = Array.from({ length: n }, (_, i) => `function h${i}(v) {\n  return ${i === n - 1 ? "lookup" : `h${i + 1}`}(v);\n}`).join("\n");
  const [found] = await findings([FOLDER(ITEM(helpers, GET("h0(i.price)")))]);
  assert.equal(found?.code, M051);
  assert.match(found?.what ?? "", /^a compute uses h0 \(h0 -> h1 -> h2 -> \.\.\. -> h2998 -> h2999 -> lookup\), which reaches server-only code/);
});

test("the build refuses an impure compute before any module code runs, and a model file that does not parse", async () => {
  await withScratch(async (dir) => {
    const files = (item: string, extra: Readonly<Record<string, string>> = {}): Record<string, string> => ({ "module.ts": MODULE_TS("crm"), "lib/rates.server.ts": SERVER, "lib/tax.ts": TAX, "models/item.ts": item, ...extra });
    const ran = 'throw new Error("module code ran");';
    // The control: the same file with a pure compute runs its top-level code, which throws.
    await assert.rejects(() => build({ dir: writeModule(join(dir, "control"), files(ITEM(ran, GET("i.price")))) }), /module code ran/);
    await assert.rejects(
      () => build({ dir: writeModule(join(dir, "impure"), files(ITEM(ran, GET("myRun(i.price)")).replace(ran, `${ran}\nconst myRun = lookup;`))) }),
      (error: unknown) => {
        const message = error instanceof Error ? error.message : String(error);
        assert.match(message, /^ZN-M051: models\/item\.ts:\d+ a compute uses myRun \(myRun -> lookup\), which reaches server-only code/);
        assert.ok(!message.includes("module code ran"), message);
        return true;
      },
    );
    await assert.rejects(() => build({ dir: writeModule(join(dir, "unparsed"), files(`${ITEM("", GET("i.price"))}\nconst broken = (;\n`)) }), /ZN-M092: models\/item\.ts:\d+ (?:does not parse|cannot be stripped of its types)/);
  });
});

test("the bundle freezes each definition's sections and entries: no file swaps a compute after model()", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "lib/rates.server.ts": SERVER,
      "models/item.ts": ITEM("", GET("i.price")),
      // A logic file runs after the model files in the bundle and shares their scope.
      "logic/swap.ts": "Item.def.computes.total.get = lookup;\nexport function noop() {}\n",
    });
    await assert.rejects(() => build({ dir: root }), /ZN-M040: the top-level code of the logic threw at logic\/swap\.ts:1:\d+: TypeError: Cannot assign to read only property 'get'/);
  });
});
