import assert from "node:assert/strict";
import { test } from "node:test";

import { currentUser } from "./user_preference.ts";

test("new preferences belong to the calling user", () => {
  const params = { now: 0, today: 0, tz: "UTC", user: "9007199254740993", company: "1", companies: ["1"] };
  const result = currentUser({ length: 3, cols: {}, valid: {} }, params);
  assert.deepEqual(Object.keys(result.cols), ["user"]);
  assert.deepEqual(Array.from(result.cols["user"] as BigInt64Array), [9007199254740993n, 9007199254740993n, 9007199254740993n]);
  assert.equal(result.valid, undefined, "no nulls");
});
