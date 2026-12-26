// The seals of a sandbox process (`evaluate.ts`, the evaluation sandbox, and `data-logic.ts`, the data sandbox):
// applied before any module code runs, so module code cannot end the process, reach outside it, schedule work
// for later or tamper with the globals and prototypes the sandbox uses. Its own file, apart from `load.ts`, so the
// data sandbox loads only these and not the definition loader (with the TypeScript package behind it).

import { createHash, createHmac, createSecretKey } from "node:crypto";
import { EventEmitter } from "node:events";
import process from "node:process";
import { Duplex, PassThrough, Readable, Stream, Transform, Writable } from "node:stream";

import { CODES, DefinitionError } from "./errors.ts";
import { P } from "./primordials.ts";

const PURE_FIX = "module definitions are pure data: declare fields, filters and rules, and do the work in logic files";

export function impure(what: string): DefinitionError {
  return new DefinitionError(`${what} is not allowed while module definitions are evaluated`, PURE_FIX, CODES.impure);
}

/**
 * Replace every global that reaches outside the process, or schedules work for later, with one that
 * throws ZN-M034. The replacements are non-writable and non-configurable, so definition code cannot put
 * the originals back, and they are never undone: the sandbox process exits after one evaluation. Then
 * freeze and lock every other global, `process` (whose own risky members are locked above) and the
 * global object's own names (`globalThis`, `global`) excepted: `--frozen-intrinsics` freezes the
 * language's built-ins but leaves their bindings on `globalThis` writable and leaves the platform's
 * own globals open (`URL`, `URLSearchParams`, `TextDecoder`, `EventTarget`, `AbortController`, `Blob`,
 * `MessagePort`, `Atomics`, `DisposableStack`, ..., and the lazy `performance`, `crypto`, `navigator`,
 * `Buffer`), so a model file could rebind `globalThis.Object` or redefine `URL.prototype.href` under
 * the SDK. Frozen, for every global but those three: the value and its whole prototype chain; for a
 * constructor, its `prototype` and that one's chain; and one level deeper, every value, getter and
 * setter on the value's and the `prototype`'s own properties (static methods such as `URL.canParse`,
 * methods such as `MessagePort.prototype.postMessage`), each with its chain. Each binding is made
 * non-writable and non-configurable (a lazy one read once and kept as a value), the names are read
 * again until a pass finds none left, and then the global object's prototype chain is frozen and the
 * global object made non-extensible: assigning or adding a global now throws, and the file fails to
 * load. Objects two levels down (what a static method returns, a member's own members) are not frozen.
 */
export function sealGlobals(): void {
  const deny = (what: string) =>
    // A plain function, so `new WebSocket(...)` reaches the throw too.
    function denied(): never {
      throw impure(what);
    };
  const lock = (target: object, name: string, what: string, asGetter = false): void => {
    const value = deny(what);
    Object.defineProperty(target, name, asGetter ? { get: value, configurable: false } : { value, writable: false, configurable: false });
  };
  for (const name of ["fetch", "WebSocket", "EventSource", "setTimeout", "setInterval", "setImmediate"]) {
    lock(globalThis, name, name);
  }
  for (const name of ["getBuiltinModule", "binding", "_linkedBinding", "dlopen", "loadEnvFile", "chdir", "kill", "_kill", "execve", "abort", "_debugProcess", "_debugEnd"]) {
    lock(process, name, `process.${name}`);
  }
  lock(process, "report", "process.report", true);
  // Web storage would write files; the sandbox has no use for it.
  for (const name of ["localStorage", "sessionStorage"]) lock(globalThis, name, name, true);
  const isObject = (value: unknown): value is object => typeof value === "function" || (typeof value === "object" && value !== null);
  /** `value` and every object on its prototype chain. */
  const freezeChain = (value: unknown): void => {
    for (let at: unknown = value; isObject(at); at = Object.getPrototypeOf(at)) P.freeze(at);
  };
  /** `value` with its chain and, for a constructor, its `prototype` with that one's chain. */
  const freezeOne = (value: unknown): void => {
    if (!isObject(value)) return;
    freezeChain(value);
    if (typeof value === "function") freezeChain(P.getOwnPropertyDescriptor(value, "prototype")?.value);
  };
  /** One level deeper: every value, getter and setter held by `holder`'s own properties. */
  const freezeMembers = (holder: unknown): void => {
    if (!isObject(holder)) return;
    for (const key of Reflect.ownKeys(holder)) {
      const found = P.getOwnPropertyDescriptor(holder, key);
      if (found === undefined) continue;
      if (P.hasOwn(found, "value")) freezeOne(found.value);
      else {
        // oxlint-disable-next-line typescript/unbound-method -- the accessor is frozen, never called
        freezeOne(found.get);
        // oxlint-disable-next-line typescript/unbound-method -- the accessor is frozen, never called
        freezeOne(found.set);
      }
    }
  };
  // Reading a lazy global can define another one, so pass over the names until a pass changes nothing.
  for (let changed = true; changed; ) {
    changed = false;
    for (const key of Reflect.ownKeys(globalThis)) {
      if (key === "process" || key === "globalThis" || key === "global") continue;
      const found = P.getOwnPropertyDescriptor(globalThis, key);
      if (found === undefined || found.configurable !== true) continue;
      // oxlint-disable-next-line typescript/unbound-method -- the getter is applied with an explicit receiver
      const value: unknown = P.hasOwn(found, "value") ? found.value : found.get === undefined ? undefined : P.apply(found.get, globalThis, []);
      freezeOne(value);
      freezeMembers(value);
      if (typeof value === "function") freezeMembers(P.getOwnPropertyDescriptor(value, "prototype")?.value);
      Object.defineProperty(globalThis, key, { value, writable: false, configurable: false, enumerable: found.enumerable === true });
      changed = true;
    }
  }
  // The global object's own prototype chain, and no new global names.
  freezeChain(Object.getPrototypeOf(globalThis));
  Object.preventExtensions(globalThis);
  freezeStreams();
}

/**
 * Replace `process.exit` and `process.reallyExit` with functions that throw ZN-M034, non-writable and
 * non-configurable: the sandbox leaves only through its own `finish` (`evaluate.ts`, which captured the
 * real low-level exit first), so definitions cannot end the process early, with or without a result of
 * their own on fd 3.
 */
export function freezeExit(): void {
  for (const name of ["exit", "reallyExit"]) {
    Object.defineProperty(process, name, {
      value: function refused(): never {
        throw impure(`process.${name}`);
      },
      writable: false,
      configurable: false,
    });
  }
}

// ── Stream prototypes (rev40j) ──

/**
 * Freeze the stream classes and prototypes module code can reach through `process.stdout` (its chain
 * runs through `Duplex`, `Readable` and `Stream`) and that the crypto objects inherit from (`Hash` and
 * `Hmac`, through the internal `LazyTransform`, `Transform` and `Duplex`), so no setter or method can be
 * hooked on them: the Hmac constructor assigned `_options` through `Duplex.prototype` (rev40j). Defence
 * in depth: the sandbox's Hmac is made before any module code runs (`evaluate.ts` `keyed`). Each chain
 * stops below `EventEmitter.prototype`, which stays open: every emitter assigns `_events` and
 * `_eventsCount` on itself, and on a frozen prototype those assignments throw. For the same reason the
 * sandbox makes no new stream with its own `_read`, `_write` or `_transform` after this point; `net.Socket`'s
 * own prototype (stdout's class) is not frozen either.
 */
function freezeStreams(): void {
  const open = new Set<unknown>([EventEmitter.prototype, Object.prototype, Function.prototype]);
  const freezeUpTo = (value: unknown): void => {
    for (let at: unknown = value; (typeof at === "function" || (typeof at === "object" && at !== null)) && !open.has(at); at = Object.getPrototypeOf(at)) P.freeze(at);
  };
  for (const stream of [Stream, Readable, Writable, Duplex, Transform, PassThrough]) {
    freezeUpTo(stream);
    freezeUpTo(stream.prototype);
  }
  // Hash and Hmac (and LazyTransform above them) are not exported: their prototypes come from instances,
  // the Hmac's keyed with bytes of their own so nothing lands in the shared Buffer pool.
  freezeUpTo(Object.getPrototypeOf(createHash("sha256")));
  freezeUpTo(Object.getPrototypeOf(createHmac("sha256", createSecretKey(new Uint8Array(1)))));
}
