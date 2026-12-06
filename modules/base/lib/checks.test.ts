import assert from "node:assert/strict";
import { test } from "node:test";

import { decimalsInRange, MAX_DECIMALS } from "./checks.ts";

test("decimals stay from 0 to 6; an empty value is left to required", () => {
  assert.equal(MAX_DECIMALS, 6n);
  for (const ok of [0n, 2n, 6n, null]) assert.equal(decimalsInRange(ok), true, String(ok));
  assert.equal(decimalsInRange(7n), "7 decimals is outside 0 to 6");
  assert.equal(decimalsInRange(-1n), "-1 decimals is outside 0 to 6");
});
