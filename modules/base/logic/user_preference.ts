import type { Batch, ColumnsResult, Params } from "@znova/sdk";

/** New preferences belong to the user who creates them. */
export function currentUser(batch: Batch, params: Params): ColumnsResult {
  return { cols: { user: new BigInt64Array(batch.length).fill(BigInt(params.user)) } };
}
