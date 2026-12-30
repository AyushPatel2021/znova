// Hardening: freeze an object graph all the way down (decisions 4 "Compute purity is proven on the syntax
// tree", the run-time half). The compute check trusts a compute's locals because they come from the record
// or from the SDK; that holds only if nothing a local reaches is a place module code could have stored a
// function: not a record's class, its base classes or their prototypes, not a getter function on them, not
// `today()`'s object or its methods, not an SDK library's export. So every graph the SDK hands to module code
// is hardened once, when it is made: its own properties (read from the descriptors, so no getter runs; the
// getter and setter functions too), its prototype, its constructor and every function object reached with
// its own `prototype`. A hardened object is remembered, so a graph that shares it stops there, and the
// built-ins are never walked (the realm freezes them before the bundle, decisions 2.1).
//
// What it holds against: a property added, changed or removed, a prototype swapped, and a function stored on
// any object of the graph, its functions and their `prototype` objects included. What freezing cannot reach:
// the contents of a `Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, `Date` or `ArrayBuffer` (refused, see the
// brand checks below), and a Proxy, whose handler answers for it and which the realm gives no way to detect.
// The proxies SDK graphs hold are the runtime's own, their handlers out of reach (the field chains', and the
// prototype that refuses a name a related record does not hold, `records.ts` `refuseAll`), and a definition, which module code writes, is out of a compute's reach: the grammar refuses
// `this` and a function's own name, and strict code throws on `arguments.callee`, so no compute reaches its
// own entry.
//
// Not an SDK library module code imports: `libraries.ts` inlines it once, before every library, as
// `__znHardener`, and turns a library's own `import { hardener } from "./harden.ts"` into a binding of that
// one. So it has no imports, and `hardener` is the only name it declares at its top level.

/** Freezes `value` and everything reachable from it; returns `value`. Throws on what freezing cannot fix. */
export type Harden = <T>(value: T) => T;

/**
 * A hardener, made when a library loads: the built-ins it calls are captured then, before any module code
 * runs, and the built-ins it must not walk are listed then. With `every`, each object of the graph but a
 * function or an array pays for the brand checks, so a `Map` whose prototype was reset to `Object.prototype`
 * or a `Date` without one is refused too: for cold graphs made once per load (the runtime's values and
 * definitions). Without it, only an object whose prototype is not plain or already hardened pays, so a
 * record's class graph, made while records are read, throws nothing.
 */
export function hardener(every = false): Harden {
  /** Built-ins whose own state freezing does not reach: a hardened graph may not hold one. */
  const MUTABLE = ["Map", "Set", "WeakMap", "WeakSet", "WeakRef", "Date", "ArrayBuffer", "SharedArrayBuffer"];
  /** Global constructors and namespaces: never walked or frozen by a hardener (the realm's own). */
  const INTRINSICS = [
    "Object", "Function", "Array", "String", "Number", "Boolean", "BigInt", "Symbol", "Math", "JSON", "Reflect",
    "Promise", "RegExp", "Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError",
    "URIError", "AggregateError", "Proxy", "DataView", "Atomics", "Intl", "Iterator", "FinalizationRegistry",
    "Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array", "Uint32Array",
    "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array", ...MUTABLE,
  ];
  const { freeze, getPrototypeOf, getOwnPropertyDescriptor, hasOwn } = Object;
  const { ownKeys, apply } = Reflect;
  const { isArray } = Array;
  const objectPrototype = Object.prototype;
  const ErrorOf = Error;
  const WeakSetOf = WeakSet;
  const weakHas = WeakSet.prototype.has;
  const weakAdd = WeakSet.prototype.add;
  const global = globalThis as unknown as Readonly<Record<string, unknown>>;
  const isObject = (v: unknown): v is object => (typeof v === "object" && v !== null) || typeof v === "function";
  // Built-ins: each listed global, its prototype, and the prototypes of syntax-made functions and iterators.
  const builtins = new WeakSetOf<object>();
  const builtin = (v: unknown): void => {
    if (!isObject(v)) return;
    apply(weakAdd, builtins, [v]);
    const prototype = getOwnPropertyDescriptor(v, "prototype")?.value as unknown;
    if (isObject(prototype)) apply(weakAdd, builtins, [prototype]);
  };
  for (let i = 0; i < INTRINSICS.length; i += 1) builtin(global[INTRINSICS[i] ?? ""]);
  builtin(globalThis);
  builtin(getPrototypeOf(Uint8Array));
  builtin(getPrototypeOf(function* () {}));
  builtin(getPrototypeOf(async function () {}));
  builtin(getPrototypeOf(async function* () {}));
  const iteratorPrototype: unknown = getPrototypeOf(getPrototypeOf([][Symbol.iterator]()));
  builtin(iteratorPrototype);
  // Brand checks: a method of each mutable built-in, which throws on any other receiver.
  const brands: { readonly name: string; readonly check: (v: object) => unknown }[] = [];
  for (let i = 0; i < MUTABLE.length; i += 1) {
    const name = MUTABLE[i] ?? "";
    const prototype = (global[name] as { readonly prototype?: object } | undefined)?.prototype;
    if (prototype === undefined) continue;
    const size = getOwnPropertyDescriptor(prototype, "size")?.get ?? getOwnPropertyDescriptor(prototype, "byteLength")?.get;
    const method = (getOwnPropertyDescriptor(prototype, "has") ?? getOwnPropertyDescriptor(prototype, "getTime") ?? getOwnPropertyDescriptor(prototype, "deref"))?.value as ((this: object, ...args: unknown[]) => unknown) | undefined;
    const probe = size ?? method;
    if (probe !== undefined) brands[brands.length] = { name, check: (v) => apply(probe, v, size === undefined ? [v] : []) };
  }
  const isBrand = (v: object, check: (v: object) => unknown): boolean => {
    try {
      check(v);
      return true;
    } catch {
      return false;
    }
  };
  const hardened = new WeakSetOf<object>();
  return function harden<T>(value: T): T {
    if (!isObject(value)) return value;
    // A stack by index: no array method, which module code could have replaced in a realm left open.
    const stack: object[] = [value];
    let top = 1;
    while (top > 0) {
      top -= 1;
      const at = stack[top];
      if (at === undefined || apply(weakHas, hardened, [at]) || apply(weakHas, builtins, [at])) continue;
      // With `every`, each object but a function or an array pays for the checks, each of which throws when it
      // fails; without it, only one that inherits from something other than a plain object, null or what this
      // hardener already hardened (an SDK class's prototype), so a record's class graph costs no throw at all.
      const prototype: unknown = getPrototypeOf(at);
      const plain = !every && (prototype === null || prototype === objectPrototype || apply(weakHas, hardened, [prototype]));
      for (let i = 0; !plain && typeof at !== "function" && !isArray(at) && i < brands.length; i += 1) {
        const brand = brands[i];
        if (brand !== undefined && isBrand(at, brand.check)) throw new ErrorOf(`a ${brand.name} cannot be hardened: freezing it leaves its contents open to change`);
      }
      freeze(at);
      apply(weakAdd, hardened, [at]);
      const keys = ownKeys(at);
      for (let i = 0; i < keys.length; i += 1) {
        const descriptor = getOwnPropertyDescriptor(at, keys[i] ?? "");
        if (descriptor === undefined) continue;
        // Own keys only: a descriptor inherits from Object.prototype.
        const parts = [hasOwn(descriptor, "value") ? descriptor.value : undefined, hasOwn(descriptor, "get") ? descriptor.get : undefined, hasOwn(descriptor, "set") ? descriptor.set : undefined];
        for (let j = 0; j < 3; j += 1) {
          const part: unknown = parts[j];
          if (isObject(part)) {
            stack[top] = part;
            top += 1;
          }
        }
      }
      if (isObject(prototype)) {
        stack[top] = prototype;
        top += 1;
      }
    }
    return value;
  };
}
