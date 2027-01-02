import assert from "node:assert/strict";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { join } from "node:path";
import { test } from "node:test";

import { sha256 } from "../src/build.ts";
import { sourceOf, splitAuthored, splitImports } from "../src/bundle.ts";
import { f, type Fields } from "../src/index.ts";
import { chainDef, type FieldChain } from "../src/chain.ts";
import type { ComputeOptions } from "../src/fields.ts";
import { action, logic, MAX_ACTION_PARAMS } from "../src/logic.ts";
import { SDK_CODE_COMMENT } from "../src/notice.ts";
import { defineModel, type ModelOptions, unique } from "../src/model.ts";
import * as bundled from "../src/runtime.ts";
import { build, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

// `action`, `logic`, `defineModel` and `unique` are what `model()` builds on, internal since #400; they take manifest fields.
const field = (chain: FieldChain, sources: { readonly compute?: ComputeOptions; readonly defaultFunction?: string } = {}): ReturnType<typeof chainDef> =>
  chainDef("crm:lead", "field", chain, sources);

test("logic definitions write their manifest form", () => {
  const confirm = action({ name: "confirm", label: "Confirm", help: "Confirms", function: "confirmOrders", ai: "confirm", records: "many", roles: ["sales:user"], reads: ["state"] });
  assert.deepEqual(confirm.json, { name: "confirm", label: "Confirm", help: "Confirms", function: "confirmOrders", ai: "confirm", records: "many", roles: ["sales:user"], reads: ["state"] });
  const bare = action({ name: "recount", label: "Recount", help: "Recounts", function: "recount", ai: "never", records: "none" });
  assert.deepEqual(bare.json, { name: "recount", label: "Recount", help: "Recounts", function: "recount", ai: "never", records: "none" });
  assert.deepEqual(logic("credit", { function: "withinCredit", depends: ["total"] }, "Within credit").json, {
    kind: "logic",
    name: "credit",
    function: "withinCredit",
    depends: ["total"],
    message: "Within credit",
  });
  assert.deepEqual(field(f.date("Day").help("Day").pii(false), { defaultFunction: "today" }), { type: { kind: "date" }, label: "Day", help: "Day", pii: false, defaultFunction: "today" });
  assert.equal(field(f.ref("base:company", "Company").help("Company"), { defaultFunction: "myCompany" }).defaultFunction, "myCompany");
});

test("logic definitions reject what the engine would refuse", () => {
  const ok = { name: "confirm", label: "Confirm", help: "Confirms", function: "confirmOrders", ai: "confirm", records: "one" } as const;
  const cases: readonly [() => unknown, RegExp][] = [
    [() => action({ ...ok, name: "Confirm" }), /action name "Confirm" is not snake_case/],
    [() => action({ ...ok, help: " " }), /help of action confirm must be a non-empty string/],
    [() => action({ ...ok, label: "\u0085" }), /label of action confirm must be a non-empty string/],
    [() => action({ ...ok, function: "confirm-orders" }), /is not a function name/],
    [() => action({ ...ok, ai: "sometimes" as "auto" }), /every action declares ai/],
    [() => action({ ...ok, records: "all" as "one" }), /use "one", "many" or "none"/],
    [() => action({ ...ok, roles: ["manager"] }), /is not a model id/],
    [() => action({ ...ok, records: "none", reads: ["state"] }), /runs on no records but reads state/],
    [() => logic("Bad", { function: "f", depends: ["a"] }, "m"), /not snake_case/],
    [() => logic("ok", { function: "1f", depends: ["a"] }, "m"), /is not a function name/],
    [() => logic("ok", { function: "f", depends: [] }, "m"), /logic constraint ok depends on no field/],
    [() => field(f.date("Day").help("x").pii(false).default("2026-01-31"), { defaultFunction: "today" }), /both default and defaultFunction/],
    [() => field(f.int("N").help("x"), { compute: { function: "count", depends: [] }, defaultFunction: "zero" }), /computed field cannot have defaultFunction/],
    [() => field(f.int("N").help("x"), { defaultFunction: "zero()" }), /is not a function name/],
    [() => field(f.refMany("a:b", "N").help("x"), { defaultFunction: "all" }), /cannot return a ref_many value/],
    [() => field(f.children("a:b", "N").help("x").inverse("c"), { compute: { function: "kids", depends: [] } }), /cannot return a children value/],
    [() => field(f.int("N").help("x"), { compute: { function: "count total", depends: [] } }), /is not a function name/],
  ];
  for (const [fn, message] of cases) assert.throws(fn, message);
});

const userFields = {
  login: field(f.email("Login").help("Login").pii(true).required()),
  active: field(f.bool("Active").help("Active")),
  roles: field(f.refMany("base:role", "Roles").help("Roles")),
  company: field(f.ref("base:company", "Company").help("Company")),
  companies: field(f.refMany("base:company", "Companies").help("Companies")),
  other: field(f.refMany("base:other", "Others").help("Others")),
  zone: field(f.string("Time zone").help("Time zone").pii(false)),
  token: field(f.string("Token").help("Token").pii(false).secret()),
};
const principal = { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies" } as const;

test("defineModel checks actions, logic constraints and the principal against its fields", () => {
  const unique_login = unique<typeof userFields>("login_unique", ["login"], "Once");
  const user = defineModel("base:user", { label: "User", help: "Signs in", fields: userFields }, { constraints: [unique_login], principal });
  assert.deepEqual(user.options.principal, principal);
  const zoned = defineModel("base:user", { label: "User", help: "Signs in", fields: userFields }, { constraints: [unique_login], principal: { ...principal, tz: "zone" } });
  assert.equal(zoned.options.principal?.tz, "zone");
  const model = (options: object): unknown => defineModel("base:user", { label: "User", help: "Signs in", fields: userFields as Fields }, options as ModelOptions<Fields>);
  const act = action({ name: "go", label: "Go", help: "Goes", function: "go", ai: "auto", records: "one" });
  const cases: readonly [object, RegExp][] = [
    [{ actions: [act, act] }, /declares action go twice/],
    [{ actions: [action({ name: "go", label: "Go", help: "Goes", function: "go", ai: "auto", records: "one", reads: ["nope.name"] })] }, /action go of base:user names unknown field "nope"/],
    [{ constraints: [logic("credit", { function: "c", depends: ["nope"] }, "m")] }, /constraint credit of base:user names unknown field "nope"/],
    [{ principal }, /has no unique constraint on it alone/],
    [{ constraints: [unique_login], principal: { ...principal, login: "active" } }, /principal login of base:user names "active", which is not a string or email field/],
    [{ constraints: [unique_login], principal: { ...principal, active: "login" } }, /principal active of base:user names "login", which is not a bool field/],
    [{ constraints: [unique_login], principal: { ...principal, roles: "company.key" } }, /principal roles of base:user names "company", which is not a ref_many field/],
    [{ constraints: [unique_login], principal: { ...principal, roles: "roles" } }, /write <ref_many field>\.<key field of the role model>/],
    [{ constraints: [unique_login], principal: { ...principal, roles: "roles.Key" } }, /role key of the principal of base:user "Key" is not snake_case/],
    [{ constraints: [unique_login], principal: { ...principal, company: "companies" } }, /principal company of base:user names "companies", which is not a ref field/],
    [{ constraints: [unique_login], principal: { ...principal, companies: "other" } }, /principal companies of base:user points at base:other, company at base:company/],
    [{ constraints: [unique_login], principal: { ...principal, tz: "active" } }, /principal tz of base:user names "active", which is not a string field/],
    [{ constraints: [unique_login], principal: { ...principal, tz: "token" } }, /principal tz token of base:user cannot be secret/],
  ];
  for (const [options, message] of cases) assert.throws(() => model(options), message);
  const optional = { ...userFields, login: field(f.email("Login").help("Login").pii(true)) };
  assert.throws(
    () => defineModel("base:user", { label: "User", help: "Signs in", fields: optional as Fields }, { constraints: [unique("login_unique", ["login"], "Once")], principal }),
    /principal login login of base:user must be required/,
  );
});

test("the imports at the top of a logic file are blanked in place", () => {
  const files = new Set(["decimal", "order"]);
  const source = 'import type { Batch } from "@znova/sdk";\n// helpers\nimport { toUnits, type Units } from "./decimal.ts";\n/* more */ import { fromUnits } from \'./decimal.ts\'\nexport function f(b: Batch) { return toUnits(b); }\n';
  const stripped = stripTypeScriptTypes(source, { mode: "strip" });
  const { text, deps, names } = splitImports("logic/order.ts", stripped, files);
  assert.deepEqual([deps, names], [["decimal", "decimal"], ["toUnits", "fromUnits"]]);
  assert.equal(text.length, source.length, "every character keeps its offset");
  assert.deepEqual(text.split("\n").map((l) => l.length), source.split("\n").map((l) => l.length));
  assert.equal(text.split("\n")[4]?.indexOf("export function f"), 0);
  assert.ok(!/import/.test(text), "no import is left");
  const refused: readonly [string, RegExp][] = [
    ['import { a as b } from "./decimal.ts";\n', /renaming imports \(as\) is not supported/],
    ['import d from "./decimal.ts";\n', /imports in a form the logic bundle cannot keep/],
    ['import * as d from "./decimal.ts";\n', /imports in a form the logic bundle cannot keep/],
    ['import "./decimal.ts";\n', /imports in a form the logic bundle cannot keep/],
    ['import { a } from "./other.ts";\n', /imports "\.\/other\.ts", which is not another file in logic\//],
    ['import { a } from "./order.ts";\n', /imports "\.\/order\.ts", which is not another file in logic\//],
    ['import { a } from "lodash";\n', /imports "lodash", which is not another file in logic\//],
    ['import { a } from "./sub/decimal.ts";\n', /which is not another file in logic\//],
    ['import { defineModel } from "@znova/sdk";\n', /logic runs without the SDK/],
  ];
  for (const [line, message] of refused) {
    assert.throws(() => splitImports("logic/order.ts", line, files), (e: unknown) => e instanceof Error && /ZN-M038/.test(e.message) && message.test(e.message), line);
  }
  assert.throws(() => splitImports("logic/order.ts", "const importance = 1;\n  import { a } from './decimal.ts';\n", files), /ZN-M038: logic\/order\.ts:2 imports after other statements/);
  assert.deepEqual(splitImports("logic/order.ts", "const importance = 1;\nconst text = `\nimportant`;\n", files).deps, []);
  assert.equal(sourceOf([{ path: "logic/a.ts", line: 1 }, { path: "logic/b.ts", line: 10 }], 12), "logic/b.ts:3");
  assert.equal(sourceOf([{ path: "logic/a.ts", line: 3 }], 2), "bundle line 2");
  const typeOnly = stripTypeScriptTypes('import { type Rounding } from "@znova/sdk/decimal";\nexport const r: Rounding = "up";\n', { mode: "strip" });
  assert.deepEqual(splitImports("logic/order.ts", typeOnly, files).libraries, new Map(), "a type-only library import inlines nothing");
  assert.deepEqual(splitImports("logic/order.ts", 'import { add } from "@znova/sdk/decimal";\n', files).libraries, new Map([["@znova/sdk/decimal", ["add"]]]));
});

/**
 * Every line of each example logic file sits at its recorded bundle line, stripped in place. A library's lines
 * also lose their comments and the white space at their ends (decisions 4 "Comments blanked in library text"):
 * each is at most as long as its source line, and every character is a space or the source's own.
 */
test("bundle positions map back to the TypeScript source", () => {
  const kept = (at: string, line: string, where: string): void => {
    assert.ok(at.length <= line.length, where);
    for (let c = 0; c < at.length; c += 1) assert.ok(at[c] === " " || at[c] === line[c], `${where}:${String(c + 1)}`);
  };
  const sales = join(SPEC, "examples", "sales");
  const manifest = readJson(join(sales, "dist/manifest.json")) as { logic: { files: { path: string; line: number }[]; sha256: string } };
  const bundle = readFileSync(join(sales, "dist/logic.js"), "utf8");
  assert.equal(sha256(bundle), manifest.logic.sha256);
  const lines = bundle.split("\n");
  assert.deepEqual(manifest.logic.files.slice(0, 2).map((f) => f.path), ["@znova/sdk/harden", "@znova/sdk/decimal"], "the hardener, then the library, open the bundle");
  assert.equal(manifest.logic.files.at(-1)?.path, "@znova/sdk/glue", "the generated glue closes the bundle");
  for (const file of manifest.logic.files) {
    // The glue is generated, not read from a file (glue.test.ts pins it).
    if (file.path === "@znova/sdk/glue") continue;
    const library = file.path.startsWith("@znova/sdk/");
    const text = readFileSync(library ? join(REPO, "packages/sdk/src", `${file.path.slice("@znova/sdk/".length)}.ts`) : join(sales, file.path), "utf8");
    const source = (text.endsWith("\n") ? text.slice(0, -1) : text).split("\n");
    source.forEach((original, i) => {
      const at = lines[file.line - 1 + i] ?? "";
      // A library opens its own scope on its first line; its exports are blanked.
      if (library && i === 0) {
        const open = /^(?:\/\* [^*]+ \*\/ )?const __zn\w+ = \(\(\) => \{/.exec(at);
        assert.ok(open !== null, at);
        return kept(at.slice(open[0].length), original, `${file.path}:1`);
      }
      const line = library ? original.replace(/^export /, "       ") : original;
      // `kept` already holds a library line to its source character by character; comments.test.ts proves no
      // code was blanked with it.
      // The hardener import, the one import a library has, binds the inlined hardener on its own line.
      if (library && line === 'import { hardener } from "./harden.ts";') return assert.equal(at, "const hardener = __znHardener;", `${file.path}:${String(i + 1)}`);
      if (library) return kept(at, line, `${file.path}:${String(i + 1)}`);
      assert.equal(at.length, line.length, `${file.path}:${String(i + 1)}`);
      const word = /\b(export function \w+|const \w+|return)\b/.exec(line);
      if (word !== null && !line.trimStart().startsWith("import")) assert.equal(at.slice(word.index, word.index + word[0].length), word[0], `${file.path}:${i + 1}`);
    });
  }
});

const MODEL_PLAIN = `import { f, model } from "@znova/sdk";\nexport const M = model("crm:lead", { label: "L", help: "h", fields: { score: f.int("Score").help("x") } });\n`;
const ROLES = `import { defineRoles } from "@znova/sdk";\nexport default defineRoles({ user: { label: "User", help: "Works leads" } });\n`;
/** A schedule that names the logic function `name`: since #400 only a schedule names a function of logic/. */
const SCHEDULE = (name: string): string =>
  `import { defineSchedule } from "@znova/sdk";\nexport const s = defineSchedule({ name: "rescore", label: "Rescore", help: "Scores leads", cron: "0 2 * * *", function: ${JSON.stringify(name)}, runAs: "crm:user" });\n`;

test("the build bundles logic/*.ts, records it and checks every function the manifest names", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": MODEL_PLAIN,
      "roles.ts": ROLES,
      "schedules.ts": SCHEDULE("score"),
      "logic/lead.ts": 'import type { Batch } from "@znova/sdk";\nimport { half } from "./math.ts";\n\nexport function score(batch: Batch) {\n  return { cols: { score: new BigInt64Array(batch.length).fill(half(2n)) } };\n}\nexport class Helper {}\nexport const LIMIT = 3;\n',
      "logic/math.ts": "export function half(n: bigint): bigint {\n  return n / 2n;\n}\n",
      "tests/logic/lead.test.ts": "this is not even code",
    });
    const result = await build({ dir: root });
    const text = readFileSync(join(root, "dist/logic.js"), "utf8");
    assert.equal(result.logicPath, join(root, "dist/logic.js"));
    assert.deepEqual(result.manifest.logic, {
      file: "dist/logic.js",
      sha256: sha256(text),
      exports: ["half", "score"],
      files: [
        { path: "logic/math.ts", line: 1 },
        { path: "logic/lead.ts", line: 4 },
      ],
    });
    assert.equal(text.split("\n")[6], "export function score(batch       ) {");

    writeFileSync(join(root, "schedules.ts"), SCHEDULE("rank"));
    await assert.rejects(() => build({ dir: root }), /ZN-M039: the logic of crm does not export rank \(schedule rescore\)[^]*exported now: half, score/);

    rmSync(join(root, "logic"), { recursive: true, force: true });
    await assert.rejects(() => build({ dir: root }), /ZN-M039: crm names logic functions but has no logic\/\*\.ts files: rank/);
    rmSync(join(root, "schedules.ts"), { force: true });
    const plain = await build({ dir: root });
    assert.equal(plain.manifest.logic, undefined);
    assert.equal(existsSync(join(root, "dist/logic.js")), false, "a stale bundle is removed");
  });
});


test("logic the bundle cannot keep or load fails the build with its code and position", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["cycle", { "logic/a.ts": 'import { b } from "./b.ts";\nexport function a() { return b(); }\n', "logic/b.ts": 'import { a } from "./a.ts";\nexport function b() { return a(); }\n' }, /ZN-M038: logic files import each other in a cycle: a\.ts -> b\.ts -> a\.ts/],
      ["late-import", { "logic/a.ts": 'export function a() { return 1; }\nimport { b } from "./b.ts";\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: logic\/a\.ts:2 imports after other statements/],
      ["default", { "logic/a.ts": "export default function a() { return 1; }\n" }, /ZN-M038: a logic file has export default/],
      ["reexport", { "logic/a.ts": 'export function a() { return 1; }\nexport * from "./b.ts";\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: logic\/a\.ts:2 re-exports from another module \(export \.\.\. from\)/],
      ["named-reexport", { "logic/a.ts": 'export function a() { return 1; }\nexport { c } from "./b.ts";\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: logic\/a\.ts:2 re-exports from another module/],
      ["same-line", { "logic/a.ts": 'export function a() { return 1; } import { zz } from "./b.ts";\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: a logic file imports "\.\/b\.ts"/],
      ["dynamic", { "logic/a.ts": 'export function a() {\n  return import("./b.ts");\n}\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: logic\/a\.ts:2 uses import\(\) or import\.meta/],
      ["meta", { "logic/a.ts": "export function a() { return import.meta.url; }\n" }, /ZN-M038: logic\/a\.ts:1 uses import\(\) or import\.meta/],
      ["missing-export", { "logic/a.ts": 'import { nothing } from "./b.ts";\nexport function a() { return 1; }\n', "logic/b.ts": "export function b() { return 2; }\n" }, /ZN-M038: logic\/a\.ts imports nothing, which no logic file exports/],
      ["clash", { "logic/a.ts": "const rate = 1;\nexport function a() { return rate; }\n", "logic/b.ts": "const rate = 2;\nexport function b() { return rate; }\n" }, /ZN-M040: the logic bundle does not compile: Identifier 'rate' has already been declared[^]*share one scope/],
      ["throws", { "logic/a.ts": "export function a() { return 1; }\n", "logic/b.ts": "export function b() { return 2; }\n\nthrow new RangeError('no');\n" }, /ZN-M040: the top-level code of the logic threw at logic\/b\.ts:3:\d+: RangeError: no/],
      ["enum", { "logic/a.ts": "enum Colour { Red }\nexport function a() { return Colour.Red; }\n" }, /ZN-M040: logic\/a\.ts cannot be stripped to JavaScript/],
      ["folder", { "logic/sub/a.ts": "export function a() { return 1; }\n" }, /ZN-M038: logic\/sub is a folder/],
      ["name", { "logic/Order.ts": "export function a() { return 1; }\n" }, /ZN-M038: logic\/Order\.ts is not a snake_case \.ts file/],
      ["hidden-dynamic", { "logic/a.ts": "export function a() {\n  return import/**/(\"./b.ts\");\n}\n" }, /ZN-M038: logic\/a\.ts:2 uses import\(\) or import\.meta/],
      ["library-name", { "logic/a.ts": 'import { addAll } from "@znova/sdk/decimal";\nexport function a() { return addAll(); }\n' }, /ZN-M038: logic\/a\.ts imports addAll from @znova\/sdk\/decimal, which exports add, addParsed, compare, div, divParsed/],
      ["library-clash", { "logic/a.ts": 'import { add } from "@znova/sdk/decimal";\nexport function a() { return add("1", "2"); }\n', "logic/b.ts": "export function add() { return 2; }\n" }, /ZN-M040: the logic bundle does not compile: Identifier 'add' has already been declared/],
      ["library-alias", { "logic/a.ts": 'import { add as plus } from "@znova/sdk/decimal";\nexport function a() { return plus("1", "2"); }\n' }, /ZN-M038: logic\/a\.ts:1 imports "add as plus": renaming imports/],
    ];
    for (const [name, files, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_PLAIN, ...files });
      await assert.rejects(() => build({ dir: root }), message, name);
    }
  });
});

test("logic imports SDK libraries by value: the build inlines them in their own scope", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": MODEL_PLAIN,
      "logic/lead.ts": 'import { add } from "@znova/sdk/decimal";\nimport { half } from "./math.ts";\n\nexport function total(a: string): string {\n  return add(a, half());\n}\n',
      "logic/math.ts": 'import { compare, div } from "@znova/sdk/decimal";\n// A private helper of the library has the same name: the library keeps its own scope.\nconst parse = 1;\nexport function half(): string {\n  return compare("1", "2") < parse ? div("1", "2", 2) : "0";\n}\n',
    });
    const result = await build({ dir: root });
    const text = readFileSync(join(root, "dist/logic.js"), "utf8");
    const files = result.manifest.logic?.files ?? [];
    // The hardener opens every bundle with a library: each library hardens the exports it returns.
    assert.deepEqual(files.map((f) => f.path), ["@znova/sdk/harden", "@znova/sdk/decimal", "logic/math.ts", "logic/lead.ts"]);
    assert.equal(files[0]?.line, 1);
    // Each opens its scope on its first line, whose comment is blanked (decisions 4 "Comments blanked in library text").
    assert.equal(text.split("\n")[0], `${SDK_CODE_COMMENT}const __znHardener = (() => {`);
    const decimalLine = files[1]?.line ?? 0;
    assert.equal(text.split("\n")[decimalLine - 1], "const { add, compare, div } = (() => {");
    assert.deepEqual(result.manifest.logic?.exports, ["half", "total"], "library functions are not exports");
    const mathLine = files[2]?.line ?? 0;
    assert.equal(text.split("\n")[mathLine - 1 + 3], "export function half()         {");
    const bundle = (await import(`data:text/javascript,${encodeURIComponent(text)}`)) as { total: (a: string) => string };
    assert.equal(bundle.total("1.25"), "1.75");
    assert.equal(sourceOf(files, decimalLine + 4), "@znova/sdk/decimal:5");
    assert.equal(sourceOf(files, 5), "@znova/sdk/harden:5");
  });
});

test("the date library is inlined beside the decimal one, each private name in its own scope", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), {
      "module.ts": MODULE_TS("crm"),
      "models/lead.ts": MODEL_PLAIN,
      "logic/lead.ts": 'import { addMonths, type Day, endOfMonth, formatDate } from "@znova/sdk/date";\nimport { div } from "@znova/sdk/decimal";\n\n// The library has a helper of this name.\nconst checked = 3;\nexport function plan(from: Day, total: string): string {\n  return `${formatDate(endOfMonth(addMonths(from, checked)))} ${div(total, "3", 2)}`;\n}\n',
    });
    const { manifest } = await build({ dir: root });
    assert.deepEqual(manifest.logic?.files.map((f) => f.path), ["@znova/sdk/harden", "@znova/sdk/date", "@znova/sdk/decimal", "logic/lead.ts"]);
    assert.deepEqual(manifest.logic.exports, ["plan"], "library functions are not exports");
    const text = readFileSync(join(root, "dist/logic.js"), "utf8");
    const bundle = (await import(`data:text/javascript,${encodeURIComponent(text)}`)) as { plan: (from: number, total: string) => string };
    assert.equal(bundle.plan(20_483, "100"), "2026-04-30 33.33");
  });
});

test("action arguments are field values the caller gives", () => {
  const ok = { name: "cancel", label: "Cancel", help: "Cancels", function: "cancelOrders", ai: "confirm", records: "many" } as const;
  const cancel = action({
    ...ok,
    params: {
      reason: field(f.text("Reason").help("Why").pii(false).required()),
      notify_by: field(f.date("Notify by").help("Last day to tell the customer").pii(false).default("2026-01-31")),
      currency: field(f.ref("base:currency", "Currency").help("Currency")),
      fee: field(f.money("Fee").help("Fee")),
    },
  });
  assert.deepEqual(cancel.json.params, [
    { name: "reason", label: "Reason", help: "Why", type: { kind: "text" }, required: true, pii: false },
    { name: "notify_by", label: "Notify by", help: "Last day to tell the customer", type: { kind: "date" }, pii: false, default: "2026-01-31" },
    { name: "currency", label: "Currency", help: "Currency", type: { kind: "ref", target: "base:currency" } },
    { name: "fee", label: "Fee", help: "Fee", type: { kind: "money", currency: "currency" } },
  ]);
  assert.equal("params" in action(ok).json, false, "no params, no key");
  const cases: readonly [() => unknown, RegExp][] = [
    [() => action({ ...ok, params: { Reason: field(f.text("Reason").help("Why").pii(false)) } }), /"Reason" is not snake_case/],
    [() => action({ ...ok, params: { token: field(f.string("Token").help("Token").pii(false).secret()) } }), /argument token of action cancel is secret/],
    [() => action({ ...ok, params: { n: field(f.int("N").help("N").index(), { defaultFunction: "count" }) } }), /sets index, defaultFunction/],
    [() => action({ ...ok, params: { n: field(f.int("N").help("N"), { compute: { function: "count", depends: [] } }) } }), /sets compute/],
    // Refs #879: the keys that act on a stored value, as a definition built by hand carries them, are refused with a code.
    [() => action({ ...ok, params: { n: field(f.int("N").help("N").readonly()) } }), /^DefinitionError: ZN-M047: argument n of action cancel sets readonly/],
    [() => action({ ...ok, params: { code: { ...field(f.string("Code").help("Code").pii(true)), sensitive: true } } }), /argument code of action cancel sets sensitive\n/],
    [() => action({ ...ok, params: { code: { ...field(f.string("Code").help("Code").pii(true)), sensitive: true, lookup: true } } }), /sets sensitive, lookup\n/],
    [() => action({ ...ok, params: { note: { ...field(f.text("Note").help("Note").pii(true)), erase: "" } } }), /argument note of action cancel sets erase\n/],
    [() => action({ ...ok, params: { note: { ...field(f.text("Note").help("Note").pii(true)), ai: true } } }), /argument note of action cancel sets ai\n/],
    [() => action({ ...ok, params: { who: { ...field(f.ref("a:b", "Who").help("Who")), subject: "anonymise" } } }), /argument who of action cancel sets subject\n/],
    [
      () => action({ ...ok, params: { code: { ...field(f.string("Code").help("Code").pii(false)), sequence: { kind: "gapless", format: "N-{n}", reset: "never", scope: [], date: null, assign: "create", start: 1 } } } }),
      /argument code of action cancel sets sequence\n/,
    ],
    [() => action({ ...ok, params: { scan: field(f.file("Scan").help("Scan").pii(false)) } }), /argument scan of action cancel is a file, which an action cannot take/],
    [() => action({ ...ok, params: { tags: field(f.refMany("a:b", "Tags").help("Tags")) } }), /is a ref_many/],
    [() => action({ ...ok, params: { lines: field(f.children("a:b", "Lines").help("Lines").inverse("c")) } }), /is a children/],
    [() => action({ ...ok, params: { fee: field(f.money("Fee").help("Fee")) } }), /takes its currency from currency, which is not a ref argument/],
    [() => action({ ...ok, params: { fee: field(f.money("Fee").help("Fee").currency("constructor")) } }), /takes its currency from constructor, which is not a ref argument/],
    [() => action({ ...ok, params: { who: field(f.ref("a:b", "Who").help("Who").onDelete("cascade")) } }), /argument who of action cancel sets onDelete/],
    [() => action({ ...ok, params: { note: field(f.text("Note").help("Note").pii(false).untrusted()) } }), /ZN-M047: argument note of action cancel sets untrusted/],
    // A definition built by hand, as plain JavaScript could hand it in, may carry `untrusted: false`; any value of
    // the key is refused.
    [() => action({ ...ok, params: { note: { ...field(f.text("Note").help("Note").pii(false)), ...({ untrusted: false } as object) } } }), /ZN-M047: argument note of action cancel sets untrusted/],
    // The names a field may not take, as zn check refuses them for arguments too.
    [() => action({ ...ok, params: { id: field(f.int("N").help("N")) } }), /argument id of action cancel uses a system column name/],
    [() => action({ ...ok, params: { ctid: field(f.int("N").help("N")) } }), /argument ctid of action cancel uses a hidden column name Postgres/],
    [() => action({ ...ok, params: { [`a${"b".repeat(63)}`]: field(f.int("N").help("N")) } }), /is 64 bytes long/],
    [() => action({ ...ok, params: { customer_id: field(f.ref("contacts:customer", "Who").help("Who")) } }), /argument customer_id of action cancel ends in _id or _ids\n {2}fix: name it by what it holds, e\.g\. customer$/],
  ];
  for (const [fn, message] of cases) assert.throws(fn, message);
});

// ── Model files the bundle cannot follow | #928 ──

/** The section of `ITEM_928` that calls the file's helper: a compute, a check, or none (no logic, no glue). */
type Section928 = "compute" | "check" | "none";
const SECTION_928: Readonly<Record<Section928, string>> = {
  compute: "  computes: { total: { uses: (i) => [i.price], get: (i) => shiftBy(i.price ?? 0) } },\n",
  check: '  checks: { shifted: { uses: (i) => [i.price], test: (i) => shiftBy(i.price ?? 0) > 0, message: "The price shifts past zero" } },\n',
  none: "",
};
/** `crm:item` whose `section` calls the file's own helper `shiftBy`, imported as `imports` says. */
const ITEM_928 = (imports: string, call = "model", fields = "f", section: Section928 = "compute"): string =>
  `${imports}\nfunction shiftBy(n: number): number {\n  return n + 1;\n}\nexport const Item = ${call}("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: {\n    price: ${fields}.int("Price").help("Price of one"),\n    total: ${fields}.int("Total").help("Price shifted")${section === "compute" ? ".computed()" : ""},\n  },\n${SECTION_928[section]}});\n`;
/** `lib/make.ts`, a helper that makes the model with the builder it is given, and a model file that calls it. */
const MAKER_928 = (section: Section928): Record<string, string> => ({
  "lib/make.ts": "export function make(build, id, def) {\n  return build(id, def);\n}\n",
  "models/item.ts": ITEM_928('import { f, model } from "@znova/sdk";\nimport { make } from "../lib/make.ts";', "model", "f", section).replace('model("crm:item", {', 'make(model, "crm:item", {'),
});

test("a model file is in the bundle with its helpers, or its import form is refused: never left out", async () => {
  await withScratch(async (dir) => {
    // The plain import builds, and the model file's code is in logic.js with the glue that calls it.
    const plain = writeModule(join(dir, "plain"), { "module.ts": MODULE_TS("crm"), "models/item.ts": ITEM_928('import { f, model } from "@znova/sdk";') });
    const built = await build({ dir: plain });
    const text = readFileSync(join(plain, "dist/logic.js"), "utf8");
    assert.match(text, /function shiftBy\(n        \)         \{/);
    assert.ok(built.manifest.logic?.files.some((file) => file.path === "models/item.ts"), "the model file is a file of the bundle");

    // A type beside the builders in one import is kept: the strip leaves the builders, and the helper is in logic.js.
    // So is a check calling the helper (the section the refusals of another name for the builder use below).
    for (const [name, item] of [
      ["mixed-type", ITEM_928('import { type Batch, f, model } from "@znova/sdk";\nexport type Rows = Batch;')],
      ["plain-check", ITEM_928('import { f, model } from "@znova/sdk";', "model", "f", "check")],
    ] as const) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/item.ts": item });
      await build({ dir: root });
      assert.match(readFileSync(join(root, "dist/logic.js"), "utf8"), /function shiftBy\(n        \)         \{/, name);
    }

    const SDK = '"@znova/sdk"';
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["renamed", { "models/item.ts": ITEM_928(`import { f, model as m } from ${SDK};`, "m") }, /ZN-M038: models\/item\.ts:1 imports "model as m": renaming imports \(as\) is not supported[^]*fix: import at the top: \{ model, f \} from "@znova\/sdk"/],
      ["renamed-fields", { "models/item.ts": ITEM_928(`import { f as fields, model } from ${SDK};`, "model", "fields") }, /ZN-M038: models\/item\.ts:1 imports "f as fields": renaming imports/],
      ["namespace", { "models/item.ts": ITEM_928(`import * as sdk from ${SDK};`, "sdk.model", "sdk.f") }, /ZN-M038: models\/item\.ts:1 imports in a form the logic bundle cannot keep: a namespace import \(import \* as name\)[^]*fix: import at the top: \{ model, f \}/],
      // The SDK has no default export: Node refuses the file as the definitions load, before the bundle.
      ["default", { "models/item.ts": ITEM_928(`import sdk from ${SDK};`, "sdk.model", "sdk.f") }, /ZN-M036: evaluating the definitions failed: SyntaxError: [^\n]*does not provide an export named 'default'/],
      ["default-lib", { "lib/kit.ts": "export default { n: 1 };\n", "models/item.ts": ITEM_928(`import { f, model } from ${SDK};\nimport kit from "../lib/kit.ts";\nconst N = kit.n;`) }, /ZN-M038: models\/item\.ts:2 imports in a form the logic bundle cannot keep: a default import/],
      ["reexport", { "lib/sdk.ts": `export { f, model } from ${SDK};\n`, "models/item.ts": ITEM_928('import { f, model } from "../lib/sdk.ts";') }, /ZN-M038: lib\/sdk\.ts:1 re-exports from another module \(export \.\.\. from\)/],
      // The builder reached through another name, by a local or a lib helper: the purity check reads only
      // `const X = model(...)` at the top of a model file and refuses any other use of the name, whatever the
      // sections (ZN-M171, before any module code runs), so neither builds without its logic.
      ["assigned", { "models/item.ts": ITEM_928(`import { f, model } from ${SDK};\nconst m = model;`, "m", "f", "check") }, /ZN-M171: models\/item\.ts:2 uses model other than as const X = model/],
      ["lib-maker", MAKER_928("check"), /ZN-M171: models\/item\.ts:\d+ uses model other than as const X = model/],
      ["lib-maker-compute", MAKER_928("compute"), /ZN-M171: models\/item\.ts:\d+ uses model other than as const X = model/],
      ["side-effect", { "models/item.ts": ITEM_928('import "@znova/sdk";\nimport { f, model } from "@znova/sdk";') }, /ZN-M038: models\/item\.ts:1 imports in a form the logic bundle cannot keep: a side-effect import/],
      ["reexport-type-only", { "lib/types.ts": 'export { type Batch } from "@znova/sdk";\n', "models/item.ts": ITEM_928('import { f, model } from "@znova/sdk";') }, /ZN-M038: lib\/types\.ts:1 re-exports from another module[^]*a type-only re-export is written export type \{ A \} from/],
      ["reexport-star", { "lib/sdk.ts": `export * from ${SDK};\n`, "models/item.ts": ITEM_928('import { f, model } from "../lib/sdk.ts";') }, /ZN-M038: lib\/sdk\.ts:1 re-exports from another module/],
      // No compute, so no glue: the form is refused all the same, not only once the model gains logic.
      ["renamed-no-logic", { "models/item.ts": ITEM_928(`import { f, model as m } from ${SDK};`, "m", "f", "none") }, /ZN-M038: models\/item\.ts:1 imports "model as m": renaming imports/],
    ];
    for (const [name, files, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), ...files });
      await assert.rejects(() => build({ dir: root }), message, name);
      assert.equal(existsSync(join(root, "dist/logic.js")), false, `${name}: no bundle is written`);
    }
  });
});

test("a refused import says its form: a phase word counts only before a binding", () => {
  const cases: readonly [string, RegExp][] = [
    ['import * as sdk from "@znova/sdk";', /: a namespace import \(import \* as name\)$/],
    ['import defer * as sdk from "@znova/sdk";', /: a deferred namespace import \(import defer \* as name\)$/],
    ['import source sdk from "@znova/sdk";', /: a source phase import \(import source name\)$/],
    ['import defer from "@znova/sdk";', /: a default import$/],
    ['import source from "@znova/sdk";', /: a default import$/],
    ['import sdk, { f } from "@znova/sdk";', /: a default import$/],
    ['import "@znova/sdk";', /: a side-effect import$/],
  ];
  for (const [line, form] of cases) {
    assert.throws(
      () => splitAuthored("models/a.ts", `${line}\n`, "models", new Set()),
      (error: unknown) => error instanceof Error && /ZN-M038: models\/a\.ts:1 imports in a form the logic bundle cannot keep/.test(error.message) && form.test(error.message.split("\n")[0] ?? ""),
      line,
    );
  }
});

// ── Entries resolved once | #950 ──

/** `crm:item` with a check `positive` in `checks`; `inBundle` is true only where the file runs in the bundle. */
const ITEM_950 = (checks: string): string =>
  `import { f, model } from "@znova/sdk";\n// The SDK's f has no zzz; the bundle's stand-in answers every name.\nconst inBundle = typeof (f as unknown as Record<string, unknown>)["zzz"] === "function";\nexport const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: { price: f.int("Price").help("Price of one") },\n  checks: ${checks},\n});\n`;
const POSITIVE_950 = '{ positive: { uses: (i) => [i.price], test: (i) => (i.price ?? 0) > 0, message: "The price is positive" } }';

test("the glue resolves every entry once at the top level: a definition kept other than recorded fails the build", async () => {
  await withScratch(async (dir) => {
    const same = writeModule(join(dir, "same"), { "module.ts": MODULE_TS("crm"), "models/item.ts": ITEM_950(POSITIVE_950) });
    await build({ dir: same });
    const text = readFileSync(join(same, "dist/logic.js"), "utf8");
    assert.match(text, /^const __znE0 = __znRuntime\.entry\("crm:item", "checks", "positive", "test"\);$/m);
    assert.match(text, /return __znRecords\.check\(\(r, c\) => __znE0\.test\(r, c\), "The price is positive"/);
    assert.equal(text.includes("__znRuntime.definition("), false, "no batch function looks its entry up when it runs");

    // Recorded with the check, kept without it: before, this built green and failed on the first record.
    const cases: readonly [string, string, RegExp][] = [
      ["dropped", `inBundle ? {} : ${POSITIVE_950}`, /keeps no checks\.positive with a function test, though the build recorded one/],
      ["no-function", `inBundle ? { positive: { uses: (i) => [i.price], message: "The price is positive" } } : ${POSITIVE_950}`, /keeps no checks\.positive with a function test/],
    ];
    for (const [name, checks, message] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), "models/item.ts": ITEM_950(checks) });
      await assert.rejects(
        () => build({ dir: root }),
        (error: unknown) => {
          const text = error instanceof Error ? error.message : "";
          assert.match(text, /^ZN-M040: the top-level code of the logic threw at @znova\/sdk\/runtime:\d+:\d+: Error: the model file of crm:item /, name);
          assert.match(text, message, name);
          assert.match(text, /fix: build each definition from literals and the SDK's builders only/, name);
          return true;
        },
      );
      assert.equal(existsSync(join(root, "dist/logic.js")), false, `${name}: no bundle is written`);
    }
  });
});

/** `crm:item` with `sections` and `top` before it; `inBundle` is true only where the file runs in the bundle. */
const ITEM_950_ALL = (sections: string, top = ""): string =>
  `import { f, model } from "@znova/sdk";\nconst inBundle = typeof (f as unknown as Record<string, unknown>)["zzz"] === "function";\n${top}export const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing sold",\n  fields: { price: f.int("Price").help("Price of one"), title: f.string("Title").help("Its title").pii(false), total: f.int("Total").help("Shifted").computed() },\n  computes: { total: { uses: (i) => [i.price], get: (i) => (i.price ?? 0) + 1 } },\n${sections}});\n`;
const BUMP_950 = 'label: "Bump", help: "Sets the price", ai: "confirm", uses: (i) => [i.price], writes: ["price"]';

test("every call kind of the glue fails the build when recorded but not kept; a throw outside the glue keeps its fix", async () => {
  await withScratch(async (dir) => {
    const GLUE_FIX = /fix: build each definition from literals and the SDK's builders only/;
    const OLD_FIX = /fix: logic files declare functions; keep top-level code to constants/;
    const cases: readonly [string, Record<string, string>, RegExp, RegExp][] = [
      ["action-run", { "models/item.ts": ITEM_950_ALL(`  actions: inBundle ? {} : { bump: { ${BUMP_950}, run: (i) => { i.price = 1; } } },\n`) }, /keeps no actions\.bump with a function run, though the build recorded one/, GLUE_FIX],
      ["action-batch", { "models/item.ts": ITEM_950_ALL(`  actions: inBundle ? {} : { bump: { ${BUMP_950}, batch(rs) { for (const r of rs) r.price = 1; } } },\n`) }, /keeps no actions\.bump with a function batch/, GLUE_FIX],
      ["default-get", { "models/item.ts": ITEM_950_ALL("  defaults: inBundle ? {} : { price: { get: (c) => 1 } },\n") }, /keeps no defaults\.price with a function get/, GLUE_FIX],
      ["suggest-get", { "models/item.ts": ITEM_950_ALL("  suggest: inBundle ? {} : { title: { uses: (i) => [i.price], get: (i) => ({ title: String(i.price) }) } },\n") }, /keeps no suggest\.title with a function get/, GLUE_FIX],
      // A throw that never reaches the glue keeps the fix it had: a model file's top level, a logic file's.
      ["model-throws", { "models/item.ts": ITEM_950_ALL("", 'if (inBundle) throw new RangeError("only in the bundle");\n') }, /threw at models\/item\.ts:3:\d+: RangeError: only in the bundle/, OLD_FIX],
      ["logic-throws", { "models/item.ts": ITEM_950_ALL(""), "logic/a.ts": "export function a() { return 1; }\nthrow new RangeError('no');\n" }, /threw at logic\/a\.ts:2:\d+: RangeError: no/, OLD_FIX],
    ];
    for (const [name, files, message, fix] of cases) {
      const root = writeModule(join(dir, name), { "module.ts": MODULE_TS("crm"), ...files });
      await assert.rejects(
        () => build({ dir: root }),
        (error: unknown) => {
          const text = error instanceof Error ? error.message : "";
          assert.match(text, /^ZN-M040: the top-level code of the logic threw at /, name);
          assert.match(text, message, name);
          assert.match(text, fix, name);
          return true;
        },
      );
      assert.equal(existsSync(join(root, "dist/logic.js")), false, `${name}: no bundle is written`);
    }
    // A compute's get cannot differ: the purity check reads only a function written in the entry, before any module code runs.
    const compute = writeModule(join(dir, "compute-get"), {
      "module.ts": MODULE_TS("crm"),
      "models/item.ts": ITEM_950_ALL("").replace("get: (i) => (i.price ?? 0) + 1", "get: inBundle ? undefined : (i) => (i.price ?? 0) + 1"),
    });
    await assert.rejects(() => build({ dir: compute }), /ZN-M171: models\/item\.ts:\d+ has get of compute total that is not a function written in the entry/);
    assert.equal(existsSync(join(compute, "dist/logic.js")), false, "compute-get: no bundle is written");
  });
});

test("runtime entry() answers the kept entry, and refuses a missing model, section, entry or function", () => {
  const run = (): number => 1;
  bundled.model("t950:item", { checks: { ok: { test: run }, bad: { test: 1 }, odd: 3 }, computes: { total: { get: run } } });
  assert.equal(bundled.entry("t950:item", "checks", "ok", "test")["test"], run);
  assert.equal(bundled.entry("t950:item", "computes", "total", "get")["get"], run);
  const refused: readonly [string, string, string, string, RegExp][] = [
    ["t950:none", "checks", "ok", "test", /the bundle has no model file for t950:none/],
    ["t950:item", "actions", "ok", "run", /keeps no actions\.ok with a function run/],
    ["t950:item", "checks", "gone", "test", /keeps no checks\.gone with a function test/],
    ["t950:item", "checks", "bad", "test", /keeps no checks\.bad with a function test/],
    ["t950:item", "checks", "odd", "test", /keeps no checks\.odd with a function test/],
    ["t950:item", "checks", "ok", "batch", /keeps no checks\.ok with a function batch/],
    // Only own properties count: nothing a prototype holds answers for an entry.
    ["t950:item", "checks", "toString", "call", /keeps no checks\.toString with a function call/],
  ];
  for (const [id, section, name, call, message] of refused) assert.throws(() => bundled.entry(id, section, name, call), message, `${id} ${section}.${name}.${call}`);
});

test("an action declares at most MAX_ACTION_PARAMS arguments, as the manifest schema says", () => {
  const params = (n: number) => Object.fromEntries(Array.from({ length: n }, (_, i) => [`a${i}`, field(f.text("Note").help("Note").pii(false))]));
  const declare = (n: number) => action({ name: "annotate", label: "Annotate", help: "Annotates", function: "annotate", ai: "never", records: "one", params: params(n) });
  assert.equal(MAX_ACTION_PARAMS, 64);
  assert.equal(declare(64).json.params?.length, 64);
  assert.throws(() => declare(65), /ZN-M047: action annotate declares 65 arguments, over the 64 one action may take/);
  const schema = readJson(join(SPEC, "manifest.schema.json")) as { $defs: { action: { properties: { params: { maxItems?: unknown } } } } };
  assert.equal(schema.$defs.action.properties.params.maxItems, MAX_ACTION_PARAMS, "spec/manifest.schema.json $defs.action.params");
});
