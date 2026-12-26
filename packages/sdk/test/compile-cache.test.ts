// The compile cache of the SDK sources (`compile-cache.ts`): the sandbox only reads it and sees nothing
// beside it, the warm-up child fills it under the sandbox's own flags, an unsafe folder is not used, its
// warnings never hide the build cache's, a build without a cache has none, folders of gone or idle
// checkouts are pruned, and the build's output is the same with no cache, a warm one and a torn one.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { build } from "../src/build.ts";
import { CHECKOUT_FILE, COMPILE_FOLDER, compileFolder, KEEP_MS, LEFTOVER, LEFTOVER_MS } from "../src/compile-cache.ts";
import type { BuildWarning } from "../src/errors.ts";
import { compileCacheFlags, sandboxFlags, warmCompileCache } from "../src/sandbox.ts";
import { sha256Hex, stampFolder } from "../src/stamp.ts";
import { copyExample, withScratch } from "./helpers.ts";

const SDK_SRC = fileURLToPath(new URL("../src/", import.meta.url));
const ENTRY = join(SDK_SRC, "sandbox-main.ts");
/** The SDK files the sandbox compiles itself: the entry, and `evaluate.ts`, which runs on import (`sandbox-warm.ts`). */
const UNCACHED = new Set(["sandbox-main.ts", "evaluate.ts"]);

/** The warning callback of a folder that must be usable. */
function unexpected(warning: BuildWarning): never {
  throw new Error(`unexpected warning: ${warning.message}`);
}

interface Ran {
  readonly code: number | null;
  readonly stdout: string;
  readonly stderr: string;
}

/** Most time a Node child of these tests may take before it is killed (and its test fails). */
const NODE_MS = 30_000;

/** Run Node with `args` and `env`, `input` on stdin, then closed, killed after NODE_MS. */
function node(args: readonly string[], env: Readonly<Record<string, string>> = {}, cwd?: string, input = ""): Promise<Ran> {
  const child = spawn(process.execPath, args, { ...(cwd === undefined ? {} : { cwd }), env, stdio: ["pipe", "pipe", "pipe"] });
  const timer = setTimeout(() => child.kill("SIGKILL"), NODE_MS);
  let stdout = "";
  let stderr = "";
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk: string) => (stdout += chunk));
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk: string) => (stderr += chunk));
  return new Promise((resolve, reject) => {
    child.on("error", (error) => {
      clearTimeout(timer);
      reject(error);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({ code, stdout, stderr });
    });
    child.stdin.end(input);
  });
}

/** Every file under `dir` (relative path to its sha256), every folder (to "folder") and every link (to "link", not followed). */
function tree(dir: string, at = ""): Map<string, string> {
  const found = new Map<string, string>();
  for (const name of readdirSync(join(dir, at)).sort()) {
    const path = join(at, name);
    const stat = lstatSync(join(dir, path));
    if (stat.isSymbolicLink()) {
      found.set(path, "link");
    } else if (stat.isDirectory()) {
      found.set(path, "folder");
      for (const [inner, hash] of tree(dir, path)) found.set(inner, hash);
    } else {
      found.set(path, createHash("sha256").update(readFileSync(join(dir, path))).digest("hex"));
    }
  }
  return found;
}

/** The first file under `dir`, as a path. */
function firstFile(dir: string): string {
  for (const [path, hash] of tree(dir)) if (hash !== "folder") return join(dir, path);
  throw new Error(`no file under ${dir}`);
}

/**
 * Each SDK source the sandbox entry loads with `folder` as its compile cache (the sandbox's flags at
 * `heapMb`), to whether Node read its stripped text from the cache. The entry runs with no request, so
 * it stops after the SDK has loaded, before any module code could. A folder without entries for these
 * flags logs no file at all.
 */
async function sandboxReads(copy: string, folder: string, heapMb = 256, run: readonly string[] = []): Promise<Map<string, boolean>> {
  const ran = await node([...sandboxFlags(copy, heapMb), ...compileCacheFlags(folder), ENTRY, folder, ...run], { NODE_DEBUG_NATIVE: "COMPILE_CACHE" }, copy);
  const reads = new Map<string, boolean>();
  for (const [, url, outcome] of ran.stderr.matchAll(/reading cache from \S+ for StrippedTypeScript (file:\/\/\S+?\.ts)\.\.\.(.*)/g)) {
    const path = fileURLToPath(url ?? "");
    if (path.startsWith(SDK_SRC)) reads.set(path.slice(SDK_SRC.length), (outcome ?? "").includes("success"));
  }
  return reads;
}

test("the sandbox cannot write the compile cache: the cache opened read only, as its entry does, and every write are refused, and the folder is unchanged", async () => {
  await withScratch(async (dir) => {
    const root = join(dir, "cache");
    const folder = compileFolder(root, unexpected);
    assert.ok(folder !== undefined);
    await warmCompileCache(folder, 256);
    const entry = firstFile(folder);
    const before = tree(folder);
    const copy = join(dir, "copy");
    mkdirSync(copy, { recursive: true });
    // Plain JavaScript in the copy, as a module file would run, without the guards `load.ts` adds: the
    // permission model alone must refuse it.
    writeFileSync(
      join(copy, "probe.mjs"),
      `import { mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { constants, enableCompileCache, flushCompileCache } from "node:module";
const [folder, entry, mode] = process.argv.slice(2);
const statusName = (status) => Object.keys(constants.compileCacheStatus).find((key) => constants.compileCacheStatus[key] === status);
const out = {};
// As sandbox-main.ts opens it, before anything else runs; "write" asks for the cache to write instead.
out.enable = statusName(enableCompileCache(mode === "write" ? { directory: folder } : { directory: folder, readOnly: true }).status);
const tries = {
  read: () => readFileSync(entry),
  list: () => readdirSync(folder),
  plant: () => writeFileSync(folder + "/planted", "x"),
  overwrite: () => writeFileSync(entry, "x"),
  mkdir: () => mkdirSync(folder + "/v0"),
  remove: () => rmSync(entry),
  rename: () => renameSync(entry, entry + ".old"),
};
for (const [name, run] of Object.entries(tries)) {
  try { run(); out[name] = "allowed"; } catch (error) { out[name] = error.code ?? String(error); }
}
// A file compiled after the cache is on, then the cache flushed: a writable cache would get its entry now.
await import("./other.mjs");
flushCompileCache();
process.stdout.write(JSON.stringify(out));
`,
    );
    writeFileSync(join(copy, "other.mjs"), "export const one = 1;\n");
    const denied = "ERR_ACCESS_DENIED";
    const refused = { read: "allowed", list: "allowed", plant: denied, overwrite: denied, mkdir: denied, remove: denied, rename: denied };
    // Read only, as the sandbox opens it: on (the happy path: the grant is there), and still nothing written.
    // Asked to write: refused at once. Either way no write of the probe's own gets through.
    for (const [mode, enable] of [
      ["readOnly", "ENABLED"],
      ["write", "FAILED"],
    ] as const) {
      const ran = await node([...sandboxFlags(copy), ...compileCacheFlags(folder), join(copy, "probe.mjs"), folder, entry, mode], {}, copy);
      assert.equal(ran.code, 0, ran.stderr);
      assert.deepEqual(JSON.parse(ran.stdout), { enable, ...refused }, mode);
      assert.deepEqual(tree(folder), before, mode);
    }
  });
});

test("the sandbox sees no new readable path beside its checkout's compile cache: not the build cache, its stamps, another checkout's folder or a look-alike", async () => {
  await withScratch(async (dir) => {
    const root = join(dir, "cache");
    const folder = compileFolder(root, unexpected);
    assert.ok(folder !== undefined);
    writeFileSync(join(folder, "inside"), "readable\n");
    mkdirSync(stampFolder(root), { recursive: true });
    writeFileSync(join(stampFolder(root), "stamp"), "{}\n");
    // A folder whose name only starts with the granted one: a prefix grant would let it through.
    mkdirSync(join(root, `${COMPILE_FOLDER}-beside`), { recursive: true });
    writeFileSync(join(root, `${COMPILE_FOLDER}-beside`, "secret"), "TOKEN=leaked\n");
    writeFileSync(join(root, `${COMPILE_FOLDER}x`), "TOKEN=leaked\n");
    // Another checkout's folder, and a name that only starts with this checkout's.
    const other = join(root, COMPILE_FOLDER, "f".repeat(64));
    mkdirSync(other, { recursive: true });
    writeFileSync(join(other, "secret"), "TOKEN=leaked\n");
    writeFileSync(`${folder}x`, "TOKEN=leaked\n");
    const copy = join(dir, "copy");
    mkdirSync(copy, { recursive: true });
    const reads = {
      inside: join(folder, "inside"),
      root: root,
      stamp: join(stampFolder(root), "stamp"),
      beside: join(root, `${COMPILE_FOLDER}-beside`, "secret"),
      suffix: join(root, `${COMPILE_FOLDER}x`),
      compile: join(root, COMPILE_FOLDER),
      other: join(other, "secret"),
      lookalike: `${folder}x`,
      // Up and back down from the granted folder, unnormalised.
      up: `${folder}/../${basename(stampFolder(root))}/stamp`,
    };
    writeFileSync(
      join(copy, "probe.mjs"),
      `import { readdirSync, readFileSync, statSync } from "node:fs";
const reads = JSON.parse(process.argv[2]);
const out = {};
for (const [name, path] of Object.entries(reads)) {
  try { statSync(path).isDirectory() ? readdirSync(path) : readFileSync(path); out[name] = "allowed"; } catch (error) { out[name] = error.code ?? String(error); }
}
process.stdout.write(JSON.stringify(out));
`,
    );
    const ran = await node([...sandboxFlags(copy), ...compileCacheFlags(folder), join(copy, "probe.mjs"), JSON.stringify(reads)], {}, copy);
    assert.equal(ran.code, 0, ran.stderr);
    const denied = "ERR_ACCESS_DENIED";
    assert.deepEqual(JSON.parse(ran.stdout), { inside: "allowed", root: denied, stamp: denied, beside: denied, suffix: denied, compile: denied, other: denied, lookalike: denied, up: denied });
  });
});

test("entries written under other V8 flags are not used; the warm-up fills every SDK file the sandbox loads", async () => {
  await withScratch(async (dir) => {
    const copy = join(dir, "copy");
    mkdirSync(copy, { recursive: true });
    const [plain, warmed] = ["plain", "warmed"].map((name) => compileFolder(join(dir, name), unexpected));
    assert.ok(plain !== undefined && warmed !== undefined);
    // The same files compiled by Node without the sandbox's flags (`--disallow-code-generation-from-strings`
    // is the V8 flag among them): a warm-up run like this would leave the sandbox cold.
    const loaded = await node([join(SDK_SRC, "sandbox-warm.ts"), plain]);
    assert.equal(loaded.code, 0, loaded.stderr);
    assert.ok(tree(plain).size > 0, "plain Node wrote its entries");
    assert.deepEqual([...(await sandboxReads(copy, plain))].filter(([, hit]) => hit), [], "nothing comes from entries of other flags");
    // The warm-up itself: every SDK file but the two the sandbox compiles itself.
    await warmCompileCache(warmed, 256);
    const reads = await sandboxReads(copy, warmed);
    assert.ok(reads.get("load.ts") === true && reads.size > 10, `the entry loaded the SDK through the cache (${String(reads.size)} files)`);
    const missed = [...reads].filter(([file, hit]) => !hit && !UNCACHED.has(file)).map(([file]) => file);
    assert.deepEqual(missed, [], "every SDK file the sandbox loads is warmed (add it to sandbox-warm.ts)");
  });
});

test("a compile cache folder that is not this user's alone is not used, and the build still works cold (ZN-M123)", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"]) copyExample(name, dir);
    const sales = copyExample("sales", dir);
    const cases: readonly [string, (root: string) => void, RegExp][] = [
      ["open-root", (root) => chmodSync(root, 0o777), /the compile cache folder \S+\/open-root is writable by its group or others \(mode 777\)/],
      ["open-folder", (root) => chmodSync(join(root, COMPILE_FOLDER), 0o755), /the compile cache folder \S+\/compile is open to its group or others \(mode 755; make it owner-only, chmod 700\)/],
      [
        "linked-checkout",
        (root) => {
          mkdirSync(join(root, "elsewhere"), { recursive: true });
          mkdirSync(join(root, COMPILE_FOLDER), { mode: 0o700 });
          symlinkSync(join(root, "elsewhere"), join(root, COMPILE_FOLDER, sha256Hex(SDK_SRC)));
        },
        /the compile cache folder \S+\/compile\/[0-9a-f]{64} is not a folder \(a link is not followed\)/,
      ],
      [
        "unmakeable",
        (root) => {
          // A file where compile/ would be made: nothing can be made under it.
          writeFileSync(join(root, "file"), "");
        },
        /the compile cache folder \S+\/file\/cache could not be made/,
      ],
      [
        "linked-folder",
        (root) => {
          mkdirSync(join(root, "elsewhere"), { recursive: true });
          symlinkSync(join(root, "elsewhere"), join(root, COMPILE_FOLDER));
        },
        /the compile cache folder \S+\/compile is not a folder \(a link is not followed\)/,
      ],
    ];
    for (const [name, spoil, message] of cases) {
      const root = join(dir, name);
      mkdirSync(root, { recursive: true });
      chmodSync(root, 0o700);
      if (name === "open-folder") mkdirSync(join(root, COMPILE_FOLDER), { recursive: true });
      spoil(root);
      const warnings: BuildWarning[] = [];
      const compileCache = name === "unmakeable" ? join(root, "file", "cache") : root;
      const built = await build({ dir: sales, compileCache, onWarning: (warning) => warnings.push(warning) });
      assert.equal(built.manifest.module.name, "sales", name);
      assert.equal(warnings.length, 1, name);
      assert.equal(warnings[0]?.code, "ZN-M123", name);
      assert.match(warnings[0]?.message ?? "", message, name);
      // Nothing was written: no compile folder in the open root, and the refused folders stay empty.
      const compile = join(root, COMPILE_FOLDER);
      if (name === "open-root" || name === "unmakeable") assert.equal(existsSync(compile), false, name);
      else assert.deepEqual([...tree(compile)].filter(([path]) => !path.endsWith(sha256Hex(SDK_SRC))), [], name);
    }
  });
});

test("the build's output is byte for byte the same with no compile cache, an empty one, a warm one and one whose every entry is torn or corrupted", async () => {
  await withScratch(async (dir) => {
    const outputs: Map<string, string>[] = [];
    const cache = join(dir, "cache");
    const checkout = join(cache, COMPILE_FOLDER, sha256Hex(SDK_SRC));
    let torn = 0;
    // "first" starts with an empty folder (the warm-up and the parser fill it as it goes); "torn" finds every
    // entry truncated or with a byte flipped, as a writer stopped mid-write or a bad disk would leave it
    // (Node renames each entry into place, so a torn one is only a crash's or a disk's).
    for (const [run, compileCache] of [["none", null], ["first", cache], ["warm", cache], ["torn", cache]] as const) {
      if (run === "torn") torn = spoilEntries(checkout);
      const at = join(dir, run);
      for (const name of ["base", "contacts"]) copyExample(name, at);
      const sales = copyExample("sales", at);
      await build({ dir: sales, compileCache });
      const files = tree(join(sales, "dist"));
      files.set("schema.lock.json", createHash("sha256").update(readFileSync(join(sales, "schema.lock.json"))).digest("hex"));
      outputs.push(files);
    }
    assert.ok(torn > 10, `the cached runs filled the cache (${String(torn)} entries spoiled)`);
    const [none, first, warm, spoiled] = outputs;
    assert.ok(none?.has("logic.js") === true && none.has("manifest.json"), "the module has logic and a manifest");
    assert.deepEqual(first, none);
    assert.deepEqual(warm, none);
    assert.deepEqual(spoiled, none);
    // The sandbox, which only reads, still finds every entry spoiled, so the torn run's sandboxes used none.
    const copy = join(dir, "copy");
    mkdirSync(copy, { recursive: true });
    const reads = await sandboxReads(copy, checkout);
    assert.ok(reads.size > 10, `the sandbox looked its SDK files up (${String(reads.size)})`);
    assert.deepEqual([...reads].filter(([, hit]) => hit), [], "no spoiled entry is used");
  });
});

/** Truncate every other entry under `folder` to half its size and flip a byte past the header in the rest; their count. */
function spoilEntries(folder: string): number {
  let count = 0;
  for (const [path, hash] of tree(folder)) {
    if (hash === "folder" || !/^[0-9a-f]{8}$/.test(basename(path))) continue;
    const at = join(folder, path);
    const bytes = readFileSync(at);
    if (count % 2 === 0) writeFileSync(at, bytes.subarray(0, Math.floor(bytes.length / 2)));
    else {
      const flipped = Uint8Array.from(bytes);
      const i = Math.min(bytes.length - 1, 20 + Math.floor((bytes.length - 20) / 2));
      flipped[i] = (flipped[i] ?? 0) ^ 0xff;
      writeFileSync(at, flipped);
    }
    count += 1;
  }
  return count;
}

test("compile cache warnings have their own latch: they never hide the build cache's, and the build cache folder is checked once", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"]) copyExample(name, dir);
    const sales = copyExample("sales", dir);
    const cache = join(dir, "cache");
    mkdirSync(cache, { mode: 0o770 });
    chmodSync(cache, 0o770);
    const open = join(dir, "open");
    mkdirSync(open, { mode: 0o777 });
    chmodSync(open, 0o777);
    const messages = async (compileCache: string): Promise<string[]> => {
      const warnings: BuildWarning[] = [];
      await build({ dir: sales, cache, compileCache, onWarning: (warning) => warnings.push(warning) });
      assert.ok(warnings.every((warning) => warning.code === "ZN-M123"));
      return warnings.map((warning) => warning.message);
    };
    // An open build cache and an open compile cache root: both are told.
    const both = await messages(open);
    assert.equal(both.length, 2, JSON.stringify(both));
    assert.match(both[0] ?? "", /^the build cache folder \S+\/cache is writable by its group or others \(mode 770\); it is not used/);
    assert.match(both[1] ?? "", /^the compile cache folder \S+\/open is writable by its group or others \(mode 777\)/);
    // The compile cache in the build cache folder (as the CLI asks): one problem, one warning, nothing made.
    const once = await messages(cache);
    assert.equal(once.length, 1, JSON.stringify(once));
    assert.match(once[0] ?? "", /^the build cache folder /);
    assert.equal(existsSync(join(cache, COMPILE_FOLDER)), false);
  });
});

test("a build without a cache has no compile cache, whatever ZN_BUILD_CACHE says; with one it is in that folder", async () => {
  await withScratch(async (dir) => {
    for (const name of ["base", "contacts"]) copyExample(name, dir);
    const sales = copyExample("sales", dir);
    // In a child, so ZN_BUILD_CACHE names a folder without changing this process's environment.
    const named = join(dir, "named");
    const script = join(dir, "build.mjs");
    writeFileSync(script, `import { build } from ${JSON.stringify(join(SDK_SRC, "build.ts"))};\nconst built = await build({ dir: process.argv[2], onWarning: (w) => { throw new Error(w.message); } });\nprocess.stdout.write(built.manifest.module.name);\n`);
    const ran = await node([script, sales], { ZN_BUILD_CACHE: named, PATH: process.env["PATH"] ?? "" });
    assert.equal(ran.code, 0, ran.stderr);
    assert.equal(ran.stdout, "sales", "the build ran");
    assert.equal(existsSync(named), false, "nothing was made in the folder ZN_BUILD_CACHE names");
    // The happy path: given a cache, the build fills its checkout's folder there, tags the cache folder and
    // marks the folder with its checkout.
    const cache = join(dir, "cache");
    await build({ dir: sales, cache, onWarning: unexpected });
    const checkout = join(cache, COMPILE_FOLDER, sha256Hex(SDK_SRC));
    assert.ok(tree(checkout).size > 2, "the build filled its checkout's folder");
    assert.equal(readFileSync(join(checkout, CHECKOUT_FILE), "utf8"), SDK_SRC);
    assert.match(readFileSync(join(cache, "CACHEDIR.TAG"), "utf8"), /^Signature: 8a477f597d28d172789f06886806bc55\n/);
  });
});

test("pruning: a gone checkout's folder goes at once, an idle one after COMPILE_KEEP_DAYS and not a second before; old Node folders and leftover temporary entries too", async () => {
  await withScratch(async (dir) => {
    const root = join(dir, "cache");
    const compile = join(root, COMPILE_FOLDER);
    // Whole seconds, so every time set on disk is exact.
    const t = Math.floor(Date.now() / 1000) * 1000;
    const at = (path: string, ms: number): void => utimesSync(path, ms / 1000, ms / 1000);
    const checkout = (name: string): string => {
      const sdk = join(dir, name, "src/");
      mkdirSync(sdk, { recursive: true });
      return sdk;
    };
    const [current, idle, gone] = [checkout("current"), checkout("idle"), checkout("gone")];
    const own = compileFolder(root, unexpected, t, current);
    const idleFolder = compileFolder(root, unexpected, t, idle);
    const goneFolder = compileFolder(root, unexpected, t, gone);
    assert.ok(own !== undefined && idleFolder !== undefined && goneFolder !== undefined);
    rmSync(join(dir, "gone"), { recursive: true, force: true });
    // A folder whose checkout file names a gone path that is not its own: only its age counts.
    const forged = join(compile, "a".repeat(64));
    mkdirSync(forged, { mode: 0o700 });
    writeFileSync(join(forged, CHECKOUT_FILE), join(dir, "nowhere/"));
    at(forged, t);
    // Names of any other shape are never removed, however old.
    const unrelated = join(compile, "kept-anyway");
    mkdirSync(unrelated, { mode: 0o700 });
    at(unrelated, 0);
    // Links are never followed. One named like a checkout's folder, to an old folder outside the cache with
    // a checkout file naming a gone path: following it would remove the link (it is old) and read the
    // target. One in this checkout's folder, to a fresh folder outside holding an old temporary entry:
    // following it would sweep that entry.
    const [oldOutside, freshOutside] = [join(dir, "old-outside"), join(dir, "fresh-outside")];
    mkdirSync(oldOutside, { mode: 0o700 });
    writeFileSync(join(oldOutside, CHECKOUT_FILE), join(dir, "nowhere/"));
    mkdirSync(freshOutside, { mode: 0o700 });
    writeFileSync(join(freshOutside, "0123abcd.Zz99Zz"), "keep");
    const checkoutLink = join(compile, "b".repeat(64));
    symlinkSync(oldOutside, checkoutLink);
    const versionLink = join(own, "v0.0.0-link");
    symlinkSync(freshOutside, versionLink);
    // In this checkout's folder: a Node version folder at the age limit, and two temporary entries.
    const limit = t + KEEP_MS;
    const version = join(own, "v0.0.0-test");
    mkdirSync(version, { mode: 0o700 });
    const fresh = join(version, "0123abcd.Ab12Cd");
    const stale = join(version, "0123abce.Ab12Ce");
    const entry = join(version, "0123abcf");
    for (const path of [fresh, stale, entry]) writeFileSync(path, "x");
    at(fresh, limit - LEFTOVER_MS);
    at(stale, limit - LEFTOVER_MS - 1000);
    at(entry, 0);
    at(version, t);
    at(idleFolder, t);
    at(join(freshOutside, "0123abcd.Zz99Zz"), 0);
    at(freshOutside, limit + 1000);
    at(oldOutside, 0);
    // At the limit: the gone checkout goes, the idle one, the forged one and the Node folder stay (exactly
    // COMPILE_KEEP_DAYS untouched), and so does the fresh temporary entry; the stale one goes.
    assert.equal(compileFolder(root, unexpected, limit, current), own);
    assert.equal(existsSync(goneFolder), false, "a gone checkout's folder");
    assert.ok(existsSync(idleFolder) && existsSync(forged) && existsSync(unrelated), "idle for exactly the limit");
    assert.deepEqual(readdirSync(version).sort(), ["0123abcd.Ab12Cd", "0123abcf"], "the stale temporary entry goes");
    // A second past it: the idle and forged folders and the Node folder go; this checkout's folder stays.
    // Removing the stale entry set the Node folder's time to the real clock, which may be over a second past
    // t on a loaded machine, so "past" counts from the later of the two (a fixed limit + 1000 flaked).
    const past = Math.max(limit, lstatSync(version).mtimeMs + KEEP_MS) + 1000;
    assert.equal(compileFolder(root, unexpected, past, current), own);
    assert.equal(existsSync(idleFolder), false, "idle past the limit");
    assert.equal(existsSync(forged), false, "forged and idle past the limit");
    assert.equal(existsSync(version), false, "a Node folder idle past the limit");
    assert.ok(existsSync(unrelated) && existsSync(join(own, CHECKOUT_FILE)), "kept");
    assert.equal(lstatSync(own).mtimeMs, past, "using a checkout's folder touches it");
    // Both links stay, and so does everything they point to.
    assert.ok(lstatSync(checkoutLink).isSymbolicLink() && lstatSync(versionLink).isSymbolicLink(), "links are kept, never followed");
    assert.deepEqual(readdirSync(oldOutside), [CHECKOUT_FILE], "nothing outside the cache is touched");
    assert.deepEqual(readdirSync(freshOutside), ["0123abcd.Zz99Zz"], "nothing outside the cache is touched");
  });
});

test("the warm-up and the parser touch the Node version folder they use, even when they write nothing, so pruning never removes one in use", async () => {
  await withScratch(async (dir) => {
    const folder = compileFolder(join(dir, "cache"), unexpected);
    assert.ok(folder !== undefined);
    const warm = (): Promise<Ran> => node([...sandboxFlags(SDK_SRC), `--allow-fs-read=${folder}/`, `--allow-fs-write=${folder}/`, join(SDK_SRC, "sandbox-warm.ts"), folder], {}, SDK_SRC);
    const parse = (): Promise<Ran> => node(["--disable-warning=ExperimentalWarning", join(SDK_SRC, "shadow-parse.ts")], { NODE_COMPILE_CACHE: folder }, undefined, JSON.stringify({ files: [] }));
    for (const run of [warm, parse]) {
      const first = await run();
      assert.equal(first.code, 0, first.stderr);
    }
    const versions = readdirSync(folder).filter((name) => name !== CHECKOUT_FILE);
    assert.equal(versions.length, 2, `one folder for the sandbox's flags, one for the parser's (${versions.join(", ")})`);
    // Every entry is fresh now, so a second run writes none: only the touch moves the folders' time.
    for (const name of versions) utimesSync(join(folder, name), 0, 0);
    for (const run of [warm, parse]) {
      const again = await run();
      assert.equal(again.code, 0, again.stderr);
    }
    for (const name of versions) assert.ok(lstatSync(join(folder, name)).mtimeMs > Date.now() - KEEP_MS, `${name} was touched`);
  });
});

test("a temporary entry real Node leaves behind has the shape pruning removes", async () => {
  await withScratch(async (dir) => {
    // A folder where each entry's name is taken by a folder: Node's rename into place fails, so the
    // temporary file it wrote stays, as after a writer stopped between writing and renaming.
    writeFileSync(join(dir, "m.mjs"), "export const one = 1;\n");
    const [first, second] = [join(dir, "first"), join(dir, "second")];
    const ran = await node([join(dir, "m.mjs")], { NODE_COMPILE_CACHE: first });
    assert.equal(ran.code, 0, ran.stderr);
    const [version] = readdirSync(first);
    assert.ok(version !== undefined);
    const entries = readdirSync(join(first, version));
    assert.ok(entries.length > 0);
    for (const entry of entries) mkdirSync(join(second, version, entry, "taken"), { recursive: true });
    const blocked = await node([join(dir, "m.mjs")], { NODE_COMPILE_CACHE: second });
    assert.equal(blocked.code, 0, blocked.stderr);
    const leftovers = readdirSync(join(second, version)).filter((name) => !entries.includes(name));
    assert.ok(leftovers.length > 0, "Node left its temporary entries");
    for (const name of leftovers) assert.match(name, LEFTOVER, "the LEFTOVER shape of compile-cache.ts");
  });
});

test("the data sandbox loads the SDK through the warmed compile cache too, and not the evaluation's files (#312)", async () => {
  await withScratch(async (dir) => {
    const folder = compileFolder(join(dir, "cache"), unexpected);
    assert.ok(folder !== undefined);
    await warmCompileCache(folder, 256);
    // The data run as `sandbox.ts` `logicInSandbox` starts it: the entry's second argument is `data`.
    const reads = await sandboxReads(SDK_SRC, folder, 256, ["data"]);
    assert.ok(reads.get("data-logic.ts") === true && reads.get("seal.ts") === true, `the data sandbox read its files from the cache (${[...reads.keys()].join(", ")})`);
    assert.ok(!reads.has("evaluate.ts") && !reads.has("load.ts"), "the data sandbox loads none of the evaluation's files");
    const missed = [...reads].filter(([file, hit]) => !hit && file !== "sandbox-main.ts").map(([file]) => file);
    assert.deepEqual(missed, [], "every SDK file the data sandbox loads is warmed (add it to sandbox-warm.ts)");
  });
});
