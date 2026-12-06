import assert from "node:assert/strict";
import { test } from "node:test";

import { ctxOf, defaultOf } from "@znova/sdk/testing";

import { UserPreference } from "./user_preference.ts";

test("new preferences belong to the calling user; a job has no user to give", () => {
  const user = defaultOf(UserPreference, "user");
  assert.equal(user(ctxOf({ user: "9007199254740993" })), "9007199254740993");
  assert.throws(() => user(ctxOf({ user: null })), /preferences belong to a user/);
});
