// The module copy (`copy.ts`): shipped records stay out of it and out of its limit (rule 18, data is never
// capped), the rest of the folder is held to ZN_BUILD_COPY_BYTES, and the sandbox's own time, heap and
// result limits are settings (ZN-M122 out of range).

import assert from "node:assert/strict";
import { existsSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { copyDefinitions, removeCopy } from "../src/copy.ts";
import { addressSpace, ADDRESS_SPACE_BYTES, sandboxFlags } from "../src/sandbox.ts";
import { COPY_BYTES, RESULT_BYTES, SANDBOX_HEAP_MB, SANDBOX_MS, type WholeSetting, wholeSetting } from "../src/settings.ts";
import { treeHash } from "../src/stamp.ts";
import { build, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const lead = MODEL_TS("crm:lead", ["name"]);
const MB = 1024 * 1024;

function big(path: string, bytes: number): void {
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, new Uint8Array(bytes).fill(0x20));
}

test("data/ and demo/ at the top of a module folder are not copied, hashed or counted; nested ones are", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    big(join(root, "data", "leads.json"), 3 * MB);
    big(join(root, "demo", "leads.json"), 3 * MB);
    const limit = 1 * MB;
    const copy = copyDefinitions(root, limit);
    try {
      assert.equal(existsSync(join(copy, "models", "lead.ts")), true);
      assert.equal(existsSync(join(copy, "data")), false);
      assert.equal(existsSync(join(copy, "demo")), false);
      assert.equal(treeHash(copy, limit), treeHash(root, limit), "a copy and its folder hash the same");
      assert.notEqual(treeHash(root, limit), undefined);
    } finally {
      removeCopy(copy);
    }
    // Below the top level they are ordinary folders, counted.
    big(join(root, "models", "data", "x.json"), 2 * MB);
    assert.throws(() => copyDefinitions(root, limit), /ZN-M037: models\/data\/x\.json takes the module folder over 1048576 bytes \(raise ZN_BUILD_COPY_BYTES\)/);
    assert.equal(treeHash(root, limit), undefined);
  });
});

test("the copy limit: exactly the limit is copied, one byte more is ZN-M037", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "a.txt": "12345" });
    removeCopy(copyDefinitions(root, 5));
    assert.throws(() => copyDefinitions(root, 4), /ZN-M037: a\.txt takes the module folder over 4 bytes/);
    assert.equal(treeHash(root, 5) === undefined, false);
    assert.equal(treeHash(root, 4), undefined);
  });
});

test("a module whose data/ is larger than the old 32 MB copy limit builds", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    big(join(root, "data", "leads.json"), 33 * MB);
    big(join(root, "demo", "more.json"), 33 * MB);
    const built = await build({ dir: root });
    assert.equal(existsSync(built.manifestPath), true);
    const small = writeModule(join(dir, "s"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    big(join(small, "filler.txt"), 2 * MB);
    await assert.rejects(() => build({ dir: small, copyBytes: 1 * MB }), /ZN-M037: filler\.txt takes the module folder over 1048576 bytes/);
    assert.equal(existsSync((await build({ dir: small, copyBytes: 4 * MB })).manifestPath), true);
  });
});

test("the sandbox limits are settings: bounds accepted, one past refused with ZN-M122", () => {
  assert.deepEqual([COPY_BYTES.fallback, SANDBOX_MS.fallback, SANDBOX_HEAP_MB.fallback, RESULT_BYTES.fallback], [32 * MB, 60_000, 256, 16 * MB]);
  const bounds: readonly [WholeSetting, number, number][] = [
    [COPY_BYTES, 1, 1024 * MB],
    [SANDBOX_MS, 1000, 3_600_000],
    [SANDBOX_HEAP_MB, 64, 4096],
    [RESULT_BYTES, MB, 256 * MB],
  ];
  for (const [setting, min, max] of bounds) {
    assert.equal(wholeSetting(setting, undefined, {}), setting.fallback, setting.name);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: String(min) }), min, `${setting.name} min`);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: String(max) }), max, `${setting.name} max`);
    for (const bad of [String(min - 1), String(max + 1)]) {
      assert.throws(() => wholeSetting(setting, undefined, { [setting.name]: bad }), new RegExp(`ZN-M122: ${setting.name} is "${bad}"`), `${setting.name}=${bad}`);
    }
  }
  assert.deepEqual([COPY_BYTES.max, SANDBOX_MS.max, SANDBOX_HEAP_MB.max, RESULT_BYTES.max], [1024 * MB, 3_600_000, 4096, 256 * MB]);
});

test("a bad sandbox setting is refused by a build before anything is copied", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    for (const [name, option] of [["ZN_BUILD_COPY_BYTES", { copyBytes: 0 }], ["ZN_BUILD_SANDBOX_MS", { sandboxMs: 999 }], ["ZN_BUILD_SANDBOX_HEAP_MB", { sandboxHeapMb: 63 }], ["ZN_BUILD_RESULT_BYTES", { resultBytes: MB - 1 }]] as const) {
      await assert.rejects(() => build({ dir: root, ...option }), new RegExp(`ZN-M122: ${name} is`), name);
    }
  });
});

test("the heap setting reaches the sandbox flags and grows its address space", () => {
  assert.ok(sandboxFlags("/x").includes("--max-old-space-size=256"));
  assert.ok(sandboxFlags("/x", 1024).includes("--max-old-space-size=1024"));
  assert.equal(addressSpace(), ADDRESS_SPACE_BYTES);
  assert.equal(addressSpace(64), ADDRESS_SPACE_BYTES);
  assert.equal(addressSpace(1280), ADDRESS_SPACE_BYTES + 1024 * MB);
});

test("a sandbox over ZN_BUILD_SANDBOX_MS is stopped (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": `${lead}\nwhile (true) {}\n` });
    await assert.rejects(() => build({ dir: root, sandboxMs: 1000 }), /ZN-M036: .*was stopped: it ran over 1 s \(ZN_BUILD_SANDBOX_MS\)/);
  });
});

test("a result over ZN_BUILD_RESULT_BYTES is stopped (ZN-M036); a larger setting lets it through", async () => {
  await withScratch(async (dir) => {
    const module = MODULE_TS("crm").replace('"crm test module"', JSON.stringify("x".repeat(2 * MB)));
    const root = writeModule(join(dir, "m"), { "module.ts": module, "models/lead.ts": lead });
    await assert.rejects(() => build({ dir: root, resultBytes: MB }), /ZN-M036: .*printed more than 1 MB on its result channel/);
    assert.equal(existsSync((await build({ dir: root, resultBytes: 8 * MB })).manifestPath), true);
  });
});

test("a sandbox out of memory at the configured heap names ZN_BUILD_SANDBOX_HEAP_MB (ZN-M036)", async () => {
  await withScratch(async (dir) => {
    const grow = `${lead}\nconst kept: string[][] = [];\nfor (;;) kept.push(new Array<string>(1_000_000).fill("x"));\n`;
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": grow });
    await assert.rejects(() => build({ dir: root, sandboxHeapMb: 64 }), /ZN-M036: .*out of memory at ZN_BUILD_SANDBOX_HEAP_MB=64 MiB/);
  });
});

// ── tests/ (#1033) ──

test("tests/ at the top of a module folder is not copied, hashed or counted, and a link in it stops no build", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    const before = treeHash(root, MB);
    assert.notEqual(before, undefined);
    writeModule(root, { "tests/models/lead.test.ts": "this is not even code" });
    big(join(root, "tests/lib/wide.test.ts"), 2 * MB);
    symlinkSync("gone", join(root, "tests/models/link.test.ts"));
    assert.equal(treeHash(root, MB), before, "a changed test rebuilds nothing");
    const copy = copyDefinitions(root, MB);
    try {
      assert.equal(existsSync(join(copy, "models/lead.ts")), true);
      assert.equal(existsSync(join(copy, "tests")), false);
    } finally {
      removeCopy(copy);
    }
    assert.equal(existsSync((await build({ dir: root })).manifestPath), true);
  });
});

test("a test file anywhere else is ZN-M038, naming its place in tests/", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": lead });
    const clean = treeHash(root);
    // `web/tests/` is a folder like any other: only the top `tests/` holds tests.
    for (const path of ["module.test.ts", "models/lead.test.ts", "lib/tax.server.test.ts", "logic/calc.test.ts", "mail/done/done.test.ts", "web/fields/range.test.ts", "web/tests/range.test.ts"]) {
      writeModule(root, { [path]: "" });
      const at = path.replaceAll(".", "\\.").replaceAll("/", "\\/");
      const refusal = new RegExp(`ZN-M038: ${at} is a test outside tests\\/[^]*move it to tests\\/${at}`);
      assert.throws(() => copyDefinitions(root), refusal, path);
      assert.notEqual(treeHash(root), clean, `${path} is hashed, so no stamp reuses the folder`);
      await assert.rejects(() => build({ dir: root }), refusal, path);
      rmSync(join(root, path), { force: true });
    }
  });
});
