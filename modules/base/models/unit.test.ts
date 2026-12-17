import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf, computeOf } from "@znova/sdk/testing";

import { Unit } from "./unit.ts";

test("unit factors are above zero", () => {
  const positive = checkOf(Unit, "factor_positive");
  for (const factor of ["1", "0.000001", "1609.344", null]) assert.equal(positive({ factor }), true, String(factor));
  for (const factor of ["0", "-0.5", "0.000000000000"]) assert.equal(positive({ factor }), `The factor ${factor} is not above zero`);
});

test("unit decimals stay from 0 to 6", () => {
  const range = checkOf(Unit, "decimals_range");
  assert.equal(range({ decimals: 6n }), true);
  assert.equal(range({ decimals: -1n }), "-1 decimals is outside 0 to 6");
});

// ── One base unit per category (SDK-12) ──

test("base_of holds the category of a base unit only, so the unique index allows one base unit per category", () => {
  const baseOf = computeOf(Unit, "base_of");
  // Two base units of one category get the same key, so the second collides on base_unique ...
  assert.deepEqual(baseOf({ base: true, category: { id: 3n } }), { id: 3n });
  assert.deepEqual(baseOf({ base: true, category: { id: 3n } }), baseOf({ base: true, category: { id: 3n } }));
  // ... the base unit of another category has its own key ...
  assert.deepEqual(baseOf({ base: true, category: { id: 2n } }), { id: 2n });
  // ... and any number of other units leave it empty (unique indexes keep NULLS DISTINCT).
  for (const base of [false, null]) assert.equal(baseOf({ base, category: { id: 3n } }), null, String(base));
});

test("a base unit has the factor 1; other units may have any factor above zero, 1 too", () => {
  const factor = checkOf(Unit, "base_factor");
  for (const f of ["1", "1.000000000000"]) assert.equal(factor({ base: true, factor: f }), true, f);
  for (const base of [false, null]) for (const f of ["1", "12", null]) assert.equal(factor({ base, factor: f }), true, `${String(base)} ${String(f)}`);
  assert.equal(factor({ base: true, factor: "1000" }), "A base unit has the factor 1, not 1000");
  assert.equal(factor({ base: true, factor: "0.999999999999" }), "A base unit has the factor 1, not 0.999999999999");
  assert.equal(factor({ base: true, factor: null }), "A base unit has the factor 1, not none");
});
