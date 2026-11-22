import assert from "node:assert/strict";
import { test } from "node:test";

import type { Batch } from "@znova/sdk";

import { companyAllowed } from "./user.ts";

/** Users with a current company (null where `undefined`) and their allowed companies. */
function users(rows: readonly (readonly [bigint | undefined, readonly bigint[]])[]): Batch {
  const offsets = new Uint32Array(rows.length + 1);
  const ids: bigint[] = [];
  const valid = new Uint8Array(Math.ceil(rows.length / 8));
  rows.forEach(([company, allowed], i) => {
    if (company !== undefined) valid[i >> 3] = (valid[i >> 3] ?? 0) | (1 << (i & 7));
    ids.push(...allowed);
    offsets[i + 1] = ids.length;
  });
  return {
    length: rows.length,
    cols: {
      company: new BigInt64Array(rows.map(([company]) => company ?? 0n)),
      companies: { length: ids.length, offsets, cols: { id: new BigInt64Array(ids) }, valid: {} },
    },
    valid: { company: valid },
  };
}

test("the current company must be one of the allowed companies", () => {
  const found = companyAllowed(
    users([
      [1n, [1n, 2n]],
      [2n, [1n, 2n]],
      [3n, [1n, 2n]],
      [undefined, [1n]],
      [undefined, []],
      [4n, []],
      [9007199254740993n, [9007199254740993n]],
    ]),
  );
  assert.deepEqual(
    found.map((v) => [v.row, v.field]),
    [
      [2, "company"],
      [5, "company"],
    ],
  );
  assert.equal(found[0]?.message, "The user's company is not one of their companies");
});
