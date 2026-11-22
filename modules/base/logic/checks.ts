import type { Batch, TextColumn, Violation } from "@znova/sdk";

/** Most digits after the decimal point amounts and quantities are rounded to. */
const MAX_DECIMALS = 6n;

/** Whether row `i` of a typed column holds a value (validity bitmaps are Arrow-ordered; none: no nulls). */
export function isValid(valid: Uint8Array | undefined, i: number): boolean {
  return valid === undefined || (((valid[i >> 3] ?? 0) >> (i & 7)) & 1) === 1;
}

/** One violation, on `field`, for every row whose text in `field` is present and fails `ok`. */
export function textViolations(batch: Batch, field: string, ok: (value: string) => boolean, message: (value: string) => string): Violation[] {
  const values = batch.cols[field] as TextColumn;
  const violations: Violation[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    const value = values[i];
    if (value != null && !ok(value)) violations.push({ row: i, field, message: message(value) });
  }
  return violations;
}

/** One violation, on `field`, for every row whose int in `field` is present and outside 0 to 6. */
export function decimalsViolations(batch: Batch, field: string): Violation[] {
  const decimals = batch.cols[field] as BigInt64Array;
  const valid = batch.valid[field];
  const violations: Violation[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    const value = decimals[i] ?? 0n;
    if (isValid(valid, i) && (value < 0n || value > MAX_DECIMALS)) {
      violations.push({ row: i, field, message: `${value} decimals is outside 0 to ${MAX_DECIMALS}` });
    }
  }
  return violations;
}
