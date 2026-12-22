// Shapes of published engine memory-safety bugs (RUSTSEC-2026-0709), run inside the sandbox. A fixed
// engine answers each with a clean result; an affected one frees memory it still reads.

// Map and Set `clear` while an iterator pins an already deleted record that only the record being
// cleared keeps alive (upstream fix b15a5f1).
export function map_clear() {
  const m = new Map();
  m.set("a", 0);
  m.set("b", 0);
  let it = m.keys();
  it.next();
  it.next();
  m.delete("b");
  m.set("a", it);
  it = null;
  m.clear();
  return m.size;
}

export function set_clear() {
  const s = new Set();
  let h = {};
  s.add(h);
  s.add("b");
  let it = s.values();
  it.next();
  it.next();
  s.delete("b");
  h.it = it;
  h = it = null;
  s.clear();
  return s.size;
}

// Several deleted records in a row, all pinned by one iterator.
export function map_clear_run() {
  const m = new Map([
    ["a", 0],
    ["b", 1],
    ["c", 2],
    ["d", 3],
  ]);
  let it = m.entries();
  it.next();
  it.next();
  m.delete("b");
  m.delete("c");
  m.set("a", it);
  it = null;
  m.clear();
  return m.size;
}

// An iterator that outlives `clear` ends cleanly and the collection stays usable.
export function iterator_after_clear() {
  const m = new Map([
    ["a", 1],
    ["b", 2],
  ]);
  const it = m.keys();
  const first = it.next().value;
  m.clear();
  const done = it.next().done;
  m.set("c", 3);
  return { first, done, size: m.size };
}

// The same shapes repeated, so freed records are reused by later allocations within one call.
export function clear_repeated() {
  let total = 0;
  for (let i = 0; i < 200; i++) {
    total += map_clear() + set_clear() + map_clear_run();
  }
  return total;
}

// `FinalizationRegistry.prototype.unregister` (upstream fix b3f3934) is reachable only through the
// constructor, which logic does not get: neither it nor `WeakRef` is a global, and no other path
// (another realm, a built-in's prototype chain) reaches one.
export function weak_collections() {
  const hidden = [];
  for (const name of Object.getOwnPropertyNames(globalThis)) {
    const value = globalThis[name];
    if (value === null || (typeof value !== "object" && typeof value !== "function")) continue;
    for (const key of Object.getOwnPropertyNames(value)) {
      if (key === "FinalizationRegistry" || key === "WeakRef") hidden.push(`${name}.${key}`);
    }
  }
  return {
    registry: typeof FinalizationRegistry,
    weak_ref: typeof WeakRef,
    on_global: "FinalizationRegistry" in globalThis || "WeakRef" in globalThis,
    hidden,
  };
}
