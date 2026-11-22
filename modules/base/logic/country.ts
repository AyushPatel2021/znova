import type { Batch, Violation } from "@znova/sdk";

import { textViolations } from "./checks.ts";

const COUNTRY_CODE = /^[A-Z]{2}$/;

/** The ISO 3166-1 alpha-2 code is two capital letters. */
export function countryCodeFormat(batch: Batch): Violation[] {
  return textViolations(batch, "code", (code) => COUNTRY_CODE.test(code), (code) => `${code} is not a two-letter ISO 3166-1 code such as BE`);
}
