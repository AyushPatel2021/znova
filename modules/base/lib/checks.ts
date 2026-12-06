// Checks the reference data models share. Plain functions: model files import them, tests call them.

/** Most digits after the decimal point amounts and quantities are rounded to. */
export const MAX_DECIMALS = 6n;

/** `true` when `decimals` is from 0 to 6, else the message saying it is not. */
export function decimalsInRange(decimals: bigint | null): true | string {
  return decimals === null || (decimals >= 0n && decimals <= MAX_DECIMALS) ? true : `${decimals} decimals is outside 0 to ${MAX_DECIMALS}`;
}
