import type { Batch, ColumnsResult, TextColumn } from "@znova/sdk";

import { divRound, fromUnits, toUnits } from "./decimal.ts";

/** amount = quantity x unit price, rounded to cents (quantity and price carry 4 decimals). */
export function lineAmount(batch: Batch): ColumnsResult {
  const quantity = batch.cols["quantity"] as TextColumn;
  const price = batch.cols["price"] as TextColumn;
  const amount: (string | null)[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    const q = quantity[i];
    const p = price[i];
    amount.push(q == null || p == null ? null : fromUnits(divRound(toUnits(q, 4) * toUnits(p, 4), 1_000_000n), 2));
  }
  return { cols: { amount } };
}
