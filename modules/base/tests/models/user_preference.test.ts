import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf, ctxOf, defaultOf } from "@znova/sdk/testing";

import { UserPreference } from "../../models/user_preference.ts";

test("new preferences belong to the calling user; a job has no user to give", () => {
  const user = defaultOf(UserPreference, "user");
  assert.equal(user(ctxOf({ user: "9007199254740993" })), "9007199254740993");
  assert.throws(() => user(ctxOf({ user: null })), /preferences belong to a user/);
});

test("the panes write keeps the layout store contract: 8 devices pass, 9 or an over-long key are refused", () => {
  const layout = checkOf(UserPreference, "panes_layout");
  const devices = (n: number, key = (i: number): string => `d${i}`) =>
    Object.fromEntries(Array.from({ length: n }, (_, i) => [key(i), { presentation: "cards", used: "2026-12-25" }]));
  assert.equal(layout({ panes: null }), true);
  assert.equal(layout({ panes: { "contacts:contact_list": { columns: [{ field: "name", width: 240 }], devices: devices(8) } } }), true);
  assert.equal(layout({ panes: { "contacts:contact_list": { devices: devices(9) } } }), "Screen contacts:contact_list keeps 9 devices; at most 8, the most recently used");
  assert.equal(layout({ panes: { "a:b": { devices: devices(1, () => "k".repeat(64)) } } }), true);
  assert.equal(layout({ panes: { "a:b": { devices: devices(1, () => "k".repeat(65)) } } }), "Screen a:b has a device key of 65 characters; at most 64");
  assert.equal(layout({ panes: { "a:b": { panels: [] } } }), 'Screen a:b has an unknown key "panels"');
});
