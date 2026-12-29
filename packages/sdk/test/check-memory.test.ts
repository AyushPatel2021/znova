// Ordinary module sizes pass the check of today, always and never at its default bounds, all of them (#920):
// the parser and its compiler are bounded by the memory they use (`ZN_BUILD_CHECK_MEMORY_MB`), not by an address
// space that V8 and Go fill with reservations, and its time bounds grow with the batch's files and bytes
// (`ZN_BUILD_CHECK_FILE_MS`, `ZN_BUILD_CHECK_MB_MS`). Under the old limits, 250 models of 30 fields and a batch of 16
// modules of 14 models were refused as out of memory, and 500 models (or 20,000 one-line files) missed the deadline
// for their syntax trees on a loaded machine: the compiler placed each opened file in a project, a cost that grew
// with the square of the files. Any refusal fails these tests: no bound is raised here.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { checkFolders } from "../src/shadow.ts";

import { withScratch, writeModule } from "./helpers.ts";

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
