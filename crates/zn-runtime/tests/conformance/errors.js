// Thrown errors keep their source position.
function check(qty) {
  if (qty < 0) {
    throw new Error("negative quantity");
  }
  return qty;
}

export function validate(batch) {
  const { qty } = batch.cols;
  for (let i = 0; i < batch.length; i++) check(qty[i]);
  return [];
}

export function null_access() {
  const missing = null;
  return missing.value;
}

export function throw_string() {
  throw "plain text";
}
