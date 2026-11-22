import assert from "node:assert/strict";
import { test } from "node:test";

import { isValid, textViolations } from "./checks.ts";

test("isValid reads Arrow-ordered validity bitmaps", () => {
  // Rows 0 and 9 present: bit 0 of byte 0, bit 1 of byte 1.
  const valid = new Uint8Array([0b0000_0001, 0b0000_0010]);
  assert.deepEqual(
    Array.from({ length: 11 }, (_, i) => isValid(valid, i)),
    [true, false, false, false, false, false, false, false, false, true, false],
  );
  assert.equal(isValid(undefined, 5), true, "no bitmap means no nulls");
});

test("textViolations names each failing row and skips nulls", () => {
  const batch = { length: 4, cols: { code: ["ok", null, "bad", "ok"] }, valid: {} };
  const found = textViolations(batch, "code", (v) => v === "ok", (v) => `${v} is wrong`);
  assert.deepEqual(found, [{ row: 2, field: "code", message: "bad is wrong" }]);
});
