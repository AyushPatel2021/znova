import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { Country } from "../../models/country.ts";

test("country codes are two capital letters; an empty code is left to required", () => {
  const format = checkOf(Country, "code_format");
  for (const code of ["BE", null]) assert.equal(format({ code }), true, String(code));
  for (const code of ["be", "B", "BEL", "B1"]) assert.equal(format({ code }), `${code} is not a two-letter ISO 3166-1 code such as BE`);
});
