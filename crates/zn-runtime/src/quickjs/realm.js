// Freezes the realm's built-ins (docs/decisions.md 2.1 "The realm is frozen before the bundle"). The host
// evaluates this module in every logic runtime it builds, after removing `Math.random` and before the
// bundle (the SDK libraries and the module's own code) is evaluated, so the realm is still as the engine
// made it. Everything reachable from the global object, and the intrinsics only reachable through syntax
// (iterator, generator and async function prototypes), is frozen: every object and function, its
// prototype chain, and every value, getter and setter of its own properties, all the way down. The global
// object itself is left to the host, which removes the globals logic does not get, adds `host`, and then
// freezes it.
//
// Two kinds of member need care first.
//
// - Assigning a property an object inherits from a frozen prototype throws in strict code (`this.name =`
//   in an `Error` subclass, `toString` or `constructor` assigned on a plain object or a function). So the
//   data properties of `Object.prototype`, `constructor`, `name` and `message` of every error prototype,
//   `toString` of `Error.prototype`, and `constructor` and `toString` of `Function.prototype` become a
//   frozen getter and setter pair: the getter answers the built-in value, and the setter defines the
//   property on the object assigned to, as an ordinary assignment would, and refuses an assignment to the
//   prototype itself. Other prototypes keep plain data members: a getter on `Array.prototype.push` would
//   cost every call, and assigning over an inherited array method is not ordinary code.
// - A native setter that writes engine state still works on a frozen object. `Error.prepareStackTrace`
//   (a function the engine calls for every error made, with call-site objects whose prototype nothing
//   else reaches) and `Error.stackTraceLimit` are such setters, so each becomes a read-only data property
//   holding the value it answered (`undefined` and the engine's default).

const { defineProperty, freeze, getOwnPropertyDescriptor, getPrototypeOf, hasOwn } = Object;
const { apply, ownKeys } = Reflect;
const TypeErrorOf = TypeError;
const StringOf = String;

/** Turns `proto[key]`, an own data property, into the getter and setter pair described above. */
function overridable(proto, key) {
  const found = getOwnPropertyDescriptor(proto, key);
  if (found === undefined || !hasOwn(found, "value")) return;
  const value = found.value;
  // Accessor methods have no `prototype` object to freeze, unlike a function expression.
  const pair = getOwnPropertyDescriptor(
    {
      get [key]() {
        return value;
      },
      set [key](next) {
        if (this === proto) {
          throw new TypeErrorOf(`${StringOf(key)} of a built-in prototype cannot be changed: the realm is frozen`);
        }
        defineProperty(this, key, { __proto__: null, value: next, writable: true, enumerable: true, configurable: true });
      },
    },
    key,
  );
  defineProperty(proto, key, { __proto__: null, get: pair.get, set: pair.set, enumerable: found.enumerable, configurable: true });
}

/** Replaces the accessor `holder[key]` with a read-only data property holding what its getter answers. */
function settled(holder, key) {
  const found = getOwnPropertyDescriptor(holder, key);
  if (found === undefined || hasOwn(found, "value")) return;
  const value = found.get === undefined ? undefined : apply(found.get, holder, []);
  defineProperty(holder, key, { __proto__: null, value, writable: false, enumerable: found.enumerable, configurable: false });
}

const isObject = (value) => typeof value === "function" || (typeof value === "object" && value !== null);

/** Everything below, inside a function so that nothing of the walk stays referenced once it is done. */
function freezeRealm() {
  // ── Engine state behind setters ──
  settled(Error, "prepareStackTrace");
  settled(Error, "stackTraceLimit");

  // ── Overridable members ──
  for (const key of ownKeys(Object.prototype)) overridable(Object.prototype, key);
  overridable(Function.prototype, "constructor");
  overridable(Function.prototype, "toString");
  const errorPrototype = Error.prototype;
  overridable(errorPrototype, "toString");
  for (const key of ownKeys(globalThis)) {
    const found = getOwnPropertyDescriptor(globalThis, key);
    const ctor = found === undefined ? undefined : found.value;
    if (typeof ctor !== "function") continue;
    const proto = getOwnPropertyDescriptor(ctor, "prototype")?.value;
    if (!isObject(proto) || (proto !== errorPrototype && getPrototypeOf(proto) !== errorPrototype)) continue;
    overridable(proto, "constructor");
    overridable(proto, "name");
    overridable(proto, "message");
  }

  // ── Roots only syntax reaches ──
  const arrayIterator = [][Symbol.iterator]();
  const roots = [
    globalThis,
    getPrototypeOf(function* () {}),
    getPrototypeOf(async function () {}),
    getPrototypeOf(async function* () {}),
    getPrototypeOf(arrayIterator),
    getPrototypeOf(new Map()[Symbol.iterator]()),
    getPrototypeOf(new Set()[Symbol.iterator]()),
    getPrototypeOf(""[Symbol.iterator]()),
    getPrototypeOf(/a/[Symbol.matchAll]("")),
  ];
  // Iterator helpers (also what `Iterator.concat` makes) and wrapped iterators, where the engine has them.
  if (typeof arrayIterator.map === "function") roots.push(getPrototypeOf(arrayIterator.map((item) => item)));
  if (typeof Iterator === "function" && typeof Iterator.from === "function") {
    roots.push(getPrototypeOf(Iterator.from({ next: () => ({ done: true, value: undefined }) })));
  }

  // ── Walk and freeze ──
  // Reading a descriptor also realizes a member the engine defines lazily, so nothing appears unfrozen
  // later. `length` and `name` of a built-in function are always primitive data, so they are skipped;
  // index loops instead of iterators, because the walk runs in every runtime built.
  const seen = new Set();
  const visited = [];
  const stack = roots;
  while (stack.length > 0) {
    const at = stack.pop();
    if (seen.has(at)) continue;
    seen.add(at);
    visited.push(at);
    const proto = getPrototypeOf(at);
    if (proto !== null) stack.push(proto);
    const isFunction = typeof at === "function";
    const keys = ownKeys(at);
    for (let i = 0; i < keys.length; i += 1) {
      const key = keys[i];
      if (isFunction && (key === "length" || key === "name")) continue;
      const found = getOwnPropertyDescriptor(at, key);
      if (hasOwn(found, "value")) {
        if (isObject(found.value)) stack.push(found.value);
      } else {
        if (found.get !== undefined) stack.push(found.get);
        if (found.set !== undefined) stack.push(found.set);
      }
    }
  }
  for (let i = 0; i < visited.length; i += 1) if (visited[i] !== globalThis) freeze(visited[i]);
}

freezeRealm();
