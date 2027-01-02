// The build cache (`stamp.ts`): a module is reused only when every input of its build is as at its last
// build and its files are what that build wrote; anything changed, stale or forged builds it again.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import type { BuildManyOptions, BuildResult } from "../src/build.ts";
import { main } from "../src/cli/build.ts";
import type { BuildWarning } from "../src/errors.ts";
import { DATA_STAMP_MS, dataCheckCache, pruneStamps, readStamp, type Stamp, STAMP_FORMAT, sha256Hex, stampFolder, toolsHash, treeHash, writeStamp } from "../src/stamp.ts";
import { buildMany, copyExample, MODEL_TS, MODULE_TS, SPEC, withScratch, writeModule } from "./helpers.ts";

/** A parser that finds every file clean and logs each start to the file a folder's `parser-log.ts` names. */
const COUNTING = new URL("./fixtures/shadow/count.ts", import.meta.url).pathname;

/** The example folders `names` copied into `root`, each logging its parser starts to `log`. */
function examples(root: string, log: string, names: readonly string[]): string[] {
  return names.map((name) => {
    const dir = copyExample(name, root);
    writeFileSync(join(dir, "parser-log.ts"), `// ${log}\n`);
    return dir;
  });
}

/** What the build wrote of each folder: its dist/ files and lockfile. */
function written(dirs: readonly string[]): string[] {
  return dirs.map((dir) => {
    const logic = join(dir, "dist/logic.js");
    return [readFileSync(join(dir, "dist/manifest.json"), "utf8"), existsSync(logic) ? readFileSync(logic, "utf8") : "", readFileSync(join(dir, "schema.lock.json"), "utf8")].join("\n---\n");
  });
}

/** How many parser processes started, from the log: none when every module is reused. */
function starts(log: string): number {
  return existsSync(log) ? readFileSync(log, "utf8").split("\n").filter((line) => line !== "").length : 0;
}

function same(a: readonly BuildResult[], b: readonly BuildResult[]): void {
  assert.deepEqual(
    a.map((r) => [r.manifest, r.lock, r.notes, r.warnings, r.manifestPath, r.logicPath, r.lockPath]),
    b.map((r) => [r.manifest, r.lock, r.notes, r.warnings, r.manifestPath, r.logicPath, r.lockPath]),
  );
}

test("unchanged folders are reused without a parser or a sandbox; a change builds the module and every module that reads it", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const log = join(dir, "parser.log");
    const dirs = examples(join(dir, "m"), log, ["base", "contacts", "sales"]);
    const [base, contacts, sales] = dirs;
    assert.ok(base !== undefined && contacts !== undefined && sales !== undefined);
    const options: BuildManyOptions = { dirs, cache, parser: COUNTING, frozen: true };
    const first = await buildMany(options);
    assert.deepEqual(
      first.map((r) => r.reused),
      [false, false, false],
    );
    assert.equal(starts(log), 1);
    const bytes = written(dirs);
    const second = await buildMany(options);
    assert.deepEqual(
      second.map((r) => r.reused),
      [true, true, true],
    );
    assert.equal(starts(log), 1, "nothing was checked or evaluated");
    same(second, first);
    assert.deepEqual(written(dirs), bytes);
    // Without the cache, or with --rebuild, everything is built: the same bytes.
    const uncached = await buildMany({ dirs, parser: COUNTING, frozen: true });
    same(uncached, first);
    const rebuilt = await buildMany({ ...options, rebuild: true });
    assert.deepEqual(
      rebuilt.map((r) => r.reused),
      [false, false, false],
    );
    assert.deepEqual(written(dirs), bytes);
    // A new contact field: contacts is built, and sales, which reads its manifest; base is reused.
    const model = join(contacts, "models/contact.ts");
    const anchor = '    website: f.url("Website")';
    assert.equal(readFileSync(model, "utf8").split(anchor).length, 2);
    writeFileSync(model, readFileSync(model, "utf8").replace(anchor, `    rank: f.int("Rank").help("Sort rank"),\n${anchor}`));
    const changed = await buildMany({ ...options, frozen: false });
    assert.deepEqual(
      changed.map((r) => [r.manifest.module.name, r.reused]),
      [
        ["base", true],
        ["contacts", false],
        ["sales", false],
      ],
    );
    // The glue holds its data as JSON text in a string literal (`frozenJson`).
    assert.match(readFileSync(join(sales, "dist/logic.js"), "utf8"), /\\"rank\\"/);
    // A lockfile that changed (the new field's id) records no stamp: the next build builds contacts once
    // more (a build that repeats itself), and from then on reuses it.
    assert.equal(changed[1]?.lockChanged, true);
    const again = await buildMany(options);
    assert.deepEqual(
      again.map((r) => r.reused),
      [true, false, false],
    );
    const settled = await buildMany(options);
    assert.deepEqual(
      settled.map((r) => r.reused),
      [true, true, true],
    );
    // A hand-edited output is never passed as built: base is built and its bytes restored, and what reads it is built too.
    const bytesNow = written(dirs);
    const manifest = join(base, "dist/manifest.json");
    writeFileSync(manifest, readFileSync(manifest, "utf8").replace('"name": "base"', '"name": "base" '));
    const restored = await buildMany(options);
    assert.deepEqual(
      restored.map((r) => r.reused),
      [false, false, false],
    );
    assert.deepEqual(written(dirs), bytesNow);
    // A removed logic bundle is rebuilt.
    rmSync(join(sales, "dist/logic.js"), { force: true });
    const bundle = await buildMany(options);
    assert.deepEqual(
      bundle.map((r) => r.reused),
      [true, true, false],
    );
    assert.deepEqual(written(dirs), bytesNow);
    // Other limits on each definition are other tools: everything is built.
    const limited = await buildMany({ ...options, definitionLimits: { nodes: 99_999 } });
    assert.deepEqual(
      limited.map((r) => r.reused),
      [false, false, false],
    );
  });
});

test("a stale, broken or misplaced stamp never lets a changed module pass", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const log = join(dir, "parser.log");
    const [base, contacts] = examples(join(dir, "m"), log, ["base", "contacts"]);
    assert.ok(base !== undefined && contacts !== undefined);
    const options = (dirs: readonly string[]): BuildManyOptions => ({ dirs, cache, parser: COUNTING, frozen: true });
    const reused = async (dirs: readonly string[]): Promise<boolean[]> => (await buildMany(options(dirs))).map((r) => r.reused);
    assert.deepEqual(await reused([base, contacts]), [false, false]);
    assert.deepEqual(await reused([base, contacts]), [true, true]);
    // A comment in a model file is a change of the folder.
    const model = join(contacts, "models/contact.ts");
    const text = readFileSync(model, "utf8");
    writeFileSync(model, `${text}// a comment\n`);
    assert.deepEqual(await reused([base, contacts]), [true, false]);
    // Back as before: the stamp names the build with the comment, so it is built again.
    writeFileSync(model, text);
    assert.deepEqual(await reused([base, contacts]), [true, false]);
    // A new file anywhere in the folder but dist/ is a change; one in dist/ is not an input.
    writeFileSync(join(contacts, "notes.txt"), "x\n");
    assert.deepEqual(await reused([base, contacts]), [true, false]);
    writeFileSync(join(contacts, "dist", "extra.txt"), "x\n");
    assert.deepEqual(await reused([base, contacts]), [true, true]);
    // A test is no input either: a new or changed one in tests/ reuses the stamp, and one beside its file is refused.
    for (const text of ["a", "b"]) {
      writeModule(contacts, { "tests/models/contact.test.ts": text });
      assert.deepEqual(await reused([base, contacts]), [true, true]);
    }
    const misplaced = join(contacts, "models/contact.test.ts");
    writeFileSync(misplaced, "a");
    await assert.rejects(() => buildMany(options([contacts])), /ZN-M038: models\/contact\.test\.ts is a test outside tests\//);
    rmSync(misplaced, { force: true });
    assert.deepEqual(await reused([base, contacts]), [true, true]);
    // Broken stamps are misses, and are replaced.
    const stamps = stampFolder(cache);
    const entries = (): string[] => readdirSync(stamps).filter((name) => name.endsWith(".json"));
    assert.equal(entries().length, 2);
    for (const name of entries()) writeFileSync(join(stamps, name), "{ not json");
    assert.deepEqual(await reused([base, contacts]), [false, false]);
    assert.deepEqual(await reused([base, contacts]), [true, true]);
    // A stamp copied to another folder's place names another folder: a miss.
    const stampOf = (folder: string): string => {
      const found = entries().find((name) => (JSON.parse(readFileSync(join(stamps, name), "utf8")) as { dir: string }).dir.endsWith(`/${folder}`));
      assert.ok(found !== undefined, folder);
      return join(stamps, found);
    };
    writeFileSync(stampOf("contacts"), readFileSync(stampOf("base"), "utf8"));
    assert.deepEqual(await reused([base, contacts]), [true, false]);
    // A stamp edited to claim other outputs misses: the files on disk must hash as it says.
    const path = stampOf("base");
    const stamp = JSON.parse(readFileSync(path, "utf8")) as { outputs: { manifest: string } };
    stamp.outputs.manifest = "0".repeat(64);
    writeFileSync(path, JSON.stringify(stamp));
    assert.deepEqual(await reused([base, contacts]), [false, false]);
    // A dependency built elsewhere: contacts alone reads base from its module path; a change of base's
    // manifest there builds contacts again.
    assert.deepEqual(await reused([contacts]), [true]);
    const manifest = join(base, "dist/manifest.json");
    const original = readFileSync(manifest, "utf8");
    writeFileSync(manifest, original.replace('"name": "base"', '"name": "base" '));
    assert.deepEqual(await reused([contacts]), [false]);
    writeFileSync(manifest, original);
    assert.deepEqual(await reused([contacts]), [false], "the stamp names the build against the edited manifest");
    assert.deepEqual(await reused([contacts]), [true]);
    // A folder the copy refuses has no tree hash: it is built, and refused there (ZN-M037).
    assert.equal(typeof treeHash(contacts), "string");
    symlinkSync(model, join(contacts, "link.ts"));
    assert.equal(treeHash(contacts), undefined);
    await assert.rejects(() => buildMany(options([contacts])), /ZN-M037: link\.ts is a symbolic link/);
  });
});

test("a new module is reused from its third build: the first writes its lockfile, the second repeats itself", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one"), "models/item.ts": MODEL_TS("one:item", ["name"]) });
    const reused = async (): Promise<[boolean, boolean]> => {
      const [result] = await buildMany({ dirs: [one], cache });
      assert.ok(result !== undefined);
      return [result.reused, result.lockChanged];
    };
    assert.deepEqual(await reused(), [false, true]);
    assert.deepEqual(await reused(), [false, false]);
    assert.deepEqual(await reused(), [true, false]);
    // A build with --rename or --retire is never reused nor recorded.
    writeFileSync(join(one, "models/item.ts"), MODEL_TS("one:item", ["title"]));
    const decisions = { renames: new Map([["one:item.name", "one:item.title"]]), retires: new Set<string>() };
    const [decided] = await buildMany({ dirs: [one], cache, decisions });
    assert.deepEqual([decided?.reused, decided?.lockChanged], [false, true]);
    assert.deepEqual(await reused(), [false, false]);
    assert.deepEqual(await reused(), [true, false]);
  });
});

test("a stamp whose module folder is gone, or a leftover of a stopped build, is removed by the next build; nothing else is", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const stamps = stampFolder(cache);
    assert.equal(stamps, join(cache, `v${String(STAMP_FORMAT)}`), "a folder per stamp format");
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") });
    const two = writeModule(join(dir, "two"), { "module.ts": MODULE_TS("two") });
    for (let i = 0; i < 2; i += 1) await buildMany({ dirs: [one, two], cache });
    const stampOne = `${sha256Hex(realpathSync(one))}.json`;
    assert.deepEqual(readdirSync(stamps).sort(), ["CACHEDIR.TAG", stampOne, `${sha256Hex(realpathSync(two))}.json`].sort());
    assert.match(readFileSync(join(stamps, "CACHEDIR.TAG"), "utf8"), /^Signature: 8a477f597d28d172789f06886806bc55\n/);
    const old = (Date.now() - 2 * 60 * 60 * 1000) / 1000;
    const file = (name: string, text: string, aged = false): string => {
      writeFileSync(join(stamps, name), text);
      if (aged) utimesSync(join(stamps, name), old, old);
      return name;
    };
    file(`${"a".repeat(64)}.json.1.abcd0123.tmp`, "{", true);
    const fresh = file(`${"b".repeat(64)}.json.1.abcd0123.tmp`, "{");
    // Not a name writeStamp writes: kept, however old.
    const foreign = file("foreign.tmp", "{", true);
    const unrelated = file("unrelated.txt", "kept\n");
    // A stamp over the 64 KB pruning reads, whose folder is gone: found from its start and removed.
    const gone = join(dir, "gone");
    file(`${sha256Hex(gone)}.json`, `{"format":${String(STAMP_FORMAT)},"dir":${JSON.stringify(gone)},"notes":["${"x".repeat(100_000)}"]}`);
    file(`${"d".repeat(64)}.json`, "{ not a stamp");
    // Another format's folder belongs to another SDK version: never touched.
    const other = join(cache, `v${String(STAMP_FORMAT + 1)}`);
    mkdirSync(other, { recursive: true });
    writeFileSync(join(other, "CACHEDIR.TAG"), readFileSync(join(stamps, "CACHEDIR.TAG")));
    writeFileSync(join(other, `${"c".repeat(64)}.json`), "{}");
    rmSync(two, { recursive: true, force: true });
    await buildMany({ dirs: [one], cache });
    assert.deepEqual(readdirSync(stamps).sort(), ["CACHEDIR.TAG", stampOne, fresh, foreign, unrelated].sort(), "a build may still be writing the fresh temporary file");
    assert.equal(readdirSync(other).length, 2);
    // A stamp folder without the tag is not one this code made: nothing in it is removed.
    rmSync(join(stamps, "CACHEDIR.TAG"), { force: true });
    const dead = file(`${sha256Hex(gone)}.json`, "{}");
    await buildMany({ dirs: [one], cache });
    assert.equal(existsSync(join(stamps, dead)), true);
    // No cache folder yet: nothing to prune, no warning.
    const warnings: string[] = [];
    pruneStamps(join(dir, "none"), (w) => warnings.push(w.message));
    assert.deepEqual(warnings, []);
  });
});

test("the tools include every JSON schema of spec/: a changed schema byte builds every module again", async () => {
  await withScratch(async (dir) => {
    const spec = join(dir, "spec");
    mkdirSync(spec, { recursive: true });
    for (const name of readdirSync(SPEC).filter((n) => n.endsWith(".schema.json"))) writeFileSync(join(spec, name), readFileSync(join(SPEC, name)));
    writeFileSync(join(spec, "notes.md"), "x\n");
    const limits = { depth: 64, nodes: 100_000 };
    const before = toolsHash(limits, undefined, spec);
    assert.equal(toolsHash(limits, undefined), before, "by default the SDK's schema/, the same schemas as spec/");
    writeFileSync(join(spec, "notes.md"), "y\n");
    assert.equal(toolsHash(limits, undefined, spec), before, "a file that is not a schema is not a tool");
    const schema = join(spec, "filter-ast.schema.json");
    writeFileSync(schema, `${readFileSync(schema, "utf8")} `);
    const changed = toolsHash(limits, undefined, spec);
    assert.notEqual(changed, before);
    writeFileSync(join(spec, "extra.schema.json"), "{}");
    assert.notEqual(toolsHash(limits, undefined, spec), changed, "a new schema too");
  });
});

test("a cache folder or a stamp another user could write to is not used (ZN-M123), and a link is not followed", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const [base] = examples(join(dir, "m"), join(dir, "parser.log"), ["base"]);
    assert.ok(base !== undefined);
    const warnings: BuildWarning[] = [];
    const reused = async (at: string = cache): Promise<boolean | undefined> => (await buildMany({ dirs: [base], cache: at, parser: COUNTING, frozen: true, onWarning: (w) => warnings.push(w) }))[0]?.reused;
    assert.equal(await reused(), false);
    assert.equal(await reused(), true);
    const warned = (pattern: RegExp): void => {
      assert.equal(warnings.length, 1, JSON.stringify(warnings));
      assert.equal(warnings[0]?.code, "ZN-M123");
      assert.match(warnings[0]?.message ?? "", pattern);
      warnings.length = 0;
    };
    const stamp = join(stampFolder(cache), `${sha256Hex(realpathSync(base))}.json`);
    const written = readFileSync(stamp, "utf8");
    for (const [folder, mode] of [
      [cache, 0o770],
      [stampFolder(cache), 0o702],
    ] as const) {
      chmodSync(folder, mode);
      assert.equal(await reused(), false);
      warned(/is writable by its group or others \(mode 7[07][02]\); it is not used and every module is built/);
      chmodSync(folder, 0o700);
      assert.equal(readFileSync(stamp, "utf8"), written, "nothing was written there");
      assert.equal(await reused(), true, "nor removed");
      assert.deepEqual(warnings, []);
    }
    // A stamp writable by others is a miss; the build replaces it with its own.
    chmodSync(stamp, 0o620);
    assert.equal(await reused(), false);
    warned(/the build cache entry .* is writable by its group or others \(mode 620\); the module is built/);
    assert.equal(await reused(), true);
    // A cache folder named through a link is not used.
    const link = join(dir, "link");
    symlinkSync(cache, link);
    assert.equal(await reused(link), false);
    warned(/is not a folder \(a link is not followed\)/);
  });
});

test("a reused module repeats the check of a stale copy of a dependency on its module path (ZN-M120)", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const m = join(dir, "m");
    const [base, contacts, sales] = examples(m, join(dir, "parser.log"), ["base", "contacts", "sales"]);
    assert.ok(base !== undefined && contacts !== undefined && sales !== undefined);
    // A copy of contacts elsewhere on the module path, its manifest no longer what contacts builds.
    const stale = join(dir, "stale");
    const copy = copyExample("contacts", stale);
    const manifest = join(copy, "dist/manifest.json");
    writeFileSync(manifest, readFileSync(manifest, "utf8").replace('"name": "contacts"', '"name": "contacts" '));
    const modulePath = [m, stale];
    const options = (dirs: readonly string[]): BuildManyOptions => ({ dirs, cache, parser: COUNTING, frozen: true, modulePath });
    assert.deepEqual((await buildMany(options([base, contacts]))).map((r) => r.reused), [false, false]);
    // Sales alone reads its dependencies' manifests (its logic is typed by them) from the module path:
    // contacts is not built in that run, so the copies are not compared.
    assert.deepEqual((await buildMany(options([sales]))).map((r) => r.reused), [false]);
    assert.deepEqual((await buildMany(options([sales]))).map((r) => r.reused), [true]);
    // With contacts in the run, every input of sales is as before, but the stale copy is refused as a
    // build without the cache refuses it.
    const refused = /ZN-M120: module contacts is built in this run at .*, but the module path of .*sales also holds .*stale\/contacts\/dist\/manifest\.json, which differs from it/;
    await assert.rejects(() => buildMany(options([base, contacts, sales])), refused);
    const { cache: _, ...uncached } = options([base, contacts, sales]);
    await assert.rejects(() => buildMany(uncached), refused);
  });
});

test("another copy of a dependency on the module path, named by --module-path or ZN_MODULE_PATH, builds the dependent again", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const m = join(dir, "m");
    const [, , sales] = examples(m, join(dir, "parser.log"), ["base", "contacts", "sales"]);
    assert.ok(sales !== undefined);
    // The default module path reads ZN_MODULE_PATH from this process's environment.
    const env = process.env as Record<string, string | undefined>;
    const saved = env["ZN_MODULE_PATH"];
    const reused = async (modulePath?: readonly string[]): Promise<boolean | undefined> =>
      (await buildMany({ dirs: [sales], cache, parser: COUNTING, frozen: true, ...(modulePath === undefined ? {} : { modulePath }) }))[0]?.reused;
    try {
      delete env["ZN_MODULE_PATH"];
      assert.equal(await reused(), false);
      assert.equal(await reused(), true);
      // A second, identical copy of contacts appears on ZN_MODULE_PATH: every copy is an input.
      const second = join(dir, "second");
      cpSync(join(m, "contacts"), join(second, "contacts"), { recursive: true });
      env["ZN_MODULE_PATH"] = second;
      assert.equal(await reused(), false);
      assert.equal(await reused(), true);
      delete env["ZN_MODULE_PATH"];
      assert.equal(await reused(), false, "and gone again");
      // --module-path to other copies of base and contacts, contacts' manifest different.
      const other = join(dir, "other");
      copyExample("base", other);
      const manifest = join(copyExample("contacts", other), "dist/manifest.json");
      writeFileSync(manifest, readFileSync(manifest, "utf8").replace('"name": "contacts"', '"name": "contacts" '));
      assert.equal(await reused([other]), false);
      assert.equal(await reused([other]), true);
      assert.equal(await reused(), false, "back to the default module path");
    } finally {
      if (saved === undefined) delete env["ZN_MODULE_PATH"];
      else env["ZN_MODULE_PATH"] = saved;
    }
  });
});

test("a module renamed in a changed folder drops the reuse of the modules reading the new name, in a second evaluation round", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const log = join(dir, "parser.log");
    const run = join(dir, "run");
    const ext = join(dir, "ext");
    const z = writeModule(join(ext, "z"), { "module.ts": MODULE_TS("z") });
    await buildMany({ dirs: [z] });
    const marker = { "parser-log.ts": `// ${log}\n` };
    const x = writeModule(join(run, "x"), { "module.ts": MODULE_TS("x"), ...marker });
    const y = writeModule(join(run, "y"), { "module.ts": MODULE_TS("y", ["z"]), ...marker });
    const w = writeModule(join(run, "w"), { "module.ts": MODULE_TS("w", ["y"]), ...marker });
    const build = async (): Promise<(readonly [string, boolean])[]> => (await buildMany({ dirs: [x, y, w], cache, parser: COUNTING, modulePath: [run, ext] })).map((r) => [r.manifest.module.name, r.reused] as const);
    for (let i = 0; i < 2; i += 1) await build();
    assert.deepEqual(await build(), [
      ["x", true],
      ["y", true],
      ["w", true],
    ]);
    const starts0 = starts(log);
    // x becomes module z: its stamp still names x, so y (reading z from ext/) and w are guessed reusable
    // and only x is evaluated first; its real name drops y, and so w, which are evaluated in a second round.
    writeFileSync(join(x, "module.ts"), MODULE_TS("z"));
    assert.deepEqual(await build(), [
      ["z", false],
      ["y", false],
      ["w", false],
    ]);
    assert.equal(starts(log) - starts0, 2, "two evaluation rounds");
  });
});

/** `main(argv)` with `env`, stdout and stderr captured. */
async function cli(argv: readonly string[], env: Readonly<Record<string, string | undefined>>): Promise<{ code: number; out: string; err: string }> {
  const err: string[] = [];
  const out: string[] = [];
  const code = await main(argv, { env, out: (text) => out.push(text), err: (text) => err.push(text) });
  return { code, out: out.join(""), err: err.join("") };
}

test("zn-build prints unchanged for a reused module, builds everything with --rebuild, and warns (ZN-M123) when the cache cannot be written", async () => {
  await withScratch(async (dir) => {
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") });
    const env = { ZN_BUILD_CACHE: join(dir, "cache") };
    const lines = async (argv: readonly string[], vars: Readonly<Record<string, string>> = env): Promise<string> => {
      const { code, out, err } = await cli(argv, vars);
      assert.equal(code, 0, err);
      // Only the lines naming a manifest written or left unchanged.
      return (out.match(/(?:wrote|unchanged) \S*dist\/manifest\.json[^\n]*\n/g) ?? []).join("");
    };
    assert.match(await lines([one]), /^wrote .*one\/dist\/manifest\.json, .*one\/dist\/sources\.json, .*one\/schema\.lock\.json\n$/);
    assert.match(await lines([one]), /^wrote .*one\/dist\/manifest\.json, .*one\/dist\/sources\.json\n$/);
    assert.match(await lines([one, "--frozen"]), /^unchanged .*one\/dist\/manifest\.json, .*one\/dist\/sources\.json\n$/);
    assert.match(await lines([one, "--frozen", "--rebuild"]), /^wrote .*one\/dist\/manifest\.json, .*one\/dist\/sources\.json\n$/);
    assert.match(await lines([one], { ZN_BUILD_CACHE: "off" }), /^wrote /);
    // A cache folder that cannot be made: the module is built, with a warning.
    const file = join(dir, "file");
    writeFileSync(file, "");
    const blocked = await cli([one], { ZN_BUILD_CACHE: join(file, "cache") });
    assert.equal(blocked.code, 0);
    assert.match(blocked.out, /wrote /);
    assert.match(blocked.err, /zn-build: ZN-M123: warning: the build cache folder .* could not be read \(ENOTDIR/);
    assert.equal(blocked.err.split("ZN-M123").length, 2, "one warning per build");
    // Settings out of range stop the build before anything runs.
    for (const [name, value] of [
      ["ZN_BUILD_SANDBOXES", "0"],
      ["ZN_BUILD_CHECK_BATCH_FOLDERS", "65"],
      ["ZN_BUILD_CHECK_BATCH_BYTES", "268435457"],
      ["ZN_BUILD_CHECK_MS", "999"],
      ["ZN_BUILD_CHECK_REQUEST_MS", "3600001"],
      ["ZN_BUILD_VIEW_MS", "99"],
      ["ZN_BUILD_VIEW_HEAP_MB", "4097"],
      ["ZN_BUILD_DATA_ROWS", "0"],
      ["ZN_BUILD_DATA_BYTES", "268435457"],
      ["ZN_BUILD_CHECK_MEMORY_MB", "132097"],
      ["ZN_BUILD_CHECK_FILE_MS", "60001"],
      ["ZN_BUILD_CHECK_MB_MS", "3600001"],
      ["ZN_BUILD_CHECK_ANSWER_BYTES", "1073741825"],
      ["ZN_BUILD_CACHE", "relative/cache"],
    ] as const) {
      const refused = await cli([one], { [name]: value });
      assert.equal(refused.code, 1, name);
      assert.match(refused.err, new RegExp(`zn-build: ZN-M122: ${name} is "${value}"`), name);
    }
  });
});

test("the typescript package is a tool by its manifest and its real path; a missing spec/ is a clear error", async () => {
  await withScratch(async (dir) => {
    const limits = { depth: 64, nodes: 100_000 };
    const manifest = '{"name":"typescript","version":"7.0.2"}\n';
    const [a, b] = [join(dir, "a", "typescript"), join(dir, "b", "typescript")];
    for (const at of [a, b]) {
      mkdirSync(at, { recursive: true });
      writeFileSync(join(at, "package.json"), manifest);
    }
    const before = toolsHash(limits, undefined, SPEC, a);
    assert.notEqual(toolsHash(limits, undefined, SPEC, b), before, "the same manifest bytes at another real path (another store entry)");
    const link = join(dir, "link");
    symlinkSync(a, link);
    assert.equal(toolsHash(limits, undefined, SPEC, link), before, "a link to the same folder is the same package");
    writeFileSync(join(a, "package.json"), manifest.replace("7.0.2", "7.0.3"));
    assert.notEqual(toolsHash(limits, undefined, SPEC, a), before, "and a changed manifest");
    assert.throws(
      () => toolsHash(limits, undefined, join(dir, "nowhere"), a),
      (error: unknown) => error instanceof Error && /^the JSON schemas the build checks every manifest against are missing: .*nowhere could not be read \(ENOENT/.test(error.message),
    );
  });
});

/** A stamp of `dir` that reads back (`readStamp`), with made-up hashes. */
function stampOf(dir: string): Stamp {
  const hex = "a".repeat(64);
  return { format: STAMP_FORMAT, dir, own: hex, deps: hex, name: "one", depends: [], reads: [], readManifests: false, outputs: { manifest: hex, logic: null, generators: null, lock: hex, sources: null, notice: null }, notes: [], warnings: [] };
}

test("a stamp folder without CACHEDIR.TAG is not pruned; writing a stamp tags it whenever the tag is missing", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const stamps = stampFolder(cache);
    // Made, but not tagged: a build stopped between the two.
    mkdirSync(stamps, { recursive: true, mode: 0o700 });
    const warnings: string[] = [];
    const warn = (w: BuildWarning): void => {
      warnings.push(w.message);
    };
    const gone = join(dir, "gone");
    const dead = join(stamps, `${sha256Hex(gone)}.json`);
    writeFileSync(dead, `${JSON.stringify(stampOf(gone))}\n`);
    pruneStamps(cache, warn);
    assert.equal(existsSync(dead), true, "an untagged folder is not pruned");
    assert.deepEqual(warnings, []);
    const one = realpathSync(writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") }));
    writeStamp(cache, stampOf(one), warn);
    assert.deepEqual(warnings, []);
    assert.match(readFileSync(join(stamps, "CACHEDIR.TAG"), "utf8"), /^Signature: 8a477f597d28d172789f06886806bc55\n/);
    pruneStamps(cache, warn);
    assert.deepEqual(readdirSync(stamps).sort(), ["CACHEDIR.TAG", `${sha256Hex(one)}.json`].sort(), "tagged now: the stamp of a gone folder goes");
    // A tag that is there is never written over, nor one a link names.
    const mine = "Signature: 8a477f597d28d172789f06886806bc55\n# kept as written\n";
    writeFileSync(join(stamps, "CACHEDIR.TAG"), mine);
    writeStamp(cache, stampOf(one), warn);
    assert.equal(readFileSync(join(stamps, "CACHEDIR.TAG"), "utf8"), mine);
    rmSync(join(stamps, "CACHEDIR.TAG"), { force: true });
    const target = join(dir, "target");
    symlinkSync(target, join(stamps, "CACHEDIR.TAG"));
    writeStamp(cache, stampOf(one), warn);
    assert.equal(existsSync(target), false, "nothing written through the link");
    assert.deepEqual(warnings, [`the build cache tag ${join(stamps, "CACHEDIR.TAG")} is a link, which is not followed; the stamp is written, but the stamps there are not pruned`]);
    warnings.length = 0;
    assert.deepEqual(readStamp(cache, one, warn), stampOf(one), "the stamp is written all the same");
  });
});

test("a stamp folder replaced by a link after the cache was checked gets no stamp; a stamp that is a link or a FIFO is a miss", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    mkdirSync(cache, { recursive: true, mode: 0o700 });
    const elsewhere = join(dir, "elsewhere");
    mkdirSync(elsewhere, { recursive: true, mode: 0o700 });
    symlinkSync(elsewhere, stampFolder(cache));
    const warnings: string[] = [];
    const warn = (w: BuildWarning): void => {
      warnings.push(w.message);
    };
    const one = realpathSync(writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") }));
    writeStamp(cache, stampOf(one), warn);
    assert.deepEqual(readdirSync(elsewhere), [], "nothing written through the link, not even the tag");
    assert.equal(warnings.length, 1);
    assert.match(warnings[0] ?? "", /the build cache folder .*v\d+ is not a folder \(a link is not followed\); no stamp is written there/);
    warnings.length = 0;
    rmSync(stampFolder(cache), { force: true });
    // A stamp file named through a link: a miss, never read through it.
    writeStamp(cache, stampOf(one), warn);
    const stamp = join(stampFolder(cache), `${sha256Hex(one)}.json`);
    assert.deepEqual(readStamp(cache, one, warn), stampOf(one));
    const real = join(elsewhere, "stamp.json");
    writeFileSync(real, readFileSync(stamp, "utf8"), { mode: 0o600 });
    rmSync(stamp, { force: true });
    symlinkSync(real, stamp);
    assert.equal(readStamp(cache, one, warn), undefined);
    assert.deepEqual(warnings.length, 1);
    assert.match(warnings[0] ?? "", /the build cache entry .* is a link, which is not followed; the module is built/);
    warnings.length = 0;
    // A FIFO is refused at once, never waited on for a writer.
    rmSync(stamp, { force: true });
    execFileSync("mkfifo", ["-m", "600", stamp], { encoding: "utf8" });
    assert.equal(readStamp(cache, one, warn), undefined);
    assert.match(warnings[0] ?? "", /the build cache entry .* is not a regular file; the module is built/);
    // Pruning reads it without waiting either; with no writer it reads as no stamp and goes.
    writeFileSync(join(stampFolder(cache), "CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n");
    pruneStamps(cache, warn);
    assert.equal(existsSync(stamp), false);
  });
});

test("pruning reads only the tag's signature, from a regular file it opened without following a link or waiting on a FIFO", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const stamps = stampFolder(cache);
    mkdirSync(stamps, { recursive: true, mode: 0o700 });
    const tagPath = join(stamps, "CACHEDIR.TAG");
    const gone = join(dir, "gone");
    const dead = join(stamps, `${sha256Hex(gone)}.json`);
    const warnings: string[] = [];
    const warn = (w: BuildWarning): void => {
      warnings.push(w.message);
    };
    /** Prunes with the tag `make` leaves and returns the warnings; the dead stamp must survive. */
    const pruned = (make: () => void): string[] => {
      rmSync(tagPath, { force: true });
      make();
      writeFileSync(dead, `${JSON.stringify(stampOf(gone))}\n`);
      warnings.length = 0;
      pruneStamps(cache, warn);
      assert.equal(existsSync(dead), true, "nothing pruned under a tag that is not one");
      return [...warnings];
    };
    const notPruned = (why: string): string => `the build cache tag ${tagPath} ${why}; the stamps there are not pruned`;
    // A FIFO: refused at once, never waited on for a writer.
    assert.deepEqual(pruned(() => execFileSync("mkfifo", ["-m", "600", tagPath], { encoding: "utf8" })), [notPruned("is not a regular file")]);
    // A link, dangling or not, is never followed.
    assert.deepEqual(pruned(() => symlinkSync(join(dir, "nowhere"), tagPath)), [notPruned("is a link, which is not followed")]);
    const big = join(dir, "big");
    writeFileSync(big, `Signature: 8a477f597d28d172789f06886806bc55\n${"x".repeat(1 << 20)}`);
    assert.deepEqual(pruned(() => symlinkSync(big, tagPath)), [notPruned("is a link, which is not followed")]);
    // A file without the signature.
    assert.deepEqual(pruned(() => writeFileSync(tagPath, "Signature: 0000\n")), [notPruned("does not start with the cache folder signature")]);
    assert.deepEqual(pruned(() => writeFileSync(tagPath, "")), [notPruned("does not start with the cache folder signature")]);
    // A big tag is read only as far as the signature, and prunes.
    rmSync(tagPath, { force: true });
    writeFileSync(tagPath, readFileSync(big, "utf8"));
    warnings.length = 0;
    pruneStamps(cache, warn);
    assert.deepEqual(warnings, []);
    assert.equal(existsSync(dead), false);
    // A temporary stamp is a new file: one planted at its name is never written through (`writeEntry`).
    assert.ok(readFileSync(new URL("../src/stamp.ts", import.meta.url).pathname, "utf8").includes('writeFileSync(temporary, text, { mode: 0o600, flag: "wx" })'));
  });
});

test("a data check stamp names its set of folders, and its key the settings and inputs; a foreign or broken one is a miss; old ones are pruned (#779)", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const warnings: string[] = [];
    const warn = (w: BuildWarning): void => {
      warnings.push(`${w.code}: ${w.message}`);
    };
    const one = join(dir, "one");
    const two = join(dir, "two");
    const settings = ["ZN_BUILD_SANDBOX_MS 60000"];
    const stamps = dataCheckCache(cache, [two, one], settings, warn);
    assert.ok(stamps !== undefined);
    assert.equal(stamps.hit("a"), false, "no stamp yet");
    stamps.passed("a");
    assert.equal(stamps.hit("a"), true);
    assert.equal(stamps.hit("b"), false, "other inputs");
    // The set is the folders' set: their order does not matter, another folder does.
    assert.equal(dataCheckCache(cache, [one, two], settings, warn)?.hit("a"), true);
    assert.equal(dataCheckCache(cache, [one], settings, warn)?.hit("a"), false);
    assert.equal(dataCheckCache(cache, [one, two], ["ZN_BUILD_SANDBOX_MS 60001"], warn)?.hit("a"), false, "another setting");
    const [name] = readdirSync(stampFolder(cache)).filter((n) => n.startsWith("data-"));
    assert.ok(name !== undefined);
    assert.equal(name, `data-${sha256Hex([one, two].sort().join("\0"))}.json`);
    const path = join(stampFolder(cache), name);
    // A broken stamp, or one of another format, is a miss.
    const good = readFileSync(path, "utf8");
    writeFileSync(path, "{ not json");
    assert.equal(stamps.hit("a"), false);
    writeFileSync(path, good.replace(`"format":${String(STAMP_FORMAT)}`, `"format":${String(STAMP_FORMAT + 1)}`));
    assert.equal(stamps.hit("a"), false);
    // One another user could write to is a miss with a warning (ZN-M123), and a later clean check replaces it.
    writeFileSync(path, good);
    chmodSync(path, 0o666);
    assert.equal(stamps.hit("a"), false);
    assert.match(warnings.join("\n"), /ZN-M123: the build cache entry .*data-.* is writable by its group or others .*; the data check runs/);
    stamps.passed("a");
    assert.equal(stamps.hit("a"), true);
    // A check that finds something removes the stamp: nothing clean is left to skip on.
    stamps.failed();
    assert.equal(stamps.hit("a"), false);
    assert.equal(existsSync(path), false);
    stamps.failed();
    stamps.passed("a");
    // A cache folder another user could write to is not used at all (the build warned about it already).
    chmodSync(cache, 0o777);
    assert.equal(dataCheckCache(cache, [one, two], settings, warn), undefined);
    chmodSync(cache, 0o700);
    // Pruning: a data stamp no clean check wrote for DATA_STAMP_MS goes, a newer one and its leftovers' rules hold.
    const leftover = `data-${"e".repeat(64)}.json.1.abcd0123.tmp`;
    writeFileSync(join(stampFolder(cache), leftover), "{");
    const old = (Date.now() - DATA_STAMP_MS - 60_000) / 1000;
    const stale = `data-${"f".repeat(64)}.json`;
    writeFileSync(join(stampFolder(cache), stale), good);
    utimesSync(join(stampFolder(cache), stale), old, old);
    utimesSync(join(stampFolder(cache), leftover), old, old);
    pruneStamps(cache, warn);
    const left = readdirSync(stampFolder(cache));
    assert.equal(left.includes(stale), false, "the old data stamp is pruned");
    assert.equal(left.includes(leftover), false, "and a leftover of a stopped write");
    assert.equal(left.includes(name), true, "the fresh one is kept");
  });
});
