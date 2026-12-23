// The test harness `zn test` runs inside the logic engine (QuickJS), next to a module's bundle and its
// logic tests (`tests.ts` builds that module). It stands in for the two Node.js modules logic tests use,
// `node:test` (test, describe, it, with skip and todo) and `node:assert/strict`, with the same meaning
// for what logic tests do: strict equality, strict deep equality (typed arrays, BigInt, Map, Set, plain
// objects), throws, match. It uses only the globals logic may see (no console, Date, Promise or timers),
// so a test, like logic, is synchronous; a test returning a promise fails.
//
// No imports: this file is inlined into the test module as text, its `export`s blanked.

type TestFn = (context: { readonly name: string }) => unknown;

interface Options {
  readonly skip?: boolean | string;
  readonly todo?: boolean | string;
}

interface Case {
  readonly file: string;
  readonly name: string;
  readonly run: TestFn | undefined;
  readonly skip: boolean;
}

export interface CaseInfo {
  readonly file: string;
  readonly name: string;
  readonly skip: boolean;
}

export interface CaseResult {
  readonly ok: boolean;
  readonly skip: boolean;
  readonly message?: string;
  readonly stack?: string;
}

export class AssertionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "AssertionError";
  }
}

/** A short, deterministic rendering of a value for failure messages. */
export function show(value: unknown, depth = 0): string {
  if (typeof value === "bigint") return `${value}n`;
  if (typeof value === "string") return JSON.stringify(value);
  if (typeof value === "function") return `[Function ${value.name === "" ? "(anonymous)" : value.name}]`;
  if (typeof value === "symbol") return value.toString();
  if (value === null || typeof value !== "object") return String(value);
  if (depth > 4) return Array.isArray(value) ? "[Array]" : "[Object]";
  if (ArrayBuffer.isView(value) && !(value instanceof DataView)) {
    const items = Array.from(value as unknown as ArrayLike<unknown>, (v) => show(v, depth + 1));
    return `${value.constructor.name}(${items.length}) [${items.join(", ")}]`;
  }
  if (Array.isArray(value)) return `[${value.map((v) => show(v, depth + 1)).join(", ")}]`;
  if (value instanceof Map) return `Map(${value.size}) {${[...value].map(([k, v]) => `${show(k, depth + 1)} => ${show(v, depth + 1)}`).join(", ")}}`;
  if (value instanceof Set) return `Set(${value.size}) {${[...value].map((v) => show(v, depth + 1)).join(", ")}}`;
  if (value instanceof Error) return `${value.name}: ${value.message}`;
  const entries = Object.keys(value).map((k) => `${k}: ${show((value as Record<string, unknown>)[k], depth + 1)}`);
  return `{${entries.join(", ")}}`;
}

/** Strict deep equality as `assert.deepStrictEqual` sees it for the values logic tests use. */
export function deepEqual(a: unknown, b: unknown, seen: Map<object, object> = new Map()): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  if (seen.get(a) === b) return true;
  seen.set(a, b);
  if (ArrayBuffer.isView(a) && ArrayBuffer.isView(b)) {
    const x = a as unknown as ArrayLike<unknown>;
    const y = b as unknown as ArrayLike<unknown>;
    if (x.length !== y.length) return false;
    for (let i = 0; i < x.length; i += 1) if (!Object.is(x[i], y[i])) return false;
    return true;
  }
  if (a instanceof Map && b instanceof Map) {
    if (a.size !== b.size) return false;
    for (const [k, v] of a) if (!b.has(k) || !deepEqual(v, b.get(k), seen)) return false;
    return true;
  }
  if (a instanceof Set && b instanceof Set) {
    if (a.size !== b.size) return false;
    for (const v of a) if (!b.has(v)) return false;
    return true;
  }
  if (a instanceof Error && b instanceof Error && (a.name !== b.name || a.message !== b.message)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (const k of ka) {
    if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
    if (!deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k], seen)) return false;
  }
  return true;
}

function fail(message: string | Error | undefined, fallback: string): never {
  if (message instanceof Error) throw message;
  throw new AssertionError(message ?? fallback);
}

type Expected = RegExp | ((error: unknown) => unknown) | Record<string, unknown> | (new (...args: never[]) => Error);

function matches(error: unknown, expected: Expected | undefined): boolean {
  if (expected === undefined) return true;
  if (expected instanceof RegExp) return expected.test(error instanceof Error ? error.message : String(error));
  if (typeof expected === "function") {
    if (expected === Error || expected.prototype instanceof Error) return error instanceof expected;
    return (expected as (error: unknown) => unknown)(error) === true;
  }
  if (typeof error !== "object" || error === null) return false;
  return Object.keys(expected).every((k) => {
    const want = expected[k];
    const got = (error as Record<string, unknown>)[k];
    return want instanceof RegExp && typeof got === "string" ? want.test(got) : deepEqual(got, want);
  });
}

/** `node:assert/strict`: the default export is a function with the assertions as its properties. */
export function createAssert() {
  const ok = (value: unknown, message?: string | Error): void => {
    if (!value) fail(message, `The expression evaluated to a falsy value: ${show(value)}`);
  };
  const assertions = {
    ok,
    equal(actual: unknown, expected: unknown, message?: string | Error): void {
      if (!Object.is(actual, expected)) fail(message, `Expected values to be strictly equal:\n  actual:   ${show(actual)}\n  expected: ${show(expected)}`);
    },
    notEqual(actual: unknown, expected: unknown, message?: string | Error): void {
      if (Object.is(actual, expected)) fail(message, `Expected "actual" to be strictly unequal to: ${show(expected)}`);
    },
    deepEqual(actual: unknown, expected: unknown, message?: string | Error): void {
      if (!deepEqual(actual, expected)) fail(message, `Expected values to be strictly deep-equal:\n  actual:   ${show(actual)}\n  expected: ${show(expected)}`);
    },
    notDeepEqual(actual: unknown, expected: unknown, message?: string | Error): void {
      if (deepEqual(actual, expected)) fail(message, `Expected "actual" not to be strictly deep-equal to: ${show(expected)}`);
    },
    throws(fn: () => unknown, expected?: Expected | string, message?: string | Error): void {
      const [want, text] = typeof expected === "string" ? [undefined, expected] : [expected, message];
      try {
        fn();
      } catch (error) {
        if (!matches(error, want)) fail(text, `The error thrown does not match: ${show(error)}`);
        return;
      }
      fail(text, "Missing expected exception.");
    },
    doesNotThrow(fn: () => unknown, message?: string | Error): void {
      try {
        fn();
      } catch (error) {
        fail(message, `Got unwanted exception: ${show(error)}`);
      }
    },
    match(value: string, pattern: RegExp, message?: string | Error): void {
      if (typeof value !== "string" || !pattern.test(value)) fail(message, `The input did not match ${String(pattern)}: ${show(value)}`);
    },
    doesNotMatch(value: string, pattern: RegExp, message?: string | Error): void {
      if (typeof value !== "string" || pattern.test(value)) fail(message, `The input was expected not to match ${String(pattern)}: ${show(value)}`);
    },
    fail(message?: string | Error): never {
      return fail(message, "Failed");
    },
  };
  const strict = Object.assign((value: unknown, message?: string) => ok(value, message), assertions, {
    // oxlint-disable-next-line typescript/unbound-method -- assert's functions take no this
    strictEqual: assertions.equal,
    // oxlint-disable-next-line typescript/unbound-method -- assert's functions take no this
    notStrictEqual: assertions.notEqual,
    // oxlint-disable-next-line typescript/unbound-method -- assert's functions take no this
    deepStrictEqual: assertions.deepEqual,
    // oxlint-disable-next-line typescript/unbound-method -- assert's functions take no this
    notDeepStrictEqual: assertions.notDeepEqual,
    AssertionError,
  });
  return Object.assign(strict, { strict });
}

/** The engine side of `zn test`: the stand-ins for `node:test` and `node:assert/strict`, then the cases. */
export function createHarness() {
  const cases: Case[] = [];
  const prefix: string[] = [];
  let file = "";
  const register = (skip: boolean) => (name: string | TestFn | undefined, options?: Options | TestFn, fn?: TestFn): void => {
    const run = typeof name === "function" ? name : typeof options === "function" ? options : fn;
    const opts = typeof options === "object" ? options : {};
    const label = typeof name === "string" ? name : (run?.name ?? "") || "<anonymous>";
    const skipped = skip || run === undefined || Boolean(opts.skip) || Boolean(opts.todo);
    cases.push({ file, name: [...prefix, label].join(" > "), run, skip: skipped });
  };
  const group = (skip: boolean) => (name: string, fn: () => unknown): void => {
    if (skip) {
      cases.push({ file, name: [...prefix, name].join(" > "), run: undefined, skip: true });
      return;
    }
    prefix.push(name);
    try {
      fn();
    } finally {
      prefix.pop();
    }
  };
  const test = Object.assign(register(false), { skip: register(true), todo: register(true) });
  const describe = Object.assign(group(false), { skip: group(true), todo: group(true) });
  const nodeTest = { test, it: test, describe, suite: describe };
  const assert = createAssert();
  return {
    assert,
    nodeTest,
    /** Runs each test file's top level, registering its cases; a file that throws is one failed case. */
    load(files: readonly (readonly [string, (api: { assert: typeof assert; nodeTest: typeof nodeTest }) => void])[]): CaseInfo[] {
      for (const [path, body] of files) {
        file = path;
        try {
          body({ assert, nodeTest });
        } catch (error) {
          const thrown = error;
          cases.push({ file: path, name: "<file>", run: () => { throw thrown; }, skip: false });
        }
      }
      return cases.map((c) => ({ file: c.file, name: c.name, skip: c.skip }));
    },
    /** Runs case `index`. */
    run(index: number): CaseResult {
      const c = cases[index];
      if (c === undefined) return { ok: false, skip: false, message: `no test ${index}` };
      if (c.skip || c.run === undefined) return { ok: true, skip: true };
      try {
        const result = c.run({ name: c.name });
        if (typeof result === "object" && result !== null && typeof (result as { then?: unknown }).then === "function") {
          return { ok: false, skip: false, message: "the test returned a promise: tests run synchronously in the engine, like logic" };
        }
        return { ok: true, skip: false };
      } catch (error) {
        const message = error instanceof Error ? `${error.name}: ${error.message}` : `thrown: ${show(error)}`;
        const stack = error instanceof Error && typeof error.stack === "string" ? error.stack : undefined;
        return stack === undefined ? { ok: false, skip: false, message } : { ok: false, skip: false, message, stack };
      }
    },
  };
}
