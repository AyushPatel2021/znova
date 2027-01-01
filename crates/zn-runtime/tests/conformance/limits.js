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

// Backtracking inside one regular expression match: the time doubles with every character, and no
// JavaScript step runs until it ends. At this length it runs far past the test's deadline, yet ends, so a
// deadline the engine no longer asks for fails the test instead of hanging it.
function backtrack() {
  return /^(a+)+$/.test("a".repeat(26) + "b");
}

export function regexp_backtracking() {
  return backtrack();
}

export function regexp_backtracking_caught() {
  try {
    return backtrack();
  } catch (e) {
    return "escaped";
  }
}

// Recursion inside the engine's own builtins. Each input is built by a loop, so only the builtin recurses,
// and is far deeper than any stack limit the tests set can hold.
const DEPTH = 50_000;

function nested_array() {
  let list = [];
  for (let i = 0; i < DEPTH; i++) list = [list];
  return list;
}

const NATIVE = {
  parse: () => JSON.parse("[".repeat(DEPTH)),
  stringify: () => JSON.stringify(nested_array()),
  proxy: () => {
    const handler = {};
    let chain = {};
    for (let i = 0; i < DEPTH; i++) chain = new Proxy(chain, handler);
    return chain.missing;
  },
  bound: () => {
    let chain = () => 0;
    for (let i = 0; i < DEPTH; i++) {
      chain = chain.bind(null);
      // A bound function's name repeats its target's with a prefix, which would fill the memory.
      Object.defineProperty(chain, "name", { value: "" });
    }
    return chain();
  },
  join: () => nested_array().join(),
  flat: () => nested_array().flat(Infinity),
  regexp: () => new RegExp("(?:".repeat(DEPTH) + "a" + ")".repeat(DEPTH)).source,
};

export function native_recursion(_, { kind, caught }) {
  if (!caught) return NATIVE[kind]();
  try {
    NATIVE[kind]();
    return "no error";
  } catch (e) {
    return `${e.name}: ${e.message}`;
  }
}
