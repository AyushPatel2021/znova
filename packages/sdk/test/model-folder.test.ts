// `models/` holds only `snake_case.ts` files (#647; tests are in `tests/`, #1033): anything else is ZN-M038, on the
// parent's real folder and in the sandbox, so a model never drops out of a build quietly.

import assert from "node:assert/strict";
import { mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { requireModelFiles } from "../src/load.ts";
import { build, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

const TEMPLATE = { name: "crm", models: [{ id: "crm:lead" }], extensions: [], disabled: [] };
const LEAD = MODEL_TS("crm:lead", ["title"]);

/** A module whose `models/` holds `lead.ts` and `extra`. */
function moduleWith(dir: string, extra: Readonly<Record<string, string>> = {}): string {
  return writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": LEAD, ...extra });
}

test("the parent refuses everything in models/ but definition files", async () => {
  await withScratch(async (dir) => {
    const root = moduleWith(dir, { "tests/models/lead.test.ts": "", "tests/models/order_line2.test.ts": "" });
    requireModelFiles(root, TEMPLATE);
    const strays: readonly (readonly [string, RegExp])[] = [
      ["sub/note.ts", /ZN-M038: models\/sub is a folder/],
      // Left out of the sandbox's copy, so only the real folder shows them.
      ["node_modules/note.ts", /ZN-M038: models\/node_modules is a folder/],
      ["dist/note.ts", /ZN-M038: models\/dist is a folder/],
      ["README.md", /ZN-M038: models\/README\.md is not a snake_case \.ts file/],
      ["note.js", /ZN-M038: models\/note\.js is not a snake_case \.ts file/],
      ["Note.ts", /ZN-M038: models\/Note\.ts is not a snake_case \.ts file/],
      ["note.test.ts", /ZN-M038: models\/note\.test\.ts is not a snake_case \.ts file/],
      ["note.d.ts", /ZN-M038: models\/note\.d\.ts is not a snake_case \.ts file/],
      [".note.ts", /ZN-M038: models\/\.note\.ts is not a snake_case \.ts file/],
    ];
    for (const [file, refusal] of strays) {
      writeModule(root, { [`models/${file}`]: "" });
      assert.throws(() => requireModelFiles(root, TEMPLATE), refusal, file);
      rmSync(join(root, "models", file.split("/")[0] ?? file), { recursive: true, force: true });
    }
    for (const target of ["lead.ts", "missing.ts"]) {
      symlinkSync(target, join(root, "models/note.ts"));
      assert.throws(() => requireModelFiles(root, TEMPLATE), /ZN-M038: models\/note\.ts is not a regular file/, target);
      rmSync(join(root, "models/note.ts"), { force: true });
    }
    requireModelFiles(root, TEMPLATE);
  });
});

test("models itself must be a folder", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm") });
    const none = { ...TEMPLATE, models: [] };
    requireModelFiles(root, none);
    writeFileSync(join(root, "models"), LEAD);
    assert.throws(() => requireModelFiles(root, none), /ZN-M038: models is not a folder/);
    await assert.rejects(() => build({ dir: root }), /ZN-M038: models is not a folder/);
    rmSync(join(root, "models"), { force: true });
    symlinkSync("gone", join(root, "models"));
    assert.throws(() => requireModelFiles(root, none), /ZN-M038: models is not a folder/);
  });
});

test("a build refuses a nested model file instead of retiring its lockfile entry", async () => {
  await withScratch(async (dir) => {
    const root = moduleWith(dir, { "models/note.ts": MODEL_TS("crm:note", ["body"]), "tests/models/lead.test.ts": "" });
    const first = await build({ dir: root });
    const lock = readFileSync(first.lockPath, "utf8");
    rmSync(join(root, "models/note.ts"), { force: true });
    mkdirSync(join(root, "models/sales"), { recursive: true });
    writeFileSync(join(root, "models/sales/note.ts"), MODEL_TS("crm:note", ["body"]));
    await assert.rejects(() => build({ dir: root }), /ZN-M038: models\/sales is a folder/);
    assert.equal(readFileSync(first.lockPath, "utf8"), lock);
  });
});

test("a build's parent check refuses what the sandbox's copy leaves out", async () => {
  await withScratch(async (dir) => {
    // models/dist is not copied, so the sandbox evaluates the module and only the real folder shows it.
    const root = moduleWith(dir, { "models/dist/note.ts": MODEL_TS("crm:note", ["body"]) });
    await assert.rejects(() => build({ dir: root }), /ZN-M038: models\/dist is a folder/);
  });
});
