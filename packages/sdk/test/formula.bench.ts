// Formula evaluation in Node (decisions 2.1 "Formulas compiled once"): 10,000 rows through
// `records.formula`, the path a module bundle runs, for three formulas. Not a test (`node --test` runs
// only `*.test.ts`) and not a CI gate: the gated number is the QuickJS bench over a built formula bundle
// (docs/status.md, Next). For an A/B, point it at another checkout of the repository (a `git worktree` of
// the base commit) and run both in turns on a quiet machine:
//
//   node --expose-gc packages/sdk/test/formula.bench.ts [repository root, default this checkout]
//
// Each formula runs 20 batches to warm up, then 30 timed batches (median and fastest printed), then one
// batch after a full collection with V8's `total_allocated_bytes` before and after (bytes allocated by
// one batch, whether or not a collection ran).

import { performance } from "node:perf_hooks";
import process from "node:process";
import { getHeapStatistics } from "node:v8";

import type * as Decimal from "../src/decimal.ts";
import type { FormulaJson } from "../src/formula.ts";
import type { Batch } from "../src/logic-types.ts";
import type * as Records from "../src/records.ts";
import type { Shape } from "../src/records.ts";

const root = process.argv[2] ?? new URL("../../..", import.meta.url).pathname;
const records = (await import(`${root}/packages/sdk/src/records.ts`)) as typeof Records;
const decimal = (await import(`${root}/packages/sdk/src/decimal.ts`)) as typeof Decimal;

const N = 10_000;
const LINES = 5;
const ids = (n: number): BigInt64Array => BigInt64Array.from({ length: n }, (_, i) => BigInt(i + 1));
const quantity = Array.from({ length: N }, (_, i) => `${(i % 97) + 1}.${String(i % 1000).padStart(3, "0")}`);
const price = Array.from({ length: N }, (_, i) => `${(i * 7) % 5000}.${String(i % 100).padStart(2, "0")}`);
const rate = Array.from({ length: N }, (_, i) => `0.${String((i * 13) % 10000).padStart(4, "0")}`);
const flat: Batch = { length: N, cols: { id: ids(N), quantity, price, rate }, valid: {} };
const amount = Array.from({ length: N * LINES }, (_, i) => `${(i * 31) % 9000}.${String(i % 100).padStart(2, "0")}`);
const lines = { length: N * LINES, offsets: Uint32Array.from({ length: N + 1 }, (_, i) => i * LINES), cols: { id: ids(N * LINES), amount }, valid: {} };
const orders = { length: N, cols: { id: ids(N), lines }, valid: {} } as unknown as Batch;

const f = (field: string): FormulaJson => ({ field });
const product: FormulaJson = { op: "mul", args: [f("quantity"), f("price")] };
const numbers: Shape = { quantity: { k: "decimal" }, price: { k: "decimal" }, rate: { k: "decimal" } };
const cases: readonly { readonly name: string; readonly ast: FormulaJson; readonly shape: Shape; readonly batch: Batch }[] = [
  { name: "round(quantity x price, 2)", ast: { op: "round", args: [product], scale: 2 }, shape: numbers, batch: flat },
  {
    name: "round(sum of 5 lines, 2)",
    ast: { op: "round", args: [{ op: "sum", path: "lines", of: f("amount") }], scale: 2 },
    shape: { lines: { k: "children", s: { amount: { k: "decimal" } } } },
    batch: orders,
  },
  {
    name: "(q x p - q x p x r / 100 + 1) / 3",
    ast: {
      op: "div",
      args: [{ op: "add", args: [{ op: "sub", args: [product, { op: "div", args: [{ op: "mul", args: [product, f("rate")] }, { value: "100" }], scale: 6 }] }, { value: "1" }] }, { value: "3" }],
      scale: 4,
      mode: "half_even",
    },
    shape: numbers,
    batch: flat,
  },
];

const gc = (globalThis as { gc?: () => void }).gc ?? ((): void => {});
const out: string[] = [];
for (const c of cases) {
  const run = (): unknown => records.formula(c.ast, "x", { k: "decimal" }, c.shape, c.batch, decimal);
  for (let i = 0; i < 20; i += 1) run();
  const times: number[] = [];
  for (let i = 0; i < 30; i += 1) {
    const start = performance.now();
    run();
    times.push(performance.now() - start);
  }
  times.sort((a, b) => a - b);
  gc();
  const before = getHeapStatistics().total_allocated_bytes;
  run();
  const bytes = getHeapStatistics().total_allocated_bytes - before;
  out.push(`${c.name.padEnd(36)} median ${(times[15] ?? 0).toFixed(2)} ms  fastest ${(times[0] ?? 0).toFixed(2)} ms  ${(bytes / 1024 / 1024).toFixed(1)} MiB per batch`);
}
process.stdout.write(`${out.join("\n")}\n`);
