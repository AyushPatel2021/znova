// Ordinary module sizes pass the check of today, always and never at its default bounds (#920): the parser
// and its compiler are bounded by the memory they use (`ZN_BUILD_CHECK_MEMORY_MB`), not by an address space
// that V8 and Go fill with reservations. Under the old limit, 250 models of 30 fields and a batch of 16
// modules of 14 models were refused as out of memory while 500 models passed. The time bounds are far off here:
// they are not what these tests are about, and a loaded machine can take more than the default 10 s for the
// syntax trees of 500 files (`ZN_BUILD_CHECK_REQUEST_MS`, an operator setting).

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { checkFolders } from "../src/shadow.ts";

/** Far-off time bounds; the memory limit is the default. */
const BOUNDS = { timeoutMs: 600_000, requestMs: 600_000 } as const;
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

/** Every folder of `dirs` read clean by the check at its default memory limit: one result each, with every file hashed. */
async function passes(dirs: readonly string[], files: number): Promise<void> {
  const results = await checkFolders(dirs, BOUNDS);
  assert.equal(results.length, dirs.length);
  for (const result of results) {
    assert.equal(result.unreadable.size, 0);
    assert.equal(result.hashes.size, files);
  }
}

test("one module of 250 models of 30 fields passes the check at its default memory limit", async () => {
  await withScratch(async (dir) => passes([generated(dir, "big", 250)], 251));
});

test("one module of 500 models of 30 fields passes the check at its default memory limit", async () => {
  await withScratch(async (dir) => passes([generated(dir, "big", 500)], 501));
});

test("a batch of 16 modules of 14 models of 30 fields passes the check at its default memory limit", async () => {
  await withScratch(async (dir) => passes(Array.from({ length: 16 }, (_, m) => generated(dir, `big${String(m)}`, 14)), 15));
});
