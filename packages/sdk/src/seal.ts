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
 * Seal the globals by their allowlist ({@link GLOBALS_ALLOWED}): every global it does not name, one that reaches
 * outside the process, schedules work for later or keeps the event loop alive (`fetch`, the timers,
 * `MessageChannel`, `BroadcastChannel`, `WebAssembly`, ...; {@link GLOBALS_LOCKED}) and one a later Node adds,
 * becomes one that throws ZN-M034, and so do the members of an allowed global that wait on the clock
 * ({@link MEMBERS_LOCKED}: `AbortSignal.timeout`, `Atomics.waitAsync`, `Atomics.wait`). The replacements are
 * non-writable and non-configurable, so definition code cannot put the originals back, and they are never undone:
 * the sandbox process exits after one evaluation. Seal `process` by its allowlist (`sealProcess`). Then freeze and
 * lock every allowed global, `process` and the
 * global object's own names (`globalThis`, `global`) excepted: `--frozen-intrinsics` freezes the
 * language's built-ins but leaves their bindings on `globalThis` writable and leaves the platform's
 * own globals open (`URL`, `URLSearchParams`, `TextDecoder`, `EventTarget`, `AbortController`, `Blob`,
 * `MessagePort`, `Atomics`, `DisposableStack`, ..., and the lazy `performance`, `crypto`, `navigator`,
 * `Buffer`), so a model file could rebind `globalThis.Object` or redefine `URL.prototype.href` under
 * the SDK. Frozen, for every global but those three: the value and its whole prototype chain; for a
 * constructor, its `prototype` and that one's chain; and one level deeper, every value, getter and
 * setter on the value's and the `prototype`'s own properties (static methods such as `URL.canParse`,
 * methods such as `TextDecoder.prototype.decode`), each with its chain. Each binding is made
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
  const lock = (target: object, name: PropertyKey, what: string, asGetter = false): void => {
    const value = deny(what);
    Object.defineProperty(target, name, asGetter ? { get: value, configurable: false } : { value, writable: false, configurable: false });
  };
  // Before the freeze below, which would leave them as they are.
  for (const [holder, name, what] of MEMBERS_LOCKED_AT) lock(holder, name, what);
  cloneWithoutTransfer();
  sealProcess();
  sealStdio();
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
  // The allowed globals first, and every one of them made: reading a lazy global can define another one, so pass
  // over the names until a pass changes nothing, and making one can use a global the allowlist locks (`Response`
  // loads code that makes a `FinalizationRegistry`), so none is locked before all are made.
  for (let changed = true; changed; ) {
    changed = false;
    for (const key of Reflect.ownKeys(globalThis)) {
      if (key === "process" || key === "globalThis" || key === "global" || !P.hasOwn(GLOBALS_ALLOWED, String(key))) continue;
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
  // Then every other global, never read, so a lazy one is not made: a function is replaced by a thrower (so `new`
  // reaches the throw too), anything else by a throwing getter.
  for (const key of Reflect.ownKeys(globalThis)) {
    if (key === "process" || key === "globalThis" || key === "global") continue;
    const found = P.getOwnPropertyDescriptor(globalThis, key);
    if (found === undefined || found.configurable !== true) continue;
    lock(globalThis, key, String(key), !(P.hasOwn(found, "value") && typeof found.value === "function"));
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

// ── The process allowlist ──

/**
 * The members of `process` (its own and those it inherits, up to `Object.prototype`) the seal leaves working,
 * each with the reason. Every other member is locked (`sealProcess`). Keys are names, or `Symbol(description)`.
 * `test/seal.test.ts` enumerates the live `process` of the sandbox on the pinned Node and fails on a member in
 * neither this set nor {@link PROCESS_LOCKED}, so a Node release that adds one is reviewed before it ships.
 */
export const PROCESS_ALLOWED: Readonly<Record<string, string>> = {
  // Facts about the running Node that Node's own code reads; those in PROCESS_PINNED are made non-writable.
  version: "a fact about the running Node",
  versions: "a fact about the running Node",
  arch: "a fact about the running Node",
  platform: "a fact about the running Node",
  release: "a fact about the running Node",
  config: "a fact about the running Node (its build options)",
  features: "a fact about the running Node; not configurable",
  moduleLoadList: "the built-in modules loaded so far, read-only",
  execArgv: "the sandbox's own flags, which the parent chose",
  execPath: "the Node binary's path, which the permission model still guards",
  argv: "the sandbox's own arguments, which the parent chose",
  argv0: "the sandbox's own name; not configurable",
  _preload_modules: "the modules preloaded with `-r`: none in the sandbox",
  pid: "the process id",
  ppid: "the parent's process id: a number, and kill is locked",
  debugPort: "a number; the inspector needs a grant the sandbox does not give",
  env: "the empty environment the parent started the sandbox with: module code may write to it, in its own process only",
  permission: "the permission model's read-only `has` query (`--permission`)",
  constructor: "the process class",
  "Symbol(Symbol.toStringTag)": "the class tag",
  // Event state and the event methods: Node itself emits and listens on `process` (warnings, uncaught errors).
  _events: "the listeners, which Node writes on every change",
  _eventsCount: "written by Node on every listener change",
  _maxListeners: "written by Node",
  "Symbol(shapeMode)": "the emitter's state, written by Node",
  "Symbol(kCapture)": "the emitter's state, written by Node",
  domain: "the domain state Node reads on every emit and rejection, pinned null: only `node:domain` writes it, and that is not reachable",
  emit: "Node emits warnings and uncaught errors through it",
  on: LISTEN(),
  addListener: LISTEN(),
  once: LISTEN(),
  prependListener: LISTEN(),
  prependOnceListener: LISTEN(),
  removeListener: LISTEN(),
  off: LISTEN(),
  removeAllListeners: LISTEN(),
  listeners: LISTEN(),
  rawListeners: LISTEN(),
  listenerCount: LISTEN(),
  eventNames: LISTEN(),
  setMaxListeners: LISTEN(),
  getMaxListeners: LISTEN(),
  exitCode: "not configurable; `finish` passes its own code to the low-level exit",
  _exiting: "set by Node when it exits; `finish` leaves before",
  // What Node's own code calls on the process object while a module loads and runs.
  nextTick: "Node's streams and warnings call it on the process object; a tick runs before the evaluation ends, as a microtask does",
  emitWarning: "Node's own warnings go through it; it writes to stderr, which the parent caps",
  _rawDebug: "Node's last-resort error output, on stderr, which the parent caps",
  _fatalException: "Node calls it for every uncaught exception (a throw in a tick, a microtask or a listener), which reaches the sandbox's own handler",
  hrtime: "a clock, as `performance.now` is; `console.time` reads it",
  cwd: "`path.resolve` reads it; the working folder is one the sandbox may read anyway",
  stdout: "console writes there; the parent caps it and reads the result on fd 3 only",
  stderr: "console and Node's warnings write there; the parent caps it",
};

/** The reason every event method of `process` stays: pinned to the original, never swapped. */
function LISTEN(): string {
  return "Node adds, removes and emits process events through it; exit and beforeExit never fire, since `finish` leaves through the captured low-level exit, and a removed sandbox handler or an error event no handler saw fails the run (`sandboxHandlers`)";
}

/**
 * The members of `process` the seal locks, reviewed one by one (any other member not in {@link PROCESS_ALLOWED}
 * is locked too; this list is what the test compares the live object with). `exit` and `reallyExit` are
 * `freezeExit`'s.
 */
export const PROCESS_LOCKED: Readonly<Record<string, string>> = {
  exit: "the sandbox leaves through `finish` only (`freezeExit`)",
  reallyExit: "the sandbox leaves through `finish` only (`freezeExit`)",
  abort: "ends the process",
  kill: "signals another process",
  _kill: "signals another process",
  execve: "replaces the process",
  getBuiltinModule: "reaches every built-in module, `node:fs` included",
  binding: "reaches Node's internal bindings",
  _linkedBinding: "reaches linked bindings",
  dlopen: "loads native code",
  loadEnvFile: "reads a file into the environment",
  chdir: "changes the working folder",
  umask: "reads or changes the file mode mask",
  report: "writes a diagnostic report of the machine",
  _debugProcess: "starts another process's inspector",
  _debugEnd: "stops the inspector",
  _startProfilerIdleNotifier: "starts a profiler hook",
  _stopProfilerIdleNotifier: "stops a profiler hook",
  setuid: "changes the process's user",
  seteuid: "changes the process's user",
  setgid: "changes the process's group",
  setegid: "changes the process's group",
  setgroups: "changes the process's groups",
  initgroups: "changes the process's groups",
  getuid: "reads the machine's user",
  geteuid: "reads the machine's user",
  getgid: "reads the machine's group",
  getegid: "reads the machine's group",
  getgroups: "reads the machine's groups",
  openStdin: "reopens input the sandbox has already read",
  stdin: "input the sandbox has already read",
  ref: "keeps the process alive for a handle",
  unref: "lets the process exit under a handle",
  _getActiveHandles: "lists the sandbox's own handles (its result channel included)",
  _getActiveRequests: "lists the sandbox's own requests",
  getActiveResourcesInfo: "lists the sandbox's own resources",
  setUncaughtExceptionCaptureCallback: "would take uncaught errors from the sandbox's own handler",
  addUncaughtExceptionCaptureCallback: "would take uncaught errors from the sandbox's own handler",
  hasUncaughtExceptionCaptureCallback: "belongs with the two above",
  _tickCallback: "runs the tick queue by hand",
  finalization: "callbacks at exit",
  uptime: "reads how long the process has run",
  cpuUsage: "reads the machine's load",
  threadCpuUsage: "reads the machine's load",
  resourceUsage: "reads the machine's load",
  memoryUsage: "reads the machine's memory",
  constrainedMemory: "reads the machine's memory",
  availableMemory: "reads the machine's memory",
  allowedNodeEnvironmentFlags: "a fact the sandbox has no use for",
  sourceMapsEnabled: "a fact the sandbox has no use for",
  mainModule: "the CommonJS entry point, deprecated; the sandbox runs ES modules",
  title: "writing it renames the process (ps, /proc/<pid>/comm)",
  setSourceMapsEnabled: "changes how errors are reported",
};

/**
 * The allowed data members Node never writes once it has started: pinned as non-writable, non-configurable values.
 * `domain` among them, pinned null: a truthy one would take rejections and errors to its own `emit`, past the
 * sandbox's handlers.
 */
export const PROCESS_PINNED: readonly string[] = ["version", "versions", "arch", "platform", "release", "config", "features", "execPath", "execArgv", "argv", "argv0", "pid", "ppid", "moduleLoadList", "domain"];

/** A key of `process` as {@link PROCESS_ALLOWED} and {@link PROCESS_LOCKED} name it. */
export function processKey(key: string | symbol): string {
  return typeof key === "symbol" ? String(key) : key;
}

/** Every key of `process` and of its prototype chain up to `Object.prototype`, with the descriptor it resolves to. */
export function processMembers(): Map<string, { readonly key: string | symbol; readonly found: PropertyDescriptor }> {
  const members = new Map<string, { readonly key: string | symbol; readonly found: PropertyDescriptor }>();
  for (let at: object | null = process; at !== null && at !== Object.prototype; at = Object.getPrototypeOf(at) as object | null) {
    for (const key of Reflect.ownKeys(at)) {
      const found = P.getOwnPropertyDescriptor(at, key);
      if (found !== undefined && !members.has(processKey(key))) members.set(processKey(key), { key, found });
    }
  }
  return members;
}

/**
 * Seal `process` by its allowlist. A member of {@link PROCESS_ALLOWED} that is a function or an accessor is pinned
 * as an own, non-writable, non-configurable property holding the same value (an inherited event method too, so
 * changing the emitter prototype does not reach it), and so is allowed data of {@link PROCESS_PINNED}; other allowed
 * data stays writable, since Node writes it (the listener table and its counts, `exitCode`) or it is the module's
 * own (`env`): it
 * changes only this sandbox process, whose result the parent re-checks.
 * Every other member, listed in {@link PROCESS_LOCKED} or not (one a later Node adds), becomes a non-configurable
 * ZN-M034 thrower: a function value, or a getter for an accessor or data. `exit` and `reallyExit` are left to
 * `freezeExit`, and a member already not configurable is left as it is (the test names each).
 */
function sealProcess(): void {
  for (const [name, { key, found }] of processMembers()) {
    if (name === "exit" || name === "reallyExit") continue;
    const own = P.getOwnPropertyDescriptor(process, key);
    if (own !== undefined && own.configurable !== true) continue;
    if (P.hasOwn(PROCESS_ALLOWED, name)) {
      if (P.hasOwn(found, "value")) {
        const value: unknown = name === "domain" ? null : found.value;
        if (typeof found.value === "function" || PROCESS_PINNED.includes(name)) Object.defineProperty(process, key, { value, writable: false, configurable: false, enumerable: found.enumerable === true });
      } else {
        // oxlint-disable-next-line typescript/unbound-method -- the accessors are moved, never called here
        const { get, set } = found;
        Object.defineProperty(process, key, { ...(get === undefined ? {} : { get }), ...(set === undefined ? {} : { set }), configurable: false, enumerable: found.enumerable === true });
      }
      continue;
    }
    const refused = function refused(): never {
      throw impure(`process.${name}`);
    };
    if (P.hasOwn(found, "value") && typeof found.value === "function") Object.defineProperty(process, key, { value: refused, writable: false, configurable: false });
    else Object.defineProperty(process, key, { get: refused, configurable: false });
  }
}

// ── The sandbox's own error handlers ──

/**
 * Install the sandbox's `uncaughtException` and `unhandledRejection` handlers (each ends the run with the error), and
 * return the check `finish` makes before it reports success: undefined when both handlers are still listening and
 * no such event was emitted, else why not. Called before the seal, which pins the `emit` set here: every one of
 * these events Node emits is seen, so module code that removes a handler and swallows an error with a listener of
 * its own (and puts the handler back) still fails the run.
 */
export function sandboxHandlers(onError: (error: unknown) => void): () => string | undefined {
  const events = ["uncaughtException", "unhandledRejection"] as const;
  const emit = Reflect.get(process, "emit") as (...args: unknown[]) => boolean;
  const listeners = Reflect.get(process, "listeners") as (event: string) => unknown[];
  const includes = Array.prototype.includes;
  let seen: string | undefined;
  Object.defineProperty(process, "emit", {
    value: function emitSeen(this: unknown, type: string | symbol, ...args: unknown[]): boolean {
      if (seen === undefined && (type === events[0] || type === events[1])) seen = type;
      return P.apply(emit, this, [type, ...args]);
    },
    writable: true,
    configurable: true,
  });
  const handler = (error: unknown): void => onError(error);
  for (const event of events) process.on(event, handler);
  return () => {
    for (const event of events) {
      if (P.apply(includes, P.apply(listeners, process, [event]), [handler]) !== true) return `the sandbox's own ${event} handler was removed`;
    }
    return seen === undefined ? undefined : `an ${seen} event was emitted that the sandbox's handler did not end the run on`;
  };
}

// ── The globals allowlist ──

/**
 * The globals left working, each with its reason; {@link sealGlobals} replaces every other one with a ZN-M034
 * thrower. `process`, `globalThis` and `global` are not listed: `process` has its own allowlist and the other two
 * are the global object itself. `test/seal-globals.test.ts` enumerates the globals of the sandbox on the pinned
 * Node and fails on a global in neither list, so a Node release that adds one is reviewed first.
 */
export const GLOBALS_ALLOWED: Readonly<Record<string, string>> = {
  // The language's own built-ins, frozen by `--frozen-intrinsics`.
  ...Object.fromEntries(
    [
      "AggregateError", "Array", "ArrayBuffer", "AsyncDisposableStack", "BigInt", "BigInt64Array", "BigUint64Array", "Boolean", "DataView", "Date",
      "DisposableStack", "Error", "EvalError", "Float16Array", "Float32Array", "Float64Array", "Infinity", "Int16Array", "Int32Array", "Int8Array",
      "Intl", "Iterator", "JSON", "Map", "Math", "NaN", "Number", "Object", "Promise", "Proxy", "RangeError", "ReferenceError", "Reflect", "RegExp",
      "Set", "SharedArrayBuffer", "String", "Symbol", "SuppressedError", "SyntaxError", "Temporal", "TypeError", "URIError", "Uint16Array",
      "Uint32Array", "Uint8Array", "Uint8ClampedArray", "WeakMap", "WeakSet", "decodeURI", "decodeURIComponent", "encodeURI",
      "encodeURIComponent", "escape", "unescape", "isFinite", "isNaN", "parseFloat", "parseInt", "undefined",
    ].map((name) => [name, LANGUAGE()]),
  ),
  Function: "a language built-in; `--disallow-code-generation-from-strings` refuses a body given as a string",
  eval: "a language built-in; `--disallow-code-generation-from-strings` refuses every string it is given",
  WeakRef: "a language built-in; `deref` only reads, it calls nothing back (unlike `FinalizationRegistry`)",
  Atomics: "the language's shared-memory operations; `wait` and `waitAsync`, which wait on the clock, are locked",
  "Symbol(Symbol.toStringTag)": "the global object's tag",
  // The platform's data types.
  ...Object.fromEntries(
    [
      "AbortController", "Blob", "Buffer", "CloseEvent", "CustomEvent", "DOMException", "ErrorEvent", "Event", "EventTarget", "File", "FormData",
      "Headers", "MessageEvent", "QuotaExceededError", "Request", "Response", "TextDecoder", "TextEncoder", "URL", "URLPattern",
      "URLSearchParams", "atob", "btoa", "Performance", "PerformanceEntry", "PerformanceMark", "PerformanceMeasure", "PerformanceObserverEntryList",
      "PerformanceResourceTiming", "Navigator", "Storage", "Crypto", "CryptoKey", "SubtleCrypto",
    ].map((name) => [name, PLATFORM()]),
  ),
  AbortSignal: "a platform type: a signal is aborted by its controller or by `AbortSignal.any`; `timeout`, which waits on the clock, is locked",
  structuredClone: "copies a value at once, only without a transfer list (`cloneWithoutTransfer`): transferring a stream makes a message channel that keeps the process alive",
  queueMicrotask: "a microtask runs before the evaluation ends, as a promise job does",
  console: "writes through the process's `stdout` and `stderr`, which the parent caps; `console.time` reads `process.hrtime`",
  performance: "a clock and marks, as `process.hrtime` is; `PerformanceObserver`, which delivers later, is locked",
  navigator: "facts about the runtime; a `locks` request waiting on a held lock keeps nothing alive and ends with the run",
  crypto: "hashes, random values and `subtle`, whose work ends when it is done, as a loop would; no clock, nothing kept alive",
  // Web streams.
  ...Object.fromEntries(
    [
      "ByteLengthQueuingStrategy", "CountQueuingStrategy", "ReadableByteStreamController", "ReadableStream", "ReadableStreamBYOBReader",
      "ReadableStreamBYOBRequest", "ReadableStreamDefaultController", "ReadableStreamDefaultReader", "TextDecoderStream", "TextEncoderStream",
      "TransformStream", "TransformStreamDefaultController", "WritableStream", "WritableStreamDefaultController", "WritableStreamDefaultWriter",
      "CompressionStream", "DecompressionStream",
    ].map((name) => [name, STREAMS()]),
  ),
};

/** The reason a language built-in stays. */
function LANGUAGE(): string {
  return "a language built-in, frozen by `--frozen-intrinsics`: it computes and holds values, it schedules nothing";
}

/** The reason a platform data type stays. */
function PLATFORM(): string {
  return "a platform data type: it parses, encodes or holds values in memory; it schedules nothing and keeps nothing alive";
}

/** The reason a web stream type stays. */
function STREAMS(): string {
  return "web streams run on promise jobs and end with the work they do (compression too, on a worker thread): no clock, nothing kept alive";
}

/** The globals reviewed and locked, each with its reason; every global not in {@link GLOBALS_ALLOWED} is locked. */
export const GLOBALS_LOCKED: Readonly<Record<string, string>> = {
  fetch: "an outbound request",
  WebSocket: "an outbound connection",
  setTimeout: "schedules work for later",
  setInterval: "schedules work for later",
  setImmediate: "schedules work for later",
  clearTimeout: "nothing to cancel: the timers are locked",
  clearInterval: "nothing to cancel: the timers are locked",
  clearImmediate: "nothing to cancel: the timers are locked",
  localStorage: "web storage writes files",
  sessionStorage: "web storage, no use in a sandbox",
  MessageChannel: "an open port keeps the event loop alive and delivers messages later",
  MessagePort: "a port keeps the event loop alive and delivers messages later",
  BroadcastChannel: "keeps the event loop alive and delivers messages later",
  FinalizationRegistry: "calls back later, after a garbage collection",
  PerformanceObserver: "delivers its entries later",
  WebAssembly: "definitions and data logic have no use for it, and it is a second code path past `--disallow-code-generation-from-strings`",
};

/** The members of allowed globals that wait on the clock, locked before the globals are frozen. */
export const MEMBERS_LOCKED: Readonly<Record<string, string>> = {
  "AbortSignal.timeout": "aborts after a delay on the clock, a timer",
  "Atomics.waitAsync": "resolves after a delay on the clock, a timer",
  "Atomics.wait": "sleeps the thread on the clock; definitions have no shared memory to wait on",
};

/** {@link MEMBERS_LOCKED} as holder and name. */
const MEMBERS_LOCKED_AT: readonly (readonly [object, string, string])[] = [
  [AbortSignal, "timeout", "AbortSignal.timeout"],
  [Atomics, "waitAsync", "Atomics.waitAsync"],
  [Atomics, "wait", "Atomics.wait"],
];

// ── structuredClone without a transfer list ──

/**
 * Replace `structuredClone` with one that refuses a transfer list (ZN-M034): transferring a `ReadableStream`,
 * `WritableStream` or `TransformStream` makes a message channel inside Node that keeps the process alive. The
 * options are read once and never passed on, so a getter cannot answer one list to the check and another to the
 * clone. Left configurable here: `sealGlobals` pins it with the other allowed globals.
 */
function cloneWithoutTransfer(): void {
  const clone = Reflect.get(globalThis, "structuredClone") as (value: unknown) => unknown;
  Object.defineProperty(globalThis, "structuredClone", {
    value: function structuredClone(value: unknown, options?: { readonly transfer?: unknown }): unknown {
      const transfer = options === undefined || options === null ? undefined : options.transfer;
      if (transfer !== undefined && !(P.isArray(transfer) && transfer.length === 0)) throw impure("structuredClone with a transfer list");
      return clone(value);
    },
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

// ── The console streams ──

/**
 * The members left working on the prototypes of `process.stdout` and `process.stderr` below the stream classes
 * `freezeStreams` freezes, and on the prototypes of their native handle, each with its reason, keyed
 * `Class.prototype.member`. `sealStdio` replaces every other member with a ZN-M034 thrower. The sandbox's parent
 * gives both streams as pipes, so the chain is a socket's (`Socket`, then the handle's `Pipe`, `LibuvStreamWrap`,
 * `HandleWrap`, `AsyncWrap`); a member of another class (a terminal's or a file's stream) is locked as unlisted.
 * `test/seal-stdio.test.ts` enumerates the chain on the pinned Node and fails on a member in neither list.
 */
export const STDIO_ALLOWED: Readonly<Record<string, string>> = {
  "Socket.prototype._unrefTimer": "Node calls it on every write; it refreshes only a timer `setTimeout` made, and that is locked",
  "Socket.prototype._final": "ends the writable side when the stream ends",
  "Socket.prototype.end": "ends console output; nothing scheduled, nothing kept alive",
  "Socket.prototype.destroySoon": "the stream's own close path",
  "Socket.prototype._destroy": "the stream's own close path, after a write error",
  "Socket.prototype._writeGeneric": "console writes go through it",
  "Socket.prototype._writev": "console writes go through it",
  "Socket.prototype._write": "console writes go through it",
  "Socket.prototype.Symbol(kAfterAsyncWrite)": "Node calls it when a write completes",
  "Socket.prototype.Symbol(kUpdateTimer)": STDIO_FIXED(),
  "Socket.prototype._handle": STDIO_FIXED(),
  "Socket.prototype._connecting": STDIO_FIXED(),
  "Socket.prototype.readyState": STDIO_FIXED(),
  "Socket.prototype.bufferSize": STDIO_FIXED(),
  "Socket.prototype.bytesRead": STDIO_FIXED(),
  "Socket.prototype.remoteAddress": STDIO_FIXED(),
  "Socket.prototype.remoteFamily": STDIO_FIXED(),
  "Socket.prototype.remotePort": STDIO_FIXED(),
  "Socket.prototype.localAddress": STDIO_FIXED(),
  "Socket.prototype.localPort": STDIO_FIXED(),
  "Socket.prototype.localFamily": STDIO_FIXED(),
  "Socket.prototype._bytesDispatched": STDIO_FIXED(),
  "Socket.prototype.bytesWritten": STDIO_FIXED(),
  "Socket.prototype.pending": "a getter: whether the socket has a handle; reads only",
  "LibuvStreamWrap.prototype.writev": "console writes go through it",
  "LibuvStreamWrap.prototype.writeBuffer": "console writes go through it",
  "LibuvStreamWrap.prototype.writeAsciiString": "console writes go through it",
  "LibuvStreamWrap.prototype.writeUtf8String": "console writes go through it",
  "LibuvStreamWrap.prototype.writeUcs2String": "console writes go through it",
  "LibuvStreamWrap.prototype.writeLatin1String": "console writes go through it",
  "LibuvStreamWrap.prototype.shutdown": "ends the writable side when the stream ends",
  "LibuvStreamWrap.prototype.readStop": "stops reading; keeps nothing alive",
  "LibuvStreamWrap.prototype.setBlocking": "makes writes to the pipe synchronous; schedules nothing, keeps nothing alive",
  "LibuvStreamWrap.prototype.isStreamBase": "a flag Node reads on the handle",
  "LibuvStreamWrap.prototype.writeQueueSize": STDIO_FIXED(),
  "LibuvStreamWrap.prototype.fd": STDIO_FIXED(),
  "LibuvStreamWrap.prototype._externalStream": STDIO_FIXED(),
  "LibuvStreamWrap.prototype.bytesRead": STDIO_FIXED(),
  "LibuvStreamWrap.prototype.bytesWritten": STDIO_FIXED(),
  "LibuvStreamWrap.prototype.onread": STDIO_FIXED(),
  "HandleWrap.prototype.close": "the stream's own close path",
  "HandleWrap.prototype.hasRef": "reads whether the handle holds the loop; it holds nothing",
  "HandleWrap.prototype.unref": "only lets the loop end sooner",
  "AsyncWrap.prototype.getAsyncId": "Node reads the handle's async id when it writes",
};

/** The reason a member Node defines non-configurable stays: it cannot be replaced, and it is a getter that reads. */
function STDIO_FIXED(): string {
  return "a getter Node defines non-configurable, so it cannot be replaced; it reads the socket's state only";
}

/** The members of the console streams' chain reviewed and locked, each with its reason. */
export const STDIO_LOCKED: Readonly<Record<string, string>> = {
  "Socket.prototype.constructor": "makes a new socket, which has no use in a sandbox",
  "Socket.prototype.setTimeout": "makes a timer on the socket, whose class makes more timers",
  "Socket.prototype._onTimeout": "the socket timer's callback",
  "Socket.prototype.setNoDelay": "a network setting",
  "Socket.prototype.setKeepAlive": "a network setting",
  "Socket.prototype.setTypeOfService": "a network setting",
  "Socket.prototype.getTypeOfService": "a network setting",
  "Socket.prototype.address": "network facts",
  "Socket.prototype._getpeername": "network facts",
  "Socket.prototype._getsockname": "network facts",
  "Socket.prototype.connect": "an outbound connection",
  "Socket.prototype.ref": "keeps the event loop alive",
  "Socket.prototype.unref": "changes whether the stream holds the loop; no use in a sandbox",
  "Socket.prototype._read": "reading starts the handle, which can keep the loop alive",
  "Socket.prototype.read": "reading starts the handle, which can keep the loop alive",
  "Socket.prototype.resume": "reading starts the handle, which can keep the loop alive",
  "Socket.prototype.pause": "the reading side, no use for console output",
  "Socket.prototype.resetAndDestroy": "resets the connection",
  "Socket.prototype._reset": "resets the connection",
  "Socket.prototype.Symbol(kReinitializeHandle)": "swaps the socket's handle",
  "Socket.prototype.Symbol(messaging_transfer_list_symbol)": "transfers the socket to another thread",
  "Socket.prototype.Symbol(messaging_transfer_symbol)": "transfers the socket to another thread",
  "Socket.prototype.Symbol(messaging_deserialize_symbol)": "transfers the socket to another thread",
  "Pipe.prototype.constructor": "makes a new pipe handle",
  "Pipe.prototype.bind": "binds a socket file",
  "Pipe.prototype.listen": "listens for connections, keeping the loop alive",
  "Pipe.prototype.connect": "an outbound connection",
  "Pipe.prototype.open": "opens a descriptor as a pipe",
  "Pipe.prototype.fchmod": "changes a socket file's mode",
  "LibuvStreamWrap.prototype.constructor": "the handle class, no use in a sandbox",
  "LibuvStreamWrap.prototype.readStart": "reading keeps the loop alive",
  "LibuvStreamWrap.prototype.hasPendingRead": "the reading side, no use for console output",
  "LibuvStreamWrap.prototype.useUserBuffer": "the reading side, no use for console output",
  "HandleWrap.prototype.constructor": "the handle class, no use in a sandbox",
  "HandleWrap.prototype.ref": "keeps the event loop alive",
  "AsyncWrap.prototype.constructor": "the handle class, no use in a sandbox",
  "AsyncWrap.prototype.asyncReset": "changes the handle's async identity",
  "AsyncWrap.prototype.getAsyncContextFrameForDebuggingOnly": "a debugging hook",
  "AsyncWrap.prototype.getProviderType": "the handle's internal kind, no use in a sandbox",
};

/** The class name of each prototype of the console streams' chain, as it was when first seen. */
const STDIO_CLASS_NAMES = new WeakMap<object, string>();

/** Where the walk up a console stream's chain stops: the stream classes `freezeStreams` freezes, and above them. */
function stdioStops(): Set<unknown> {
  return new Set<unknown>([Stream, Readable, Writable, Duplex, Transform, PassThrough].map((stream) => stream.prototype).concat([EventEmitter.prototype, Object.prototype, null]));
}

/**
 * Every member of the console streams' chain, keyed `Class.prototype.member`: the prototypes of `process.stdout`
 * and `process.stderr` up to the stream classes, and of their native handles up to `Object.prototype`.
 */
export function stdioMembers(): Map<string, { readonly holder: object; readonly key: PropertyKey; readonly found: PropertyDescriptor }> {
  const stops = stdioStops();
  const prototypes = new Set<object>();
  const climb = (start: unknown): void => {
    for (let at: unknown = start; (typeof at === "object" || typeof at === "function") && at !== null && !stops.has(at); at = Object.getPrototypeOf(at)) prototypes.add(at);
  };
  for (const stream of [process.stdout, process.stderr]) {
    climb(Object.getPrototypeOf(stream));
    climb(Object.getPrototypeOf(Reflect.get(stream, "_handle") ?? null));
  }
  const members = new Map<string, { readonly holder: object; readonly key: PropertyKey; readonly found: PropertyDescriptor }>();
  for (const holder of prototypes) {
    // Named once, from the constructor it had before the seal replaced it.
    let className = STDIO_CLASS_NAMES.get(holder);
    if (className === undefined) {
      const named: unknown = P.getOwnPropertyDescriptor(holder, "constructor")?.value;
      className = typeof named === "function" ? named.name : "?";
      STDIO_CLASS_NAMES.set(holder, className);
    }
    for (const key of Reflect.ownKeys(holder)) {
      const found = P.getOwnPropertyDescriptor(holder, key);
      if (found !== undefined) members.set(`${className}.prototype.${String(key)}`, { holder, key, found });
    }
  }
  return members;
}

/**
 * Seal the console streams' chain by {@link STDIO_ALLOWED}: an allowed member is pinned (non-writable,
 * non-configurable), every other member becomes a non-configurable ZN-M034 thrower, a function value or a getter.
 * A member already not configurable is left as it is (the test names each). Run before any module code: a socket's
 * `setTimeout` would leave a timer whose class makes new timers on the stream.
 */
function sealStdio(): void {
  for (const [name, { holder, key, found }] of stdioMembers()) {
    if (found.configurable !== true) continue;
    if (P.hasOwn(STDIO_ALLOWED, name)) {
      if (P.hasOwn(found, "value")) Object.defineProperty(holder, key, { value: found.value, writable: false, configurable: false, enumerable: found.enumerable === true });
      else {
        // oxlint-disable-next-line typescript/unbound-method -- the accessors are moved, never called here
        const { get, set } = found;
        Object.defineProperty(holder, key, { ...(get === undefined ? {} : { get }), ...(set === undefined ? {} : { set }), configurable: false, enumerable: found.enumerable === true });
      }
      continue;
    }
    const refused = function refused(): never {
      throw impure(name);
    };
    Object.defineProperty(holder, key, P.hasOwn(found, "value") && typeof found.value === "function" ? { value: refused, writable: false, configurable: false, enumerable: found.enumerable === true } : { get: refused, configurable: false, enumerable: found.enumerable === true });
  }
}
