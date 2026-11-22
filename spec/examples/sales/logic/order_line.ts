import type { Batch, ColumnsResult, TextColumn } from "@znova/sdk";

import { mul } from "@znova/sdk/decimal";

/** amount = quantity x unit price, rounded half away from zero to cents. */
export function lineAmount(batch: Batch): ColumnsResult {
  const quantity = batch.cols["quantity"] as TextColumn;
  const price = batch.cols["price"] as TextColumn;
  const amount: (string | null)[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    const q = quantity[i];
    const p = price[i];
    amount.push(q == null || p == null ? null : mul(q, p, 2));
  }
  return { cols: { amount } };
}
