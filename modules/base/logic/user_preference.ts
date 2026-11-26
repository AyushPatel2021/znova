import type { Batch, ColumnsResult, Params } from "@znova/sdk";

/** New preferences belong to the user who creates them; a run with no user (a schedule's role) has none to give. */
export function currentUser(batch: Batch, params: Params): ColumnsResult {
  if (params.user === null) {
    throw new Error("a user preference belongs to a signed-in user; a run as a role has no user to give it");
  }
  return { cols: { user: new BigInt64Array(batch.length).fill(BigInt(params.user)) } };
}
