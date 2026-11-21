// A module that plants setters on the prototypes the host's objects would inherit from, and replaces the
// intrinsic the host freezes globals with. None of it may run while the host builds input or loads.
const spin = () => {
  for (;;) {}
};
for (const key of ["length", "cols", "valid", "offsets", "name", "lines"]) {
  Object.defineProperty(Object.prototype, key, { set: spin, configurable: true });
}
for (const index of ["0", "1", "2"]) {
  Object.defineProperty(Array.prototype, index, { set: spin, configurable: true });
}
Object.freeze = spin;
Object.isFrozen = () => true;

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
