import assert from "node:assert/strict";
import { test } from "node:test";

import { currencyCodeFormat, currencyDecimalsRange } from "./currency.ts";

test("currency codes are three capital letters", () => {
  const codes = ["EUR", "eur", "EU", "EURO", "E1R", "JPY"];
  const found = currencyCodeFormat({ length: codes.length, cols: { code: codes }, valid: {} });
  assert.deepEqual(
    found.map((v) => v.row),
    [1, 2, 3, 4],
  );
  assert.equal(found[0]?.field, "code");
  assert.match(found[0]?.message ?? "", /eur is not a three-letter ISO 4217 code/);
});

test("currency decimals stay from 0 to 6; a null row is left to required", () => {
  const decimals = new BigInt64Array([0n, 2n, 3n, 6n, 7n, -1n, 99n]);
  // Row 6 is null: bits 0 to 5 set.
  const valid = new Uint8Array([0b0011_1111]);
  const found = currencyDecimalsRange({ length: 7, cols: { decimals }, valid: { decimals: valid } });
  assert.deepEqual(
    found.map((v) => [v.row, v.field]),
    [
      [4, "decimals"],
      [5, "decimals"],
    ],
  );
  assert.equal(found[0]?.message, "7 decimals is outside 0 to 6");
});
