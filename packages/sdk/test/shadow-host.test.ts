// The ZN-M092 parser's compiler reads module sources and nothing else (`shadow-host.ts`): a module file that imports
// or references files that really are on the disk, in every form the compiler follows (a static import, `import()`,
// `export * from`, `/// <reference path>` and `/// <reference types>`, by path and by package name), finds them
// missing, as it finds a name that does not exist. The probe's source sits inside a scratch folder, beside those files
// and below a `node_modules/@types`, a stricter place than the parser's own root. Each of the two lines is tested
// alone, and a control proves the test sees every one of those files read from the disk when a line is open, so a
// pass is never a test that could not see a leak.

import assert from "node:assert/strict";
import { lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { API, type RawCompilerOptions } from "typescript/async";
import { type FileSystemCallbacks, serverFS } from "typescript/fs";

import { readSources } from "../src/shadow.ts";
import { sourcesOnly, SYNTAX_OPTIONS } from "../src/shadow-host.ts";
import { REPO, withScratch } from "./helpers.ts";

const ROOT = "/zn-shadow";
const SOURCE = `${ROOT}/g0f0.mjs`;

/** The files of the probe on the disk, each reached by one form, and a name beside them that does not exist. */
interface Disk {
  readonly root: string;
  readonly source: string;
  readonly reached: Readonly<Record<string, string>>;
  readonly missing: string;
}

/** Writes the probe's files into `dir`: each file the module source reaches, by the form that names it. */
function onDisk(dir: string): Disk {
  const at = realpathSync(dir);
  const file = (path: string, text: string): string => {
    mkdirSync(join(at, path, ".."), { recursive: true });
    writeFileSync(join(at, path), text);
    return join(at, path);
  };
  const reached = {
    "static import": file("static.mjs", "export const leaked = 1;\n"),
    "import()": file("dynamic.mjs", "export const leaked = 1;\n"),
    "export * from": file("star.mjs", "export const starred = 1;\n"),
    "reference path": file("ref.mjs", "export const referenced = 1;\n"),
    "reference types by path": file("typed/index.d.ts", "declare const typed: number;\n"),
    "reference types by name": file("node_modules/@types/zn-probe/index.d.ts", "declare const named: number;\n"),
    "the repository's package.json": join(REPO, "package.json"),
  };
  const root = join(at, "zn-shadow");
  return { root, source: join(root, "g0f0.mjs"), reached, missing: join(at, "missing.mjs") };
}

/** Every path under `dir`, relative and sorted, with each file's size: what a write or removal would change. */
function tree(dir: string, under = ""): string[] {
  return readdirSync(join(dir, under))
    .flatMap((name) => {
      const path = join(under, name);
      const stats = lstatSync(join(dir, path));
      return stats.isDirectory() ? [`${path}/`, ...tree(dir, path)] : [`${path} ${String(stats.size)}`];
    })
    .sort();
}

/** The sources of the probe: one module file that reaches every file of `disk` and its missing name, and one more file. */
function probe(disk: Disk): Map<string, string> {
  const r = disk.reached;
  const text = [
    `/// <reference path="${r["reference path"] ?? ""}" />`,
    `/// <reference types="${join(r["reference types by path"] ?? "", "..")}" />`,
    '/// <reference types="zn-probe" />',
    `import { leaked } from "${r["static import"] ?? ""}";`,
    `import "${disk.missing}";`,
    `import "${r["the repository's package.json"] ?? ""}";`,
    `export * from "${r["export * from"] ?? ""}";`,
    `void import("${r["import()"] ?? ""}");`,
    "export const seen = leaked;",
    "",
  ].join("\n");
  return new Map([
    [disk.source, text],
    [join(disk.root, "g0f1.mjs"), "export const other = 1;\n"],
  ]);
}

/**
 * Which of `disk`'s files the compiler, started with `host` and given `request` for the snapshot, read, by the form
 * that names it, with the module source itself and the missing name. The source is opened as an editor opens a file
 * (its project follows every import and reference), or, given `options`, is the one root of a program of those
 * compiler options, as the parser's is.
 */
async function reads(host: FileSystemCallbacks | undefined, request: ReturnType<typeof sourcesOnly>["request"], disk: Disk, options?: RawCompilerOptions): Promise<Record<string, boolean>> {
  const api = new API({ cwd: disk.root, ...(host === undefined ? {} : { fs: host }) });
  try {
    const program =
      options === undefined
        ? (await (await api.createSnapshot({ openFiles: [disk.source], fileSystem: request })).getDefaultProjectForFile(disk.source))?.program
        : (await api.createSnapshot({ createPrograms: [{ rootFiles: [disk.source], compilerOptions: options }], fileSystem: request })).operation.createdPrograms[0];
    assert.ok(program !== undefined, "the compiler has a project for the module source");
    const has = async (path: string): Promise<boolean> => (await program.getSourceFile(path)) !== undefined;
    const read: Record<string, boolean> = { source: await has(disk.source), missing: await has(disk.missing) };
    for (const [form, path] of Object.entries(disk.reached)) read[form] = await has(path);
    return read;
  } finally {
    await api.close();
  }
}

/** What `reads` answers when the compiler read the module source and nothing else; with `disk: true`, every file. */
function only(disk: Disk, read: boolean): Record<string, boolean> {
  return { source: true, missing: false, ...Object.fromEntries(Object.keys(disk.reached).map((form) => [form, read])) };
}

/** `host` with every callback that is a function counted in `calls` (a sentinel is answered by the compiler itself). */
function counted(host: FileSystemCallbacks, calls: string[]): FileSystemCallbacks {
  const wrap = <T>(name: string, callback: T): T => (typeof callback === "function" ? (((...args: unknown[]) => (calls.push(`${name} ${String(args[0])}`), (callback as (...a: unknown[]) => unknown)(...args))) as T) : callback);
  return {
    directoryExists: wrap("directoryExists", host.directoryExists),
    fileExists: wrap("fileExists", host.fileExists),
    getAccessibleEntries: wrap("getAccessibleEntries", host.getAccessibleEntries),
    readFile: wrap("readFile", host.readFile),
    realpath: wrap("realpath", host.realpath),
    stat: wrap("stat", host.stat),
    writeFile: wrap("writeFile", host.writeFile),
    removeFile: wrap("removeFile", host.removeFile),
  };
}

test("the parser's file systems: files on the disk are missing to a module source, in every form, and the host is never asked", async () => {
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    const files = sourcesOnly(probe(disk));
    const before = tree(dir);
    const repo = readFileSync(join(REPO, "package.json"), "utf8");
    const calls: string[] = [];
    assert.deepEqual(await reads(counted(files.host, calls), files.request, disk), only(disk, false));
    // The full request file system answered everything: a resolver that starts asking the host fails here.
    assert.deepEqual(calls, []);
    // Nothing was written or removed either.
    assert.deepEqual(tree(dir), before);
    assert.equal(readFileSync(disk.reached["static import"] ?? "", "utf8"), "export const leaked = 1;\n");
    assert.equal(readFileSync(join(REPO, "package.json"), "utf8"), repo);
  });
});

test("the first line alone: the full request file system is total, even over the disk as host", async () => {
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    // No host callbacks: the compiler's host is the disk.
    assert.deepEqual(await reads(undefined, sourcesOnly(probe(disk)).request, disk), only(disk, false));
  });
});

test("the second line alone: under a request layer, which falls back to the host, the host serves only the sources", async () => {
  // End to end this line catches a host that answers from the disk for every question. It alone misses a single
  // callback sent to the disk (`readFile: serverFS.useOS`, or `fileExists` answering from the disk), because the
  // compiler asks the other callback first and stops at its "missing"; the direct calls of every callback in the
  // last test of this file are what catch those.
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    const texts = probe(disk);
    const layer = { kind: "layer" as const, files: Object.fromEntries(texts) };
    assert.deepEqual(await reads(sourcesOnly(texts).host, layer, disk), only(disk, false));
  });
});

test("control: a request layer over the disk as host reads every one of the files, so the tests above can see a leak", async () => {
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    const layer = { kind: "layer" as const, files: Object.fromEntries(probe(disk)) };
    assert.deepEqual(await reads(undefined, layer, disk), only(disk, true));
  });
});

test("every host callback answers only for the sources: missing for a file on the disk, never the disk itself", async () => {
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    // The parser's own root and names.
    const texts = new Map([
      [SOURCE, "export const a = 1;\n"],
      [`${ROOT}/g0f1.mjs`, "export const b = 1;\n"],
    ]);
    const { host } = sourcesOnly(texts);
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
    for (const path of [...Object.values(disk.reached), disk.missing, "/etc/hostname"]) {
      assert.equal(call("readFile", path), undefined, path);
      assert.equal(call("fileExists", path), false, path);
    }
    for (const path of [realpathSync(dir), join(realpathSync(dir), "node_modules/@types"), REPO, "/etc", "/tmp"]) {
      assert.equal(call("directoryExists", path), false, path);
      assert.deepEqual(call("getAccessibleEntries", path), { files: [], directories: [], symlinks: undefined }, path);
    }
    // The sources themselves are served, folders included.
    assert.equal(call("readFile", SOURCE), texts.get(SOURCE));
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
    const real = onDisk(dir).reached["static import"] ?? "";
    const before = tree(dir);
    // Same length as `real` (static.mjs), so every offset in the answer stays the same.
    const gone = join(realpathSync(dir), "absent.mjs");
    const head = (path: string): string => `/// <reference path="${path}" />\nimport "${path}";\nexport * from "${path}";\nvoid import("${path}");\nimport "${join(REPO, "package.json")}";\n`;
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
    assert.deepEqual(tree(dir), before);
  });
});

test("the third line alone: the parser's own program follows no import or reference, even where both file systems would serve the disk", async () => {
  // The control's file systems (a request layer over the disk as host), which read every file of the probe; the
  // parser's program of SYNTAX_OPTIONS reads the source alone. With resolution on, the same program reads them all,
  // so this sees a leak too.
  await withScratch(async (dir) => {
    const disk = onDisk(dir);
    const layer = { kind: "layer" as const, files: Object.fromEntries(probe(disk)) };
    assert.deepEqual(await reads(undefined, layer, disk, SYNTAX_OPTIONS), only(disk, false));
    const resolving = { allowJs: true };
    assert.deepEqual(await reads(undefined, layer, disk, resolving), only(disk, true));
  });
});
