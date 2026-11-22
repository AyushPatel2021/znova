// Exact decimal arithmetic on the canonical decimal strings logic receives and returns (decisions 2.1):
// a value becomes a BigInt count of 10^-scale units, so nothing is ever a float.

/** `text` as a count of 10^-scale units, rounded half away from zero. */
export function toUnits(text: string, scale: number): bigint {
  const negative = text.startsWith("-");
  const [whole = "0", fraction = ""] = (negative ? text.slice(1) : text).split(".");
  const kept = BigInt(whole + fraction.padEnd(scale, "0").slice(0, scale));
  const units = fraction.charAt(scale) >= "5" ? kept + 1n : kept;
  return negative ? -units : units;
}

/** A count of 10^-scale units as canonical decimal text with `scale` decimals. */
export function fromUnits(units: bigint, scale: number): string {
  const digits = (units < 0n ? -units : units).toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${digits.slice(digits.length - scale)}`;
  return units < 0n ? `-${text}` : text;
}

/** `a / b` rounded half away from zero. */
export function divRound(a: bigint, b: bigint): bigint {
  const quotient = a / b;
  const remainder = a % b;
  const abs = (n: bigint): bigint => (n < 0n ? -n : n);
  if (2n * abs(remainder) < abs(b)) return quotient;
  return a < 0n !== b < 0n ? quotient - 1n : quotient + 1n;
}
