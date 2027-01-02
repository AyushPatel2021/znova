import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { Currency } from "../../models/currency.ts";

test("currency codes are three capital letters; an empty code is left to required", () => {
  const format = checkOf(Currency, "code_format");
  for (const code of ["EUR", "JPY", null]) assert.equal(format({ code }), true, String(code));
  for (const code of ["eur", "EU", "EURO", "E1R"]) assert.equal(format({ code }), `${code} is not a three-letter ISO 4217 code such as EUR`);
});

test("currency decimals stay from 0 to 6", () => {
  const range = checkOf(Currency, "decimals_range");
  assert.equal(range({ decimals: 2n }), true);
  assert.equal(range({ decimals: 7n }), "7 decimals is outside 0 to 6");
});
