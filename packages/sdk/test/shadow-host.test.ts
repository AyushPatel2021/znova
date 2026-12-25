// The ZN-M092 parser's compiler reads module sources and nothing else (`shadow-host.ts`): a module file that imports
// or references a file that really is on the disk finds it missing, as it finds a name that does not exist. Each
// of the two lines is tested alone, and a control proves the test sees a file read from the disk when a line is
// open, so a pass is never a test that could not see a leak.

import assert from "node:assert/strict";
import { readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { API } from "typescript/async";
import { type FileSystemCallbacks, serverFS } from "typescript/fs";

import { readSources } from "../src/shadow.ts";
import { sourcesOnly } from "../src/shadow-host.ts";
import { REPO, withScratch } from "./helpers.ts";

const ROOT = "/zn-shadow";
const SOURCE = `${ROOT}/g0f0.mjs`;

/** The sources of the probe: one module file that imports and references `real` (on the disk) and `missing` (nowhere). */
function probe(real: string, missing: string): Map<string, string> {
  const text = [`/// <reference path="${real}" />`, `import { leaked } from "${real}";`, `import "${missing}";`, `import "${join(REPO, "package.json")}";`, "export const seen = leaked;", ""].join("\n");
  return new Map([
    [SOURCE, text],
    [`${ROOT}/g0f1.mjs`, "export const other = 1;\n"],
  ]);
}

/**
 * Whether the compiler, started with `host` and given `request` for the snapshot, read the module source, the file
 * on the disk, the missing name and the repository's package.json.
 */
async function reads(host: FileSystemCallbacks | undefined, request: ReturnType<typeof sourcesOnly>["request"], real: string, missing: string): Promise<{ source: boolean; real: boolean; missing: boolean; repo: boolean }> {
  const api = new API({ cwd: ROOT, ...(host === undefined ? {} : { fs: host }) });
  try {
    const snapshot = await api.createSnapshot({ openFiles: [SOURCE], fileSystem: request });
    const program = (await snapshot.getDefaultProjectForFile(SOURCE))?.program;
    assert.ok(program !== undefined, "the compiler has a project for the module source");
    const has = async (path: string): Promise<boolean> => (await program.getSourceFile(path)) !== undefined;
    return { source: await has(SOURCE), real: await has(real), missing: await has(missing), repo: await has(join(REPO, "package.json")) };
  } finally {
    await api.close();
  }
}

/** A real module file in `dir` and a name beside it that does not exist. */
function onDisk(dir: string): { real: string; missing: string } {
  const real = join(realpathSync(dir), "real.mjs");
  writeFileSync(real, "export const leaked = 1;\n");
  return { real, missing: join(realpathSync(dir), "missing.mjs") };
}

const NOTHING_READ = { source: true, real: false, missing: false, repo: false };

test("the parser's file systems: a file on the disk is missing to a module source, as a name that does not exist is", async () => {
  await withScratch(async (dir) => {
    const { real, missing } = onDisk(dir);
    const files = sourcesOnly(probe(real, missing));
    const repo = readFileSync(join(REPO, "package.json"), "utf8");
    assert.deepEqual(await reads(files.host, files.request, real, missing), NOTHING_READ);
    // Nothing was written or removed either.
    assert.deepEqual(readdirSync(dir), ["real.mjs"]);
    assert.equal(readFileSync(real, "utf8"), "export const leaked = 1;\n");
    assert.equal(readFileSync(join(REPO, "package.json"), "utf8"), repo);
  });
});

test("the first line alone: the full request file system is total, even over the disk as host", async () => {
  await withScratch(async (dir) => {
    const { real, missing } = onDisk(dir);
    // No host callbacks: the compiler's host is the disk.
    assert.deepEqual(await reads(undefined, sourcesOnly(probe(real, missing)).request, real, missing), NOTHING_READ);
  });
});

test("the second line alone: under a request layer, which falls back to the host, the host serves only the sources", async () => {
  await withScratch(async (dir) => {
    const { real, missing } = onDisk(dir);
    const texts = probe(real, missing);
    const layer = { kind: "layer" as const, files: Object.fromEntries(texts) };
    assert.deepEqual(await reads(sourcesOnly(texts).host, layer, real, missing), NOTHING_READ);
  });
});

test("control: a request layer over the disk as host reads the file on the disk, so the tests above can see a leak", async () => {
  await withScratch(async (dir) => {
    const { real, missing } = onDisk(dir);
    const layer = { kind: "layer" as const, files: Object.fromEntries(probe(real, missing)) };
    assert.deepEqual(await reads(undefined, layer, real, missing), { source: true, real: true, missing: false, repo: true });
  });
});

test("every host callback answers only for the sources: missing for a file on the disk, never the disk itself", async () => {
  await withScratch(async (dir) => {
    const { real, missing } = onDisk(dir);
    const { host } = sourcesOnly(probe(real, missing));
    const sentinels: readonly unknown[] = [serverFS.useOS, serverFS.error];
    for (const [name, callback] of Object.entries(host)) assert.ok(!sentinels.includes(callback), `${name} is not ${String(callback)}`);
    // The sentinels kept: no disk behind any of them.
    assert.equal(host.realpath, serverFS.identity);
    assert.equal(host.stat, serverFS.fakeStat);
    assert.equal(host.writeFile, serverFS.noop);
    assert.equal(host.removeFile, serverFS.noop);
    const call = (name: "directoryExists" | "fileExists" | "getAccessibleEntries" | "readFile", path: string): unknown => {
      const callback = host[name];
      assert.equal(typeof callback, "function", name);
      return (callback as (path: string) => unknown)(path);
    };
    for (const path of [real, missing, join(REPO, "package.json"), "/etc/hostname"]) {
      assert.equal(call("readFile", path), undefined, path);
      assert.equal(call("fileExists", path), false, path);
    }
    for (const path of [realpathSync(dir), REPO, "/etc", "/tmp"]) {
      assert.equal(call("directoryExists", path), false, path);
      assert.deepEqual(call("getAccessibleEntries", path), { files: [], directories: [], symlinks: undefined }, path);
    }
    // The sources themselves are served, folders included.
    assert.equal(call("readFile", SOURCE), probe(real, missing).get(SOURCE));
    assert.equal(call("fileExists", SOURCE), true);
    assert.equal(call("directoryExists", ROOT), true);
    assert.equal(call("directoryExists", `${ROOT}/`), true);
    assert.equal(call("directoryExists", "/"), true);
    assert.deepEqual(call("getAccessibleEntries", "/"), { files: [], directories: ["zn-shadow"], symlinks: undefined });
    assert.deepEqual(call("getAccessibleEntries", ROOT), { files: ["g0f0.mjs", "g0f1.mjs"], directories: [], symlinks: undefined });
  });
});

test("the shadow check answers a module that imports and references a real file exactly as one naming a file that does not exist", async () => {
  await withScratch(async (dir) => {
    const { real } = onDisk(dir);
    // Same length as `real`, so every offset in the answer stays the same.
    const gone = join(realpathSync(dir), "gone.mjs");
    const head = (path: string): string => `/// <reference path="${path}" />\nimport "${path}";\nimport "${join(REPO, "package.json")}";\n`;
    const module = (path: string): Map<string, string> =>
      new Map([
        ["models/a.ts", `${head(path)}const always = 1;\nvoid always;\n`],
        ["models/b.ts", `${head(path)}export const __znPeek = 1;\n`],
        ["models/c.ts", `${head(path)}export function WeakMap(): void {}\n`],
        ["models/d.ts", `${head(path)}export const fine = 1;\n`],
      ]);
    const withReal = await readSources(module(real));
    assert.deepEqual(withReal, await readSources(module(gone)));
    // The answer is the check's own, not an empty one: ZN-M092, M135 and M136 each found, the clean file passed.
    assert.match(withReal.found.get("models/a.ts")?.what ?? "", /binds or uses always/);
    assert.match(withReal.found.get("models/b.ts")?.what ?? "", /names __znPeek/);
    assert.match(withReal.found.get("models/c.ts")?.what ?? "", /binds WeakMap, a global of the logic runtime/);
    assert.equal(withReal.found.get("models/d.ts"), undefined);
    assert.deepEqual(readdirSync(dir), ["real.mjs"]);
  });
});
