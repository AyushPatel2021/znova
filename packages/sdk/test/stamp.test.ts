// The build cache (`stamp.ts`): a module is reused only when every input of its build is as at its last
// build and its files are what that build wrote; anything changed, stale or forged builds it again.

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";

import { type BuildManyOptions, type BuildResult, buildMany } from "../src/build.ts";
import { main } from "../src/cli/build.ts";
import { pruneStamps, treeHash } from "../src/stamp.ts";
import { copyExample, MODEL_TS, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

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
    assert.match(readFileSync(join(sales, "dist/logic.js"), "utf8"), /"rank"/);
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
    // Broken stamps are misses, and are replaced.
    const entries = (): string[] => readdirSync(cache).filter((name) => name.endsWith(".json"));
    assert.equal(entries().length, 2);
    for (const name of entries()) writeFileSync(join(cache, name), "{ not json");
    assert.deepEqual(await reused([base, contacts]), [false, false]);
    assert.deepEqual(await reused([base, contacts]), [true, true]);
    // A stamp copied to another folder's place names another folder: a miss.
    const stampOf = (folder: string): string => {
      const found = entries().find((name) => (JSON.parse(readFileSync(join(cache, name), "utf8")) as { dir: string }).dir.endsWith(`/${folder}`));
      assert.ok(found !== undefined, folder);
      return join(cache, found);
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

test("a stamp whose module folder is gone, or a leftover of a stopped build, is removed by the next build", async () => {
  await withScratch(async (dir) => {
    const cache = join(dir, "cache");
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") });
    const two = writeModule(join(dir, "two"), { "module.ts": MODULE_TS("two") });
    for (let i = 0; i < 2; i += 1) await buildMany({ dirs: [one, two], cache });
    assert.equal(readdirSync(cache).length, 2);
    const leftover = join(cache, `${"a".repeat(64)}.json.1.abcd.tmp`);
    const fresh = join(cache, `${"b".repeat(64)}.json.1.abcd.tmp`);
    writeFileSync(leftover, "{");
    writeFileSync(fresh, "{");
    const old = (Date.now() - 2 * 60 * 60 * 1000) / 1000;
    utimesSync(leftover, old, old);
    writeFileSync(join(cache, "unrelated.txt"), "kept\n");
    rmSync(two, { recursive: true, force: true });
    await buildMany({ dirs: [one], cache });
    assert.deepEqual(readdirSync(cache).sort().length, 3, "one stamp, the fresh temporary file and the unrelated file");
    assert.equal(existsSync(leftover), false);
    assert.equal(existsSync(fresh), true, "a build may still be writing it");
    assert.equal(existsSync(join(cache, "unrelated.txt")), true);
    // No cache folder yet: nothing to prune, no warning.
    const warnings: string[] = [];
    pruneStamps(join(dir, "none"), (w) => warnings.push(w.message));
    assert.deepEqual(warnings, []);
  });
});

/** `main(argv)` with `env`, stdout and stderr captured. */
async function cli(argv: readonly string[], env: Readonly<Record<string, string | undefined>>): Promise<{ code: number; out: string; err: string }> {
  const err: string[] = [];
  const out: string[] = [];
  const realErr = process.stderr.write;
  const realOut = process.stdout.write;
  process.stderr.write = ((chunk: string) => (err.push(String(chunk)), true)) as typeof process.stderr.write;
  process.stdout.write = ((chunk: string) => (out.push(String(chunk)), true)) as typeof process.stdout.write;
  try {
    return { code: await main(argv, { env }), out: out.join(""), err: err.join("") };
  } finally {
    process.stderr.write = realErr;
    process.stdout.write = realOut;
  }
}

test("zn-build prints unchanged for a reused module, builds everything with --rebuild, and warns (ZN-M123) when the cache cannot be written", async () => {
  await withScratch(async (dir) => {
    const one = writeModule(join(dir, "one"), { "module.ts": MODULE_TS("one") });
    const env = { ZN_BUILD_CACHE: join(dir, "cache") };
    const lines = async (argv: readonly string[], vars: Readonly<Record<string, string>> = env): Promise<string> => {
      const { code, out, err } = await cli(argv, vars);
      assert.equal(code, 0, err);
      // Only the build's lines: the test runner reports through stdout too.
      return (out.match(/(?:wrote|unchanged) \S*dist\/manifest\.json[^\n]*\n/g) ?? []).join("");
    };
    assert.match(await lines([one]), /^wrote .*one\/dist\/manifest\.json, .*one\/schema\.lock\.json\n$/);
    assert.match(await lines([one]), /^wrote .*one\/dist\/manifest\.json\n$/);
    assert.match(await lines([one, "--frozen"]), /^unchanged .*one\/dist\/manifest\.json\n$/);
    assert.match(await lines([one, "--frozen", "--rebuild"]), /^wrote .*one\/dist\/manifest\.json\n$/);
    assert.match(await lines([one], { ZN_BUILD_CACHE: "off" }), /^wrote /);
    // A cache folder that cannot be made: the module is built, with a warning.
    const file = join(dir, "file");
    writeFileSync(file, "");
    const blocked = await cli([one], { ZN_BUILD_CACHE: join(file, "cache") });
    assert.equal(blocked.code, 0);
    assert.match(blocked.out, /wrote /);
    assert.match(blocked.err, /zn-build: ZN-M123: warning: the build cache entry .* could not be read \(ENOTDIR/);
    assert.equal(blocked.err.split("ZN-M123").length, 2, "one warning per build");
    // Settings out of range stop the build before anything runs.
    for (const [name, value] of [
      ["ZN_BUILD_SANDBOXES", "0"],
      ["ZN_BUILD_CHECK_BATCH_FOLDERS", "65"],
      ["ZN_BUILD_CHECK_BATCH_BYTES", "268435457"],
      ["ZN_BUILD_CACHE", "relative/cache"],
    ] as const) {
      const refused = await cli([one], { [name]: value });
      assert.equal(refused.code, 1, name);
      assert.match(refused.err, new RegExp(`zn-build: ZN-M122: ${name} is "${value}"`), name);
    }
  });
});
