// Computes reach no server-only code (ZN-M051, ZN-M170 to ZN-M173): `purity.ts` reads every compute on the
// syntax tree of the build's parser, follows every name it reaches and refuses what it cannot prove, before
// any module code runs.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { stripQuietly } from "../src/bundle.ts";
import { hardenerPrelude, loadLibrary, prelude } from "../src/libraries.ts";
import type { Batch, Nested, Params } from "../src/logic-types.ts";
import * as records from "../src/records.ts";
import * as runtime from "../src/runtime.ts";
import { readFolders } from "../src/shadow.ts";
import { build, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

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

/** A line Node's stripper keeps but the TypeScript parser rejects (an octal escape). */
const UNPARSED = 'const octal = "\\08";\n';
/** `function base(v)` at the top of the file and a logic file that stores a server function on it. */
const BASE = "function base(v) {\n  return v;\n}";
const STORE = { "logic/z.ts": `${SERVER_IMPORT}\nbase.impl = lookup;\nexport function noop() {}\n` };
/** A compute whose `get` is the method or function written as `get`. */
const ENTRY = (get: string): string => `{ total: { uses: (i) => [i.price], ${get} } }`;

test("every way a compute reaches server-only code, or something the check cannot follow, is refused with its code", async () => {
  // Name, folder, code, message, and the file it is reported in when not models/item.ts.
  const refused: [string, Map<string, string>, string, RegExp, string?][] = [
    // Caught by the token scan before, still caught.
    ["direct", FOLDER(ITEM("", GET("lookup(i.price)"))), M051, /^a compute uses lookup, which reaches server-only code \(lib\/\*\.server\.ts\): lookup comes from lib\/rates\.server\.ts$/],
    ["alias", FOLDER(ITEM("const run = lookup;", GET("run(i.price)"))), M051, /^a compute uses run \(run -> lookup\), which reaches server-only code/],
    ["helpers", FOLDER(ITEM("function viaHelper(v) {\n  return lookup(v);\n}\nconst twice = (v) => viaHelper(v);", GET("twice(i.price)"))), M051, /^a compute uses twice \(twice -> viaHelper -> lookup\), which reaches/],
    ["spread of a computes object", FOLDER(ITEM(`const shared = ${GET("lookup(i.price)")};`, "{ ...shared }")), M172, /^has in the computes section a spread, a computed key, __proto__/],
    // The three bypasses of the token scan (review 2026-12-18).
    ["computes bound to a name", FOLDER(ITEM(`const myComputes = ${GET("lookup(i.price)")};`, "myComputes")), M171, /^has a computes section that is not an object literal written in the definition/],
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
    ["a let assigned elsewhere", FOLDER(ITEM("let pick = (v) => v;\nexport function swap() {\n  pick = lookup;\n}", GET("pick(i.price)"))), M172, /pick is declared with let or var/],
    ["a let never assigned", FOLDER(ITEM("let pick = (v) => v;", GET("pick(i.price)"))), M172, /^a compute uses pick: pick is declared with let or var, which another file of the module may declare again or assign/],
    // A `var` another bundled file declares again (review of #119, 2).
    ["a var declared again in another model file", FOLDER(ITEM("var h = (v) => v;", GET("h(i.price)")), { "models/other.ts": `${SERVER_IMPORT}\nvar h = lookup;\n` }), M172, /^a compute uses h: h is declared with let or var/],
    ["a var declared again in a logic file", FOLDER(ITEM("var h = (v) => v;", GET("h(i.price)")), { "logic/z.ts": `${SERVER_IMPORT}\nvar h = lookup;\nexport function noop() {}\n` }), M172, /h is declared with let or var/],
    ["an object table", FOLDER(ITEM("const RATES = { pick: lookup };", GET("RATES.pick(i.price)"))), M172, /RATES holds a value the check does not follow/],
    ["a frozen table holding a function", FOLDER(ITEM("const RATES = Object.freeze({ pick: lookup });", GET("RATES.pick(i.price)"))), M172, /RATES holds a value/],
    ["a class", FOLDER(ITEM("class Calc {\n  static run(v) {\n    return lookup(v);\n  }\n}", GET("Calc.run(i.price)"))), M172, /Calc is a class/],
    ["declared twice", FOLDER(ITEM("var pick = (v) => v;\nvar pick = lookup;", GET("pick(i.price)"))), M172, /pick is declared more than once/],
    // A function is an object any file can store on: a followed function or import is only called (review of #119, 3).
    ["a property of a function", FOLDER(ITEM(`${BASE}\nbase.impl = lookup;`, GET("base.impl(i.price)"))), M172, /^a compute uses base: base is a function, which a compute may only call, base\(\.\.\.\), never read, pass on or store/],
    ["a property of an import", FOLDER(ITEM("", GET("withTax.call(null, i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`)), M172, /^a compute uses withTax: withTax is an import, which a compute may only call/],
    ["a function aliased inside the compute", FOLDER(ITEM(BASE, ENTRY("get: (i) => {\n    const b = base;\n    return b.impl(i.price);\n  }")), STORE), M172, /^a compute uses base: base is a function, which a compute may only call/],
    ["a function behind a comma", FOLDER(ITEM(BASE, GET("(0, base).impl(i.price)")), STORE), M172, /base is a function, which a compute may only call/],
    ["a function read by Reflect.get", FOLDER(ITEM(BASE, GET('Reflect.get(base, "impl")(i.price)')), STORE), M172, /base is a function, which a compute may only call/],
    ["a function's own name", FOLDER(ITEM("const base = function me(v) {\n  return me.impl(v);\n};", GET("base(i.price)")), STORE), M172, /^a compute uses base, which names me, the function's own name, other than to call it/],
    ["an entry function's own name", FOLDER(ITEM("", ENTRY("get: function me(i) {\n    return me.impl(i.price);\n  }"))), M172, /^a compute names me, the function's own name, other than to call it/],
    ["a lib import aliased inside the compute", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const t = withTax;\n    return t.impl(i.price);\n  }"), `${SERVER_IMPORT}\n${TAX_IMPORT}`)), M172, /^a compute uses withTax: withTax is an import, which a compute may only call/],
    ["another name of a lib helper", FOLDER(ITEM("const run = withTax;", GET("run(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`)), M172, /^a compute uses run \(run -> withTax\): withTax is an import, which a compute may only call/],
    ["an SDK function passed on", FOLDER(ITEM("", GET("[i.price].map(add)"), `${SERVER_IMPORT}\nimport { add } from "@znova/sdk/decimal";`)), M172, /^a compute uses add: add is an import, which a compute may only call.*: call add\(\.\.\.\) by its own name, inside an arrow where a callback is needed \(xs\.map\(\(x\) => add\(x\)\)\)$/],
    ["this in a method", FOLDER(ITEM("", ENTRY("get(i) {\n    return this.uses(i);\n  }"))), M172, /^a compute reads this, which could reach the function itself/],
    ["super in a method", FOLDER(ITEM("", ENTRY("get(i) {\n    return super.toString();\n  }"))), M172, /^a compute reads super/],
    ["this in a helper", FOLDER(ITEM("function helper(v) {\n  return this === undefined ? v : this.impl(v);\n}", GET("helper(i.price)"))), M172, /^a compute uses helper, which reads this/],
    // Globals that reach past the file, and code loaded at run time.
    ["Function", FOLDER(ITEM("", GET('Function("return 1")()'))), M170, /Function is a global a compute may not use/],
    ["host", FOLDER(ITEM("", GET("host.call(i)"))), M170, /host is a global a compute may not use/],
    ["eval", FOLDER(ITEM("", GET('eval("lookup")(i.price)'))), M170, /neither declares nor imports eval/],
    ["import()", FOLDER(ITEM("", GET('import("../lib/rates.server.ts")'))), M170, /^a compute loads code at run time/],
    ["import.meta", FOLDER(ITEM("", GET("import.meta.url"))), M170, /loads code at run time/],
    ["import() in a helper", FOLDER(ITEM('const load = () => import("../lib/rates.server.ts");', GET("load()"))), M170, /^a compute uses load, which loads code at run time/],
    // Scopes as JavaScript reads them: a block's function, a catch variable and a parameter's default.
    ["a block function does not leak", FOLDER(ITEM("", ENTRY("get: (i) => {\n    {\n      function lookup(v) { return v; }\n    }\n    return lookup(i.price);\n  }"))), M051, /uses lookup, which reaches/],
    ["a catch variable does not leak", FOLDER(ITEM("", ENTRY("get: (i) => {\n    try { JSON.parse(\"1\"); } catch (lookup) { }\n    return lookup(i.price);\n  }"))), M051, /uses lookup, which reaches/],
    ["a parameter's default", FOLDER(ITEM("", ENTRY("get: (i, run = lookup) => run(i.price)"))), M051, /uses lookup, which reaches/],
    // A default is read before the body's own names exist, so it reads the outer one (review of #119, 1).
    ["a default before a body var", FOLDER(ITEM("", ENTRY("get(i, run = lookup) {\n    var lookup;\n    return run(i.price);\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a default before a body let", FOLDER(ITEM("", ENTRY("get(i, run = lookup) {\n    let lookup = 1;\n    return run(i.price) + lookup;\n  }"))), M051, /^a compute uses lookup, which reaches/],
    ["a default before a body function", FOLDER(ITEM("", ENTRY("get(i, run = lookup) {\n    function lookup() {}\n    return run(i.price);\n  }"))), M051, /^a compute uses lookup, which reaches/],
    ["a default before an arrow's body var", FOLDER(ITEM("", ENTRY("get: (i, run = lookup) => {\n    var lookup;\n    return run(i.price);\n  }"))), M051, /^a compute uses lookup, which reaches/],
    ["a default in a helper before its body var", FOLDER(ITEM("function helper(v, run = lookup) {\n  var lookup;\n  return run(v);\n}", GET("helper(i.price)"))), M051, /^a compute uses helper \(helper -> lookup\), which reaches/],
    // Every way into an entry: shorthand, a method, a sibling read through this.
    ["shorthand get", FOLDER(ITEM("const get = (i) => lookup(i.price);", ENTRY("get"))), M171, /^has get of compute total that is not a function written in the entry/],
    ["method get", FOLDER(ITEM("", ENTRY("get(i) { return lookup(i.price); }"))), M051, /uses lookup, which reaches/],
    ["a value in an entry", FOLDER(ITEM("", ENTRY("helper: lookup, get(i) { return this.helper(i.price); }"))), M171, /^has helper of compute total that is not a function written in the entry/],
    ["a get made when the file loads", FOLDER(ITEM("const make = () => (i) => i.price;", ENTRY("get: make()"))), M171, /^has get of compute total that is not a function/],
    // The definition, its computes section and each entry: literals with plain keys (review of #119, 4).
    ["model passed as a value", FOLDER(ITEM("const make = model;", GET("i.price"))), M171, /^uses model other than as const X = model\("<id>", \{ \.\.\. \}\) at the top of the file/],
    ["a wrapped call", FOLDER(ITEM("", GET("i.price")).replace('= model("crm:item"', '= Object.freeze(model("crm:item"').replace(/\}\);\n$/, "}));\n")), M171, /uses model other than as const X/],
    ["the definition in a variable", FOLDER(`import { f, model } from "@znova/sdk";\n${SERVER_IMPORT}\nconst def = { label: "Item", help: "h", fields: { total: f.decimal("T", 12, 2).help("t").computed() }, computes: ${GET("lookup(i.price)")} };\nexport const Item = model("crm:item", def);\n`), M171, /^passes a definition that is not an object literal written in the call/],
    ["the definition a function", FOLDER(`import { model } from "@znova/sdk";\nfunction def() {}\nexport const Item = model("crm:item", def);\n`), M171, /^passes a definition that is not an object literal/],
    ["a spread into the definition", FOLDER(ITEM(`const base = { computes: ${GET("lookup(i.price)")} };`, GET("i.price")).replace('help: "A thing sold",', 'help: "A thing sold",\n  ...base,')), M172, /^has in the definition a spread, a computed key, __proto__/],
    ["a computed key", FOLDER(ITEM("", GET("lookup(i.price)")).replace("computes:", '["comp" + "utes"]:')), M172, /^has in the definition a spread, a computed key/],
    ["extend", FOLDER(ITEM("", GET("lookup(i.price)"), SERVER_IMPORT, "extend")), M051, /uses lookup, which reaches/],
    ["an inherited computes", FOLDER(ITEM(`const base = { computes: ${GET("lookup(i.price)")} };`, GET("i.price")).replace('help: "A thing sold",', 'help: "A thing sold",\n  __proto__: base,')), M172, /^has in the definition a spread, a computed key, __proto__/],
    ["a computes getter", FOLDER(ITEM(`const box = ${GET("lookup(i.price)")};`, GET("i.price")).replace("computes:", "get computes() {\n    return box;\n  },\n  other:")), M172, /^has in the definition a spread, a computed key, __proto__, a method, a getter or a setter/],
    ["a computes method", FOLDER(ITEM("", GET("i.price")).replace("computes:", "computes() {},\n  other:")), M172, /^has in the definition a spread/],
    ["an entry bound to a name", FOLDER(ITEM("const ent = (i) => i.price;", "{ total: ent }")), M171, /^has a compute total that is not an object literal written in the computes section/],
    ["an entry inheriting", FOLDER(ITEM("const base = { get: lookup };", ENTRY("get: (i) => i.price, __proto__: base"))), M172, /^has in compute total a spread, a computed key, __proto__, a getter or a setter/],
    ["a spread into an entry", FOLDER(ITEM("const parts = { get: lookup };", ENTRY("...parts"))), M172, /^has in compute total a spread/],
    ["a getter in an entry", FOLDER(ITEM("", ENTRY("get get() { return lookup; }"))), M172, /^has in compute total a spread, a computed key, __proto__, a getter or a setter/],
    ["an entry under a computed key", FOLDER(ITEM("", '{ ["to" + "tal"]: { uses: (i) => [i.price], get: (i) => lookup(i.price) } }')), M172, /^has in the computes section a spread, a computed key/],
    ["an entry named __proto__", FOLDER(ITEM("", "{ __proto__: { total: { uses: (i) => [i.price], get: (i) => lookup(i.price) } } }")), M172, /^has in the computes section a spread, a computed key, __proto__/],
    // model() and extend() from a file that does not import them: the bundle binds them in the shared scope.
    ["model() from a lib file", FOLDER(ITEM("", GET("i.price")), { "lib/tax.ts": `${TAX}export const Other = model("crm:item", { computes: ${GET("lookup(i.price)")} });\n` }), M171, /^names model without importing it, so in the bundle/, "lib/tax.ts"],
    ["extend() from a logic file", FOLDER(ITEM("", GET("i.price")), { "logic/hack.ts": `export function act() {\n  return extend("crm:item", {});\n}\n` }), M171, /^names extend without importing it/, "logic/hack.ts"],
    // A file the check must read but cannot: every bundled file shares the scope (review of #119, 5).
    // Node strips these, but the parser rejects them: the bundle could still hold them.
    ["a lib file that does not parse", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": `${TAX}${UNPARSED}` }), M173, /^does not parse \(Octal escape sequences are not allowed.*\), so the check of today, always and never cannot read it, and the compute check reads every lib, model and logic file/, "lib/tax.ts"],
    ["a logic file that does not parse", FOLDER(ITEM("", GET("i.price")), { "logic/z.ts": `${UNPARSED}export function noop() {}\n` }), M173, /^does not parse .*, and the compute check reads every lib, model and logic file/, "logic/z.ts"],
    // A file Node cannot strip stays the bundle's to refuse (ZN-M040); a compute that reaches one is refused here.
    ["a lib file Node cannot strip", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export function withTax(v {\n" }), M173, /^a compute uses withTax: withTax comes from lib\/tax\.ts, which does not parse/],
    ["a lib file not in the module", FOLDER(ITEM("", GET("gone(i.price)"), `${SERVER_IMPORT}\nimport { gone } from "../lib/gone.ts";`)), M173, /gone is imported from lib\/gone\.ts, which is not a file of the module/],
    // A binding an import leads to is admitted by the same rules as the model file's own (review of #119, round 3, 1a to 1d).
    ["a lib function a logic file assigns", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "logic/z.ts": `${SERVER_IMPORT}\nwithTax = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses withTax: withTax is assigned somewhere in the module/],
    ["a lib function's helper a logic file assigns", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": 'import { half } from "./half.ts";\nexport function withTax(v) {\n  return half(v);\n}\n', "lib/half.ts": "export function half(v) {\n  return v;\n}\n", "logic/z.ts": `${SERVER_IMPORT}\nhalf = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses withTax \(withTax -> half\): half is assigned somewhere in the module/],
    ["a lib let", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export let withTax = (v) => v;\n" }), M172, /^a compute uses withTax: withTax is declared with let or var/],
    ["a lib var", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export var withTax = function (v) {\n  return v;\n};\n" }), M172, /^a compute uses withTax: withTax is declared with let or var/],
    ["a lib re-export", FOLDER(ITEM("", GET("hb(i.price)"), `${SERVER_IMPORT}\nimport { hb } from "../lib/tax.ts";`), { "lib/tax.ts": 'import { hb } from "./b.ts";\nexport { hb };\n', "lib/b.ts": 'import { lookup } from "./rates.server.ts";\nexport function hb(v) {\n  return lookup(v);\n}\n' }), M051, /^a compute uses hb \(hb -> lookup\), which reaches server-only code \(lib\/\*\.server\.ts\): lookup comes from lib\/rates\.server\.ts$/],
    ["a lib re-export of a server file", FOLDER(ITEM("", GET("lookup(i.price)"), 'import { lookup } from "../lib/tax.ts";'), { "lib/tax.ts": 'import { lookup } from "./rates.server.ts";\nexport { lookup };\n' }), M051, /^a compute uses lookup, which reaches server-only code \(lib\/\*\.server\.ts\): lookup comes from lib\/rates\.server\.ts$/],
    ["a lib re-export of a missing file", FOLDER(ITEM("", GET("hb(i.price)"), `${SERVER_IMPORT}\nimport { hb } from "../lib/tax.ts";`), { "lib/tax.ts": 'import { hb } from "./b.ts";\nexport { hb };\n' }), M173, /^a compute uses hb: hb is imported from lib\/b\.ts, which is not a file of the module/],
    ["a lib re-export of an aliased import", FOLDER(ITEM("", GET("hb(i.price)"), `${SERVER_IMPORT}\nimport { hb } from "../lib/tax.ts";`), { "lib/tax.ts": 'import { lookup as hb } from "./rates.server.ts";\nexport { hb };\n' }), M172, /^a compute uses hb: hb is imported in a form the check does not follow/],
    ["arguments.callee", FOLDER(ITEM("", ENTRY("get: function (i) {\n    return arguments.callee.impl(i.price);\n  }"))), M172, /^a compute reads arguments\.callee, which would reach the function itself/],
    // A followed function is a plain or async one: a generator's result inherits from the function's own prototype,
    // which a logic file can store on (review of #119, round 4, 1).
    ["a lib generator", FOLDER(ITEM("", GET("withTax(i.price).impl(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export function* withTax(v) {\n  yield v;\n}\n", "logic/z.ts": `${SERVER_IMPORT}\nwithTax.prototype.impl = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses withTax: withTax is a generator or a function of a kind the check does not follow/],
    ["a lib async generator", FOLDER(ITEM("", GET("withTax(i.price).impl(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": "export async function* withTax(v) {\n  yield v;\n}\n", "logic/z.ts": `${SERVER_IMPORT}\nwithTax.prototype.impl = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses withTax: withTax is a generator/],
    ["a const generator expression", FOLDER(ITEM("const g = function* () {\n  yield 1;\n};", GET("g().impl(i.price)")), { "logic/z.ts": `${SERVER_IMPORT}\ng.prototype.impl = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses g: g is a generator/],
    ["a generator's result's prototype", FOLDER(ITEM("function* g() {\n  yield 1;\n}", GET("Object.getPrototypeOf(g()).impl(i.price)")), { "logic/z.ts": `${SERVER_IMPORT}\ng.prototype.impl = lookup;\nexport function noop() {}\n` }), M172, /^a compute uses g: g is a generator/],
    ["a generator method as get", FOLDER(ITEM("", ENTRY("*get(i) {\n    yield i.price;\n  }"))), M172, /^has get of compute total that is a generator or a function of a kind the check does not follow/],
    ["a generator function as get", FOLDER(ITEM("", ENTRY("get: function* (i) {\n    yield i.price;\n  }"))), M172, /^has get of compute total that is a generator/],
    // SDK imports: only the names the bundle binds, in a model file, and the libraries module code may use (round 4, 3).
    ["an internal SDK library", FOLDER(ITEM("", GET("rowClass(i.price)"), `${SERVER_IMPORT}\nimport { rowClass } from "@znova/sdk/records";`)), M172, /^a compute uses rowClass: rowClass is imported from "@znova\/sdk\/records", which is not a lib file/],
    ["an SDK name the bundle does not bind", FOLDER(ITEM("", GET("definition(i.price)"), `${SERVER_IMPORT}\nimport { definition } from "@znova/sdk";`)), M172, /^a compute uses definition: definition is imported from "@znova\/sdk", which is not a lib file/],
    ["an SDK name in a lib file", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": 'import { today } from "@znova/sdk";\nexport function withTax(v) {\n  return today(v);\n}\n' }), M172, /^a compute uses withTax \(withTax -> today\): today is imported from "@znova\/sdk", which is not a lib file/],
    // A computed key, a decorator and a class expression's decorator are read where the function or class is
    // made, never in its own scope: `[x](x)` names the outer x (system review 2026-12-21).
    ["a method's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { [lookup](lookup) { return lookup; } };\n    return o === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a getter's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { get [arguments]() { return 1; } };\n    return o === null ? null : i.price;\n  }"))), M170, /^a compute uses arguments: models\/item\.ts neither declares nor imports arguments/],
    ["a setter's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { set [lookup](lookup) { } };\n    return o === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a class expression method's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const C = class { [lookup](lookup) { return lookup; } };\n    return C === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a static method's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const C = class { static [lookup](lookup) { return lookup; } };\n    return C === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a class declaration's getter key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    class K { static get [arguments]() { return 1; } }\n    return K === null ? null : i.price;\n  }"))), M170, /^a compute uses arguments: models\/item\.ts neither declares nor imports arguments/],
    ["a default beside a computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { [i.price](run = lookup) { return run; } };\n    return o === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a method's decorator", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const C = class { @lookup m(lookup) { return lookup; } };\n    return C === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a class expression's decorator", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const C = @lookup class lookup { };\n    return C === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    // A parameter's decorator never reaches the walk: the parser refuses it, and the file with it.
    ["a parameter's decorator", FOLDER(ITEM("", ENTRY("get: (i) => {\n    class K { m(@lookup lookup) { return lookup; } }\n    return K === null ? null : i.price;\n  }"))), M173, /^does not parse \(Decorators are not valid here\.\)/],
    // Pins of the review of #149: the same reads reached through a class declaration, a nested class, a default, a pair.
    ["a class declaration method's computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    class K { [lookup](lookup) { return lookup; } }\n    return K === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a nested class in a computed key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { [class { static [lookup] = 1; }.x](lookup) { return lookup; } };\n    return o === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a method in an object default", FOLDER(ITEM("", ENTRY("get(i, a = { [lookup](lookup) { return lookup; } }) {\n    return a === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    ["a getter and setter pair on one key", FOLDER(ITEM("", ENTRY("get: (i) => {\n    const o = { set [lookup](lookup) { }, get [lookup]() { return 1; } };\n    return o === null ? null : i.price;\n  }"))), M051, /^a compute uses lookup, which reaches server-only code/],
    // An alias of a function, even called, is refused with a message saying to call the function directly (review 2026-12-21).
    ["a local alias of a function, called", FOLDER(ITEM(BASE, ENTRY("get: (i) => {\n    const run = base;\n    return run(i.price);\n  }"))), M172, /^a compute uses base: base is a function, which a compute may only call, base\(\.\.\.\), never read, pass on or store; another name for it is refused too, even when called \(const run = base; run\(\.\.\.\)\): call base\(\.\.\.\) by its own name, inside an arrow where a callback is needed \(xs\.map\(\(x\) => base\(x\)\)\)$/],
    ["a top-level alias of a function, called", FOLDER(ITEM(`${BASE}\nconst run = base;`, GET("run(i.price)"))), M172, /^a compute uses run \(run -> base\): base is a function, which a compute may only call, base\(\.\.\.\), never read, pass on or store; another name for it is refused too, even when called/],
  ];
  const found = await findings(refused.map(([, folder]) => folder));
  refused.forEach(([name, , code, what, file], i) => {
    assert.equal(found[i]?.code, code, `${name}: ${found[i]?.what ?? "accepted"}`);
    assert.equal(found[i]?.file, file ?? "models/item.ts", name);
    assert.match(found[i]?.what ?? "", what, name);
  });
});

test("pure computes are accepted: lib helpers, the file's own functions, constants, frozen tables, locals in every scope", async () => {
  const accepted: [string, Map<string, string>][] = [
    ["a lib helper", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["async helpers and an async get", FOLDER(ITEM("async function later(v) {\n  return v;\n}\nconst soon = async (v) => later(v);", ENTRY("async get(i) {\n    return soon(i.price);\n  }")))],
    ["today() from @znova/sdk", FOLDER(ITEM("", GET("today() === null ? null : i.price")).replace("import { f, model }", "import { f, model, today }"))],
    ["a lib helper called in parentheses and optionally", FOLDER(ITEM("", GET("(withTax)(i.price) ?? withTax?.(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["a lib helper using its own helpers and the decimal library", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`), { "lib/tax.ts": 'import { add } from "@znova/sdk/decimal";\nimport { half } from "./half.ts";\nconst RATE = "0.21";\nfunction raw(v: string): string {\n  return add(v, RATE);\n}\nexport function withTax(v: string | null): string | null {\n  return v === null ? null : half(raw(v));\n}\n', "lib/half.ts": "export const half = (v: string): string => v;\n" })],
    ["the decimal library", FOLDER(ITEM("", GET('i.price === null ? null : add(i.price, "1")'), `${SERVER_IMPORT}\nimport { add } from "@znova/sdk/decimal";`))],
    ["the file's own functions and constants", FOLDER(ITEM('const RATE = "0.21";\nconst LABEL = "x";\nconst LIMIT = -5;\nconst TABLE = Object.freeze({ low: "0.1", tiers: Object.freeze([1, 2n, true, null]) });\nfunction pick(v) {\n  return v === null ? RATE : TABLE.low + LABEL + String(LIMIT);\n}\nconst twice = (v) => pick(pick(v));\nconst fact = function inner(n) { return n <= 1 ? 1 : n * inner(n - 1); };\nfunction depth(n) { return n <= 0 ? 0 : depth(n - 1); }\nfunction first() { return arguments[0]; }', GET("twice(i.price) + fact(3) + depth(2) + first(1)")))],
    ["locals in every scope", FOLDER(ITEM("", ENTRY('get: (i) => {\n    const { price } = i;\n    let out = price;\n    for (const k of [1, 2]) { out = String(k); }\n    for (let n = 0; n < 1; n += 1) { out = String(n); }\n    try { JSON.parse("1"); } catch (e) { out = String(e); }\n    var hoisted = Math.max(1, 2);\n    outer: for (const a of [1]) { if (a) break outer; }\n    switch (out) { case "1": { const inCase = 1; out = String(inCase); break; } default: }\n    const C = class K { static m() { return K; } };\n    function local(v) { return v; }\n    const pass = [local, (v) => v];\n    return C.m() && out !== null && pass.length > 0 ? String(hoisted) : ({ lookup: 1 }).lookup + String(i.lookup);\n  }')))],
    ["a var hoisted out of a block", FOLDER(ITEM("", ENTRY("get: (i) => {\n    if (i.price === null) { var lookup = (v) => v; }\n    return lookup(i.price);\n  }")))],
    ["defaults reading parameters, and a body var of a parameter's name", FOLDER(ITEM("", ENTRY("get(i, p = i.price, q = withTax(p)) {\n    var p;\n    return q ?? p;\n  }"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["a method", FOLDER(ITEM("", ENTRY("get(i) { return withTax(i.price); }"), `${SERVER_IMPORT}\n${TAX_IMPORT}`))],
    ["a function expression and a formula", FOLDER(ITEM("", "{ total: { uses: function (i) { return [i.price]; }, get: function named(i) { return i.price; } }, other: { formula: (i) => i.price.round(2) } }"))],
    ["a formula and a check on server code", FOLDER(ITEM("", "{ total: { formula: (i) => i.price.round(2) } }"))],
    ["string keys", FOLDER(ITEM("", '{ "total": { "uses": (i) => [i.price], "get": (i) => i.price } }').replace("computes:", '"computes":'))],
    ["extend", FOLDER(ITEM("", GET("withTax(i.price)"), `${SERVER_IMPORT}\n${TAX_IMPORT}`, "extend"))],
    ["a local named model in a logic file", FOLDER(ITEM("", GET("i.price")), { "logic/act.ts": "export function act(model, extend) {\n  const pick = (model2) => model2;\n  return pick(model) ?? extend;\n}\n" })],
    ["a computed key the compute may read, beside a parameter of the same name", FOLDER(ITEM('const KEY = "k";', ENTRY("get: (i) => {\n    const o = { [KEY](KEY) { return KEY; }, get [KEY]() { return 1; }, set [i.price](v) { } };\n    const C = class { static [KEY](KEY) { return KEY; } };\n    return o === null || C === null ? null : i.price;\n  }")))],
    ["arguments of a function in a field initializer, and in a method's key", FOLDER(ITEM("", ENTRY("get(i) {\n    const C = class { f = function () { return arguments[0]; }; [arguments[0]]() { return 1; } };\n    return C === null ? null : i.price;\n  }")))],
    // The form the "only call" message suggests for a callback.
    ["a function called inside an arrow passed as a callback", FOLDER(ITEM(BASE, GET("[i.price].map((x) => base(x))[0] ?? null")))],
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
    // Node cannot strip it: unreadable, refused when the build loads it (ZN-M092 with its reason).
    await assert.rejects(() => build({ dir: writeModule(join(dir, "unstripped"), files(`${ITEM("", GET("i.price"))}\nconst broken = (;\n`)) }), /ZN-M092: models\/item\.ts:\d+ (?:does not parse|cannot be stripped of its types)/);
    // Node strips it but the parser rejects it: refused before anything loads, since the bundle could hold it.
    await assert.rejects(
      () => build({ dir: writeModule(join(dir, "unparsed"), files(ITEM(ran, GET("i.price")), { "logic/z.ts": `${UNPARSED}export function noop() {}\n` })) }),
      (error: unknown) => {
        const message = error instanceof Error ? error.message : String(error);
        assert.match(message, /^ZN-M173: logic\/z\.ts:1 does not parse .*, and the compute check reads every lib, model and logic file/);
        assert.ok(!message.includes("module code ran"), message);
        return true;
      },
    );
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

test("the bundle's model() refuses a definition, section or entry that is not plain data, and freezes the rest", () => {
  const server = (): string => "server";
  const box = { t: { uses: () => [], get: server } };
  // An entry that is a function: a file could store get on it later (review of #119, 4a).
  const entry = Object.assign(() => 0, { uses: () => [], get: () => 1 });
  assert.throws(() => runtime.model("t:a", { computes: { t: entry } }), /an entry of a section is a function, not plain data/);
  // An entry inheriting get: a file could change what it inherits (4b).
  const base: Record<string, unknown> = {};
  assert.throws(() => runtime.model("t:b", { computes: { t: { uses: [], __proto__: base } } }), /an entry of a section inherits from something other than a plain object/);
  // A definition that is a function (4c), a section that is one, and arrays as definitions.
  assert.throws(() => runtime.model("t:c", Object.assign(() => 0, { computes: box })), /a definition is not an object literal/);
  assert.throws(() => runtime.model("t:c2", [box]), /a definition is not an object literal/);
  assert.throws(() => runtime.model("t:c3", { computes: Object.assign(() => 0, box) }), /a section of a definition is a function, not plain data/);
  // A getter, which could answer differently after the freeze, on the definition (4d), a section or an entry; no getter runs.
  let ran = false;
  const getter = (at: object, key: string): object =>
    Object.defineProperty(at, key, {
      get: () => {
        ran = true;
        return box;
      },
      enumerable: false,
    });
  assert.throws(() => runtime.model("t:d", getter({}, "computes")), /a definition has a getter or a setter, not plain data/);
  assert.throws(() => runtime.model("t:d2", { computes: getter({}, "t") }), /a section of a definition has a getter or a setter/);
  assert.throws(() => runtime.model("t:d3", { computes: { t: getter({ uses: () => [] }, "get") } }), /an entry of a section has a getter or a setter/);
  assert.equal(ran, false);
  // `capabilities` may hold a condition, which the build has evaluated; what else a function can be is refused there too.
  const locked = Object.assign(() => 0, { note: { at: 1 } });
  assert.equal(runtime.model("t:l", { capabilities: { immutableWhen: locked, history: true }, computes: box }).def, runtime.definition("t:l"));
  assert.ok(Object.isFrozen(locked) && Object.isFrozen(locked.note));
  assert.throws(() => runtime.model("t:l2", { capabilities: { immutableWhen: getter(() => 0, "note") } }), /a function of a section has a getter or a setter/);
  assert.throws(() => runtime.model("t:l3", { capabilities: { immutableWhen: Object.setPrototypeOf(() => 0, base) as object } }), /a function of a section inherits from something other than a plain function/);
  assert.throws(() => runtime.model("t:l4", { capabilities: getter({}, "immutableWhen") }), /a section of a definition has a getter or a setter/);
  assert.throws(() => runtime.model("t:l5", { capabilities: Object.assign(() => 0, { immutableWhen: () => 0 }) }), /a section of a definition is a function/);
  assert.equal(ran, false);
  for (const section of ["fields", "computes", "defaults", "checks", "suggest", "actions", "access", "principal"]) {
    assert.throws(() => runtime.model(`t:l_${section}`, { [section]: { t: () => 0 } }), /an entry of a section is a function, not plain data/, section);
  }
  // A class instance as a section.
  assert.throws(() => runtime.extend("t:e", { computes: new (class Box {})() }), /a section of a definition inherits/);
  // Plain data: literals, null prototypes, arrays, primitives and the field chains' proxies pass, and are frozen.
  const def = { label: "T", computes: { t: { uses: () => [], get: () => 1 } }, capabilities: { search: ["a"], history: true }, order: [{ field: "a" }], bare: Object.assign(Object.create(null) as object, { x: { y: 1 } }) };
  const kept = runtime.model("t:f", def);
  assert.equal(kept.def, def);
  for (const frozen of [def, def.computes, def.computes.t, def.capabilities, def.capabilities.search, def.order, def.bare]) assert.ok(Object.isFrozen(frozen));
  // Hardened all the way down: the entry's functions and anything deeper too (review of #119, round 3).
  assert.deepEqual(unfrozen(kept), []);
  assert.ok(Object.isFrozen(def.computes.t.get) && Object.isFrozen(def.bare.x));
  // Built-ins whose contents freezing leaves open are refused, not frozen in name only.
  assert.throws(() => runtime.model("t:g", { capabilities: { search: { seen: new Map() } } }), /a Map cannot be hardened/);
  assert.throws(() => runtime.model("t:h", { capabilities: { search: { at: new Date(0) } } }), /a Date cannot be hardened/);
  // Definitions get the checks on every object, whatever its prototype (review of #119, round 4, 2).
  assert.throws(() => runtime.model("t:i", { capabilities: { search: { seen: Object.setPrototypeOf(new Map(), Object.prototype) as object } } }), /a Map cannot be hardened/);
  assert.throws(() => runtime.model("t:j", { capabilities: { search: { at: Object.setPrototypeOf(new Date(0), null) as object } } }), /a Date cannot be hardened/);
  assert.throws(() => runtime.model("t:k", { capabilities: { search: { ids: Object.setPrototypeOf(new WeakSet(), null) as object } } }), /a WeakSet cannot be hardened/);
  // The conditions are one frozen value each, never made per call.
  assert.equal(runtime.always(), runtime.always());
  assert.equal(runtime.never(), runtime.never());
});

// ── Hardening (review of #119, round 3, 2) ──

/** Objects the realm owns: a hardened graph stops there (the runtime's realm freezes them itself). */
const BUILT_IN: ReadonlySet<unknown> = new Set([Object.prototype, Function.prototype, Array.prototype, globalThis]);

/**
 * Every object reachable from `root` that is not frozen, by path: own properties read from their descriptors
 * (values, getters and setters, none called), prototypes, and so constructors and function objects with their
 * own `prototype`. Built-ins are not entered.
 */
function unfrozen(root: unknown): string[] {
  const open: string[] = [];
  const seen = new Set<unknown>();
  const stack: [unknown, string][] = [[root, "root"]];
  for (let next = stack.pop(); next !== undefined; next = stack.pop()) {
    const [value, path] = next;
    if ((typeof value !== "object" || value === null) && typeof value !== "function") continue;
    if (seen.has(value) || BUILT_IN.has(value)) continue;
    seen.add(value);
    if (!Object.isFrozen(value)) open.push(path);
    for (const key of Reflect.ownKeys(value)) {
      const d = Object.getOwnPropertyDescriptor(value, key);
      const name = `${path}.${String(key)}`;
      if (d === undefined) continue;
      if ("value" in d) stack.push([d.value, name]);
      // oxlint-disable-next-line typescript/unbound-method -- walked, never called
      if (d.get !== undefined) stack.push([d.get, `${name}<get>`]);
      // oxlint-disable-next-line typescript/unbound-method -- walked, never called
      if (d.set !== undefined) stack.push([d.set, `${name}<set>`]);
    }
    stack.push([Object.getPrototypeOf(value), `${path}.<proto>`]);
  }
  return open;
}

const PARAMS = { now: 0, today: "2024-01-31", user: "7", company: "3", companies: ["3"], tenant: "1", args: {} } as unknown as Params;
/** Fields of every kind that makes an object: a plain value, a ref by id (a handle), a ref loaded (a row) and children. */
const READS = { state: { k: "enum" }, customer: { k: "ref", a: ["name"] }, contact: { k: "ref", s: { name: { k: "string" } } }, lines: { k: "children", s: { amount: { k: "decimal" } } } } as const;
const FIELDS = { state: { k: "enum", w: true }, lines: { k: "children", t: "t:line", inv: "order", w: true } } as const;

/** One order with a customer by id, a contact loaded and one line. */
function batch(): Batch {
  const one = (cols: Record<string, unknown>): Nested => ({ length: 1, offsets: Uint32Array.from([0, 1]), cols, valid: {} }) as unknown as Nested;
  return { length: 1, cols: { id: BigInt64Array.from([1n]), state: ["draft"], customer: BigInt64Array.from([5n]), contact: one({ id: BigInt64Array.from([6n]), name: ["P"] }), lines: one({ id: BigInt64Array.from([7n]), amount: ["1.00"] }) }, valid: {} } as unknown as Batch;
}

test("every object a compute or an action reaches from a record, a draft, a handle or today() is frozen all the way down", () => {
  const Row = records.rowClass(READS);
  const row = new Row(batch(), 0) as unknown as Record<string, unknown>;
  const handle = row["customer"];
  assert.equal(typeof handle, "object");
  let draft: unknown;
  records.action((d: unknown) => {
    draft = d;
    return undefined;
  }, false, "t:order", READS, FIELDS, batch(), PARAMS);
  const reached: [string, unknown][] = [
    ["row", row],
    ["handle", handle],
    ["related row", row["contact"]],
    ["children", row["lines"]],
    ["draft", draft],
    ["today()", runtime.today()],
    ["today().plus(1)", (runtime.today() as unknown as { plus: (n: number) => unknown }).plus(1)],
    ["me", runtime.me],
    ["always()", runtime.always()],
  ];
  for (const [name, value] of reached) assert.deepEqual(unfrozen(value), [], name);
  // The walk reached what the review named: the base classes behind each class, their prototypes and getters.
  const RecordBase = Object.getPrototypeOf(Row) as object;
  assert.equal(Object.getPrototypeOf(Object.getPrototypeOf((draft as object).constructor)), RecordBase);
  // oxlint-disable-next-line typescript/unbound-method -- the getter is checked for frozenness, never called
  assert.ok(Object.isFrozen(RecordBase) && Object.isFrozen(Object.getOwnPropertyDescriptor(Row.prototype, "state")?.get));
  assert.ok(Object.isFrozen((runtime.today() as unknown as { plus: object }).plus));
});

/** What storing a property on a frozen object throws in strict code. */
const NOT_EXTENSIBLE = /^TypeError: Cannot add property impl, object is not extensible$/;

test("the review's run-time bypasses throw: nothing stores on today()'s methods or on a record's classes", () => {
  const lookup = (): string => "server";
  const store = (at: unknown): void => {
    (at as Record<string, unknown>)["impl"] = lookup;
  };
  // A model file's top level: `today().plus.impl = lookup`, then a compute calls `today().plus.impl(i.price)`.
  assert.throws(() => store((runtime.today() as unknown as { plus: object }).plus), NOT_EXTENSIBLE);
  // An action: `Object.getPrototypeOf(Object.getPrototypeOf(draft.constructor)).impl = lookup`, then a compute
  // reads `Object.getPrototypeOf(i.constructor).impl(i.price)`.
  records.action((draft: unknown) => {
    const base = Object.getPrototypeOf(Object.getPrototypeOf((draft as object).constructor)) as object;
    assert.throws(() => store(base), NOT_EXTENSIBLE);
    assert.throws(() => store((draft as object).constructor), NOT_EXTENSIBLE);
    // oxlint-disable-next-line typescript/unbound-method -- passed to be stored, never called
    assert.throws(() => store(Object.getOwnPropertyDescriptor(Object.getPrototypeOf(draft), "state")?.get), NOT_EXTENSIBLE);
    return undefined;
  }, false, "t:order", READS, FIELDS, batch(), PARAMS);
  const row = new (records.rowClass(READS))(batch(), 0);
  assert.throws(() => store(Object.getPrototypeOf(row.constructor)), NOT_EXTENSIBLE);
  assert.throws(() => store((row as unknown as { customer: object }).customer.constructor), NOT_EXTENSIBLE);
});

test("an SDK library hardens what it returns, and a model file cannot store on today()'s methods in a real build", async () => {
  // The bundle's form: the hardener once, then each library returning its exports through it; the runtime and
  // the records import the hardener, a line the bundle turns into the binding of the one before them.
  const library = (specifier: string, names: readonly string[], holder?: string): string => prelude(loadLibrary(specifier, stripQuietly), names, holder);
  const text = `${hardenerPrelude(stripQuietly)}${library("@znova/sdk/decimal", ["add"])}${library("@znova/sdk/runtime", ["today"], "__znRuntime")}${library("@znova/sdk/records", [], "__znRecords")}export { add, today, __znRuntime, __znRecords };\n`;
  assert.ok(loadLibrary("@znova/sdk/records", stripQuietly).hardened && !loadLibrary("@znova/sdk/decimal", stripQuietly).hardened);
  const bundle = (await import(`data:text/javascript,${encodeURIComponent(text)}`)) as { add: (a: string, b: string) => string; today: () => unknown; __znRuntime: object; __znRecords: object };
  assert.equal(bundle.add("1", "2"), "3");
  for (const [name, value] of Object.entries(bundle)) assert.deepEqual(unfrozen(value), [], name);
  assert.deepEqual(unfrozen(bundle.today()), []);
  await withScratch(async (dir) => {
    const item = ITEM("today().plus.impl = lookup;", GET("today().plus.impl(i.price)")).replace("import { f, model }", "import { f, model, today }");
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "lib/rates.server.ts": SERVER, "models/item.ts": item });
    // The compute check accepts it (a call of an SDK name, then property reads): the hardened runtime refuses it.
    await assert.rejects(() => build({ dir: root }), /ZN-M040: the top-level code of the logic threw at models\/item\.ts:\d+:\d+: TypeError: Cannot add property impl, object is not extensible/);
  });
});

test("arguments in a class static block or field initializer never reaches the compute check: Node's stripper refuses the file", async () => {
  // A SyntaxError in JavaScript; the scopes would read it as the enclosing function's (review of #149).
  const bodies = ["static { const a = arguments; }", "f = arguments;", "static f = () => arguments;"];
  const reads = await readFolders(bodies.map((body) => FOLDER(ITEM("", ENTRY(`get(i) {\n    const C = class { ${body} };\n    return C === null ? null : i.price;\n  }`)))));
  reads.forEach((read, i) => {
    const item = [...read.found].find(([file]) => file === "models/item.ts")?.[1];
    assert.equal(item?.unreadable, true, bodies[i]);
    assert.match(item?.what ?? "", /^cannot be stripped of its types as Node loads it \('arguments' is only allowed in functions and class methods\)/, bodies[i]);
  });
});

// ── Sections that hold a function: the conditions of `capabilities` | #1060 ──

/** `crm:loan` with `capabilities` as written and a default, so the module has a bundle. */
const LOAN = (capabilities: string): string =>
  `import { f, model } from "@znova/sdk";\nexport const Loan = model("crm:loan", {\n  label: "Loan",\n  help: "A tool lent",\n  display: "code",\n  fields: {\n    code: f.string("Code").help("Its code").pii(false).required().max(20),\n    places: f.int("Places").help("Decimal places").required(),\n    closed: f.bool("Closed").help("Given back").required(),\n    logo: f.file("Logo").help("A picture").pii(false),\n    color: f.string("Colour").help("The main colour").pii(false),\n  },\n  capabilities: ${capabilities},\n  defaults: { closed: { get: () => false } },\n  checks: { code_unique: { unique: ["code"], message: "Once" } },\n});\n`;

test("a model that declares immutableWhen, alone or beside every other capability, builds with logic", async () => {
  const every = `{ history: true, timeline: true, search: ["code"], embed: ["code"], files: true, analytics: true, immutableWhen: (l) => l.closed.is(true), brand: { logo: "logo", color: "color", accent: "color" }, currency: { code: "code", decimals: "places" } }`;
  for (const capabilities of ["{ immutableWhen: (l) => l.closed.is(true) }", every]) {
    await withScratch(async (dir) => {
      const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/loan.ts": LOAN(capabilities) });
      const built = await build({ dir: root });
      assert.deepEqual(built.manifest.models?.[0]?.capabilities?.immutable_when, ["closed", "=", true], capabilities);
    });
  }
});

test("no file of the bundle swaps or marks a model's immutableWhen after model() kept it", async () => {
  const cases: readonly [string, RegExp][] = [
    ["Loan.def.capabilities.immutableWhen = () => 0;", /TypeError: Cannot assign to read only property 'immutableWhen'/],
    ["Loan.def.capabilities.immutableWhen.seen = 1;", /TypeError: Cannot add property seen, object is not extensible/],
  ];
  for (const [line, message] of cases) {
    await withScratch(async (dir) => {
      const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/loan.ts": LOAN("{ immutableWhen: (l) => l.closed.is(true) }"), "logic/swap.ts": `${line}\nexport function noop() {}\n` });
      await assert.rejects(() => build({ dir: root }), (error: unknown) => {
        const text = error instanceof Error ? error.message : String(error);
        assert.match(text, /^ZN-M040: the top-level code of the logic threw at logic\/swap\.ts:1:/);
        assert.match(text, message);
        return true;
      });
    });
  }
});
