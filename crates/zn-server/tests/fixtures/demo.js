// The demo fixture's logic bundle (`logic/item.ts`, types stripped): `total` is ten times the weight,
// plus one when the item is in a group.
export function total(batch) {
  const weight = batch.cols["weight"];
  const group = batch.valid["group"];
  const out = new BigInt64Array(batch.length);
  const valid = new Uint8Array(Math.ceil(batch.length / 8));
  const present = batch.valid["weight"];
  const has = (bits, i) => bits === undefined || ((bits[i >> 3] >> (i & 7)) & 1) === 1;
  for (let i = 0; i < batch.length; i += 1) {
    if (has(present, i)) {
      out[i] = weight[i] * 10n + (has(group, i) ? 1n : 0n);
      valid[i >> 3] |= 1 << (i & 7);
    }
  }
  return { cols: { total: out }, valid: { total: valid } };
}

export function score() {
  throw new Error("score is computed on read, which is not available yet");
}
