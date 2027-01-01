// The test module `zn test` runs in the engine (src/tests.ts): what it binds, what it refuses, and that
// the module it builds runs the tests against the bundle. Here the module is loaded in Node.js; the
// QuickJS run is covered by crates/zn-cli.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdirSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { DefinitionError } from "../src/errors.ts";
import { bundleTests, HARNESS_PATH } from "../src/tests.ts";
import { REPO, withScratch, writeModule } from "./helpers.ts";

const BUNDLE = "export function double(n) {\n  return n * 2;\n}\nexport function half(n) {\n  return n / 2;\n}\n";

function manifest(extra: Record<string, unknown> = {}): string {
  return JSON.stringify({
    format: 1,
    module: { name: "calc", ...extra },
    logic: { file: "dist/logic.js", exports: ["double", "half"], files: [{ path: "logic/calc.ts", line: 1 }] },
  });
}

const LOGIC = "export function double(n: number): number {\n  return n * 2;\n}\n";

function calc(dir: string, tests: Readonly<Record<string, string>>, extra: Record<string, unknown> = {}): string {
  return writeModule(join(dir, "calc"), {
    "dist/manifest.json": manifest(extra),
    "dist/logic.js": BUNDLE,
    "logic/calc.ts": LOGIC,
    "logic/other.ts": "export function half(n: number): number {\n  return n / 2;\n}\n",
    ...tests,
  });
}

interface Loaded {
  __znLoad(): { file: string; name: string; skip: boolean }[];
  __znCase(batch: unknown, params: { index: number }): { ok: boolean; skip: boolean; message?: string };
}

async function load(text: string): Promise<Loaded> {
  return (await import(`data:text/javascript,${encodeURIComponent(text)}`)) as Loaded;
}

const PASSING = `import assert from "node:assert/strict";
import { test, describe as group } from "node:test";
import { equal } from "node:assert/strict";
import type { Batch } from "@znova/sdk";
import { add } from "@znova/sdk/decimal";
import { double, half as halve } from "../../logic/calc.ts";

type Unused = Batch;

group("double", () => {
  test("doubles", () => {
    assert.equal(double(2), 4);
    equal(halve(4), 2);
    equal(add("1.5", "1"), "2.5");
  });
  test("is wrong on purpose", () => {
    const x: number = double(1);
    assert.equal(x, 3);
  });
});
`;

test("the test module binds the bundle, the stand-ins and libraries, and maps every line", async () => {
  await withScratch(async (dir) => {
    const module = calc(dir, { "tests/logic/calc.test.ts": PASSING });
    const built = bundleTests(module);
    assert.deepEqual(built.tests, ["tests/logic/calc.test.ts"]);
    assert.deepEqual(
      built.files.map((f) => f.path),
      ["logic/calc.ts", HARNESS_PATH, "@znova/sdk/decimal", "tests/logic/calc.test.ts"],
    );
    const lines = built.text.split("\n");
    const at = built.files.find((f) => f.path === "tests/logic/calc.test.ts")?.line ?? 0;
    // Each test line keeps its place: line 10 of the file is line `at + 9` of the module.
    assert.equal(lines[at + 9 - 1]?.trim(), 'group("double", () => {');
    assert.ok(built.text.startsWith(BUNDLE), "the bundle comes first, unchanged");

    const m = await load(built.text);
    const cases = m.__znLoad();
    assert.deepEqual(
      cases.map((c) => c.name),
      ["double > doubles", "double > is wrong on purpose"],
    );
    assert.deepEqual(m.__znCase(null, { index: 0 }), { ok: true, skip: false });
    const failed = m.__znCase(null, { index: 1 });
    assert.equal(failed.ok, false);
    assert.match(failed.message ?? "", /actual: {3}2\n {2}expected: 3/);
  });
});

test("a module without logic and without tests builds an empty test module", async () => {
  await withScratch(async (dir) => {
    const module = writeModule(join(dir, "bare"), { "dist/manifest.json": JSON.stringify({ format: 1, module: { name: "bare" } }) });
    const built = bundleTests(module);
    assert.deepEqual(built.tests, []);
    assert.deepEqual(built.files.map((f) => f.path), [HARNESS_PATH]);
    const m = await load(built.text);
    assert.deepEqual(m.__znLoad(), []);
  });
});

test("tests of a disabled logic file are left out with it", async () => {
  await withScratch(async (dir) => {
    const module = calc(
      dir,
      { "tests/logic/calc.test.ts": 'import { test } from "node:test";\ntest("a", () => {});\n', "tests/logic/other.test.ts": "throw 1;\n" },
      { disabled: ["logic/other.ts"] },
    );
    assert.deepEqual(bundleTests(module).tests, ["tests/logic/calc.test.ts"]);
  });
});

test("imports the engine cannot run are refused with a fix", async () => {
  const refused: [string, RegExp][] = [
    ['import * as t from "node:test";\n', /cannot run \(import \* or a bare import\)/],
    ['import "node:test";\n', /cannot run/],
    ['import { mock } from "node:test";\n', /imports mock from node:test/],
    ['import { rejects } from "node:assert/strict";\n', /imports rejects from node:assert\/strict/],
    ['import { f } from "@znova/sdk";\n', /imports values from @znova\/sdk/],
    ['import x from "@znova/sdk/decimal";\n', /imports a default from @znova\/sdk\/decimal/],
    ['import { nothing } from "@znova/sdk/decimal";\n', /imports nothing from @znova\/sdk\/decimal, which exports/],
    ['import { readFileSync } from "node:fs";\n', /"node:fs", which is not a models\/, lib\/ or logic\/ file of this module/],
    ['import { double } from "../../logic/missing.ts";\n', /"\.\.\/\.\.\/logic\/missing\.ts", which is not an enabled file of this module \(logic\/missing\.ts\)/],
    ['import x from "../../logic/calc.ts";\n', /"\.\.\/\.\.\/logic\/calc\.ts", which has no default export/],
    ['import { triple } from "../../logic/calc.ts";\n', /imports triple from \.\.\/\.\.\/logic\/calc\.ts, which the built bundle does not export/],
    ['import { "a-b" as c } from "../../logic/calc.ts";\n', /which is not a name/],
    ['const a = 1;\nimport { double } from "../../logic/calc.ts";\n', /imports after other statements/],
    // The old forms, from when a test sat beside its file, and a file of a folder the bundle does not hold.
    ['import { double } from "./calc.ts";\n', /"\.\/calc\.ts", which is not a models\/, lib\/ or logic\/ file/],
    ['import { double } from "../logic/calc.ts";\n', /"\.\.\/logic\/calc\.ts", which is not a models\/, lib\/ or logic\/ file/],
    ['import { x } from "../../mail/done/done.ts";\n', /done\.ts", which is not a models\/, lib\/ or logic\/ file/],
    ["export const a = 1;\n", /exports something/],
    ["const m = import.meta;\n", /import\(\) or import\.meta/],
    ["enum E { A }\n", /cannot be stripped to JavaScript/],
  ];
  await withScratch(async (dir) => {
    for (const [source, message] of refused) {
      const module = calc(dir, { "tests/logic/calc.test.ts": source });
      assert.throws(() => bundleTests(module), (e: unknown) => e instanceof DefinitionError && message.test(e.message), source);
    }
    assert.throws(() => bundleTests(join(dir, "nowhere")), (e: unknown) => e instanceof DefinitionError && /manifest\.json is missing/.test(e.message));
  });
});

/** Runs `zn-test` with `args`; resolves to its status, stdout and stderr. */
function znTest(args: readonly string[]): Promise<{ status: number | null; stdout: string; stderr: string }> {
  const script = join(REPO, "packages/sdk/src/cli/zn-test.ts");
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [script, ...args], { env: {}, stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.stdin.end("");
    child.on("error", reject);
    child.on("close", (status) => resolve({ status, stdout, stderr }));
  });
}

test("zn-test prints the test module as JSON and reports failures on stderr", async () => {
  await withScratch(async (dir) => {
    const module = calc(dir, { "tests/logic/calc.test.ts": 'import { test } from "node:test";\ntest("a", () => {});\n' });
    const ok = await znTest([module]);
    assert.equal(ok.status, 0, ok.stderr);
    const printed = JSON.parse(ok.stdout) as { text: string; tests: string[] };
    assert.deepEqual(printed.tests, ["tests/logic/calc.test.ts"]);

    const broken = await znTest([join(dir, "nowhere")]);
    assert.equal(broken.status, 1);
    assert.match(broken.stderr, /manifest\.json is missing/);

    const usage = await znTest([]);
    assert.equal(usage.status, 2);
    assert.match(usage.stderr, /usage: zn-test/);
  });
});

// ── The tests/ folder (#1033) ──

/** A test file importing `what` from `from`, with one test. */
const IMPORTING = (what: string, from: string): string => `import { test } from "node:test";\nimport { ${what} } from "${from}";\ntest("${what}", () => void ${what});\n`;

test("tests/lib, tests/models and tests/logic run in that order, each importing any of the three folders", async () => {
  await withScratch(async (dir) => {
    const module = writeModule(join(dir, "crm"), {
      "dist/manifest.json": JSON.stringify({
        format: 1,
        module: { name: "crm" },
        logic: { file: "dist/logic.js", exports: ["double"], files: [{ path: "lib/tax.server.ts", line: 1 }, { path: "models/item.ts", line: 2 }, { path: "logic/calc.ts", line: 3 }] },
      }),
      "dist/logic.js": "function tax() {}\nconst Item = {};\nexport function double() {}\n",
      "lib/tax.server.ts": "export function tax() {}\n",
      "models/item.ts": "export const Item = {};\n",
      "logic/calc.ts": "export function double() {}\n",
      "mail/done/done.ts": "",
      "web/fields/range.vue": "",
      "tests/logic/calc.test.ts": IMPORTING("Item", "../../models/item.ts"),
      "tests/models/item.test.ts": IMPORTING("double", "../../logic/calc.ts"),
      "tests/lib/tax.server.test.ts": IMPORTING("Item", "../../models/item.ts"),
      "tests/mail/done/done.test.ts": "this is not even code",
      "tests/web/fields/range.test.ts": "",
      "tests/module.test.ts": "",
    });
    const built = bundleTests(module);
    assert.deepEqual(built.tests, ["tests/lib/tax.server.test.ts", "tests/models/item.test.ts", "tests/logic/calc.test.ts"]);
    // The rest is named, so no test is passed over without a word.
    assert.deepEqual(built.node, ["tests/mail/done/done.test.ts", "tests/module.test.ts", "tests/web/fields/range.test.ts"]);
    assert.deepEqual((await load(built.text)).__znLoad().map((c) => c.file), built.tests);
  });
});

test("zn test refuses what no runner would read, in tests/ and outside it", async () => {
  const one = 'import { test } from "node:test";\ntest("a", () => {});\n';
  const refused: [Record<string, string>, RegExp][] = [
    // A built module is not copied again, so the build's ZN-M038 does not protect this run.
    [{ "logic/calc.test.ts": one }, /^ZN-M038: logic\/calc\.test\.ts is a test outside tests\/[^]*move it to tests\/logic\/calc\.test\.ts/],
    [{ "models/item.test.ts": one }, /^ZN-M038: models\/item\.test\.ts is a test outside tests\//],
    [{ "lib/tax.server.test.ts": one }, /^ZN-M038: lib\/tax\.server\.test\.ts is a test outside tests\//],
    // In any folder, or `zn test` would pass with nothing run: a mistyped top folder, and a folder Node's tests are for.
    [{ "test/models/item.test.ts": one }, /^ZN-M038: test\/models\/item\.test\.ts is a test outside tests\//],
    [{ "mail/done/done.ts": "", "mail/done/done.test.ts": one }, /^ZN-M038: mail\/done\/done\.test\.ts is a test outside tests\//],
    [{ "tests/model/item.test.ts": one }, /tests\/model mirrors no folder of this module: there is no model\//],
    [{ "mail/done/done.ts": "", "tests/mail/dome/done.test.ts": one }, /tests\/mail\/dome mirrors no folder of this module/],
    [{ "logic/deep/a.ts": "", "tests/logic/deep/a.test.ts": one }, /tests\/logic\/deep is a folder/],
    [{ "tests/logic/Calc.test.ts": one }, /tests\/logic\/Calc\.test\.ts is not a snake_case \.test\.ts file/],
    [{ "tests/logic/helper.ts": one }, /tests\/logic\/helper\.ts is not a snake_case \.test\.ts file/],
    [{ "mail/done/done.ts": "", "tests/mail/done/done.tests.ts": one }, /tests\/mail\/done\/done\.tests\.ts is not a \.test\.ts file/],
    [{ "tests/helper.ts": one }, /tests\/helper\.ts is not a \.test\.ts file/],
    [{ tests: "" }, /tests is not a folder/],
  ];
  for (const [files, message] of refused) {
    await withScratch(async (dir) => {
      const module = calc(dir, files);
      assert.throws(() => bundleTests(module), (e: unknown) => e instanceof DefinitionError && message.test(e.message), JSON.stringify(files));
    });
  }
  await withScratch(async (dir) => {
    const module = calc(dir, { "tests/logic/calc.test.ts": one });
    symlinkSync("calc.test.ts", join(module, "tests/logic/other.test.ts"));
    assert.throws(() => bundleTests(module), /tests\/logic\/other\.test\.ts is not a regular file/);
    rmSync(join(module, "tests/logic/other.test.ts"), { force: true });
    mkdirSync(join(module, "tests/mail"));
    assert.throws(() => bundleTests(module), /tests\/mail mirrors no folder of this module/);
    rmSync(join(module, "tests/mail"), { recursive: true, force: true });
    assert.deepEqual(bundleTests(module).tests, ["tests/logic/calc.test.ts"]);
  });
});
