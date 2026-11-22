// Exact decimal arithmetic on the canonical decimal strings logic receives and returns (decisions 2.1):
// a value becomes a BigInt count of 10^-scale units, so nothing is ever a float.

/** `text` as a count of 10^-scale units, rounded half away from zero. */
export function toUnits(text        , scale        )         {
  const negative = text.startsWith("-");
  const [whole = "0", fraction = ""] = (negative ? text.slice(1) : text).split(".");
  const kept = BigInt(whole + fraction.padEnd(scale, "0").slice(0, scale));
  const units = fraction.charAt(scale) >= "5" ? kept + 1n : kept;
  return negative ? -units : units;
}

/** A count of 10^-scale units as canonical decimal text with `scale` decimals. */
export function fromUnits(units        , scale        )         {
  const digits = (units < 0n ? -units : units).toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${digits.slice(digits.length - scale)}`;
  return units < 0n ? `-${text}` : text;
}

/** `a / b` rounded half away from zero. */
export function divRound(a        , b        )         {
  const quotient = a / b;
  const remainder = a % b;
  const abs = (n        )         => (n < 0n ? -n : n);
  if (2n * abs(remainder) < abs(b)) return quotient;
  return a < 0n !== b < 0n ? quotient - 1n : quotient + 1n;
}
                                                                                                                 

                                                  

/** total = the sum of the line amounts. */
export function orderTotal(batch       )                {
  const lines = batch.cols["lines"]          ;
  const amounts = lines.cols["amount"]              ;
  const total           = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = 0n;
    for (let j = lines.offsets[i] ?? 0; j < (lines.offsets[i + 1] ?? 0); j += 1) {
      const amount = amounts[j];
      if (amount != null) sum += toUnits(amount, 2);
    }
    total.push(fromUnits(sum, 2));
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
    if (max != null && value != null && toUnits(value, 2) > toUnits(max, 2)) {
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
                                                                   

                                                            

/** amount = quantity x unit price, rounded to cents (quantity and price carry 4 decimals). */
export function lineAmount(batch       )                {
  const quantity = batch.cols["quantity"]              ;
  const price = batch.cols["price"]              ;
  const amount                    = [];
  for (let i = 0; i < batch.length; i += 1) {
    const q = quantity[i];
    const p = price[i];
    amount.push(q == null || p == null ? null : fromUnits(divRound(toUnits(q, 4) * toUnits(p, 4), 1_000_000n), 2));
  }
  return { cols: { amount } };
}
