// @znova/sdk/decimal: exact arithmetic on the canonical decimal strings logic receives and returns for
// decimal and money fields (docs/decisions.md section 2.1): `-?(0|[1-9][0-9]*)(\.[0-9]+)?`. Inside, a value
// is a BigInt count of 10^-scale units, so nothing is ever a float.
//
//   import { add, mul, compare } from "@znova/sdk/decimal";
//   const amount = mul(quantity, price, 2);              // rounded half away from zero to 2 decimals
//
// A chain of operations can parse each input once and format only its result: `parseDecimal`, the
// `*Parsed` functions (the same arithmetic on `Parsed` values, as exact and unbounded) and `formatDecimal`.
// Formula computes run that way (`records.ts` `compileFormula`).
//
//   const total = formatDecimal(addParsed(mulParsed(parseDecimal(q), parseDecimal(p), 2), parseDecimal(fee)));
//
// zn-build inlines this file into a module's logic bundle when a logic file imports from it, so it stays
// erasable TypeScript with no imports, its public surface is its `export function` declarations, and it
// uses only what the logic runtime offers (no Intl, no Date).

/**
 * How a result with more decimals than asked is cut: `half_up` rounds a half away from zero (the
 * default, as on paper), `half_even` a half to the even neighbour (banker's rounding), `down` toward
 * zero, `up` away from zero, `floor` toward negative and `ceiling` toward positive infinity.
 */
export type Rounding = "half_up" | "half_even" | "down" | "up" | "floor" | "ceiling";


const MODES: readonly Rounding[] = ["half_up", "half_even", "down", "up", "floor", "ceiling"];

/** The most decimals a result may ask for: Postgres `numeric` keeps at most 16383 after the point. */
const MAX_SCALE = 16383;

// ── Built-ins captured when the library loads ──
// A logic bundle opens with the SDK libraries, so these lines run before any module code, which shares
// the realm and could replace a static (`Number.isSafeInteger`), a global (`globalThis.BigInt`) or a
// prototype method (`String.prototype.padStart`, `RegExp.prototype.exec`) before a formula runs. Every
// call this file makes at call time goes through one of these (error texts included: the list of modes is
// joined here), and lists are walked by index, never iterated (decisions 4
// "Module code cannot replace what the bundle's libraries call").
const BigIntOf = BigInt;
const RangeErrorOf = RangeError;
const StringOf = String;
const { isSafeInteger } = Number;
const { stringify } = JSON;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver (`slice(text, 1)` for `text.slice(1)`), which looks nothing up when called. */
function uncurry<T, A extends unknown[], R>(method: (this: T, ...args: A) => R): (self: T, ...args: A) => R {
  return bindOf.call(callOf, method) as (self: T, ...args: A) => R;
}
const slice = uncurry(String.prototype.slice) as (text: string, start: number, end?: number) => string;
const indexOf = uncurry(String.prototype.indexOf) as (text: string, search: string) => number;
const padStart = uncurry(String.prototype.padStart) as (text: string, length: number, fill: string) => string;
const push = uncurry(Array.prototype.push) as <T>(list: T[], item: T) => number;
/** The modes for an error text, joined when the library loads (`MODES.join` could be replaced later). */
const MODE_LIST = MODES.join(", ");

/**
 * A decimal as `units` x 10^-`scale`: what `parseDecimal` and the `*Parsed` functions return. `scale` is a
 * whole number from 0 up (the decimals written, trailing zeros kept), never capped; a value made by hand
 * must keep that, or the result means nothing.
 */
export interface Parsed {
  readonly units: bigint;
  readonly scale: number;
}

function parse(text: string): Parsed {
  if (typeof text !== "string" || !canonical(text)) {
    throw new RangeErrorOf(`${stringify(text)} is not a decimal string such as "-12.50"`);
  }
  const negative = text[0] === "-";
  const body = negative ? slice(text, 1) : text;
  const dot = indexOf(body, ".");
  const fraction = dot < 0 ? "" : slice(body, dot + 1);
  const units = BigIntOf((dot < 0 ? body : slice(body, 0, dot)) + fraction);
  return { units: negative ? -units : units, scale: fraction.length };
}

/** A result's scale and rounding mode, checked before any arithmetic. */
function checkCut(scale: number, mode: Rounding): void {
  if (!isSafeInteger(scale) || scale < 0 || scale > MAX_SCALE) {
    throw new RangeErrorOf(`scale must be a whole number from 0 to ${MAX_SCALE}, got ${StringOf(scale)}`);
  }
  if (!isMode(mode)) throw new RangeErrorOf(`${stringify(mode)} is not a rounding mode: use ${MODE_LIST}`);
}

/** `units` 10^-scale as canonical text with exactly `scale` decimals; zero is never negative. */
function format(units: bigint, scale: number): string {
  const negative = units < 0n;
  const digits = padStart(`${negative ? -units : units}`, scale + 1, "0");
  const whole = slice(digits, 0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${slice(digits, digits.length - scale)}`;
  return negative ? `-${text}` : text;
}

/** `n / d` as a whole number, cut by `mode`. */
function divide(n: bigint, d: bigint, mode: Rounding): bigint {
  if (d === 0n) throw new RangeErrorOf("division by zero");
  const quotient = n / d;
  const remainder = n % d;
  if (remainder === 0n) return quotient;
  const negative = n < 0n !== d < 0n;
  const away = negative ? quotient - 1n : quotient + 1n;
  const twice = 2n * (remainder < 0n ? -remainder : remainder);
  const half = d < 0n ? -d : d;
  switch (mode) {
    case "down":
      return quotient;
    case "up":
      return away;
    case "floor":
      return negative ? away : quotient;
    case "ceiling":
      return negative ? quotient : away;
    case "half_up":
      return twice >= half ? away : quotient;
    case "half_even":
      return twice > half || (twice === half && quotient % 2n !== 0n) ? away : quotient;
  }
}

/** Units at scale `from` as units at scale `to`, cut by `mode` when decimals are dropped. */
function rescale(units: bigint, from: number, to: number, mode: Rounding): bigint {
  return to >= from ? units * 10n ** BigIntOf(to - from) : divide(units, 10n ** BigIntOf(from - to), mode);
}

/** Whether `text` is a canonical decimal string (trailing zeros allowed). */
export function isDecimal(text: string): boolean {
  return typeof text === "string" && canonical(text);
}

/** `a + b`, exact, with the larger of their two numbers of decimals. */
export function add(a: string, b: string): string {
  return formatDecimal(addParsed(parse(a), parse(b)));
}

/** `a - b`, exact, with the larger of their two numbers of decimals. */
export function sub(a: string, b: string): string {
  return formatDecimal(subParsed(parse(a), parse(b)));
}

/** `a x b` with `scale` decimals, the exact product cut by `mode`. */
export function mul(a: string, b: string, scale: number, mode: Rounding = "half_up"): string {
  checkCut(scale, mode);
  const x = parse(a);
  return format(product(x, parse(b), scale, mode), scale);
}

/** `a / b` with `scale` decimals, cut by `mode`; a zero `b` throws. */
export function div(a: string, b: string, scale: number, mode: Rounding = "half_up"): string {
  checkCut(scale, mode);
  const x = parse(a);
  return format(quotient(x, parse(b), scale, mode), scale);
}

/** `a` with exactly `scale` decimals: padded with zeros, or cut by `mode`. */
export function round(a: string, scale: number, mode: Rounding = "half_up"): string {
  checkCut(scale, mode);
  const x = parse(a);
  return format(rescale(x.units, x.scale, scale, mode), scale);
}

/** -1, 0 or 1 as `a` is below, equal to (whatever the decimals: "1.50" equals "1.5") or above `b`. */
export function compare(a: string, b: string): -1 | 0 | 1 {
  const x = parse(a);
  const y = parse(b);
  const scale = x.scale > y.scale ? x.scale : y.scale;
  const l = rescale(x.units, x.scale, scale, "down");
  const r = rescale(y.units, y.scale, scale, "down");
  return l < r ? -1 : l > r ? 1 : 0;
}

/** `values` added exactly, keeping the most decimals among them; "0" for none. One parse each, one format. */
export function sum(values: readonly string[]): string {
  const parsed: Parsed[] = [];
  for (let i = 0; i < values.length; i += 1) push(parsed, parse(values[i] ?? ""));
  return formatDecimal(sumParsed(parsed));
}

// ── Parsed values: parse once, compute exactly, format once ──

/** `text` as a `Parsed` value; anything but a decimal string throws, as everywhere in this file. */
export function parseDecimal(text: string): Parsed {
  return parse(text);
}

/**
 * `value` as canonical text with exactly its scale's decimals; zero is never negative. A value that is not
 * `Parsed` (units not a BigInt, a scale that is not a whole number from 0 up) throws instead of printing
 * text that means nothing.
 */
export function formatDecimal(value: Parsed): string {
  const { units, scale } = value;
  if (typeof units !== "bigint" || !isSafeInteger(scale) || scale < 0) {
    throw new RangeErrorOf(`not a Parsed decimal: units must be a BigInt and scale a whole number from 0 up, got ${typeof units} and ${StringOf(scale)}`);
  }
  return format(units, scale);
}

/** `x + y`, exact, with the larger of their two scales (`add`). */
export function addParsed(x: Parsed, y: Parsed): Parsed {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") + rescale(y.units, y.scale, scale, "down"), scale };
}

/** `x - y`, exact, with the larger of their two scales (`sub`). */
export function subParsed(x: Parsed, y: Parsed): Parsed {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") - rescale(y.units, y.scale, scale, "down"), scale };
}

/** `x x y` at `scale`, the exact product cut by `mode` (`mul`); `x.scale + y.scale` keeps it exact. */
export function mulParsed(x: Parsed, y: Parsed, scale: number, mode: Rounding = "half_up"): Parsed {
  checkCut(scale, mode);
  return { units: product(x, y, scale, mode), scale };
}

/** `x / y` at `scale`, cut by `mode` (`div`); a zero `y` throws. */
export function divParsed(x: Parsed, y: Parsed, scale: number, mode: Rounding = "half_up"): Parsed {
  checkCut(scale, mode);
  return { units: quotient(x, y, scale, mode), scale };
}

/** `x` at exactly `scale`: padded with zeros, or cut by `mode` (`round`). */
export function roundParsed(x: Parsed, scale: number, mode: Rounding = "half_up"): Parsed {
  checkCut(scale, mode);
  return { units: rescale(x.units, x.scale, scale, mode), scale };
}

/** `values` added exactly, at the largest scale among them; zero at scale 0 for none (`sum`). */
export function sumParsed(values: readonly Parsed[]): Parsed {
  let scale = 0;
  for (let i = 0; i < values.length; i += 1) {
    const p = values[i];
    if (p !== undefined && p.scale > scale) scale = p.scale;
  }
  let total = 0n;
  for (let i = 0; i < values.length; i += 1) {
    const p = values[i];
    if (p !== undefined) total += rescale(p.units, p.scale, scale, "down");
  }
  return { units: total, scale };
}

/** The exact product of `x` and `y` in units of 10^-`scale`, cut by `mode`. */
function product(x: Parsed, y: Parsed, scale: number, mode: Rounding): bigint {
  return rescale(x.units * y.units, x.scale + y.scale, scale, mode);
}

/** `x / y` in units of 10^-`scale`, cut by `mode`; a zero `y` throws. */
function quotient(x: Parsed, y: Parsed, scale: number, mode: Rounding): bigint {
  const shift = scale - x.scale + y.scale;
  const n = shift >= 0 ? x.units * 10n ** BigIntOf(shift) : x.units;
  const d = shift >= 0 ? y.units : y.units * 10n ** BigIntOf(-shift);
  return divide(n, d, mode);
}

/** Whether `mode` is one of `MODES`, compared without a call (`includes` could be replaced). */
function isMode(mode: unknown): mode is Rounding {
  return mode === "half_up" || mode === "half_even" || mode === "down" || mode === "up" || mode === "floor" || mode === "ceiling";
}

/**
 * Whether `text` is a canonical decimal string, `-?(0|[1-9][0-9]*)(\.[0-9]+)?`: read character by
 * character with operators only, so no replaced method (`RegExp.prototype.exec`, which `test` calls) is
 * reached, and nothing is allocated.
 */
function canonical(text: string): boolean {
  const n = text.length;
  let i = text[0] === "-" ? 1 : 0;
  if (i >= n) return false;
  if (text[i] === "0") i += 1;
  else {
    if (!digit(text[i])) return false;
    while (i < n && digit(text[i])) i += 1;
  }
  if (i === n) return true;
  if (text[i] !== "." || i + 1 === n) return false;
  for (i += 1; i < n; i += 1) if (!digit(text[i])) return false;
  return true;
}

function digit(c: string | undefined): boolean {
  return c !== undefined && c >= "0" && c <= "9";
}
