// The counter-based generator (decisions 7.26 part 5, "Determinism"): its edges and refusals, and that its
// distributions have the shapes the recipes promise. The exact values are the shared vectors'
// (generate-vectors.test.ts).

import assert from "node:assert/strict";
import { test } from "node:test";

import { BASIS, below, draw, draws, holds, inRange, MAX_INDEX, MAX_SPAN, position, rowSeed, streamKey } from "../src/generate-counter.ts";

const WORD_MAX = (1n << 64n) - 1n;

test("draws(seed) is the row's draw sequence from draw 1, and every helper reads the next draw", () => {
  const seed = rowSeed(streamKey(7n, "sales:1", "sales:3"), 12n);
  const d = draws(seed);
  assert.equal(d.seed, seed);
  assert.equal(d.next(), draw(seed, 1));
  assert.equal(d.next(), draw(seed, 2));
  assert.equal(d.below(10n), below(draw(seed, 3), 10n));
  assert.equal(d.chance(5_000), holds(draw(seed, 4), 5_000));
  assert.equal(d.pick(["a", "b", "c"]), ["a", "b", "c"][Number(below(draw(seed, 5), 3n))]);
  assert.ok(Object.isFrozen(d));
  assert.throws(() => draws(seed).pick([]), /empty list/);
});

test("the same inputs give the same words; another field, model, seed or index gives others", () => {
  const key = streamKey(42n, "sales:1", "sales:3");
  assert.equal(streamKey(42n, "sales:1", "sales:3"), key);
  const others = [streamKey(43n, "sales:1", "sales:3"), streamKey(42n, "sales:2", "sales:3"), streamKey(42n, "sales:1", "sales:4"), streamKey(42n, "sales:1", "person")];
  for (const other of others) assert.notEqual(other, key);
  const seeds = new Set<bigint>();
  for (let i = 0n; i < 10_000n; i++) seeds.add(rowSeed(key, i));
  assert.equal(seeds.size, 10_000, "row seeds of one stream never repeat (step is a bijection of the index)");
});

test("seeds and indexes outside their words are refused", () => {
  assert.throws(() => streamKey(-1n, "m:1", "m:2"), RangeError);
  assert.throws(() => streamKey(WORD_MAX + 1n, "m:1", "m:2"), RangeError);
  assert.equal(typeof streamKey(WORD_MAX, "m:1", "m:2"), "bigint");
  const key = streamKey(0n, "m:1", "m:2");
  assert.throws(() => rowSeed(key, -1n), RangeError);
  assert.throws(() => rowSeed(key, MAX_INDEX + 1n), RangeError);
  assert.equal(typeof rowSeed(key, MAX_INDEX), "bigint");
  assert.throws(() => draws(-1n), RangeError);
});

test("below maps a word into [0, n) at both edges of n, and refuses a span outside 1 to 2^62", () => {
  assert.equal(below(WORD_MAX, 1n), 0n);
  assert.equal(below(0n, MAX_SPAN), 0n);
  assert.equal(below(WORD_MAX, MAX_SPAN), MAX_SPAN - 1n);
  assert.throws(() => below(1n, 0n), RangeError);
  assert.throws(() => below(1n, MAX_SPAN + 1n), RangeError);
});

test("shares hold at their edges: 0 never, 10,000 always", () => {
  assert.equal(holds(0n, 0), false);
  assert.equal(holds(WORD_MAX, BASIS), true);
  assert.equal(holds(0n, 1), true);
  assert.equal(holds(WORD_MAX, BASIS - 1), false);
  assert.throws(() => holds(0n, -1), RangeError);
  assert.throws(() => holds(0n, BASIS + 1), RangeError);
  assert.throws(() => holds(0n, 0.5), RangeError);
});

test("each distribution reaches both ends of its range and nothing outside it", () => {
  const key = streamKey(1n, "sales:1", "sales:3");
  for (const dist of ["uniform", "normal", "zipf"] as const) {
    const seen = new Set<bigint>();
    for (let i = 0n; i < 20_000n; i++) {
      const v = inRange(draws(rowSeed(key, i)), dist, -2n, 2n);
      assert.ok(v >= -2n && v <= 2n, `${dist} ${v}`);
      seen.add(v);
    }
    assert.equal(seen.size, 5, dist);
  }
  assert.equal(inRange(draws(1n), "zipf", 9n, 9n), 9n);
  assert.throws(() => inRange(draws(1n), "uniform", 2n, 1n), /empty/);
  assert.throws(() => position(draws(1n), "triangle" as never, 3n), /unknown distribution/);
});

test("the shapes: uniform flat, normal a bell around the middle, zipf falling by rank", () => {
  const key = streamKey(3n, "sales:1", "sales:8");
  const count = (dist: "uniform" | "normal" | "zipf", n: bigint): number[] => {
    const out = Array.from({ length: Number(n) }, () => 0);
    for (let i = 0n; i < 40_000n; i++) out[Number(position(draws(rowSeed(key, i)), dist, n))]! += 1;
    return out;
  };
  const uniform = count("uniform", 4n);
  for (const c of uniform) assert.ok(c > 9_000 && c < 11_000, `uniform ${uniform.join(",")}`);
  const normal = count("normal", 10n);
  assert.ok(normal[4]! > 8 * normal[1]! && normal[5]! > 8 * normal[8]!, `normal ${normal.join(",")}`);
  assert.ok(Math.abs(normal[4]! - normal[5]!) < 1_000, "symmetric about the middle");
  // 1,000 ranks: 10 octaves, rank 0 alone in the first, so about a tenth of all draws.
  const zipf = count("zipf", 1_000n);
  assert.ok(zipf[0]! > 3_500 && zipf[0]! < 4_500, `zipf rank 0 ${zipf[0]}`);
  assert.ok(zipf[0]! > zipf[1]! && zipf[1]! > zipf[10]! && zipf[10]! > zipf[900]!, "falling by rank");
});
