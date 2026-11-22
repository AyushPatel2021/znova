import type { Batch, Nested, Violation } from "@znova/sdk";

import { isValid } from "./checks.ts";

/**
 * The current company is one of the allowed companies. The framework never lets `company` widen what
 * `$ctx companies` grants (decisions 7.1); this keeps the stored value honest too.
 */
export function companyAllowed(batch: Batch): Violation[] {
  const company = batch.cols["company"] as BigInt64Array;
  const valid = batch.valid["company"];
  const companies = batch.cols["companies"] as Nested;
  const allowed = companies.cols["id"] as BigInt64Array;
  const violations: Violation[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (!isValid(valid, i)) continue;
    let found = false;
    for (let j = companies.offsets[i] ?? 0; j < (companies.offsets[i + 1] ?? 0); j += 1) {
      if (allowed[j] === company[i]) {
        found = true;
        break;
      }
    }
    if (!found) violations.push({ row: i, field: "company", message: "The user's company is not one of their companies" });
  }
  return violations;
}
