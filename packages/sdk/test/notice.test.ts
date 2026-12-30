// The licence notice of the SDK code in a built module (`notice.ts`): the bundle's opening comment and `dist/NOTICE`,
// only where the bundle holds SDK code, from the SDK's own NOTICE, on the bundle's first line so no position moves.

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import type { BuildResult } from "../src/build.ts";
import { LOGIC_FILE } from "../src/manifest.ts";
import { holdsSdkCode, NOTICE_FILE, SDK_CODE_COMMENT, SDK_NOTICE } from "../src/notice.ts";
import { build, MODEL_TS, MODULE_TS, readJson, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

const WITH_LIBRARY = 'import { add } from "@znova/sdk/decimal";\nexport function total(a: string): string {\n  return add(a, "1");\n}\n';
const PLAIN = "export function total(a: string): string {\n  return a;\n}\n";
const OWN_NOTICE = "Shipped data of another owner.\n";

function crm(dir: string, files: Record<string, string>): string {
  return writeModule(join(dir, "crm"), { "module.ts": MODULE_TS("crm"), "models/lead.ts": MODEL_TS("crm:lead", ["name"]), ...files });
}

const bundleOf = (root: string): string => readFileSync(join(root, LOGIC_FILE), "utf8");

/** Asserts that `result` wrote no notice and none is left on disk. */
function noNotice(root: string, result: BuildResult): void {
  assert.equal(result.noticePath, undefined);
  assert.equal(existsSync(join(root, NOTICE_FILE)), false);
}

test("a bundle with SDK code opens with the comment, and dist/NOTICE carries the SDK's notice whole", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir, { "logic/lead.ts": WITH_LIBRARY, NOTICE: OWN_NOTICE });
    const result = await build({ dir: root });
    const text = bundleOf(root);
    assert.equal(SDK_CODE_COMMENT.trim(), "/* Contains code from @znova/sdk, Apache-2.0, see NOTICE */");
    assert.ok(text.startsWith(`${SDK_CODE_COMMENT}const __znHardener = `), text.slice(0, 120));
    assert.equal(text.split(SDK_CODE_COMMENT).length, 2, "once");
    assert.equal(result.manifest.logic?.files[0]?.line, 1, "the comment takes no line of its own");
    assert.equal(result.noticePath, join(root, NOTICE_FILE));
    const notice = readFileSync(join(root, NOTICE_FILE), "utf8");
    assert.ok(notice.endsWith(`\n----\n\n${readFileSync(SDK_NOTICE, "utf8")}`), "the SDK's notice, unchanged, ends the file");
    assert.match(notice, /covers that code only/);
    assert.equal(readFileSync(join(root, "NOTICE"), "utf8"), OWN_NOTICE, "the module's own notice is not touched");
  });
});

test("the comment is outside every function, so no function's text holds it", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir, { "logic/lead.ts": WITH_LIBRARY });
    await build({ dir: root });
    const bundle = (await import(`data:text/javascript,${encodeURIComponent(bundleOf(root))}`)) as { total: (a: string) => string };
    assert.equal(bundle.total("1.5"), "2.5");
    assert.equal(bundle.total.toString().includes("Apache"), false);
  });
});

test("a module without logic, or whose bundle is its own files only, gets no notice, and a build removes one left before", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir, { "logic/lead.ts": WITH_LIBRARY });
    assert.ok((await build({ dir: root })).noticePath !== undefined);
    writeFileSync(join(root, "logic/lead.ts"), PLAIN);
    const plain = await build({ dir: root });
    assert.deepEqual(plain.manifest.logic?.files, [{ path: "logic/lead.ts", line: 1 }]);
    assert.ok(bundleOf(root).startsWith("export function total("), "its own first line opens the bundle");
    noNotice(root, plain);
    writeFileSync(join(root, "logic/lead.ts"), WITH_LIBRARY);
    assert.ok((await build({ dir: root })).noticePath !== undefined);
    rmSync(join(root, "logic"), { recursive: true, force: true });
    const none = await build({ dir: root });
    assert.equal(none.logicPath, undefined);
    noNotice(root, none);
  });
});

test("a reused module reports its notice, and one edited or removed by hand is written again", async () => {
  await withScratch(async (dir) => {
    const root = crm(dir, { "logic/lead.ts": WITH_LIBRARY });
    const cache = join(dir, "cache");
    // The first build writes schema.lock.json, so only the second leaves a stamp to reuse.
    for (let i = 0; i < 2; i += 1) await build({ dir: root, cache });
    const path = join(root, NOTICE_FILE);
    const first = readFileSync(path, "utf8");
    const again = await build({ dir: root, cache });
    assert.equal(again.reused, true);
    assert.equal(again.noticePath, path);
    for (const spoil of [() => writeFileSync(path, "edited\n"), () => rmSync(path, { force: true })]) {
      spoil();
      assert.equal((await build({ dir: root, cache })).reused, false);
      assert.equal(readFileSync(path, "utf8"), first);
    }
  });
});

test("every committed dist has the comment and the notice exactly when its bundle holds SDK code", () => {
  const under = (folder: string): string[] => readdirSync(folder).map((name) => join(folder, name));
  const roots = [...under(join(SPEC, "examples")), ...under(join(REPO, "modules")), ...under(join(SPEC, "upgrade/fixture")).flatMap(under)];
  const built = roots.filter((root) => existsSync(join(root, "dist/manifest.json")));
  const holding = built.filter((root) => {
    const manifest = readJson(join(root, "dist/manifest.json")) as { logic?: { files: { path: string }[] } };
    const holds = holdsSdkCode(manifest.logic?.files ?? []);
    assert.equal(existsSync(join(root, NOTICE_FILE)), holds, `${root}: ${NOTICE_FILE}`);
    if (manifest.logic !== undefined) assert.equal(bundleOf(root).startsWith(SDK_CODE_COMMENT), holds, `${root}: the comment`);
    if (holds) assert.ok(readFileSync(join(root, NOTICE_FILE), "utf8").endsWith(readFileSync(SDK_NOTICE, "utf8")), `${root}: ${NOTICE_FILE} is stale`);
    return holds;
  });
  assert.ok(holding.length > 1 && holding.length < built.length, "both kinds are committed");
});
