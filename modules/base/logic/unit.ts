import type { Batch, Violation } from "@znova/sdk";

import { compare } from "@znova/sdk/decimal";

import { decimalsViolations, textViolations } from "./checks.ts";

/** Converting through a factor of zero or below would lose or flip every quantity. */
export function unitFactorPositive(batch: Batch): Violation[] {
  return textViolations(batch, "factor", (factor) => compare(factor, "0") > 0, (factor) => `The factor ${factor} is not above zero`);
}

/** Quantities are rounded to 0 to 6 decimals. */
export function unitDecimalsRange(batch: Batch): Violation[] {
  return decimalsViolations(batch, "decimals");
}
