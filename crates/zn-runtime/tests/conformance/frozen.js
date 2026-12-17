// The realm logic runs in is frozen before the bundle loads, and ordinary code still works in it.

/** Every object reachable from the global object or through syntax that is not frozen, by path. */
export function unfrozen() {
  const arrayIterator = [][Symbol.iterator]();
  const roots = [
    ["globalThis", globalThis],
    ["generator function", Object.getPrototypeOf(function* () {})],
    ["async function", Object.getPrototypeOf(async function () {})],
    ["async generator function", Object.getPrototypeOf(async function* () {})],
    ["array iterator", Object.getPrototypeOf(arrayIterator)],
    ["map iterator", Object.getPrototypeOf(new Map()[Symbol.iterator]())],
    ["set iterator", Object.getPrototypeOf(new Set()[Symbol.iterator]())],
    ["string iterator", Object.getPrototypeOf(""[Symbol.iterator]())],
    ["regexp string iterator", Object.getPrototypeOf(/a/[Symbol.matchAll](""))],
    ["arguments", Object.getPrototypeOf((function () { return arguments; })())],
  ];
  if (typeof arrayIterator.map === "function") roots.push(["iterator helper", Object.getPrototypeOf(arrayIterator.map((x) => x))]);
  // Roots of its own, reached another way than the freeze reaches them, so a root the freeze drops
  // still shows here. An instance made here is not frozen and is not checked: its prototype and the
  // members it has from the engine are.
  const inside = (path, instance) => {
    roots.push([`${path}.[[Prototype]]`, Object.getPrototypeOf(instance)]);
    for (const key of Reflect.ownKeys(instance)) {
      const d = Object.getOwnPropertyDescriptor(instance, key);
      if (Object.hasOwn(d, "value")) roots.push([`${path}.${String(key)}`, d.value]);
      else roots.push([`${path}.${String(key)}.get`, d.get], [`${path}.${String(key)}.set`, d.set]);
    }
  };
  const promise = (async () => {})();
  inside("async result", promise);
  roots.push(["async result.constructor", Object.getPrototypeOf(promise).constructor]);
  const Iterator = Object.getPrototypeOf(Object.getPrototypeOf([].values())).constructor;
  roots.push(["Iterator", Iterator], ["Iterator.from", Iterator.from], ["Iterator.zip", Iterator.zip]);
  if (typeof Iterator.from === "function") inside("Iterator.from result", Iterator.from({ next: () => ({ done: true }) }));
  // A zip's `next` and `return` are closures made for each zip (the engine writes it in JavaScript), so
  // only its prototype is shared; two zips not sharing them is checked below. Besides the zip's own
  // state the closures hold only the built-in `TypeError`, `InternalError` and `call`, captured when the
  // engine made `zip` at load: frozen built-ins, and the bindings themselves are no property of anything,
  // so module code cannot reach or replace them.
  const zips = typeof Iterator.zip === "function" ? [Iterator.zip([]), Iterator.zip([])] : [];
  if (zips.length > 0) roots.push(["Iterator.zip result.[[Prototype]]", Object.getPrototypeOf(zips[0])]);
  inside("strict arguments", (function () { "use strict"; return arguments; })());
  try {
    null.x;
  } catch (thrown) {
    inside("engine error", thrown);
  }
  const generator = (function* () {})();
  // Its prototype is the generator function's own `prototype`, made with the function; the one above it
  // is the engine's.
  inside("generator", Object.getPrototypeOf(generator));
  const isObject = (value) => typeof value === "function" || (typeof value === "object" && value !== null);
  const seen = new Set();
  const found = [];
  for (const key of zips.length > 0 ? Reflect.ownKeys(zips[0]) : []) {
    if (zips[0][key] === zips[1][key]) found.push(`Iterator.zip result.${String(key)} (shared)`);
  }
  const stack = roots.slice();
  while (stack.length > 0) {
    const [path, at] = stack.pop();
    if (!isObject(at) || seen.has(at)) continue;
    seen.add(at);
    if (!Object.isFrozen(at)) found.push(path);
    stack.push([`${path}.[[Prototype]]`, Object.getPrototypeOf(at)]);
    for (const key of Reflect.ownKeys(at)) {
      const d = Object.getOwnPropertyDescriptor(at, key);
      const name = `${path}.${String(key)}`;
      if (Object.hasOwn(d, "value")) stack.push([name, d.value]);
      else stack.push([`${name}.get`, d.get], [`${name}.set`, d.set]);
    }
  }
  return { checked: seen.size, unfrozen: found.sort() };
}

// ── Ordinary code ──

class LimitError extends Error {
  constructor(message) {
    super(message);
    this.name = "LimitError";
  }
}

function Money(amount) {
  this.amount = amount;
}
Money.prototype.toString = function () {
  return `${this.amount} EUR`;
};
Money.prototype.constructor = Money;

class Line {
  constructor(qty) {
    this.qty = qty;
  }
  toJSON() {
    return { qty: this.qty, kind: "line" };
  }
}
Line.prototype.unit = "pcs";

export function ordinary() {
  const out = {};
  const error = new LimitError("over");
  error.message = "over the limit";
  out.error = `${String(error)} ${error instanceof Error} ${typeof error.stack}`;
  const plain = {};
  plain.toString = () => "plain";
  plain.constructor = "a field";
  plain.valueOf = () => 7;
  plain.hasOwnProperty = "shadowed";
  out.plain = `${plain} ${plain.constructor} ${plain + 1} ${plain.hasOwnProperty}`;
  out.money = String(new Money(5));
  const fn = () => 1;
  fn.toString = () => "fn";
  out.fn = String(fn);
  const typeError = new TypeError("t");
  typeError.name = "Custom";
  out.type_error = String(typeError);
  out.line = JSON.stringify([new Line(2)]);
  out.unit = new Line(1).unit;
  const counts = new Map([["a", 1]]);
  counts.set("b", 2);
  const seen = new Set([1, 2, 2]);
  out.collections = `${counts.get("b")} ${seen.size} ${[...counts.keys()].join("")}`;
  const list = [3, 1, 2];
  list.push(4);
  list[5] = 6;
  out.list = `${list.sort().join(",")} ${[...list].length} ${list.map((x) => x * 2)[0]}`;
  function* twice(x) {
    yield x;
    yield x;
  }
  out.generator = [...twice(1)].length;
  const own = Object.freeze({ a: 1 });
  out.frozen = Object.isFrozen(own);
  out.tag = Object.prototype.toString.call([]);
  out.own = Object.prototype.hasOwnProperty.call({ x: 1 }, "x");
  out.big = (10n ** 20n).toString();
  return out;
}
