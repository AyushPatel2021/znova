// Results and errors built to trap the host: getters, Proxy traps and sizes that must not hang an engine
// thread or exhaust host memory.
const spin = () => {
  for (;;) {}
};

export function looping_message() {
  const e = new Error("x");
  Object.defineProperty(e, "message", { get: spin });
  throw e;
}

export function looping_cols(b) {
  const cols = {};
  Object.defineProperty(cols, "amount", { get: spin, enumerable: true });
  return { cols };
}

export function looping_valid(b) {
  const valid = {};
  Object.defineProperty(valid, "amount", { get: spin, enumerable: true });
  return { cols: { amount: new Float64Array(b.length) }, valid };
}

export function proxy_result(b) {
  return new Proxy({ cols: { amount: new Float64Array(b.length).fill(2) } }, {});
}

export function looping_keys() {
  return new Proxy({}, { ownKeys: spin });
}

export function proxy_strings(b) {
  return { cols: { label: new Proxy(Array(b.length).fill("p"), {}) } };
}

export function looping_strings(b) {
  return { cols: { label: new Proxy(Array(b.length).fill("p"), { get: spin }) } };
}

export function cyclic() {
  const a = {};
  a.self = a;
  return a;
}

export function resizable(b) {
  const buffer = new ArrayBuffer(b.length * 8, { maxByteLength: b.length * 16 });
  return { cols: { amount: new Float64Array(buffer).fill(4) } };
}

export function repeated_string(b) {
  const big = "x".repeat(1 << 16);
  return { cols: { label: Array(b.length).fill(big) } };
}

export function big_json() {
  return "x".repeat(1 << 21);
}

export function constructor_field(b) {
  return { cols: { constructor: b.cols.constructor } };
}

export function no_constructor() {
  return { cols: {} };
}

// Tries to catch running out of memory, keeping the garbage reachable; the engine does not let it.
const keep = [];
export function hoard() {
  try {
    for (;;) keep.push(new Array(1 << 16).fill(1));
  } catch (e) {
    return "caught";
  }
}

// A short JSON text that grows many times once parsed on the host.
export function tiny_values() {
  return new Array(300000).fill(0);
}

// Both columns are unexpected; the first one met is named, not the smallest.
export function extra_columns() {
  return { cols: { zz: 1, aa: 2 } };
}

export function long_key() {
  return { cols: { ["k".repeat(1 << 21)]: 1 } };
}

export function detached(b) {
  const amount = new Float64Array(b.length);
  amount.buffer.transfer();
  return { cols: { amount } };
}

export function long_message() {
  throw new Error("m".repeat(1 << 21));
}

export function long_name() {
  const name = "f".repeat(1 << 12);
  const holder = {
    [name]() {
      throw new Error("deep");
    },
  };
  return holder[name]();
}
