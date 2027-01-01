import assert from "node:assert/strict";
import { test } from "node:test";

import { decimalsInRange, loginInSignInForm, MAX_DECIMALS, signInForm } from "../../lib/checks.ts";

test("decimals stay from 0 to 6; an empty value is left to required", () => {
  assert.equal(MAX_DECIMALS, 6n);
  for (const ok of [0n, 2n, 6n, null]) assert.equal(decimalsInRange(ok), true, String(ok));
  assert.equal(decimalsInRange(7n), "7 decimals is outside 0 to 6");
  assert.equal(decimalsInRange(-1n), "-1 decimals is outside 0 to 6");
});

// ── Logins in the sign-in form (SDK-12) ──

test("signInForm trims what Rust's str::trim trims and lower-cases like str::to_lowercase", () => {
  assert.equal(signInForm("  Ann@Example.TEST\t"), "ann@example.test");
  // Every White_Space character at either end, and only those: U+FEFF is not one (String.prototype.trim
  // would drop it), U+0085 is one (String.prototype.trim would keep it).
  const spaces = "\t\n\v\f\r \u0085\u00a0\u1680\u2000\u2005\u200a\u2028\u2029\u202f\u205f\u3000";
  assert.equal(signInForm(`${spaces}ann${spaces}`), "ann");
  assert.equal(signInForm("\ufeffann"), "\ufeffann");
  assert.equal(signInForm("a n\u00a0n"), "a n\u00a0n", "spaces inside a login stay");
  assert.equal(signInForm("\u0130"), "i\u0307", "dotted capital I lower-cases to i and a combining dot, as in Rust");
  assert.equal(signInForm("\u00c4\u00d6\u00dc"), "\u00e4\u00f6\u00fc");
  assert.equal(signInForm(""), "");
});

test("loginInSignInForm passes only the sign-in form and leaves an empty value to required", () => {
  assert.equal(loginInSignInForm(null), true);
  assert.equal(loginInSignInForm("ann"), true);
  assert.equal(loginInSignInForm("ann\ufeff"), true, "U+FEFF is not trimmed by sign-in either");
  assert.equal(loginInSignInForm("Ann"), 'Write the login as "ann": logins are lower case, without spaces at either end');
  assert.equal(loginInSignInForm("ann\u3000"), 'Write the login as "ann": logins are lower case, without spaces at either end');
  assert.equal(loginInSignInForm(""), "The login is empty");
  assert.equal(loginInSignInForm("\u2028"), "The login is empty");
  for (const login of ["a\u0000", "\tann", "ann\u0085", "a\u007fb", "a\u009fb"]) assert.equal(loginInSignInForm(login), "The login holds a control character", JSON.stringify(login));
  // U+0378 and U+10FFFF have been unassigned in every Unicode version so far.
  for (const login of ["a\u0378b", "a\u{10ffff}"]) assert.equal(loginInSignInForm(login), "The login holds a character this version does not know yet", JSON.stringify(login));
});
