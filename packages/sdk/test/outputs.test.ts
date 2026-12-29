// zn-build's outputs (`outputs.ts`): written only into a real module folder and `dist/`, only over regular files,
// each whole (a temporary file renamed into place), the manifest last; anything else is ZN-E525 before a write.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, linkSync, mkdirSync, readdirSync, readFileSync, renameSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { CODES, DefinitionError } from "../src/errors.ts";
import { type ManifestJson } from "../src/manifest.ts";
import { LEFTOVER_MS, writeOutputs } from "../src/outputs.ts";
import { writeRegistry } from "../src/registry.ts";
import { treeHash } from "../src/stamp.ts";
import { build, buildMany, copyExample, EXAMPLES, MODEL_TS, MODULE_TS, SPEC, withScratch, writeModule } from "./helpers.ts";

const refused = (message: RegExp) => (error: unknown) => error instanceof DefinitionError && error.code === CODES.outputUnsafe && message.test(error.message);

/** A small module `crm` without logic in `dir/m`. */
function crm(dir: string): string {
  return writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name"]) });
}

test("a dist that links to another folder is refused and nothing is written there or beside it", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    const outside = join(dir, "outside");
    mkdirSync(outside);
    symlinkSync(outside, join(root, "dist"));
    await assert.rejects(() => build({ dir: root }), refused(/dist\/ of .* is a symbolic link/));
    assert.deepEqual(readdirSync(outside), []);
    assert.equal(existsSync(join(root, "schema.lock.json")), false, "the check runs before the first write");
  });
});

test("a dist linked away after a cached build is refused, not reused from the cache", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    const cache = join(dir, "cache");
    // The first build writes the lockfile, one of the inputs: the second is the one a third reuses.
    for (let i = 0; i < 2; i += 1) await build({ dir: root, cache });
    assert.equal((await build({ dir: root, cache })).reused, true);
    const outside = join(dir, "outside");
    renameSync(join(root, "dist"), outside);
    symlinkSync(outside, join(root, "dist"));
    const before = readFileSync(join(outside, "manifest.json"));
    await assert.rejects(() => build({ dir: root, cache }), refused(/dist\/ of .* is a symbolic link/));
    assert.deepEqual(readFileSync(join(outside, "manifest.json")), before);
  });
});

test("an output that is a link, a folder or a special kind of file is refused and its target is unchanged", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    const target = join(dir, "target.txt");
    writeFileSync(target, "kept\n");
    mkdirSync(join(root, "dist"));
    for (const path of ["dist/manifest.json", "dist/logic.js", "dist/generators.json", "schema.lock.json"]) {
      symlinkSync(target, join(root, path));
      await assert.rejects(() => build({ dir: root }), refused(new RegExp(`${path.replaceAll(".", "\\.")} of .* is a symbolic link`)), path);
      assert.equal(readFileSync(target, "utf8"), "kept\n", path);
      if (path !== "dist/manifest.json") assert.equal(existsSync(join(root, "dist", "manifest.json")), false, `${path}: nothing written`);
      renameSync(join(root, path), join(dir, "moved"));
    }
    mkdirSync(join(root, "dist", "logic.js"));
    await assert.rejects(() => build({ dir: root }), refused(/dist\/logic\.js of .* is a folder/));
    assert.equal(existsSync(join(root, "dist", "logic.js")), true, "a folder in the way is not removed");
  });
});

test("a dist that is a file, not a folder, is refused", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    writeFileSync(join(root, "dist"), "not a folder\n");
    await assert.rejects(() => build({ dir: root }), refused(/dist\/ of .* is not a folder/));
    assert.equal(readFileSync(join(root, "dist"), "utf8"), "not a folder\n");
  });
});

test("temporary files a stopped build left do not break the next build; old ones are removed", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    mkdirSync(join(root, "dist"));
    const old = join(root, "dist", ".manifest.json.1.deadbeef.tmp");
    const young = join(root, "dist", ".logic.js.2.cafebabe.tmp");
    const lock = join(root, ".schema.lock.json.3.0badf00d.tmp");
    for (const path of [old, young, lock]) writeFileSync(path, "{ half");
    const past = (Date.now() - LEFTOVER_MS - 60_000) / 1000;
    utimesSync(old, past, past);
    utimesSync(lock, past, past);
    const result = await build({ dir: root });
    assert.equal(existsSync(old), false);
    assert.equal(existsSync(lock), false);
    assert.equal(existsSync(young), true, "a temporary file of a build that may still run is kept");
    assert.deepEqual(JSON.parse(readFileSync(join(root, "dist", "manifest.json"), "utf8")), result.manifest);
    assert.deepEqual(readdirSync(join(root, "dist")).sort(), [".logic.js.2.cafebabe.tmp", "manifest.json", "sources.json"]);
  });
});

test("outputs land whole and match: the spec examples rebuild --frozen to their committed files, no temporary file left", async () => {
  await withScratch(async (dir) => {
    const roots = EXAMPLES.map((name) => copyExample(name, dir));
    await buildMany({ dirs: roots, frozen: true });
    for (const [i, name] of EXAMPLES.entries()) {
      const root = roots[i] ?? "";
      const files = readdirSync(join(root, "dist")).sort();
      assert.deepEqual(files, readdirSync(join(SPEC, "examples", name, "dist")).sort(), name);
      for (const file of files) assert.deepEqual(readFileSync(join(root, "dist", file)), readFileSync(join(SPEC, "examples", name, "dist", file)), `${name}/dist/${file}`);
      const manifest = JSON.parse(readFileSync(join(root, "dist", "manifest.json"), "utf8")) as ManifestJson;
      if (manifest.logic !== undefined) {
        assert.equal(manifest.logic.sha256, createHash("sha256").update(readFileSync(join(root, "dist", "logic.js"))).digest("hex"), name);
      }
    }
  });
});

test("writeOutputs checks every output before the first write, then writes, keeps and removes", async () => {
  await withScratch(async (dir) => {
    const root = join(dir, "m");
    mkdirSync(root);
    const target = join(dir, "target.txt");
    writeFileSync(target, "kept\n");
    mkdirSync(join(root, "dist"));
    symlinkSync(target, join(root, "dist", "manifest.json"));
    const outputs = [
      { path: "schema.lock.json", kind: "write", text: "lock\n" },
      { path: "dist/logic.js", kind: "write", text: "logic\n" },
      { path: "dist/manifest.json", kind: "write", text: "manifest\n" },
    ] as const;
    assert.throws(() => writeOutputs(root, outputs), refused(/dist\/manifest\.json of .* is a symbolic link/));
    assert.deepEqual(readdirSync(root), ["dist"]);
    assert.equal(readFileSync(target, "utf8"), "kept\n");
    renameSync(join(root, "dist", "manifest.json"), join(dir, "moved"));
    writeOutputs(root, outputs);
    assert.equal(readFileSync(join(root, "dist", "manifest.json"), "utf8"), "manifest\n");
    writeOutputs(root, [{ path: "dist/logic.js", kind: "remove" }, { path: "schema.lock.json", kind: "keep" }]);
    assert.deepEqual(readdirSync(join(root, "dist")), ["manifest.json"]);
    assert.equal(readFileSync(join(root, "schema.lock.json"), "utf8"), "lock\n");
    assert.throws(() => writeOutputs(join(dir, "missing"), outputs), refused(/the folder .* does not exist/));
  });
});

/** Whether this process can be refused a write by a folder's mode (not as root). */
const modesBind = process.getuid?.() !== 0;

/** Runs `fn` with `folder` read-only, its mode put back afterwards whatever happens. */
async function readOnly<T>(folder: string, fn: () => Promise<T> | T): Promise<T> {
  chmodSync(folder, 0o555);
  try {
    return await fn();
  } finally {
    chmodSync(folder, 0o755);
  }
}

test("writeOutputs writes in the order given: a write that fails leaves the outputs after it as they were", { skip: !modesBind }, async () => {
  await withScratch(async (dir) => {
    const root = join(dir, "m");
    mkdirSync(join(root, "dist"), { recursive: true });
    writeFileSync(join(root, "dist", "manifest.json"), "old manifest\n");
    const outputs = [
      { path: "dist/logic.js", kind: "write", text: "logic\n" },
      { path: "schema.lock.json", kind: "write", text: "lock\n" },
      { path: "dist/manifest.json", kind: "write", text: "manifest\n" },
    ] as const;
    await readOnly(root, () => assert.throws(() => writeOutputs(root, outputs), /EACCES/));
    assert.equal(readFileSync(join(root, "dist", "logic.js"), "utf8"), "logic\n", "the write before it landed");
    assert.equal(readFileSync(join(root, "dist", "manifest.json"), "utf8"), "old manifest\n", "the manifest after it is untouched");
    assert.deepEqual(readdirSync(root).sort(), ["dist"]);
  });
});

test("a build whose lockfile cannot be written leaves the old manifest untouched", { skip: !modesBind }, async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    await build({ dir: root });
    const before = readFileSync(join(root, "dist", "manifest.json"));
    writeFileSync(join(root, "models", "lead.ts"), MODEL_TS("crm:lead", ["name", "email"]));
    await readOnly(root, () => assert.rejects(() => build({ dir: root }), /EACCES/));
    assert.deepEqual(readFileSync(join(root, "dist", "manifest.json")), before);
    const after = await build({ dir: root });
    assert.equal(after.lockChanged, true);
    assert.deepEqual(JSON.parse(readFileSync(join(root, "dist", "manifest.json"), "utf8")), after.manifest);
  });
});

test("an output hard-linked from another folder is replaced, and the file it shares content with is unchanged", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    const outside = join(dir, "outside.json");
    writeFileSync(outside, "kept\n");
    mkdirSync(join(root, "dist"));
    linkSync(outside, join(root, "dist", "manifest.json"));
    const result = await build({ dir: root });
    assert.equal(readFileSync(outside, "utf8"), "kept\n");
    assert.deepEqual(JSON.parse(readFileSync(join(root, "dist", "manifest.json"), "utf8")), result.manifest);
  });
});

test("a temporary lockfile a stopped build left at the top of the module folder is neither hashed nor copied", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir);
    const cache = join(dir, "cache");
    for (let i = 0; i < 2; i += 1) await build({ dir: root, cache });
    const hash = treeHash(root);
    const leftover = join(root, ".schema.lock.json.7.0badf00d.tmp");
    writeFileSync(leftover, "{ half");
    assert.equal(treeHash(root), hash);
    assert.equal((await build({ dir: root, cache })).reused, true);
    assert.equal(existsSync(leftover), true, "young: kept for a build that may still run");
    // Any other file at the top still counts.
    writeFileSync(join(root, ".notes.tmp"), "x");
    assert.notEqual(treeHash(root), hash);
  });
});

test("zn-types writes the registry whole into a real .gen/ only", async () => {
  await withScratch(async (dir) => {
    const folder = join(dir, "modules");
    mkdirSync(folder);
    const outside = join(dir, "outside");
    mkdirSync(outside);
    symlinkSync(outside, join(folder, ".gen"));
    assert.throws(() => writeRegistry(folder), refused(/\.gen\/ of .* is a symbolic link/));
    assert.deepEqual(readdirSync(outside), []);
    renameSync(join(folder, ".gen"), join(dir, "moved-link"));
    const target = join(dir, "target.txt");
    writeFileSync(target, "kept\n");
    mkdirSync(join(folder, ".gen"));
    symlinkSync(target, join(folder, ".gen", "models.d.ts"));
    assert.throws(() => writeRegistry(folder), refused(/\.gen\/models\.d\.ts of .* is a symbolic link/));
    assert.equal(readFileSync(target, "utf8"), "kept\n");
    renameSync(join(folder, ".gen", "models.d.ts"), join(dir, "moved-file"));
    const out = writeRegistry(folder);
    assert.match(readFileSync(out, "utf8"), /^\/\/ Generated by zn-types/);
    assert.deepEqual(readdirSync(join(folder, ".gen")), ["models.d.ts"]);
  });
});
