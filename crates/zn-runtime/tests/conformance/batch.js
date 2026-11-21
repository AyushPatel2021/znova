// A batch compute: amount = qty * price for every row, in one call.
export function amount(batch) {
  const { qty, price } = batch.cols;
  const out = new Float64Array(batch.length);
  for (let i = 0; i < batch.length; i++) out[i] = qty[i] * price[i];
  return { cols: { amount: out } };
}

// The cheapest possible call, for the call-overhead benchmark.
export function noop() {
  return null;
}
