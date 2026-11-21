// Limit probes.
export function spin() {
  for (;;) {}
}

// The interrupt cannot be caught.
export function spin_caught() {
  try {
    for (;;) {}
  } catch (e) {
    return "escaped";
  }
}

export function hog() {
  const keep = [];
  for (;;) keep.push(new Array(1 << 16).fill(1));
}

export function deep(n) {
  return deep(n + 1) + 1;
}

export function ok() {
  return "still alive";
}
