// A module that tries to plant setters on the prototypes the host's objects would inherit from, and to
// replace the intrinsics the host once froze globals with. The realm is frozen before the bundle loads, so
// every attempt is refused; none of it may run while the host builds input or loads.
const spin = () => {
  for (;;) {}
};
const refused = [];
const attempt = (name, patch) => {
  try {
    patch();
  } catch {
    refused.push(name);
  }
};
for (const key of ["length", "cols", "valid", "offsets", "name", "lines"]) {
  attempt(`Object.prototype.${key}`, () => Object.defineProperty(Object.prototype, key, { set: spin, configurable: true }));
}
for (const index of ["0", "1", "2"]) {
  attempt(`Array.prototype[${index}]`, () => Object.defineProperty(Array.prototype, index, { set: spin, configurable: true }));
}
attempt("Object.freeze", () => {
  Object.freeze = spin;
});
attempt("Object.isFrozen", () => {
  Object.isFrozen = () => true;
});

export function refused_patches() {
  return refused.length;
}

export function first_label(batch) {
  return { cols: { label: [batch.cols.name[0]] } };
}

export function line_count(batch) {
  const { offsets } = batch.cols.lines;
  return offsets[offsets.length - 1];
}

export function set_global() {
  globalThis.leak = 1;
  return 1;
}
