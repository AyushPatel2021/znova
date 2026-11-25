import type { Batch, ColumnsResult, Nested, Params, TextColumn, Violation, WriteOp, WriteSet } from "@znova/sdk";

import { add, compare, round } from "@znova/sdk/decimal";

/** total = the sum of the line amounts. */
export function orderTotal(batch: Batch): ColumnsResult {
  const lines = batch.cols["lines"] as Nested;
  const amounts = lines.cols["amount"] as TextColumn;
  const total: string[] = [];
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
export function quoteDate(batch: Batch, params: Params): ColumnsResult {
  return { cols: { quoted_on: new Int32Array(batch.length).fill(params.today) } };
}

/** The total may not exceed the customer's credit limit, when the customer has one. */
export function withinCreditLimit(batch: Batch): Violation[] {
  const total = batch.cols["total"] as TextColumn;
  const customer = batch.cols["customer"] as Nested;
  const limit = customer.cols["credit_limit"] as TextColumn;
  const violations: Violation[] = [];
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
export function confirmOrders(batch: Batch, params: Params): WriteSet {
  const ids = batch.cols["id"] as BigInt64Array;
  const state = batch.cols["state"] as TextColumn;
  const number = batch.cols["number"] as TextColumn;
  const ops: WriteOp[] = [];
  const skipped: string[] = [];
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
export function cancelOrders(batch: Batch, params: Params): WriteSet {
  const ids = batch.cols["id"] as BigInt64Array;
  const state = batch.cols["state"] as TextColumn;
  const number = batch.cols["number"] as TextColumn;
  const reason = params.args?.["reason"] ?? null;
  const ops: WriteOp[] = [];
  const skipped: string[] = [];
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
export function expireQuotations(batch: Batch): WriteSet {
  const ids = batch.cols["id"] as BigInt64Array;
  const state = batch.cols["state"] as TextColumn;
  const ops: WriteOp[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "draft") {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "cancelled", cancel_reason: "Expired: quoted more than 30 days ago" } });
    }
  }
  return ops.length === 0 ? { ops } : { ops, messages: [`Expired ${ops.length} quotation(s)`] };
}
