import assert from "node:assert/strict";
import { test } from "node:test";

import { countryCodeFormat } from "./country.ts";

test("country codes are two capital letters", () => {
  const codes = ["BE", "be", "B", "BEL", "B1", null];
  const found = countryCodeFormat({ length: codes.length, cols: { code: codes }, valid: {} });
  assert.deepEqual(
    found.map((v) => v.row),
    [1, 2, 3, 4],
  );
  assert.equal(found[3]?.message, "B1 is not a two-letter ISO 3166-1 code such as BE");
});
