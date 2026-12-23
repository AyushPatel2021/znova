// LOGIC_FILE, the one path a manifest's `logic.file` takes (`manifest.ts`): the SDK's public entry, the manifest
// schema, zn-engine's own constant and every committed build agree on it, and the build writes the bundle there.

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import * as sdk from "../src/index.ts";
import { LOGIC_FILE } from "../src/manifest.ts";
import { build, copyExample, EXAMPLES, MODEL_TS, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

test("LOGIC_FILE is the bundle's path in dist/, and the public entry exports the same value", () => {
  assert.equal(LOGIC_FILE, "dist/logic.js");
  assert.equal(sdk.LOGIC_FILE, LOGIC_FILE);
});

test("the manifest schema and zn-engine take exactly LOGIC_FILE as logic.file", () => {
  const schema = readJson(join(SPEC, "manifest.schema.json")) as { $defs: { logic: { properties: { file: { const?: unknown } } } } };
  assert.equal(schema.$defs.logic.properties.file.const, LOGIC_FILE, "spec/manifest.schema.json $defs.logic.file");
  const rust = readFileSync(join(REPO, "crates/zn-engine/src/manifest/logic.rs"), "utf8");
  const found = [...rust.matchAll(/^pub const LOGIC_FILE: &str = "([^"]*)";$/gm)].map((m) => m[1]);
  assert.deepEqual(found, [LOGIC_FILE], "zn-engine's manifest::logic::LOGIC_FILE");
});

test("every committed build with logic names LOGIC_FILE and has its bundle there", () => {
  const modules = readdirSync(join(REPO, "modules")).map((name) => join(REPO, "modules", name));
  const folders = [...EXAMPLES.map((name) => join(SPEC, "examples", name)), ...modules.filter((folder) => existsSync(join(folder, "dist/manifest.json")))];
  assert.ok(folders.length > EXAMPLES.length, "modules/ has built modules");
  let withLogic = 0;
  for (const folder of folders) {
    const manifest = readJson(join(folder, "dist/manifest.json")) as { logic?: { file: string } };
    if (manifest.logic === undefined) continue;
    withLogic += 1;
    assert.equal(manifest.logic.file, LOGIC_FILE, folder);
    assert.ok(existsSync(join(folder, LOGIC_FILE)), `${folder}: no bundle at ${LOGIC_FILE}`);
  }
  assert.ok(withLogic > 1, "some committed builds have logic");
});

test("a build writes the bundle at LOGIC_FILE and names it so in the manifest", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"]) copyExample(name, dir);
    const sales = copyExample("sales", dir);
    const built = await build({ dir: sales });
    assert.equal(built.logicPath, join(sales, LOGIC_FILE));
    assert.equal(built.manifest.logic?.file, LOGIC_FILE);
    // A module without logic writes no bundle and names none.
    const plain = writeModule(join(dir, "plain"), { "module.ts": MODULE_TS("plain"), "models/item.ts": MODEL_TS("plain:item", ["name"]) });
    const none = await build({ dir: plain });
    assert.equal(none.logicPath, undefined);
    assert.equal(none.manifest.logic, undefined);
    assert.equal(existsSync(join(plain, LOGIC_FILE)), false);
  });
});
