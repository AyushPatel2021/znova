const { compare } = (() => {// @znova/sdk/decimal: exact arithmetic on the canonical decimal strings logic receives and returns for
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
return { compare };
})();
                                                               

/** Most digits after the decimal point amounts and quantities are rounded to. */
const MAX_DECIMALS = 6n;

/** Whether row `i` of a typed column holds a value (validity bitmaps are Arrow-ordered; none: no nulls). */
export function isValid(valid                        , i        )          {
  return valid === undefined || (((valid[i >> 3] ?? 0) >> (i & 7)) & 1) === 1;
}

/** One violation, on `field`, for every row whose text in `field` is present and fails `ok`. */
export function textViolations(batch       , field        , ok                            , message                           )              {
  const values = batch.cols[field]              ;
  const violations              = [];
  for (let i = 0; i < batch.length; i += 1) {
    const value = values[i];
    if (value != null && !ok(value)) violations.push({ row: i, field, message: message(value) });
  }
  return violations;
}

/** One violation, on `field`, for every row whose int in `field` is present and outside 0 to 6. */
export function decimalsViolations(batch       , field        )              {
  const decimals = batch.cols[field]                 ;
  const valid = batch.valid[field];
  const violations              = [];
  for (let i = 0; i < batch.length; i += 1) {
    const value = decimals[i] ?? 0n;
    if (isValid(valid, i) && (value < 0n || value > MAX_DECIMALS)) {
      violations.push({ row: i, field, message: `${value} decimals is outside 0 to ${MAX_DECIMALS}` });
    }
  }
  return violations;
}
                                                   

                                             

const COUNTRY_CODE = /^[A-Z]{2}$/;

/** The ISO 3166-1 alpha-2 code is two capital letters. */
export function countryCodeFormat(batch       )              {
  return textViolations(batch, "code", (code) => COUNTRY_CODE.test(code), (code) => `${code} is not a two-letter ISO 3166-1 code such as BE`);
}
                                                   

                                                                 

const CURRENCY_CODE = /^[A-Z]{3}$/;

/** The ISO 4217 code is three capital letters. */
export function currencyCodeFormat(batch       )              {
  return textViolations(batch, "code", (code) => CURRENCY_CODE.test(code), (code) => `${code} is not a three-letter ISO 4217 code such as EUR`);
}

/** Amounts are rounded to 0 to 6 decimals: ISO 4217 minor units in use are 0 to 4, 6 leaves room for internal units. */
export function currencyDecimalsRange(batch       )              {
  return decimalsViolations(batch, "decimals");
}
                                                   

                                             

/**
 * A BCP 47 tag in its canonical case: a language (2 to 3 letters, or 5 to 8 when registered), then an
 * optional script (`Latn`), region (`BR` or `419`) and variants. Extensions and private use are not
 * offered as interface languages.
 */
const LANGUAGE_TAG = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?(?:-(?:[0-9a-z]{5,8}|[0-9][0-9a-z]{3}))*$/;

/** The code is a BCP 47 language tag such as en, pt-BR or sr-Latn. */
export function languageCodeFormat(batch       )              {
  return textViolations(batch, "code", (code) => LANGUAGE_TAG.test(code), (code) => `${code} is not a BCP 47 language tag such as en, pt-BR or sr-Latn`);
}
                                                   

                                             

                                                                 

/** Converting through a factor of zero or below would lose or flip every quantity. */
export function unitFactorPositive(batch       )              {
  return textViolations(batch, "factor", (factor) => compare(factor, "0") > 0, (factor) => `The factor ${factor} is not above zero`);
}

/** Quantities are rounded to 0 to 6 decimals. */
export function unitDecimalsRange(batch       )              {
  return decimalsViolations(batch, "decimals");
}
                                                           

                                      

/**
 * The current company is one of the allowed companies. The framework never lets `company` widen what
 * `$ctx companies` grants (decisions 7.1); this keeps the stored value honest too.
 */
export function companyAllowed(batch       )              {
  const company = batch.cols["company"]                 ;
  const valid = batch.valid["company"];
  const companies = batch.cols["companies"]          ;
  const allowed = companies.cols["id"]                 ;
  const violations              = [];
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
                                                               

/** New preferences belong to the user who creates them; a run with no user (a schedule's role) has none to give. */
export function currentUser(batch       , params        )                {
  if (params.user === null) {
    throw new Error("a user preference belongs to a signed-in user; a run as a role has no user to give it");
  }
  return { cols: { user: new BigInt64Array(batch.length).fill(BigInt(params.user)) } };
}
