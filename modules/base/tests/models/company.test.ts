import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { Company } from "../../models/company.ts";

test("brand colours are # and six hex digits, or empty", () => {
  for (const [name, field] of [["color_format", "color"], ["accent_format", "accent"]] as const) {
    const format = checkOf(Company, name);
    for (const value of ["#1f4e79", "#C55A11", "", null]) assert.equal(format({ [field]: value }), true, `${field} ${value}`);
    for (const value of ["1f4e79", "#1f4", "#1f4e7g", "blue"]) assert.match(String(format({ [field]: value })), /is not a hex colour/, `${field} ${value}`);
  }
});
