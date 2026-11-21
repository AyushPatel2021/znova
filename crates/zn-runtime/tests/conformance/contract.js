// Results that break the declared output shape.
const zeros = (b) => new Float64Array(b.length);

export function wrong_type(b) {
  return { cols: { amount: new Float32Array(b.length) } };
}
export function wrong_length(b) {
  return { cols: { amount: new Float64Array(b.length + 1) } };
}
export function missing() {
  return { cols: {} };
}
export function extra(b) {
  return { cols: { amount: zeros(b), other: zeros(b) } };
}
export function plain_array(b) {
  return { cols: { amount: Array.from({ length: b.length }, () => 1) } };
}
export function not_object() {
  return 42;
}
export function bad_bool(b) {
  return { cols: { flag: new Uint8Array(b.length).fill(2) } };
}
export function bad_valid(b) {
  return { cols: { amount: zeros(b) }, valid: { amount: new Uint8Array(0) } };
}
export function bad_string(b) {
  return { cols: { label: Array.from({ length: b.length }, () => 1) } };
}
export function stray_key(b) {
  return { cols: { amount: zeros(b) }, extra: 1 };
}
export function not_json() {
  return { big: 1n };
}
export function nothing() {}

// A view into a larger buffer is copied with its own offset and length.
export function view(b) {
  const all = new Float64Array(b.length + 2).fill(7);
  const v = all.subarray(1, b.length + 1);
  v[0] = 1;
  return { cols: { amount: v } };
}

// The host copies a column out: changing or detaching the array afterwards cannot reach the copy.
let kept = null;
export function keep(b) {
  kept = new Float64Array(b.length).fill(3);
  return { cols: { amount: kept } };
}
export function mutate_kept() {
  kept.fill(9);
  const moved = kept.buffer.transfer();
  return moved.byteLength;
}
export function detached(b) {
  const a = new Float64Array(b.length);
  a.buffer.transfer();
  return { cols: { amount: a } };
}
