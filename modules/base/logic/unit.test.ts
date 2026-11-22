import assert from "node:assert/strict";
import { test } from "node:test";

import { unitDecimalsRange, unitFactorPositive } from "./unit.ts";

test("unit factors are above zero", () => {
  const values = ["1", "0.000001", "1609.344", "0", "-0.5", "0.000000000000", null];
  const found = unitFactorPositive({ length: values.length, cols: { factor: values }, valid: {} });
  assert.deepEqual(
    found.map((v) => [v.row, v.field]),
    [
      [3, "factor"],
      [4, "factor"],
      [5, "factor"],
    ],
  );
  assert.equal(found[1]?.message, "The factor -0.5 is not above zero");
});

test("unit decimals stay from 0 to 6", () => {
  const decimals = new BigInt64Array([0n, 6n, 7n, -1n]);
  const found = unitDecimalsRange({ length: 4, cols: { decimals }, valid: {} });
  assert.deepEqual(
    found.map((v) => [v.row, v.field]),
    [
      [2, "decimals"],
      [3, "decimals"],
    ],
  );
});
