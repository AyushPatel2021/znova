// A constraint returns one violation per failing row; an empty array means every row passes.
export function qty_positive(batch) {
  const { qty } = batch.cols;
  const violations = [];
  for (let i = 0; i < batch.length; i++) {
    if (qty[i] <= 0) violations.push({ row: i, field: "qty", message: "Quantity must be positive" });
  }
  return violations;
}
