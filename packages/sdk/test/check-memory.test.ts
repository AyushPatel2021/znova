// Ordinary module sizes pass the check of today, always and never at its default bounds, all of them (#920):
// the parser and its compiler are bounded by the memory they use (`ZN_BUILD_CHECK_MEMORY_MB`), not by an address
// space that V8 and Go fill with reservations, and its time bounds grow with the batch's files and bytes
// (`ZN_BUILD_CHECK_FILE_MS`, `ZN_BUILD_CHECK_MB_MS`). Under the old limits, 250 models of 30 fields and a batch of 16
// modules of 14 models were refused as out of memory, and 500 models (or 20,000 one-line files) missed the deadline
// for their syntax trees on a loaded machine: the compiler placed each opened file in a project, a cost that grew
// with the square of the files. Any refusal fails these tests: no bound is raised here. The parser's answer is bounded
// by the folder's files and source too (#921): a module of over 45,000 declared keys, whose source positions came to
// more than the fixed 4 MiB the answer had, builds whole.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { readFileSync } from "node:fs";

import { compactPositions } from "../src/positions.ts";
import { checkFolders, readFolders, SHADOW_OUTPUT_BYTES } from "../src/shadow.ts";

import { build, withScratch, writeModule } from "./helpers.ts";

/** One field of each kind a model commonly has, cycled over its 30 fields. */
const KINDS: readonly ((i: number) => string)[] = [
  (i) => `f.string("Field ${String(i)}").help("A text value ${String(i)}").pii(false).max(200)`,
  (i) => `f.int("Count ${String(i)}").help("A whole number ${String(i)}")`,
  (i) => `f.date("Date ${String(i)}").help("A date ${String(i)}").pii(false)`,
  (i) => `f.bool("Flag ${String(i)}").help("A flag ${String(i)}")`,
  (i) => `f.enum("Kind ${String(i)}", { a: "A", b: "B", c: "C" }).help("A choice ${String(i)}").default("a")`,
  (i) => `f.richText("Notes ${String(i)}").help("Long text ${String(i)}").pii(false)`,
];

/** A module folder `name` under `dir` of `models` model files of 30 fields each, one model per file. */
function generated(dir: string, name: string, models: number): string {
  const files: Record<string, string> = {
    "module.ts": `import { defineModule } from "@znova/sdk";\n\nexport default defineModule({ name: "${name}", version: "0.1.0", framework: "^0.1", label: "${name}", summary: "A generated module", depends: [] });\n`,
  };
  for (let k = 0; k < models; k += 1) {
    const fields = Array.from({ length: 30 }, (_, i) => `    field_${String(i)}: ${KINDS[i % KINDS.length]?.(i) ?? ""},`).join("\n");
    files[`models/item_${String(k)}.ts`] = `import { f, model } from "@znova/sdk";\n\nexport const Item${String(k)} = model("${name}:item_${String(k)}", {\n  label: "Item ${String(k)}",\n  help: "A generated record ${String(k)}",\n  display: "field_0",\n\n  fields: {\n${fields}\n  },\n});\n`;
  }
  return writeModule(join(dir, name), files);
}

/** Every folder of `dirs` read clean by the check at its default bounds: one result each, with every file hashed. */
async function passes(dirs: readonly string[], files: number): Promise<void> {
  const results = await checkFolders(dirs);
  assert.equal(results.length, dirs.length);
  for (const result of results) {
    assert.equal(result.unreadable.size, 0);
    assert.equal(result.hashes.size, files);
  }
}

test("one module of 250 models of 30 fields passes the check at its default bounds", async () => {
  await withScratch(async (dir) => passes([generated(dir, "big", 250)], 251));
});

test("one module of 500 models of 30 fields passes the check at its default bounds", async () => {
  await withScratch(async (dir) => passes([generated(dir, "big", 500)], 501));
});

test("a batch of 16 modules of 14 models of 30 fields passes the check at its default bounds", async () => {
  await withScratch(async (dir) => passes(Array.from({ length: 16 }, (_, m) => generated(dir, `big${String(m)}`, 14)), 15));
});

// 5,000 files: the quadratic path of before took 44 s for 1,000 at load 9, past every default bound, so a regression
// still fails clearly, in a fraction of the time 20,000 took.
test("one module of 5,000 one-line files passes the check at its default bounds", async () => {
  await withScratch(async (dir) => {
    const files: Record<string, string> = {
      "module.ts": `import { defineModule } from "@znova/sdk";\n\nexport default defineModule({ name: "tiny", version: "0.1.0", framework: "^0.1", label: "tiny", summary: "A generated module", depends: [] });\n`,
    };
    for (let k = 0; k < 5_000; k += 1) files[`lib/t_${String(k)}.ts`] = `export const t${String(k)} = ${String(k)};\n`;
    await passes([writeModule(join(dir, "tiny"), files)], 5_001);
  });
});

test("one module of 500 models of 30 fields and 30 checks (63,000 declared keys) builds on its share of the answer bound alone, its source positions in the dist", async () => {
  await withScratch(async (dir) => {
    const files: Record<string, string> = {
      "module.ts": `import { defineModule } from "@znova/sdk";\n\nexport default defineModule({ name: "keys", version: "0.1.0", framework: "^0.1", label: "keys", summary: "A generated module", depends: [] });\n`,
    };
    for (let k = 0; k < 500; k += 1) {
      const fields = Array.from({ length: 30 }, (_, i) => `    field_${String(i)}: f.string("Field ${String(i)}").help("A text value ${String(i)}").pii(false).max(200),`).join("\n");
      const checks = Array.from({ length: 30 }, (_, i) => `    unique_${String(i)}: { unique: ["field_${String(i)}"], message: "Field ${String(i)} is unique" },`).join("\n");
      files[`models/item_${String(k)}.ts`] =
        `import { f, model } from "@znova/sdk";\n\nexport const Item${String(k)} = model("keys:item_${String(k)}", {\n  label: "Item ${String(k)}",\n  help: "A generated record ${String(k)}",\n  display: "field_0",\n\n  fields: {\n${fields}\n  },\n\n  checks: {\n${checks}\n  },\n});\n`;
    }
    const root = writeModule(join(dir, "keys"), files);
    // The positions in the plain form of before would not fit the old fixed cap; in the compact form they take a
    // fraction of it. Read, and built below, at a base of 0: the folder's share alone, so the bound that holds them
    // is the one that grows with the folder (the compact form alone would fit the old 4 MiB too).
    const [read] = await readFolders([new Map(Object.entries(files))], { answerBytes: 0 });
    const found = read?.positions.found ?? [];
    const count = found.reduce((all, [, positions]) => all + positions.length, 0);
    assert.ok(count > 45_000, String(count));
    const plain = new TextEncoder().encode(JSON.stringify(found)).length;
    const compact = new TextEncoder().encode(JSON.stringify(compactPositions(found))).length;
    assert.ok(plain > SHADOW_OUTPUT_BYTES, `the plain form: ${String(plain)} bytes`);
    assert.ok(compact * 2 < plain, `the compact form: ${String(compact)} bytes against ${String(plain)}`);
    // The build writes the positions to the dist: over 45,000 pointers, every field of every model.
    await build({ dir: root, checkAnswerBytes: 0 });
    const { at } = JSON.parse(readFileSync(join(root, "dist/sources.json"), "utf8")) as { readonly at: Record<string, unknown> };
    const pointers = Object.keys(at);
    assert.ok(pointers.length > 45_000, String(pointers.length));
    assert.equal(pointers.filter((pointer) => /^\/models\/\d+\/fields\/\d+$/.test(pointer)).length, 500 * 30);
  });
});
