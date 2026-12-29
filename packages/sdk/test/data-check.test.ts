// zn-build's data check (`data-check.ts`, #312): each kind of bad shipped data file is refused (fixtures in a
// scratch folder, so a checker that passed everything would fail here), the measured protections hold (links
// refused, the byte limit, linear key lookups, only the hashed bundle text runs), the logic constraints run in
// the data sandbox (`data-logic.ts`, `sandbox.ts` `logicInSandbox`) and nowhere else, hostile bundles and forged
// results are refused, a module's rows go over bounded requests (the same findings at any bound), and
// `zn-build --frozen` fails a module whose shipped data breaks a check.

import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { checkData, checkLoaded, type DataCheckCache, type DataFile, type DataRecord, type LogicAnswer, type LogicCall, type LogicRunner, MAX_FILE_BYTES, renderDataFile, requestsOf } from "../src/data-check.ts";
import type { Batch, Violation } from "../src/logic-types.ts";
import { logicAnswer, logicInSandbox } from "../src/sandbox.ts";
import { DATA_BYTES, DATA_ROWS, RESULT_BYTES, SANDBOX_HEAP_MB, SANDBOX_MS, SANDBOXES } from "../src/settings.ts";
import { STAMP_FORMAT } from "../src/stamp.ts";
import { MODULE_TS, withScratch, writeModule } from "./helpers.ts";

/** The data sandbox with the build's default caps. */
const sandboxed = logicInSandbox({ timeoutMs: 60_000, heapMb: 256, resultBytes: 16 * 1024 * 1024 });
const ZN_BUILD = fileURLToPath(new URL("../src/cli/zn-build.ts", import.meta.url));

/**
 * A stand-in for the many fixture cases below, which would each start a sandbox: it imports the bundle in this
 * process, so it only ever gets this file's own fixture text (the tests marked "in the sandbox" run the real one).
 */
const inProcess: LogicRunner = async (_module, bundle, calls, params): Promise<LogicAnswer> => {
  let exports: Record<string, unknown>;
  try {
    exports = (await import(`data:text/javascript;charset=utf-8,${encodeURIComponent(bundle)}`)) as Record<string, unknown>;
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
  return {
    results: calls.map((call) => {
      const fn = exports[call.function];
      if (typeof fn !== "function") return "missing";
      try {
        return (fn as (batch: Batch, p: object) => Violation[])(call.batch, params);
      } catch (error) {
        return { threw: error instanceof Error ? error.message : String(error) };
      }
    }),
  };
};

// ── Fixtures ──

const LOGIC = [
  "export function codeUpper(batch) {",
  '  return batch.cols.code.flatMap((c, row) => (c !== null && c !== c.toUpperCase() ? [{ row, field: "code", message: `${c} is not upper case` }] : []));',
  "}",
  "export function levelOk(batch) {",
  '  return Array.from(batch.cols.level).flatMap((l, row) => (l > 10n ? [{ row, field: "level", message: `level ${l} is above 10` }] : []));',
  "}",
  "",
].join("\n");

const field = (name: string, type: object, extra: object = {}): object => ({ name, stable_id: 1, label: name, help: name, type, ...extra });
const text = (name: string, extra: object = {}): object => field(name, { kind: "string", max: 8 }, { pii: false, ...extra });
const ref = (name: string, target: string, extra: object = {}): object => field(name, { kind: "ref", target }, extra);
const model = (id: string, fields: readonly object[], extra: object = {}): object => ({ id, stable_id: 1, label: id, help: id, fields, ...extra });

interface Variant {
  readonly depends?: readonly string[];
  /** Extra constraints on shop:color. */
  readonly constraints?: readonly object[];
}

function manifest(variant: Variant): object {
  const depends = variant.depends ?? [];
  const color = [
    text("code", { required: true }),
    text("name", { required: true }),
    field("active", { kind: "bool" }, { default: true }),
    field("count", { kind: "int" }, { compute: { function: "codeUpper", depends: ["code"] } }),
    ref("best", "shop:shade"),
    field("level", { kind: "int" }),
    field("weight", { kind: "decimal", precision: 4, scale: 2 }),
    field("tone", { kind: "enum", values: [{ key: "warm", label: "Warm" }] }),
    field("since", { kind: "date" }, { pii: false }),
    field("at", { kind: "datetime" }, { pii: false }),
  ];
  return {
    format: 1,
    module: { name: "shop", version: "0.1.0", framework: "^0.1", label: "shop", summary: "shop", ...(depends.length > 0 ? { depends } : {}) },
    models: [
      model("shop:color", color, {
        constraints: [
          { kind: "unique", name: "code_unique", fields: ["code"], message: "Codes are unique" },
          { kind: "logic", name: "code_upper", function: "codeUpper", depends: ["code"], message: "Codes are upper case" },
          { kind: "logic", name: "level_ok", function: "levelOk", depends: ["level"], message: "Levels are at most 10" },
          ...(variant.constraints ?? []),
        ],
      }),
      model("shop:shade", [ref("color", "shop:color", { required: true }), text("name"), ref("parent", "shop:shade")]),
      model("shop:member", [text("login", { required: true }), field("grants", { kind: "ref_many", target: "shop:grant" })]),
      model("shop:grant", [text("key", { required: true })]),
    ],
    principal: { model: "shop:member", login: "login", active: "login", roles: "grants.key", company: "login", companies: "login" },
    logic: { file: "dist/logic.js", sha256: createHash("sha256").update(LOGIC, "utf8").digest("hex"), exports: ["codeUpper", "levelOk"], files: [{ path: "logic/color.ts", line: 1 }] },
  };
}

type Body = { model: string; records: DataRecord[] } | string;

const GOOD: Record<string, Body> = {
  "data/color.json": {
    model: "shop:color",
    records: [
      { key: "red", values: { code: "RED", name: "Red", level: 3, weight: "12.50", tone: "warm", since: "2026-01-31", at: "2026-01-31T10:00:00Z" } },
      { key: "blue", values: { code: "BLUE", name: "Blue", active: false } },
    ],
  },
  "data/shade.json": { model: "shop:shade", records: [{ key: "dark_red", values: { color: { $key: "shop.red" }, name: "Dark" } }, { key: "darker_red", values: { color: { $key: "shop.red" }, parent: { $key: "shop.dark_red" } } }] },
  "demo/shade.json": { model: "shop:shade", records: [{ key: "pale_blue", values: { color: { $key: "shop.blue" } } }] },
};

interface Setup {
  /** `null` removes a file; a path may leave `shop/`. */
  readonly change?: Record<string, Body | null>;
  readonly variant?: Variant;
  /** Symbolic links (path inside shop/ to a target path inside shop/), made after the files. */
  readonly links?: Record<string, string>;
  readonly extra?: (shop: string) => void;
  readonly runLogic?: LogicRunner;
  /** The request bounds and the sandboxes at once (`DataCheckOptions`). */
  readonly bounds?: { readonly requestRows?: number; readonly requestBytes?: number; readonly sandboxes?: number };
}

/**
 * Findings for the folders of `<scratch>/modules/` (module `shop` holding GOOD with the setup's changes, and
 * `other`), named relative to the scratch folder, so every finding reads `modules/shop/...` as in CI.
 */
async function findings(setup: Setup = {}): Promise<string[]> {
  const root = mkdtempSync(join(tmpdir(), "zn-data-test-"));
  const modules = join(root, "modules");
  try {
    for (const name of ["shop", "other"]) {
      mkdirSync(join(modules, name, "dist"), { recursive: true });
      writeFileSync(join(modules, name, "module.ts"), "");
    }
    writeFileSync(join(modules, "shop", "dist", "manifest.json"), JSON.stringify(manifest(setup.variant ?? {})));
    writeFileSync(join(modules, "shop", "dist", "logic.js"), LOGIC);
    writeFileSync(join(modules, "other", "dist", "manifest.json"), JSON.stringify({ format: 1, module: { name: "other", version: "0.1.0", framework: "^0.1", label: "o", summary: "o" } }));
    for (const [path, body] of Object.entries({ ...GOOD, ...setup.change })) {
      if (body === null) continue;
      const file = join(modules, "shop", path);
      mkdirSync(join(file, ".."), { recursive: true });
      writeFileSync(file, typeof body === "string" ? body : renderDataFile(body.model, body.records));
    }
    for (const [path, target] of Object.entries(setup.links ?? {})) symlinkSync(join(modules, "shop", target), join(modules, "shop", path));
    setup.extra?.(join(modules, "shop"));
    const dirs = readdirSync(modules).map((name) => join(modules, name));
    return await checkData(dirs, { runLogic: setup.runLogic ?? inProcess, base: root, ...setup.bounds });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const colors = (...records: DataRecord[]): Body => ({ model: "shop:color", records });
const shades = (...records: DataRecord[]): Body => ({ model: "shop:shade", records });
const red = (values: Readonly<Record<string, unknown>>): DataRecord => ({ key: "red", values: { code: "RED", name: "Red", ...values } });

/** A setup step: `shop`'s bundle replaced by `bundle`, with the manifest's sha256 to match. */
const withBundle = (bundle: string) => (shop: string): void => {
  writeFileSync(join(shop, "dist", "logic.js"), bundle);
  const path = join(shop, "dist", "manifest.json");
  const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { sha256: string } };
  built.logic.sha256 = createHash("sha256").update(bundle, "utf8").digest("hex");
  writeFileSync(path, JSON.stringify(built));
};

test("the good fixture passes, in the sandbox too", async () => {
  assert.deepEqual(await findings(), []);
  assert.deepEqual(await findings({ runLogic: sandboxed }), []);
});

test("checkData refuses each kind of bad data file", async () => {
  const cases: readonly [string, Record<string, Body | null>, RegExp, Variant?][] = [
    ["forward reference", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.red" }, parent: { $key: "shop.b" } } }, { key: "b", values: { color: { $key: "shop.red" } } }) }, /b comes later in the same file/],
    ["cycle between files", { "data/color.json": colors(red({ best: { $key: "shop.dark_red" } })) }, /reference each other in a cycle/],
    ["demo hides no data cycle", { "data/color.json": colors(red({ best: { $key: "shop.dark_red" } })), "demo/color.json": colors({ key: "green", values: { code: "GREEN", name: "Green" } }) }, /reference each other in a cycle/],
    [
      "demo cycle beside data files",
      {
        "demo/color.json": colors({ key: "green", values: { code: "GREEN", name: "Green", best: { $key: "shop.pale_green" } } }),
        "demo/shade.json": shades({ key: "pale_green", values: { color: { $key: "shop.green" } } }),
      },
      /reference each other in a cycle/,
    ],
    ["principal model", { "data/member.json": { model: "shop:member", records: [{ key: "a", values: { login: "a" } }] } }, /principal or its role model/],
    ["role model", { "data/grant.json": { model: "shop:grant", records: [{ key: "a", values: { key: "shop:user" } }] } }, /principal or its role model/],
    ["unknown field", { "data/color.json": colors(red({ shade: "x" })) }, /has no field shade/],
    ["system field", { "data/color.json": colors(red({ id: 4 })) }, /id is a system column/],
    ["computed field", { "data/color.json": colors(red({ count: 1 })) }, /count is computed or secret/],
    ["file named after another model", { "data/colors.json": colors(red({})) }, /holds shop:color; a module ships records of its own models only/],
    ["file name not snake_case", { "data/Color.json": colors(red({})) }, /data files are <entity>.json/],
    ["model the module lacks", { "data/thing.json": { model: "shop:thing", records: [] } }, /shop has no model shop:thing/],
    ["another module's model", { "data/other_thing.json": { model: "other:thing", records: [] } }, /own models only/],
    ["not JSON", { "data/color.json": "{" }, /not JSON/],
    ["$key outside depends", { "data/shade.json": shades({ key: "a", values: { color: { $key: "other.red" } } }) }, /other.red names neither this module nor one in its depends/],
    ["missing target", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.green" } } }) }, /shop.green is no shop:color record/],
    ["data into demo", { "data/shade.json": shades({ key: "a", values: { color: { $key: "shop.red" }, parent: { $key: "shop.pale_blue" } } }) }, /shop.pale_blue is no shop:shade record in modules\/shop\/data$/],
    ["duplicate key", { "data/color.json": colors(red({}), { key: "red", values: { code: "ROSE", name: "Rose" } }) }, /key red appears twice/],
    ["key in data and demo", { "demo/color.json": colors({ key: "red", values: { code: "ROSE", name: "Rose" } }) }, /key red is also in modules\/shop\/data\/color.json/],
    ["unique broken", { "data/color.json": colors(red({}), { key: "rose", values: { code: "RED", name: "Rose" } }) }, /rose: breaks code_unique/],
    ["unique broken across data and demo", { "demo/color.json": colors({ key: "rose", values: { code: "RED", name: "Rose" } }) }, /demo\/color.json rose: breaks code_unique/],
    ["required missing", { "data/color.json": colors({ key: "red", values: { code: "RED" } }) }, /required name is missing/],
    ["required null", { "data/color.json": colors(red({ name: null })) }, /required name is null/],
    ["bool", { "data/color.json": colors(red({ active: "yes" })) }, /active: true or false/],
    ["int, not run by logic", { "data/color.json": colors(red({ level: 2.5 })) }, /level: a whole number/],
    ["decimal", { "data/color.json": colors(red({ weight: 12.5 })) }, /weight: a decimal string/],
    ["decimal fit", { "data/color.json": colors(red({ weight: "123.4" })) }, /123.4 does not fit decimal\(4, 2\)/],
    ["decimal scale", { "data/color.json": colors(red({ weight: "1.234" })) }, /1.234 does not fit decimal\(4, 2\)/],
    ["enum", { "data/color.json": colors(red({ tone: "cold" })) }, /tone: one of warm/],
    ["date", { "data/color.json": colors(red({ since: "31/01/2026" })) }, /since: an ISO date/],
    ["datetime", { "data/color.json": colors(red({ at: "2026-01-31T10:00" })) }, /at: an ISO date-time with an offset/],
    ["too long", { "data/color.json": colors(red({ code: "REDREDRED" })) }, /code: longer than 8 characters/],
    ["bad key", { "data/color.json": colors({ key: "Red", values: { code: "RED", name: "Red" } }) }, /key "Red" is not snake_case/],
    ["logic constraint", { "data/color.json": colors(red({ code: "Red" })) }, /red: breaks code_upper: Red is not upper case/],
    ["logic constraint on an int", { "data/color.json": colors(red({ level: 11 })) }, /red: breaks level_ok: level 11 is above 10/],
    ["constraint it cannot batch", {}, /constraint best_named depends on best.name, which the data check cannot build a batch for yet; extend column\(\) in packages\/sdk\/src\/data-check.ts/, { constraints: [{ kind: "logic", name: "best_named", function: "codeUpper", depends: ["best.name"], message: "m" }] }],
    ["function not exported", {}, /missingFunction is not exported by dist\/logic.js/, { constraints: [{ kind: "logic", name: "gone", function: "missingFunction", depends: ["code"], message: "m" }] }],
    ["layout", { "data/color.json": JSON.stringify({ format: 1, ...(colors(red({})) as object) }, null, 2) }, /not in the canonical layout/],
    ["shape", { "data/color.json": '{"format": 2, "model": "shop:color", "records": []}\n' }, /a data file is/],
    ["stale bundle", { "dist/logic.js": `${LOGIC}\n` }, /does not match the manifest's sha256/],
    ["module not built", { "../ghost/module.ts": "" }, /modules\/ghost: not built/],
  ];
  for (const [name, change, expected, variant] of cases) {
    const found = await findings({ change, ...(variant === undefined ? {} : { variant }) });
    assert.ok(
      found.some((f) => expected.test(f)),
      `${name}: expected ${String(expected)} in ${JSON.stringify(found)}`,
    );
  }
});

test("a reference into a module listed in depends passes the visibility check", async () => {
  const found = await findings({ change: { "data/shade.json": shades({ key: "a", values: { color: { $key: "other.red" } } }) }, variant: { depends: ["other"] } });
  assert.deepEqual(found, ["modules/shop/data/shade.json a: other.red is no shop:color record in modules/other/data"]);
});

test("a reference into a module outside the build is left to install", async () => {
  const root = mkdtempSync(join(tmpdir(), "zn-data-test-"));
  try {
    const shop = join(root, "modules", "shop");
    mkdirSync(join(shop, "dist"), { recursive: true });
    writeFileSync(join(shop, "module.ts"), "");
    const built = { ...manifest({ depends: ["other"] }), logic: undefined };
    writeFileSync(join(shop, "dist", "manifest.json"), JSON.stringify(built));
    writeModule(shop, { "data/shade.json": renderDataFile("shop:shade", [{ key: "a", values: { color: { $key: "other.red" } } }]) });
    assert.deepEqual(await checkData([shop], { runLogic: inProcess, base: root }), []);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

// ── Logic constraints in the data sandbox ──

test("logic constraints run in the sandbox: violations on text and int columns, a missing function", async () => {
  const found = await findings({
    change: { "data/color.json": colors(red({ code: "Red", level: 11 }), { key: "blue", values: { code: "BLUE", name: "Blue" } }) },
    variant: { constraints: [{ kind: "logic", name: "gone", function: "missingFunction", depends: ["code"], message: "m" }] },
    runLogic: sandboxed,
  });
  assert.deepEqual(found, [
    "modules/shop/data/color.json red: breaks code_upper: Red is not upper case",
    "modules/shop/data/color.json red: breaks level_ok: level 11 is above 10",
    "modules/shop: missingFunction is not exported by dist/logic.js",
  ]);
});

test("a bundle that throws while loading is one finding, not a crash", async () => {
  for (const runLogic of [inProcess, sandboxed]) {
    const thrown = await findings({ extra: withBundle(`throw new Error("boom");\n${LOGIC}`), runLogic });
    assert.deepEqual(thrown, ["modules/shop/dist/logic.js: cannot be loaded (boom)"]);
  }
});

test("a constraint that throws, returns no list or names a row outside its batch is a finding of its file", async () => {
  const bundle = [
    LOGIC,
    'export function boom() { throw new Error("no luck"); }',
    "export function notList() { return 3; }",
    'export function farRow(batch) { return [{ row: batch.length, message: "past the end" }]; }',
    'export function noRow() { return [{ message: "where" }]; }',
    "",
  ].join("\n");
  const constraints = ["boom", "notList", "farRow", "noRow"].map((fn) => ({ kind: "logic", name: `c_${fn}`, function: fn, depends: ["code"], message: "m" }));
  const found = await findings({ variant: { constraints }, extra: withBundle(bundle), runLogic: sandboxed });
  assert.deepEqual(found, [
    "modules/shop/data/color.json: constraint c_boom threw (no luck)",
    "modules/shop/data/color.json: constraint c_notList threw (it did not return a list of violations)",
    "modules/shop/data/color.json: constraint c_farRow threw (it returned a violation whose row 2 is not a row of the batch (0 to 1))",
    "modules/shop/data/color.json: constraint c_noRow threw (it returned a violation whose row undefined is not a row of the batch (0 to 1))",
  ]);
});

test("module code in the sandbox reaches no file, environment, exit or import", async () => {
  const probe = (body: string): string =>
    `${LOGIC}export function probe(batch) {\n  try {\n    ${body}\n    return [{ row: 0, message: "reached" }];\n  } catch (error) {\n    return [{ row: 0, message: "refused: " + String(error && error.message) }];\n  }\n}\n`;
  const constraints = [{ kind: "logic", name: "probe", function: "probe", depends: ["code"], message: "m" }];
  const run = (body: string): Promise<string[]> => findings({ variant: { constraints }, extra: withBundle(probe(body)), runLogic: sandboxed });
  // The sandbox starts with an empty environment, whatever this process holds.
  const env = await run(`if (Object.keys(process.env).length > 0) throw new Error("the environment is visible");`);
  assert.deepEqual(env, ["modules/shop/data/color.json red: breaks probe: reached"]);
  for (const body of [`process.getBuiltinModule("node:fs").readFileSync("/etc/hostname", "utf8");`, "process.exit(0);", "process.reallyExit(0);", "process.binding('fs');", 'setTimeout(() => {}, 1);', 'fetch("http://127.0.0.1:9/");']) {
    const found = await run(body);
    assert.equal(found.length, 1, `${body}: ${found.join("\n")}`);
    assert.match(found[0] ?? "", /^modules\/shop\/data\/color\.json red: breaks probe: refused: /, body);
  }
  // A static import of a built-in is refused: the bundle imports nothing.
  const imported = await findings({ variant: { constraints }, extra: withBundle(`import { readFileSync } from "node:fs";\n${probe("readFileSync;")}`), runLogic: sandboxed });
  assert.equal(imported.length, 1, imported.join("\n"));
  assert.match(imported[0] ?? "", /^modules\/shop\/dist\/logic\.js: cannot be loaded \(the logic bundle imports "node:fs"\)$/);
});

test("a sandbox that runs over its time is stopped and fails the check", async () => {
  const slow = logicInSandbox({ timeoutMs: 1000, heapMb: 256, resultBytes: 16 * 1024 * 1024 });
  const bundle = `${LOGIC}export function spin() { for (;;) {} }\n`;
  const constraints = [{ kind: "logic", name: "spin", function: "spin", depends: ["code"], message: "m" }];
  await assert.rejects(() => findings({ variant: { constraints }, extra: withBundle(bundle), runLogic: slow }), /running the logic constraints of shop was stopped: it ran over 1 s \(ZN_BUILD_SANDBOX_MS\)/);
});

test("a result over the result cap is refused, never read", async () => {
  const small = logicInSandbox({ timeoutMs: 60_000, heapMb: 256, resultBytes: 1024 });
  const bundle = `${LOGIC}export function loud(batch) { return [{ row: 0, message: "x".repeat(4096) }]; }\n`;
  const constraints = [{ kind: "logic", name: "loud", function: "loud", depends: ["code"], message: "m" }];
  await assert.rejects(() => findings({ variant: { constraints }, extra: withBundle(bundle), runLogic: small }), /was stopped: it printed more than .* MB on its result channel/);
});

// ── Files read without following a link ──

test("a symlinked data file is refused like a regular one is accepted", async () => {
  assert.deepEqual(await findings(), []);
  const linked = await findings({ change: { "data/color.json": null }, links: { "data/color.json": "demo/shade.json" } });
  assert.ok(linked.some((e) => /data\/color\.json: ZN-M076: a data file must be a regular file/.test(e)), linked.join("\n"));
});

test("a symlinked data folder and a non-regular entry are refused", async () => {
  const folder = await findings({ change: { "data/color.json": null, "data/shade.json": null }, links: { data: "demo" } });
  assert.ok(folder.some((e) => /modules\/shop\/data: ZN-M076: a data folder must be a regular folder/.test(e)), folder.join("\n"));
  const dangling = await findings({ change: { "data/color.json": null, "data/shade.json": null }, links: { data: "nowhere" } });
  assert.ok(dangling.some((e) => /modules\/shop\/data: ZN-M076/.test(e)), dangling.join("\n"));
  const dir = await findings({
    extra: (shop: string): void => {
      mkdirSync(join(shop, "data", "x.json"), { recursive: true });
    },
  });
  assert.ok(dir.some((e) => /data\/x\.json: ZN-M076/.test(e)), dir.join("\n"));
  const fifo = await findings({
    extra: (shop: string): void => {
      execFileSync("mkfifo", [join(shop, "data", "y.json")], { encoding: "utf8" });
    },
  });
  assert.ok(fifo.some((e) => /data\/y\.json: ZN-M076/.test(e)), fifo.join("\n"));
});

test("a linked module.ts, manifest or logic bundle is refused", async () => {
  const swap = (path: string) => (shop: string): void => {
    rmSync(join(shop, path), { force: true });
    symlinkSync(join(shop, "..", "other", "module.ts"), join(shop, path));
  };
  const module = await findings({ extra: swap("module.ts") });
  assert.ok(module.some((e) => /modules\/shop\/module\.ts: ZN-M076/.test(e)), module.join("\n"));
  const built = await findings({ extra: swap("dist/manifest.json") });
  assert.ok(built.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M076/.test(e)), built.join("\n"));
  const logic = await findings({ extra: swap("dist/logic.js") });
  assert.ok(logic.some((e) => /modules\/shop\/dist\/logic\.js: ZN-M076/.test(e)), logic.join("\n"));
  const dist = await findings({
    extra: (shop: string): void => {
      renameSync(join(shop, "dist"), join(shop, "built"));
      symlinkSync(join(shop, "built"), join(shop, "dist"));
    },
  });
  assert.ok(dist.some((e) => /modules\/shop\/dist: ZN-M076/.test(e)), dist.join("\n"));
});

test("a missing logic bundle is named, and a dist that is a file is refused", async () => {
  const missing = await findings({
    extra: (shop: string): void => {
      rmSync(join(shop, "dist", "logic.js"), { recursive: true, force: true });
    },
  });
  assert.ok(missing.some((e) => /modules\/shop\/dist\/logic\.js: is missing \(rebuild\)/.test(e)), missing.join("\n"));
  const file = await findings({
    extra: (shop: string): void => {
      rmSync(join(shop, "dist"), { recursive: true, force: true });
      writeFileSync(join(shop, "dist"), "");
    },
  });
  assert.ok(file.some((e) => /modules\/shop\/dist: ZN-M076/.test(e)), file.join("\n"));
});

test("a stale or linked logic bundle is reported and never run", async () => {
  const ran: string[] = [];
  const recording: LogicRunner = (module, bundle, calls, params) => {
    ran.push(bundle);
    return inProcess(module, bundle, calls, params);
  };
  const bad = { "data/color.json": colors(red({ code: "Red" })) };
  const stale = await findings({
    change: bad,
    runLogic: recording,
    extra: (shop: string): void => {
      writeFileSync(join(shop, "dist", "logic.js"), `${LOGIC}\n// stale\n`);
    },
  });
  assert.ok(stale.some((e) => /dist\/logic\.js: does not match the manifest's sha256/.test(e)), stale.join("\n"));
  const linked = await findings({
    change: bad,
    runLogic: recording,
    extra: (shop: string): void => {
      writeFileSync(join(shop, "elsewhere.js"), LOGIC);
      rmSync(join(shop, "dist", "logic.js"), { recursive: true, force: true });
      symlinkSync(join(shop, "elsewhere.js"), join(shop, "dist", "logic.js"));
    },
  });
  assert.ok(linked.some((e) => /dist\/logic\.js: ZN-M076/.test(e)), linked.join("\n"));
  assert.deepEqual(ran, []);
  for (const found of [stale, linked]) assert.ok(!found.some((e) => /breaks code_upper/.test(e)), found.join("\n"));
  // The happy path runs exactly the checked bundle text: the same data's violation is found.
  const good = await findings({ change: bad, runLogic: recording });
  assert.ok(good.some((e) => /red: breaks code_upper: Red is not upper case/.test(e)), good.join("\n"));
  assert.deepEqual(ran, [LOGIC]);
});

// ── Limits and linear work (rule 18) ──

test("a manifest that is not JSON, or a logic.file that leaves dist/, is a finding, not a crash", async () => {
  const garbage = await findings({
    extra: (shop: string): void => {
      writeFileSync(join(shop, "dist", "manifest.json"), "{");
    },
  });
  assert.ok(garbage.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M076: not a JSON manifest/.test(e)), garbage.join("\n"));
  const notObject = await findings({
    extra: (shop: string): void => {
      writeFileSync(join(shop, "dist", "manifest.json"), "null");
    },
  });
  assert.ok(notObject.some((e) => /not a JSON manifest/.test(e)), notObject.join("\n"));
  for (const file of ["../module.ts", "dist/../module.ts", "/etc/hostname", "dist", "", "dist/", "dist/.", "dist/..", "dist/sub/logic.js", "./dist/logic.js", "dist/other.js", "dist/logic.js\u0000", "dist/logic.js/"]) {
    const escaped = await findings({
      extra: (shop: string): void => {
        const path = join(shop, "dist", "manifest.json");
        const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { file: string } };
        built.logic.file = file;
        writeFileSync(path, JSON.stringify(built));
      },
    });
    assert.ok(escaped.some((e) => /ZN-M076: logic\.file .* is not dist\/logic\.js, the one bundle file the build writes/.test(e)), `${JSON.stringify(file)}: ${escaped.join("\n")}`);
  }
});

test("a file over the byte limit is refused with ZN-M095 and never read", async () => {
  const big = (path: string) => (shop: string): void => writeFileSync(join(shop, path), new Uint8Array(MAX_FILE_BYTES + 1));
  const data = await findings({ extra: big("data/color.json") });
  assert.ok(data.some((e) => /modules\/shop\/data\/color\.json: ZN-M095: the file is larger than 33554432 bytes/.test(e)), data.join("\n"));
  const built = await findings({ extra: big("dist/manifest.json") });
  assert.ok(built.some((e) => /modules\/shop\/dist\/manifest\.json: ZN-M095: the file is larger than 33554432 bytes/.test(e)), built.join("\n"));
  const bundle = await findings({ extra: big("dist/logic.js") });
  assert.ok(bundle.some((e) => /modules\/shop\/dist\/logic\.js: ZN-M095: the file is larger than 33554432 bytes/.test(e)), bundle.join("\n"));
  // At the limit exactly, a file is read (and fails on its own content, not the size).
  const at = await findings({ extra: (shop: string): void => writeFileSync(join(shop, "data", "color.json"), new Uint8Array(MAX_FILE_BYTES)) });
  assert.ok(!at.some((e) => /ZN-M095/.test(e)), at.join("\n"));
});

test("references, unique keys and load order do linear work: no key is searched for by scanning", () => {
  const n = 20_000;
  let reads = 0;
  const record = (key: string, values: Record<string, unknown>): DataRecord => ({
    get key(): string {
      reads += 1;
      return key;
    },
    values,
  });
  const ids = Array.from({ length: n }, (_, i) => `k${String(i)}`);
  const unique = (id: string, fields: object[]): never => ({ id, fields, constraints: [{ kind: "unique", name: "u", fields: ["name"], message: "m" }] }) as never;
  const colorModel = unique("shop:color", [{ name: "name", type: { kind: "string" } }]);
  const shadeModel = unique("shop:shade", [{ name: "name", type: { kind: "string" } }, { name: "color", type: { kind: "ref", target: "shop:color" } }, { name: "parent", type: { kind: "ref", target: "shop:shade" } }]);
  const file = (kind: string, name: string, m: never, records: DataRecord[]): DataFile => ({ module: "shop", kind, where: `modules/shop/${kind}/${name}.json`, model: m, records, clean: true });
  const files = [
    file("data", "color", colorModel, ids.map((k, i) => record(k, { name: `c${String(i)}` }))),
    file("data", "shade", shadeModel, ids.map((k, i) => record(`s${k}`, { name: `s${String(i)}`, color: { $key: `shop.${k}` }, ...(i > 0 ? { parent: { $key: `shop.s${ids[i - 1] ?? ""}` } } : {}) }))),
    file("demo", "shade", shadeModel, ids.map((k, i) => record(`d${k}`, { name: `d${String(i)}`, color: { $key: `shop.${k}` }, parent: { $key: `shop.s${k}` } }))),
  ];
  const errors: string[] = [];
  checkLoaded(files, new Map([["shop", { format: 1, module: { name: "shop" } } as never]]), new Map([["shop", "modules/shop"]]), errors);
  assert.deepEqual(errors, []);
  // Each key is read to build an index and once more in the unique pass and the order pass: a small constant per record.
  assert.ok(reads <= 8 * 3 * n, `${String(reads)} key reads for ${String(3 * n)} records`);
});

test("a logic.file through a symlinked folder inside dist/ is refused, never followed", async () => {
  // O_NOFOLLOW guards only the last component: a linked subfolder holding a matching bundle would be read (review 2026-12-21).
  const ran: string[] = [];
  const bundle = `${LOGIC}\n// elsewhere\n`;
  const linked = await findings({
    change: { "data/color.json": colors(red({ code: "Red" })) },
    runLogic: (module, text, calls, params) => {
      ran.push(text);
      return inProcess(module, text, calls, params);
    },
    extra: (shop: string): void => {
      mkdirSync(join(shop, "elsewhere"), { recursive: true });
      writeFileSync(join(shop, "elsewhere", "logic.js"), bundle);
      symlinkSync(join(shop, "elsewhere"), join(shop, "dist", "sub"));
      const path = join(shop, "dist", "manifest.json");
      const built = JSON.parse(readFileSync(path, "utf8")) as { logic: { file: string; sha256: string } };
      built.logic.file = "dist/sub/logic.js";
      built.logic.sha256 = createHash("sha256").update(bundle, "utf8").digest("hex");
      writeFileSync(path, JSON.stringify(built));
    },
  });
  assert.ok(linked.some((e) => /ZN-M076: logic\.file "dist\/sub\/logic\.js" is not dist\/logic\.js, the one bundle file the build writes/.test(e)), linked.join("\n"));
  assert.deepEqual(ran, []);
  assert.ok(!linked.some((e) => /breaks code_upper/.test(e)), linked.join("\n"));
});

test("a symlinked module folder is refused, never followed", async () => {
  // Every later check lstats a path below the module folder: a linked one would carry them all elsewhere (review 2026-12-22).
  const linked = await findings({
    extra: (shop: string): void => {
      mkdirSync(join(shop, "..", "..", "stash"), { recursive: true });
      renameSync(shop, join(shop, "..", "..", "stash", "shop"));
      symlinkSync(join(shop, "..", "..", "stash", "shop"), shop);
    },
  });
  assert.deepEqual(linked, ["modules/shop: ZN-M076: a symbolic link under modules/ is refused: a module must be a real folder"]);
  // A file given beside the module folders (a test or a config file) is no module and no finding.
  assert.deepEqual(await findings({ extra: (shop: string): void => writeFileSync(join(shop, "..", "notes.ts"), "") }), []);
});

// ── zn-build ──

/**
 * zn-build run as its own process (its output is the test runner's channel in this one), without the build cache
 * unless `cache` names its folder: the exit status and stderr.
 */
function znBuild(argv: readonly string[], cache = "off", settings: Readonly<Record<string, string>> = {}): Promise<{ code: number | null; err: string }> {
  const env: Record<string, string> = { ZN_BUILD_CACHE: cache, ...settings };
  for (const [name, value] of Object.entries(process.env)) if (value !== undefined && env[name] === undefined) env[name] = value;
  const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", ZN_BUILD, ...argv], { env, stdio: ["ignore", "ignore", "pipe"] });
  let err = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk: string) => {
    err += chunk;
  });
  return new Promise((resolve, reject) => {
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, err }));
  });
}

test("zn-build, also --frozen, fails a module whose shipped data breaks a check and passes it once fixed", async () => {
  await withScratch(async (dir) => {
    const shop = writeModule(join(dir, "shop"), {
      "module.ts": MODULE_TS("shop"),
      "models/color.ts": [
        'import { f, model } from "@znova/sdk";',
        'export const Color = model("shop:color", {',
        '  label: "Color",',
        '  help: "A color",',
        "  fields: {",
        '    code: f.string("Code").help("Code of the color").pii(false).required().max(8),',
        "  },",
        "  checks: {",
        '    code_upper: { uses: (c) => [c.code], test: (c) => c.code === null || c.code === c.code.toUpperCase() || `${c.code} is not upper case`, field: "code", message: "Codes are upper case" },',
        "  },",
        "});",
        "",
      ].join("\n"),
    });
    const data = (code: string): void => {
      writeModule(shop, { "data/color.json": renderDataFile("shop:color", [{ key: "red", values: { code } }]) });
    };
    data("Red");
    const first = await znBuild([shop]);
    assert.equal(first.code, 1, first.err);
    assert.match(first.err, /^zn-build: .*shop\/data\/color\.json red: breaks code_upper: Red is not upper case$/m);
    const frozen = await znBuild([shop, "--frozen"]);
    assert.equal(frozen.code, 1, frozen.err);
    assert.match(frozen.err, /breaks code_upper: Red is not upper case/);
    data("RED");
    const fixed = await znBuild([shop, "--frozen"]);
    assert.deepEqual(fixed, { code: 0, err: "" });
  });
});

test("zn-build with the build cache checks shipped data once: an unchanged build runs no logic, a change checks it again (#779)", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const shop = writeModule(join(dir, "shop"), {
      "module.ts": MODULE_TS("shop"),
      "models/color.ts": [
        'import { f, model } from "@znova/sdk";',
        'export const Color = model("shop:color", {',
        '  label: "Color",',
        '  help: "A color",',
        "  fields: {",
        '    code: f.string("Code").help("Code of the color").pii(false).required().max(8),',
        "  },",
        "  checks: {",
        '    code_upper: { uses: (c) => [c.code], test: (c) => c.code === null || c.code === c.code.toUpperCase() || `${c.code} is not upper case`, field: "code", message: "Codes are upper case" },',
        "  },",
        "});",
        "",
      ].join("\n"),
    });
    const data = (code: string): void => {
      writeModule(shop, { "data/color.json": renderDataFile("shop:color", [{ key: "red", values: { code } }]) });
    };
    data("RED");
    // The first build writes the lockfile, which the second reads: from then on the module and its data are as built.
    for (let i = 0; i < 2; i += 1) assert.deepEqual(await znBuild([shop], cache), { code: 0, err: "" });
    const stamps = join(cache, `v${String(STAMP_FORMAT)}`);
    const [name] = readdirSync(stamps).filter((n) => n.startsWith("data-"));
    assert.ok(name !== undefined, "the clean check is stamped");
    // Aged by hand, a day back (pruning keeps it for DATA_STAMP_MS): a check run again would write the stamp anew, a
    // skipped one leaves it as it is.
    const aged = (): number => {
      const back = (Date.now() - 86_400_000) / 1000;
      utimesSync(join(stamps, name), back, back);
      return statSync(join(stamps, name)).mtimeMs;
    };
    const old = aged();
    assert.deepEqual(await znBuild([shop], cache), { code: 0, err: "" });
    assert.equal(statSync(join(stamps, name)).mtimeMs, old, "an unchanged build checks nothing again");
    data("Red");
    const changed = await znBuild([shop], cache);
    assert.equal(changed.code, 1, changed.err);
    assert.match(changed.err, /breaks code_upper: Red is not upper case/);
    assert.equal(existsSync(join(stamps, name)), false, "a finding removes the clean stamp");
    data("RED");
    assert.deepEqual(await znBuild([shop], cache), { code: 0, err: "" });
    assert.equal(existsSync(join(stamps, name)), true, "the fixed data is checked and stamped");
    const before = aged();
    data("BLUE");
    assert.deepEqual(await znBuild([shop], cache), { code: 0, err: "" });
    assert.notEqual(statSync(join(stamps, name)).mtimeMs, before, "other clean data is checked and stamped");
    const again = aged();
    assert.deepEqual(await znBuild([shop, "--rebuild"], cache), { code: 0, err: "" });
    assert.notEqual(statSync(join(stamps, name)).mtimeMs, again, "--rebuild checks again");
    // Each setting of the check is in its key: another value of any one checks again.
    for (const setting of [SANDBOX_MS, SANDBOX_HEAP_MB, RESULT_BYTES, DATA_ROWS, DATA_BYTES, SANDBOXES]) {
      const value = setting.fallback < setting.max ? setting.fallback + 1 : setting.fallback - 1;
      // Stamped with every default first, so only this setting differs from the stamp's key.
      assert.deepEqual(await znBuild([shop], cache), { code: 0, err: "" });
      const stamped = aged();
      assert.deepEqual(await znBuild([shop], cache, { [setting.name]: String(value) }), { code: 0, err: "" }, setting.name);
      assert.notEqual(statSync(join(stamps, name)).mtimeMs, stamped, `another ${setting.name} checks again`);
    }
  });
});

// ── Hardening and bounded requests ──

/** A constraint `probe` over `code` whose bundle is LOGIC plus `extra`, with `probe` defined by `body` (default: one violation). */
function probeBundle(extra: string, body = 'return [{ row: 0, message: "ran" }];'): Setup {
  const constraints = [{ kind: "logic", name: "probe", function: "probe", depends: ["code"], message: "m" }];
  return { variant: { constraints }, extra: withBundle(`${LOGIC}${extra}\nexport function probe(batch) {\n  ${body}\n}\n`), runLogic: sandboxed };
}

test("an error whose message is not text is reported as such, whether the bundle throws it loading or a constraint does", async () => {
  const hostile = "class E extends Error { get message() { return { toString: 1 }; } }";
  const loading = await findings(probeBundle(`${hostile}\nthrow new E();`));
  assert.deepEqual(loading, ["modules/shop/dist/logic.js: cannot be loaded (a non-text error)"]);
  const calling = await findings(probeBundle(hostile, "throw new E();"));
  assert.deepEqual(calling, ["modules/shop/data/color.json: constraint probe threw (a non-text error)"]);
  // A getter that throws, and a thrown value whose text conversion throws.
  const getter = await findings(probeBundle("class F extends Error { get message() { throw new Error(\"no\"); } }", "throw new F();"));
  assert.deepEqual(getter, ["modules/shop/data/color.json: constraint probe threw (a non-text error)"]);
  const value = await findings(probeBundle("", "throw { toString() { throw 1; } };"));
  assert.deepEqual(value, ["modules/shop/data/color.json: constraint probe threw (a non-text error)"]);
});

test("the parent refuses every malformed data sandbox answer, whatever the child would have sent", () => {
  const ok = [{ row: 0, message: "m" }];
  const v = (violations: unknown): object => ({ violations });
  // Well-formed: an error, or one result per call (violations inside the batch, missing, threw).
  assert.deepEqual(logicAnswer(1, { error: "boom" }, [2]), { error: "boom" });
  assert.deepEqual(logicAnswer(0, { results: [v(ok), "missing", { threw: "t" }] }, [1, 1, 1]), { results: [ok, "missing", { threw: "t" }] });
  assert.deepEqual(logicAnswer(0, { results: [v([])] }, [0]), { results: [[]] });
  const forged: readonly [string, number | null, unknown, readonly number[]][] = [
    ["not an object", 0, "results", [1]],
    ["null", 0, null, [1]],
    ["an error that is not text", 1, { error: { toString: 1 } }, [1]],
    ["an error with exit code 0", 0, { error: "e" }, [1]],
    ["results with exit code 1", 1, { results: [v(ok)] }, [1]],
    ["results with another exit code", 2, { results: [v(ok)] }, [1]],
    ["results killed by a signal", null, { results: [v(ok)] }, [1]],
    ["results not a list", 0, { results: { 0: v(ok) } }, [1]],
    ["results a list-like object", 0, { results: { 0: v(ok), length: 1 } }, [1]],
    ["fewer results than calls", 0, { results: [v(ok)] }, [1, 1]],
    ["more results than calls", 0, { results: [v(ok), v(ok)] }, [1]],
    ["a result neither violations nor known", 0, { results: ["absent"] }, [1]],
    ["a null result", 0, { results: [null] }, [1]],
    ["a bare list for a result", 0, { results: [ok] }, [1]],
    ["a threw that is not text", 0, { results: [{ threw: 3 }] }, [1]],
    ["violations not a list", 0, { results: [v({ 0: ok[0] })] }, [1]],
    ["a violation that is not an object", 0, { results: [v([null])] }, [1]],
    ["a row that is not a number", 0, { results: [v([{ row: "0", message: "m" }])] }, [1]],
    ["a row that is not whole", 0, { results: [v([{ row: 0.5, message: "m" }])] }, [1]],
    ["a row below the batch", 0, { results: [v([{ row: -1, message: "m" }])] }, [1]],
    ["a row past the batch", 0, { results: [v([{ row: 1, message: "m" }])] }, [1]],
    ["a row of an empty batch", 0, { results: [v([{ row: 0, message: "m" }])] }, [0]],
    ["a message that is not text", 0, { results: [v([{ row: 0, message: { toString: 1 } }])] }, [1]],
  ];
  for (const [why, code, parsed, lengths] of forged) assert.equal(logicAnswer(code, parsed, lengths), undefined, why);
});

test("module code cannot write a forged result beside the real one, import a built-in at run time, or tamper with the globals the sandbox reads", async () => {
  // Every route module code might take to file descriptor 3 is refused (this test proves the routes are closed;
  // that the parent refuses a result with other bytes beside it, the HMAC check, is covered in sandbox.test.ts).
  const forge = [
    'const forged = "0".repeat(64) + "\\n" + JSON.stringify({ results: [[]] });',
    "for (const write of [",
    '  () => process.getBuiltinModule("node:fs").writeSync(3, forged),',
    '  () => process.binding("fs").writeString(3, forged),',
    "  () => new process.stdout.constructor({ fd: 3 }).write(forged),",
    "]) { try { write(); } catch {} }",
  ].join("\n");
  assert.deepEqual(await findings(probeBundle(forge)), ["modules/shop/data/color.json red: breaks probe: ran"]);
  // A dynamic import at the top level: the hook refuses it, as it refuses a static one.
  const imported = await findings(probeBundle('const fs = await import("node:fs");\nfs.writeSync(3, "x");'));
  assert.deepEqual(imported, ['modules/shop/dist/logic.js: cannot be loaded (the logic bundle imports "node:fs")']);
  // Tampering with an intrinsic or a global the result path reads fails the load (frozen intrinsics, sealed globals).
  for (const tamper of ["Number.isInteger = () => true;", "JSON.stringify = () => \"{}\";", "globalThis.JSON = { stringify: () => \"{}\" };", "Array.isArray = () => true;"]) {
    const found = await findings(probeBundle(tamper));
    assert.equal(found.length, 1, `${tamper}: ${found.join("\n")}`);
    assert.match(found[0] ?? "", /^modules\/shop\/dist\/logic\.js: cannot be loaded \(.*(read only|read-only|not extensible|Cannot assign|Cannot add|frozen)/, tamper);
  }
});

test("the built-in module, binding, raw kill, execve, handle and stdin probes are refused by the sandbox's own seal (ZN-M034), not only by Node's permission model", async () => {
  const constraints = [{ kind: "logic", name: "probe", function: "probe", depends: ["code"], message: "m" }];
  for (const body of ['process.getBuiltinModule("node:fs");', "process.binding('fs');", "process._kill(process.ppid, 0);", 'process.execve("/bin/true");', "process._getActiveHandles();", "process.openStdin();"]) {
    const bundle = `${LOGIC}export function probe(batch) {\n  try {\n    ${body}\n    return [{ row: 0, message: "reached" }];\n  } catch (error) {\n    return [{ row: 0, message: "refused: " + String(error && error.message) }];\n  }\n}\n`;
    const found = await findings({ variant: { constraints }, extra: withBundle(bundle), runLogic: sandboxed });
    assert.equal(found.length, 1, `${body}: ${found.join("\n")}`);
    assert.match(found[0] ?? "", /^modules\/shop\/data\/color\.json red: breaks probe: refused: .*ZN-M034/, body);
  }
});

test("in the data sandbox, the globals that schedule work, keep the loop alive, wait on the clock or compile code are refused (ZN-M034)", async () => {
  const constraints = [{ kind: "logic", name: "probe", function: "probe", depends: ["code"], message: "m" }];
  const run = async (top: string): Promise<string[]> => findings({ variant: { constraints }, extra: withBundle(`${top}\n${LOGIC}export function probe() {\n  return [];\n}\n`), runLogic: sandboxed });
  const cases: readonly [string, string][] = [
    ["AbortSignal.timeout(5);", "AbortSignal.timeout"],
    ['new MessageChannel().port1.on("message", () => undefined);', "MessageChannel"],
    ['new BroadcastChannel("x");', "BroadcastChannel"],
    ["Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);", "Atomics.waitAsync"],
    ["Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);", "Atomics.wait"],
    ["new FinalizationRegistry(() => undefined);", "FinalizationRegistry"],
    ["void WebAssembly.compile(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));", "WebAssembly"],
    ["process.stdout.setTimeout(1e9);", "Socket.prototype.setTimeout"],
    ["new (process.stdout.constructor)();", "Socket.prototype.constructor"],
    ["process.stderr._handle.ref();", "HandleWrap.prototype.ref"],
    ["const rs = new ReadableStream(); structuredClone(rs, { transfer: [rs] });", "structuredClone with a transfer list"],
  ];
  for (const [top, what] of cases) {
    const found = await run(top);
    assert.equal(found.length, 1, `${top}: ${found.join("\n")}`);
    assert.match(found[0] ?? "", new RegExp(`^modules/shop/dist/logic\\.js: cannot be loaded \\(.*ZN-M034: ${what.replaceAll(".", "\\.")} is not allowed`), top);
  }
});

test("in the data sandbox, an error thrown later (a microtask, a listener) and taking its error handlers away are findings", async () => {
  const constraints = [{ kind: "logic", name: "probe", function: "probe", depends: ["code"], message: "m" }];
  const run = async (top: string): Promise<string[]> => findings({ variant: { constraints }, extra: withBundle(`${top}\n${LOGIC}export function probe() {\n  return [];\n}\n`), runLogic: sandboxed });
  const cases: readonly [string, string][] = [
    ['queueMicrotask(() => { throw new Error("thrown in a microtask"); });', "thrown in a microtask"],
    ['process.on("custom", () => { throw new Error("thrown in a listener"); }); queueMicrotask(() => process.emit("custom"));', "thrown in a listener"],
    ['process.removeAllListeners("uncaughtException"); process.on("uncaughtException", () => undefined);', "the sandbox's own uncaughtException handler was removed"],
    ['process.removeAllListeners("unhandledRejection"); process.on("unhandledRejection", () => undefined); void Promise.reject(new Error("swallowed"));', "the sandbox's own unhandledRejection handler was removed"],
    ['process.domain = { emit() { return true; } }; void Promise.reject(new Error("swallowed"));', "Cannot assign to read only property 'domain' of object '[object process]'"],
  ];
  for (const [top, why] of cases) {
    assert.deepEqual(await run(top), [`modules/shop/dist/logic.js: cannot be loaded (${why})`], top);
  }
  // The data sandbox finishes with no turn of the event loop, so a tick the bundle schedules never runs.
  assert.deepEqual(await run('process.nextTick(() => { throw new Error("thrown in a tick"); });'), []);
});

test("requests hold at most the row and byte bounds, one row at least, and every call goes, even over no rows", () => {
  const call = (length: number, text = "ab"): LogicCall => ({ function: "f", batch: { length, cols: { c: Array.from({ length }, () => text) }, valid: {} } });
  // Rows: at the bound one request, one over it two, the call cut between rows.
  assert.deepEqual(requestsOf([call(3)], 3, 1e9), [[{ call: 0, start: 0, end: 3 }]]);
  assert.deepEqual(requestsOf([call(4)], 3, 1e9), [[{ call: 0, start: 0, end: 3 }], [{ call: 0, start: 3, end: 4 }]]);
  // Calls share a request up to the bound, across calls.
  assert.deepEqual(requestsOf([call(2), call(1), call(2)], 3, 1e9), [
    [{ call: 0, start: 0, end: 2 }, { call: 1, start: 0, end: 1 }],
    [{ call: 2, start: 0, end: 2 }],
  ]);
  // Bytes: each row of call(_, "ab") is `"ab"` and its comma, 5 bytes, plus none for validity maps.
  assert.deepEqual(requestsOf([call(2)], 100, 10), [[{ call: 0, start: 0, end: 2 }]]);
  assert.deepEqual(requestsOf([call(3)], 100, 10), [[{ call: 0, start: 0, end: 2 }], [{ call: 0, start: 2, end: 3 }]]);
  // A row over the byte bound still goes, alone.
  assert.deepEqual(requestsOf([call(2, "x".repeat(50))], 100, 10), [[{ call: 0, start: 0, end: 1 }], [{ call: 0, start: 1, end: 2 }]]);
  // A call over no rows goes in the current request, and no calls make one empty request (the bundle still loads).
  assert.deepEqual(requestsOf([call(0), call(1)], 1, 1e9), [[{ call: 0, start: 0, end: 0 }, { call: 1, start: 0, end: 1 }]]);
  assert.deepEqual(requestsOf([], 1, 1), [[]]);
});

test("a module's rows over many requests give the same findings as one request, at any bound, in the sandbox too, up to the sandboxes at once", async () => {
  const blue = { key: "blue", values: { code: "Blue", name: "Blue", level: 12 } };
  const bad = { "data/color.json": colors(red({ code: "Red", level: 11 }), blue) };
  const constraints = [
    { kind: "logic", name: "gone", function: "missingFunction", depends: ["code"], message: "m" },
    { kind: "logic", name: "boom", function: "boom", depends: ["code"], message: "m" },
  ];
  const variant = { constraints };
  const extra = withBundle(`${LOGIC}export function boom(batch) { if (batch.cols.code.includes("Blue")) throw new Error("no blue"); return []; }\n`);
  const whole = await findings({ change: bad, variant, extra });
  assert.deepEqual(whole, [
    "modules/shop/data/color.json red: breaks code_upper: Red is not upper case",
    "modules/shop/data/color.json blue: breaks code_upper: Blue is not upper case",
    "modules/shop/data/color.json red: breaks level_ok: level 11 is above 10",
    "modules/shop/data/color.json blue: breaks level_ok: level 12 is above 10",
    "modules/shop: missingFunction is not exported by dist/logic.js",
    "modules/shop/data/color.json: constraint boom threw (no blue)",
  ]);
  let running = 0;
  let most = 0;
  let requests = 0;
  const counting: LogicRunner = async (module, bundle, calls, params) => {
    requests += 1;
    running += 1;
    most = Math.max(most, running);
    try {
      await Promise.resolve();
      return await inProcess(module, bundle, calls, params);
    } finally {
      running -= 1;
    }
  };
  for (const bounds of [{ requestRows: 1 }, { requestRows: 2 }, { requestBytes: 1 }, { requestRows: 3, requestBytes: 12 }]) {
    requests = 0;
    most = 0;
    assert.deepEqual(await findings({ change: bad, variant, extra, runLogic: counting, bounds: { ...bounds, sandboxes: 2 } }), whole, JSON.stringify(bounds));
    assert.ok(requests > 1, `${JSON.stringify(bounds)}: ${String(requests)} requests`);
    assert.equal(most, 2, `${JSON.stringify(bounds)}: at most two at once, and two used`);
  }
  // Each row in a data sandbox of its own: the rows still count from the whole file.
  assert.deepEqual(await findings({ change: bad, variant, extra, runLogic: sandboxed, bounds: { requestRows: 1 } }), whole);
  // A bundle that does not load is named once, however many requests found it.
  const broken = withBundle(`throw new Error("boom");\n${LOGIC}`);
  assert.deepEqual(await findings({ change: bad, extra: broken, bounds: { requestRows: 1 } }), ["modules/shop/dist/logic.js: cannot be loaded (boom)"]);
});

test("a failed request stops the running ones and starts no more, and a stopped data sandbox is killed", async () => {
  const bad = { "data/color.json": colors(red({ code: "Red", level: 11 }), { key: "blue", values: { code: "Blue", name: "Blue" } }) };
  let started = 0;
  let aborted = false;
  const failing: LogicRunner = async (_module, _bundle, _calls, _params, stopped) => {
    started += 1;
    if (started === 1) {
      // Fails once the second request runs beside it.
      await Promise.resolve();
      throw new Error("first request failed");
    }
    // The second waits for its signal, as a sandbox would run until killed (a hang guard ends the wait if no
    // signal ever comes, and the assertion below fails).
    await new Promise<void>((done) => {
      const guard = setTimeout(done, 30_000);
      const end = (): void => {
        clearTimeout(guard);
        done();
      };
      if (stopped?.aborted === true) end();
      stopped?.addEventListener("abort", end, { once: true });
    });
    aborted = stopped?.aborted === true;
    return { results: [] };
  };
  await assert.rejects(() => findings({ change: bad, runLogic: failing, bounds: { requestRows: 1, sandboxes: 2 } }), /first request failed/);
  assert.equal(aborted, true, "the running request saw its signal abort");
  assert.equal(started, 2, "no request started after the failure");
  // The data sandbox honours the signal: an aborted one is stopped, never waited for.
  const stop = new AbortController();
  stop.abort();
  const call: LogicCall = { function: "spin", batch: { length: 1, cols: { code: ["A"] }, valid: {} } };
  const params = { now: 0, today: 0, tz: "UTC", user: null, company: null, companies: [], companiesCount: 0, companiesNext: null } as const;
  await assert.rejects(() => sandboxed("shop", `export function spin() { for (;;) {} }\n`, [call], params, stop.signal), /running the logic constraints of shop was stopped: it was not needed/);
});

test("a data sandbox gone before it reads its request fails as that run, never as a stray write error (#766)", async () => {
  // A request far past the pipe's buffer (1 MiB of bundle text), so most of it is still being written when the
  // child goes: killed by a 1 ms time bound before it starts reading, or killed at once by an aborted signal.
  const bundle = `export function f() { return [[]]; }\n//${"x".repeat(1024 * 1024)}\n`;
  const call: LogicCall = { function: "f", batch: { length: 1, cols: { code: ["A"] }, valid: {} } };
  const params = { now: 0, today: 0, tz: "UTC", user: null, company: null, companies: [], companiesCount: 0, companiesNext: null } as const;
  const stray: unknown[] = [];
  const keep = (error: unknown): void => {
    stray.push(error);
  };
  process.on("uncaughtException", keep);
  try {
    const hurried = logicInSandbox({ timeoutMs: 1, heapMb: 256, resultBytes: 1024 * 1024 });
    await assert.rejects(() => hurried("shop", bundle, [call], params), /running the logic constraints of shop was stopped: it ran over 0\.001 s \(ZN_BUILD_SANDBOX_MS\)/);
    const stop = new AbortController();
    stop.abort();
    await assert.rejects(() => sandboxed("shop", bundle, [call], params, stop.signal), /running the logic constraints of shop was stopped: it was not needed/);
    // A write error comes on a later turn than the child's exit: give one every chance to land before looking.
    await new Promise<void>((done) => {
      setTimeout(() => done(), 200);
    });
  } finally {
    process.removeListener("uncaughtException", keep);
  }
  assert.deepEqual(stray, [], "no error escaped the runs");
});

test("a clean check is known by the digest of its inputs: an unchanged one runs no logic, a change to any input runs it again (#779)", async () => {
  const root = mkdtempSync(join(tmpdir(), "zn-data-test-"));
  const modules = join(root, "modules");
  const shop = join(modules, "shop");
  try {
    for (const name of ["shop", "other"]) {
      mkdirSync(join(modules, name, "dist"), { recursive: true });
      writeFileSync(join(modules, name, "module.ts"), "");
    }
    const otherManifest = (label: string): string => JSON.stringify({ format: 1, module: { name: "other", version: "0.1.0", framework: "^0.1", label, summary: "o" } });
    const reset = (): void => {
      rmSync(join(shop, "data"), { recursive: true, force: true });
      rmSync(join(shop, "demo"), { recursive: true, force: true });
      writeFileSync(join(shop, "dist", "manifest.json"), JSON.stringify(manifest({})));
      writeFileSync(join(shop, "dist", "logic.js"), LOGIC);
      writeFileSync(join(modules, "other", "dist", "manifest.json"), otherManifest("o"));
      for (const [path, body] of Object.entries(GOOD)) {
        mkdirSync(join(shop, path, ".."), { recursive: true });
        writeFileSync(join(shop, path), typeof body === "string" ? body : renderDataFile(body.model, body.records));
      }
    };
    const BLUE: DataRecord = { key: "blue", values: { code: "BLUE", name: "Blue" } };
    const clean = new Set<string>();
    const cache: DataCheckCache = {
      hit: (inputs) => clean.has(inputs),
      passed: (inputs) => clean.add(inputs),
      failed: () => {
        clean.clear();
      },
    };
    let runs = 0;
    const counting: LogicRunner = async (...args) => {
      runs += 1;
      return inProcess(...args);
    };
    const all = ["shop", "other"].map((name) => join(modules, name));
    const day = 20_000 * 86_400_000;
    /** The findings, and whether any logic ran. */
    const check = async (dirs: readonly string[] = all, now = day): Promise<{ readonly found: string[]; readonly ran: boolean }> => {
      const before = runs;
      const found = await checkData(dirs, { runLogic: counting, base: root, cache, now });
      return { found, ran: runs > before };
    };
    reset();
    assert.deepEqual(await check(), { found: [], ran: true }, "the first check runs the logic");
    assert.equal(clean.size, 1, "and is recorded");
    assert.deepEqual(await check(), { found: [], ran: false }, "the same inputs run nothing again");
    assert.deepEqual(await check(all, day + 86_399_999), { found: [], ran: false }, "later the same day neither");
    // Each input changed alone, from the same start: the logic runs again, and the start is still known after.
    const changes: readonly (readonly [string, () => void])[] = [
      ["a data file's bytes", () => writeFileSync(join(shop, "data", "color.json"), renderDataFile("shop:color", [red({ level: 4 }), BLUE]))],
      ["a new data file", () => writeFileSync(join(shop, "demo", "color.json"), renderDataFile("shop:color", [{ key: "green", values: { code: "GREEN", name: "Green" } }]))],
      ["a data file gone", () => rmSync(join(shop, "demo", "shade.json"), { force: true })],
      ["the bundle, with its manifest", () => withBundle(`${LOGIC}\n`)(shop)],
      ["another module's manifest", () => writeFileSync(join(modules, "other", "dist", "manifest.json"), otherManifest("o2"))],
      ["a folder that is no module any more", () => rmSync(join(modules, "other", "module.ts"), { force: true })],
    ];
    for (const [what, change] of changes) {
      change();
      assert.deepEqual(await check(), { found: [], ran: true }, what);
      reset();
      writeFileSync(join(modules, "other", "module.ts"), "");
      assert.deepEqual(await check(), { found: [], ran: false }, `${what}, undone`);
    }
    assert.deepEqual(await check([join(modules, "shop")]), { found: [], ran: true }, "another set of folders");
    assert.deepEqual(await check(all, day + 86_400_000), { found: [], ran: true }, "the next day");
    // A check with a finding is never recorded: it runs every time.
    writeFileSync(join(shop, "data", "color.json"), renderDataFile("shop:color", [red({ level: 11 }), BLUE]));
    for (let i = 0; i < 2; i += 1) {
      const { found, ran } = await check();
      assert.equal(ran, true, `a finding is checked again (${String(i)})`);
      assert.match(found.join("\n"), /level 11 is above 10/);
    }
    // A finding before the logic (a file in the wrong layout) is never skipped either, whatever is recorded.
    reset();
    writeFileSync(join(shop, "data", "color.json"), `${renderDataFile("shop:color", [red({}), BLUE])} `);
    assert.match((await check()).found.join("\n"), /not in the canonical layout/);
    assert.equal(clean.size, 0, "a finding forgets the clean checks");
    // A --rebuild (no skip) that finds something on unchanged inputs, as a constraint on the time may: the next plain
    // build checks again and finds it too, never skipping on the clean check of the morning.
    reset();
    assert.deepEqual(await check(), { found: [], ran: true });
    const noon: LogicRunner = async (_module, _bundle, calls) => ({ results: calls.map((_, i) => (i === 0 ? [{ row: 0, field: "code", message: "too late" }] : [])) });
    const rebuild = await checkData(all, { runLogic: noon, base: root, cache: { ...cache, hit: () => false }, now: day });
    assert.match(rebuild.join("\n"), /too late/);
    const next = await checkData(all, { runLogic: noon, base: root, cache, now: day });
    assert.match(next.join("\n"), /too late/, "the next build is not skipped on the morning's clean check");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
