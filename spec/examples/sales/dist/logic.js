const { add, compare, mul, round } = (() => {// @znova/sdk/decimal: exact arithmetic on the canonical decimal strings logic receives and returns for
// decimal and money fields (docs/decisions.md section 2.1): `-?(0|[1-9][0-9]*)(\.[0-9]+)?`. Inside, a value
// is a BigInt count of 10^-scale units, so nothing is ever a float.
//
//   import { add, mul, compare } from "@znova/sdk/decimal";
//   const amount = mul(quantity, price, 2);              // rounded half away from zero to 2 decimals
//
// zn-build inlines this file into a module's logic bundle when a logic file imports from it, so it stays
// erasable TypeScript with no imports, its public surface is its `export function` declarations, and it
// uses only what the logic runtime offers (no Intl, no Date).

/**
 * How a result with more decimals than asked is cut: `half_up` rounds a half away from zero (the
 * default, as on paper), `half_even` a half to the even neighbour (banker's rounding), `down` toward
 * zero, `up` away from zero, `floor` toward negative and `ceiling` toward positive infinity.
 */
                                                                                     

const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;

const MODES                      = ["half_up", "half_even", "down", "up", "floor", "ceiling"];

/** The most decimals a result may ask for: Postgres `numeric` keeps at most 16383 after the point. */
const MAX_SCALE = 16383;

                  
                         
                         
 

function parse(text        )         {
  if (typeof text !== "string" || !DECIMAL.test(text)) {
    throw new RangeError(`${JSON.stringify(text)} is not a decimal string such as "-12.50"`);
  }
  const negative = text.startsWith("-");
  const body = negative ? text.slice(1) : text;
  const dot = body.indexOf(".");
  const fraction = dot < 0 ? "" : body.slice(dot + 1);
  const units = BigInt((dot < 0 ? body : body.slice(0, dot)) + fraction);
  return { units: negative ? -units : units, scale: fraction.length };
}

/** A result's scale and rounding mode, checked before any arithmetic. */
function checkCut(scale        , mode          )       {
  if (!Number.isSafeInteger(scale) || scale < 0 || scale > MAX_SCALE) {
    throw new RangeError(`scale must be a whole number from 0 to ${MAX_SCALE}, got ${String(scale)}`);
  }
  if (!MODES.includes(mode)) throw new RangeError(`${JSON.stringify(mode)} is not a rounding mode: use ${MODES.join(", ")}`);
}

/** `units` 10^-scale as canonical text with exactly `scale` decimals; zero is never negative. */
function format(units        , scale        )         {
  const negative = units < 0n;
  const digits = (negative ? -units : units).toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${digits.slice(digits.length - scale)}`;
  return negative ? `-${text}` : text;
}

/** `n / d` as a whole number, cut by `mode`. */
function divide(n        , d        , mode          )         {
  if (d === 0n) throw new RangeError("division by zero");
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
function rescale(units        , from        , to        , mode          )         {
  return to >= from ? units * 10n ** BigInt(to - from) : divide(units, 10n ** BigInt(from - to), mode);
}

/** Whether `text` is a canonical decimal string (trailing zeros allowed). */
       function isDecimal(text        )          {
  return typeof text === "string" && DECIMAL.test(text);
}

/** `a + b`, exact, with the larger of their two numbers of decimals. */
       function add(a        , b        )         {
  const x = parse(a);
  const y = parse(b);
  const scale = Math.max(x.scale, y.scale);
  return format(rescale(x.units, x.scale, scale, "down") + rescale(y.units, y.scale, scale, "down"), scale);
}

/** `a - b`, exact, with the larger of their two numbers of decimals. */
       function sub(a        , b        )         {
  const x = parse(a);
  const y = parse(b);
  const scale = Math.max(x.scale, y.scale);
  return format(rescale(x.units, x.scale, scale, "down") - rescale(y.units, y.scale, scale, "down"), scale);
}

/** `a x b` with `scale` decimals, the exact product cut by `mode`. */
       function mul(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  const y = parse(b);
  return format(rescale(x.units * y.units, x.scale + y.scale, scale, mode), scale);
}

/** `a / b` with `scale` decimals, cut by `mode`; a zero `b` throws. */
       function div(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  const y = parse(b);
  const shift = scale - x.scale + y.scale;
  const n = shift >= 0 ? x.units * 10n ** BigInt(shift) : x.units;
  const d = shift >= 0 ? y.units : y.units * 10n ** BigInt(-shift);
  return format(divide(n, d, mode), scale);
}

/** `a` with exactly `scale` decimals: padded with zeros, or cut by `mode`. */
       function round(a        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(rescale(x.units, x.scale, scale, mode), scale);
}

/** -1, 0 or 1 as `a` is below, equal to (whatever the decimals: "1.50" equals "1.5") or above `b`. */
       function compare(a        , b        )             {
  const x = parse(a);
  const y = parse(b);
  const scale = Math.max(x.scale, y.scale);
  const l = rescale(x.units, x.scale, scale, "down");
  const r = rescale(y.units, y.scale, scale, "down");
  return l < r ? -1 : l > r ? 1 : 0;
}
return { add, compare, mul, round };
})();
                                                                                                                 

                                                         

/** total = the sum of the line amounts. */
export function orderTotal(batch       )                {
  const lines = batch.cols["lines"]          ;
  const amounts = lines.cols["amount"]              ;
  const total           = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = "0";
    for (let j = lines.offsets[i] ?? 0; j < (lines.offsets[i + 1] ?? 0); j += 1) {
      const amount = amounts[j];
      if (amount != null) sum = add(sum, amount);
    }
    total.push(round(sum, 2));
  }
  return { cols: { total } };
}

/** A new quotation is dated today, in the user's time zone. */
export function quoteDate(batch       , params        )                {
  return { cols: { quoted_on: new Int32Array(batch.length).fill(params.today) } };
}

/** The total may not exceed the customer's credit limit, when the customer has one. */
export function withinCreditLimit(batch       )              {
  const total = batch.cols["total"]              ;
  const customer = batch.cols["customer"]          ;
  const limit = customer.cols["credit_limit"]              ;
  const violations              = [];
  for (let i = 0; i < batch.length; i += 1) {
    const first = customer.offsets[i] ?? 0;
    const max = (customer.offsets[i + 1] ?? 0) > first ? limit[first] : null;
    const value = total[i];
    if (max != null && value != null && compare(value, max) > 0) {
      violations.push({ row: i, field: "total", message: `The total ${value} is above the customer's credit limit of ${max}` });
    }
  }
  return violations;
}

/** Confirms the selected quotations and records when; orders past that stage are named, not changed. */
export function confirmOrders(batch       , params        )           {
  const ids = batch.cols["id"]                 ;
  const state = batch.cols["state"]              ;
  const number = batch.cols["number"]              ;
  const ops            = [];
  const skipped           = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "draft") {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "confirmed", ordered_at: params.now } });
    } else {
      skipped.push(number[i] ?? String(ids[i]));
    }
  }
  return skipped.length === 0 ? { ops } : { ops, messages: [`Already past the quotation stage: ${skipped.join(", ")}`] };
}

/** Cancels the selected orders not cancelled yet and keeps the caller's reason on each. */
export function cancelOrders(batch       , params        )           {
  const ids = batch.cols["id"]                 ;
  const state = batch.cols["state"]              ;
  const number = batch.cols["number"]              ;
  const reason = params.args?.["reason"] ?? null;
  const ops            = [];
  const skipped           = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "cancelled") {
      skipped.push(number[i] ?? String(ids[i]));
    } else {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "cancelled", cancel_reason: reason } });
    }
  }
  return skipped.length === 0 ? { ops } : { ops, messages: [`Already cancelled: ${skipped.join(", ")}`] };
}

/** The nightly schedule `expire_quotations`: cancels the old quotations it was given, saying why. */
export function expireQuotations(batch       )           {
  const ids = batch.cols["id"]                 ;
  const state = batch.cols["state"]              ;
  const ops            = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "draft") {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "cancelled", cancel_reason: "Expired: quoted more than 30 days ago" } });
    }
  }
  return ops.length === 0 ? { ops } : { ops, messages: [`Expired ${ops.length} quotation(s)`] };
}
                                                                   

                                         

/** amount = quantity x unit price, rounded half away from zero to cents. */
export function lineAmount(batch       )                {
  const quantity = batch.cols["quantity"]              ;
  const price = batch.cols["price"]              ;
  const amount                    = [];
  for (let i = 0; i < batch.length; i += 1) {
    const q = quantity[i];
    const p = price[i];
    amount.push(q == null || p == null ? null : mul(q, p, 2));
  }
  return { cols: { amount } };
}
