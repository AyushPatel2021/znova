// One-to-many: row i owns child rows offsets[i] .. offsets[i + 1].
export function total(batch) {
  const lines = batch.cols.lines;
  const { qty, price } = lines.cols;
  const { offsets } = lines;
  const total = new Float64Array(batch.length);
  const count = new Int32Array(batch.length);
  for (let i = 0; i < batch.length; i++) {
    let sum = 0;
    for (let j = offsets[i]; j < offsets[i + 1]; j++) sum += qty[j] * price[j];
    total[i] = sum;
    count[i] = offsets[i + 1] - offsets[i];
  }
  return { cols: { total, line_count: count } };
}
