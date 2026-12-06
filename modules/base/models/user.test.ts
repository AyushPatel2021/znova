import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { User } from "./user.ts";

const allowed = checkOf(User, "company_allowed");
const ref = (id: bigint): { readonly id: bigint } => ({ id });

test("the current company must be one of the allowed companies", () => {
  const big = 9007199254740993n;
  for (const [company, companies] of [
    [ref(1n), [ref(1n), ref(2n)]],
    [ref(2n), [ref(1n), ref(2n)]],
    [null, [ref(1n)]],
    [null, []],
    [ref(big), [ref(big)]],
  ] as const) {
    assert.equal(allowed({ company, companies }), true);
  }
  for (const [company, companies] of [
    [ref(3n), [ref(1n), ref(2n)]],
    [ref(4n), []],
  ] as const) {
    assert.equal(allowed({ company, companies }), "The user's company is not one of their companies");
  }
});

test("the check reads only what its uses declares", () => {
  assert.throws(() => checkOf(User, "nope"), /base:user has no checks\.nope \(it has: login_unique, company_allowed\)/);
  const reads = checkOf({ id: "t:x", def: { checks: { c: { uses: (r: { a: unknown }) => [r.a], test: (r: { a: unknown; b: unknown }) => r.a === r.b } } } }, "c");
  assert.throws(() => reads({ a: 1, b: 1 }), /ZN-M052: checks\.c of t:x reads b, which its uses does not declare/);
});
