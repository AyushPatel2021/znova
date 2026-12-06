import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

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
