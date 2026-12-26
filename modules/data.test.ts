// Facts about the shipped data of modules/ that no general check knows. The shipped data itself is checked by
// zn-build's data check (packages/sdk/src/data-check.ts) on every build of modules/, which fails on a finding.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

// ── Module base: one base unit per unit category (SDK-12) ──

interface UnitValues {
  readonly category: { readonly $key: string };
  readonly factor: string;
  readonly base?: boolean;
}

test("base ships exactly one base unit per unit category, with the factor 1", () => {
  const read = <V>(file: string): { records: { key: string; values: V }[] } => JSON.parse(readFileSync(join(import.meta.dirname, "base", "data", file), "utf8")) as never;
  const categories = read<object>("unit_category.json").records.map((r) => `base.${r.key}`);
  const units = read<UnitValues>("unit.json").records;
  for (const category of categories) {
    const bases = units.filter((u) => u.values.category.$key === category && u.values.base === true);
    assert.equal(bases.length, 1, `${category} has ${String(bases.length)} base units`);
    assert.equal(bases[0]?.values.factor, "1", `the base unit of ${category}`);
  }
  // Every unit belongs to a shipped category, so no base unit sits outside the loop above.
  for (const unit of units) assert.ok(categories.includes(unit.values.category.$key), unit.key);
});
