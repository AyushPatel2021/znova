import type { Batch, Violation } from "@znova/sdk";

import { decimalsViolations, textViolations } from "./checks.ts";

const CURRENCY_CODE = /^[A-Z]{3}$/;

/** The ISO 4217 code is three capital letters. */
export function currencyCodeFormat(batch: Batch): Violation[] {
  return textViolations(batch, "code", (code) => CURRENCY_CODE.test(code), (code) => `${code} is not a three-letter ISO 4217 code such as EUR`);
}

/** Amounts are rounded to 0 to 6 decimals: ISO 4217 minor units in use are 0 to 4, 6 leaves room for internal units. */
export function currencyDecimalsRange(batch: Batch): Violation[] {
  return decimalsViolations(batch, "decimals");
}
