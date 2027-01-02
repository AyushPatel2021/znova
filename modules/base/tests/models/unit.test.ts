import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf, computeOf } from "@znova/sdk/testing";

import { Unit } from "../../models/unit.ts";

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
  assert.deepEqual(baseOf({ base: true, category: { id: 3n }, factor: "1" }), { id: 3n });
  assert.deepEqual(baseOf({ base: true, category: { id: 3n }, factor: "1.000000000000" }), { id: 3n });
  // ... the base unit of another category has its own key ...
  assert.deepEqual(baseOf({ base: true, category: { id: 2n }, factor: "1" }), { id: 2n });
  // ... and any number of other units leave it empty (unique indexes keep NULLS DISTINCT), also with
  // the factor 1.
  for (const base of [false, null]) assert.equal(baseOf({ base, category: { id: 3n }, factor: "1" }), null, String(base));
});

test("a unit marked base counts as the base unit only while its factor is 1", () => {
  const baseOf = computeOf(Unit, "base_of");
  // A category the tenant rebased (gram 1, kilogram 1000): kilogram marked base is not its base unit.
  for (const factor of ["1000", "0.999999999999", "1.000000000001", null]) assert.equal(baseOf({ base: true, category: { id: 2n }, factor }), null, String(factor));
});
