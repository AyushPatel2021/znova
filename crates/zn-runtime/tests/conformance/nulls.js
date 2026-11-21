// Nulls: bit i of byte i >> 3, least significant bit first; 1 means a value is present.
function present(bits, i) {
  return bits === undefined || ((bits[i >> 3] >> (i & 7)) & 1) === 1;
}

// A null quantity gives a null amount.
export function amount(batch) {
  const { qty, price } = batch.cols;
  const n = batch.length;
  const out = new Float64Array(n);
  const valid = new Uint8Array((n + 7) >> 3);
  for (let i = 0; i < n; i++) {
    if (present(batch.valid.qty, i)) {
      out[i] = qty[i] * price[i];
      valid[i >> 3] |= 1 << (i & 7);
    }
  }
  return { cols: { amount: out }, valid: { amount: valid } };
}

// Strings arrive as an array with null for a null row, and leave the same way.
export function label(batch) {
  return { cols: { label: batch.cols.name.map((s) => (s === null ? null : s.toUpperCase())) } };
}

// Booleans are 0 and 1; a null flag reads as 0 and its bit is clear.
export function flagged(batch) {
  const { flag } = batch.cols;
  let count = 0;
  for (let i = 0; i < batch.length; i++) if (present(batch.valid.flag, i) && flag[i] === 1) count++;
  return count;
}
