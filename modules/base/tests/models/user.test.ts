import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { User } from "../../models/user.ts";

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
  assert.throws(() => checkOf(User, "nope"), /base:user has no checks\.nope \(it has: login_unique, company_allowed, login_sign_in_form\)/);
  const reads = checkOf({ id: "t:x", def: { checks: { c: { uses: (r: { a: unknown }) => [r.a], test: (r: { a: unknown; b: unknown }) => r.a === r.b } } } }, "c");
  assert.throws(() => reads({ a: 1, b: 1 }), /ZN-M052: checks\.c of t:x reads b, which its uses does not declare/);
});

// ── Logins in the sign-in form (SDK-12) ──

test("a login is stored as sign-in looks it up, so logins differing only in case cannot both exist", () => {
  const form = checkOf(User, "login_sign_in_form");
  for (const login of ["ann@example.test", "ann", "ann o'neil", "\u00e9mile@example.test", "i\u0307", null]) assert.equal(form({ login }), true, String(login));
  // Each case variant of a stored login is refused at the write, naming the one form it may take.
  for (const login of ["Ann@example.test", "ANN@EXAMPLE.TEST", "ann@Example.test", "\u00c9mile@example.test", "\u0130"]) {
    const answer = form({ login });
    assert.equal(typeof answer, "string", login);
    assert.match(answer as string, /^Write the login as ".+": logins are lower case, without spaces at either end$/u, login);
  }
  assert.equal(form({ login: "Ann@Example.test" }), 'Write the login as "ann@example.test": logins are lower case, without spaces at either end');
  assert.equal(form({ login: " ann " }), 'Write the login as "ann": logins are lower case, without spaces at either end');
  assert.equal(form({ login: "   " }), "The login is empty");
  assert.equal(form({ login: "an\u0000n" }), "The login holds a control character");
});
