// The counter-based generator of volume generators (decisions 7.26 part 5, "Determinism"): every generated value
// is a pure function of (seed, model stable key, field stable key, item index), so a scenario gives the same values
// whatever the page size, the number of workers or where a resumed run picks up. SplitMix64 over a mix of the four;
// distributions and shares in integers only, never floating point, so Rust and TypeScript agree to the bit. The
// exact specification and its shared vectors: `tools/generate_vectors.py` and `spec/vectors/generate.json`.
//
// Pure code, no I/O and no Node module: a `fn` recipe in a module's `generators/` file uses `draws` (below) with
// the per-row seeds it is handed, inside the logic sandbox.

const GAMMA = 0x9e3779b97f4a7c15n;
const MIX1 = 0xbf58476d1ce4e5b9n;
const MIX2 = 0x94d049bb133111ebn;
const FNV_OFFSET = 0xcbf29ce484222325n;
const FNV_PRIME = 0x100000001b3n;
/** 2^64 - 1: `x & MASK` keeps the low 64 bits (bigint bit operations are two's complement), no global needed. */
const MASK = (1n << 64n) - 1n;

/** Most positions one distribution may span (2^62): `below` and `normal` stay inside 128-bit products in Rust. */
export const MAX_SPAN = 1n << 62n;
/** The largest item index (2^63 - 1, the largest `int8`). */
export const MAX_INDEX = (1n << 63n) - 1n;
/** Shares are integers in basis points: of 10,000. */
export const BASIS = 10_000;

/** The distributions a range or a pick is drawn with. */
export type Dist = "uniform" | "normal" | "zipf";
export const DISTS: readonly Dist[] = Object.freeze(["uniform", "normal", "zipf"]);

/** Field keys reserved for record-level streams; never a field's, which always holds a colon. */
export const PERSON_STREAM = "person";
export const TRASHED_STREAM = "trashed";

/** The SplitMix64 finalizer. */
export function mix64(x: bigint): bigint {
  let z = x & MASK;
  z = ((z ^ (z >> 30n)) * MIX1) & MASK;
  z = ((z ^ (z >> 27n)) * MIX2) & MASK;
  return z ^ (z >> 31n);
}

/** One SplitMix64 step from `x`. */
function step(x: bigint): bigint {
  return mix64(x + GAMMA);
}

const encoder = new TextEncoder();

/** FNV-1a 64 over the UTF-8 bytes of `text`: how a stable key enters the mix. */
export function text64(text: string): bigint {
  let h = FNV_OFFSET;
  for (const byte of encoder.encode(text)) h = ((h ^ BigInt(byte)) * FNV_PRIME) & MASK;
  return h;
}

function requireWord(what: string, value: bigint, max: bigint): void {
  if (typeof value !== "bigint" || value < 0n || value > max) throw new RangeError(`${what} must be a bigint from 0 to ${max}`);
}

/**
 * The stream key of one field: `model` the model's stable key (`<module>:<stable id>`), `field` the field's
 * stable key (`<declaring module>:<stable id>`) or a reserved record-level stream (`person`, `trashed`).
 */
export function streamKey(seed: bigint, model: string, field: string): bigint {
  requireWord("seed", seed, MASK);
  return step(step(step(seed) ^ text64(model)) ^ text64(field));
}

/** The seed of item `index`'s row in a stream: what a `fn` recipe is handed per row. */
export function rowSeed(key: bigint, index: bigint): bigint {
  requireWord("item index", index, MAX_INDEX);
  return step(key ^ index);
}

/** Draw `j` of a row: the SplitMix64 sequence seeded with the row seed. Draw 0 is the null draw. */
export function draw(row: bigint, j: number): bigint {
  return mix64(row + BigInt(j + 1) * GAMMA);
}

/** A position in [0, n) from draw `d`: floor(d * n / 2^64), for 1 <= n <= 2^62. */
export function below(d: bigint, n: bigint): bigint {
  if (n < 1n || n > MAX_SPAN) throw new RangeError(`a span of ${n} positions is outside 1 to 2^62`);
  return (d * n) >> 64n;
}

/** Whether a share of `bp` basis points holds on draw `d`. */
export function holds(d: bigint, bp: number): boolean {
  if (!Number.isSafeInteger(bp) || bp < 0 || bp > BASIS) throw new RangeError(`a share of ${bp} basis points is outside 0 to ${BASIS}`);
  return below(d, BigInt(BASIS)) < BigInt(bp);
}

/** The draws of one row, from draw 1 on (draw 0, the null draw, is read with `draw(seed, 0)`). */
export interface Draws {
  /** The row seed the draws come from. */
  readonly seed: bigint;
  /** The next draw: a 64-bit word. */
  next(): bigint;
  /** A position in [0, n) from the next draw. */
  below(n: bigint): bigint;
  /** A whole number in [lo, hi] by the distribution (default uniform), from the next draws. */
  int(lo: bigint, hi: bigint, dist?: Dist): bigint;
  /** Whether a share given in basis points (0 to 10,000) holds on the next draw. */
  chance(bp: number): boolean;
  /** One entry of a non-empty list, uniformly, from the next draw. */
  pick<T>(list: readonly T[]): T;
}

/** The draws of the row seeded `seed`, from draw 1: the helper a `fn` recipe uses with its per-row seeds. */
export function draws(seed: bigint): Draws {
  requireWord("row seed", seed, MASK);
  let j = 0;
  const next = (): bigint => draw(seed, ++j);
  const self: Draws = {
    seed,
    next,
    below: (n) => below(next(), n),
    int: (lo, hi, dist = "uniform") => inRange(self, dist, lo, hi),
    chance: (bp) => holds(next(), bp),
    pick: <T>(list: readonly T[]): T => {
      if (list.length === 0) throw new RangeError("pick from an empty list");
      return list[Number(below(next(), BigInt(list.length)))] as T;
    },
  };
  return Object.freeze(self);
}

/** The bit length of a positive `n`. */
function bitLength(n: bigint): bigint {
  return BigInt(n.toString(2).length);
}

/** A position in [0, n) by the distribution: uniform one draw, normal four (Irwin-Hall), zipf two (octaves). */
export function position(row: Draws, dist: Dist, n: bigint): bigint {
  if (n < 1n || n > MAX_SPAN) throw new RangeError(`a span of ${n} positions is outside 1 to 2^62`);
  switch (dist) {
    case "uniform":
      return below(row.next(), n);
    case "normal": {
      const total = row.next() + row.next() + row.next() + row.next();
      return (total * n) >> 66n;
    }
    case "zipf": {
      const octave = below(row.next(), bitLength(n));
      const first = 1n << octave;
      const twice = (1n << (octave + 1n)) - 1n;
      const last = twice < n ? twice : n;
      return first + below(row.next(), last - first + 1n) - 1n;
    }
    default:
      throw new RangeError(`unknown distribution ${JSON.stringify(dist)}`);
  }
}

/** A whole number in [lo, hi] by the distribution. */
export function inRange(row: Draws, dist: Dist, lo: bigint, hi: bigint): bigint {
  if (lo > hi) throw new RangeError(`range ${lo} to ${hi} is empty`);
  return lo + position(row, dist, hi - lo + 1n);
}
