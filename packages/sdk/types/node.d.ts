// The few Node.js APIs the SDK build and its tests use, declared by hand instead of depending on a
// type package. Only what is called is declared; extend it when a new API is needed.

interface ImportMeta {
  readonly url: string;
  readonly dirname: string;
  readonly filename: string;
  resolve(specifier: string): string;
}

interface ErrorConstructor {
  captureStackTrace(target: object, from?: (...args: never[]) => unknown): void;
}

declare function setTimeout(callback: () => void, ms: number): unknown;
declare function clearTimeout(timer: unknown): void;

declare class TextEncoder {
  encode(text: string): Uint8Array;
}

declare class AbortSignal {
  readonly aborted: boolean;
  addEventListener(type: "abort", listener: () => void, options?: { readonly once?: boolean }): void;
  removeEventListener(type: "abort", listener: () => void): void;
}

declare class AbortController {
  readonly signal: AbortSignal;
  abort(): void;
}

declare class TextDecoder {
  constructor(label?: "utf-8", options?: { readonly fatal?: boolean });
  decode(bytes: ArrayBuffer | Uint8Array): string;
}

declare class URL {
  constructor(input: string, base?: string | URL);
  readonly href: string;
  readonly protocol: string;
  readonly pathname: string;
}

declare module "node:fs" {
  export function readFileSync(path: string, encoding: "utf8"): string;
  export function writeFileSync(path: string, data: string): void;
  export function existsSync(path: string): boolean;
  export function readdirSync(path: string): string[];
  export function mkdirSync(path: string, options: { recursive: true }): void;
  export function mkdtempSync(prefix: string): string;
  export function rmSync(path: string, options: { recursive: true; force: true }): void;
  export function cpSync(from: string, to: string, options: { recursive: true }): void;
  export function realpathSync(path: string): string;
  export function symlinkSync(target: string, path: string): void;
  export function linkSync(existing: string, path: string): void;
  export interface Stats {
    readonly size: number;
    readonly nlink: number;
    readonly uid: number;
    readonly mode: number;
    readonly mtimeMs: number;
    isFile(): boolean;
    isDirectory(): boolean;
    isSymbolicLink(): boolean;
  }
  export function lstatSync(path: string): Stats;
  export function lstatSync(path: string, options: { throwIfNoEntry: false }): Stats | undefined;
  export function fstatSync(fd: number): Stats;
  export function openSync(path: string, flags: number): number;
  export function closeSync(fd: number): void;
  export function readFileSync(fd: number): Uint8Array;
  export function readFileSync(fd: number, encoding: "utf8"): string;
  export function readFileSync(path: string): Uint8Array;
  export function writeFileSync(path: string, data: Uint8Array): void;
  export function writeSync(fd: number, data: Uint8Array, offset: number, length: number): number;
  export const constants: {
    readonly O_RDONLY: number;
    readonly O_NOFOLLOW: number;
    readonly O_NONBLOCK: number;
    readonly O_WRONLY: number;
    readonly O_CREAT: number;
    readonly O_EXCL: number;
    readonly O_DIRECTORY: number;
  };
  /** The first folder it made, `undefined` when every folder existed. */
  export function mkdirSync(path: string, options: { recursive?: boolean; mode: number }): string | undefined;
  export function writeFileSync(path: string, data: string, options: { mode: number; flag?: "wx" }): void;
  export function rmSync(path: string, options: { force: true }): void;
  export function renameSync(from: string, to: string): void;
  export function statSync(path: string): Stats & { readonly mtimeMs: number };
  export function utimesSync(path: string, atime: number, mtime: number): void;
  export function readSync(fd: number, buffer: Uint8Array, offset: number, length: number, position: number): number;
  export function chmodSync(path: string, mode: number): void;
  export function openSync(path: string, flags: number, mode: number): number;
  export function writeFileSync(fd: number, data: string): void;
  export function fsyncSync(fd: number): void;
  export function unlinkSync(path: string): void;
  export function mkdirSync(path: string): void;
}

declare module "node:crypto" {
  export function randomUUID(): string;
  export interface Hash {
    update(data: string, encoding: "utf8"): Hash;
    update(data: Uint8Array): Hash;
    digest(encoding: "hex"): string;
  }
  export function createHash(algorithm: "sha256"): Hash;
  export interface Hmac {
    update(data: string, encoding: "utf8"): Hmac;
    digest(encoding: "hex"): string;
  }
  export interface KeyObject {
    readonly type: "secret";
  }
  export function createSecretKey(key: Uint8Array): KeyObject;
  export function createHmac(algorithm: "sha256", key: string | KeyObject): Hmac;
  export function randomBytes(size: number): { toString(encoding: "hex"): string };
  export function timingSafeEqual(a: Uint8Array, b: Uint8Array): boolean;
}

declare module "node:child_process" {
  interface Readable {
    setEncoding(encoding: "utf8"): void;
    on(event: "data", listener: (chunk: string) => void): void;
    /** Without `setEncoding`: the bytes as they arrive. */
    on(event: "data", listener: (chunk: Uint8Array) => void): void;
    destroy(): void;
  }
  interface Writable {
    /** `written` runs once the data was handed to the system. */
    write(data: string | Uint8Array, written?: () => void): boolean;
    end(data?: string | Uint8Array): void;
    destroy(): void;
    on(event: "error", listener: (error: Error) => void): void;
  }
  export interface ChildProcess {
    readonly pid: number | undefined;
    readonly stdin: Writable;
    readonly stdout: Readable;
    readonly stderr: Readable;
    readonly stdio: readonly [Writable, Readable, Readable, Readable | undefined];
    kill(signal?: string): boolean;
    on(event: "close", listener: (code: number | null, signal: string | null) => void): void;
    on(event: "exit", listener: (code: number | null, signal: string | null) => void): void;
    on(event: "error", listener: (error: Error) => void): void;
  }
  export function spawn(
    command: string,
    args: readonly string[],
    options: { readonly cwd?: string; readonly env: Readonly<Record<string, string>>; readonly stdio: readonly ("pipe" | "ignore")[]; readonly detached?: boolean },
  ): ChildProcess;
  export function execFileSync(command: string, args: readonly string[], options: { readonly encoding: "utf8"; readonly timeout?: number; readonly input?: string; readonly env?: Readonly<Record<string, string>> }): string;
}

declare module "node:path" {
  export function join(...parts: string[]): string;
  export function resolve(...parts: string[]): string;
  export function relative(from: string, to: string): string;
  export function dirname(path: string): string;
  export function basename(path: string, suffix?: string): string;
  export function isAbsolute(path: string): boolean;
  export const sep: string;
}

declare module "node:url" {
  export function pathToFileURL(path: string): URL;
  export function fileURLToPath(url: string | URL): string;
}

declare module "node:os" {
  export function tmpdir(): string;
  export function homedir(): string;
  export function availableParallelism(): number;
}

declare module "node:module" {
  export interface ResolveContext {
    readonly parentURL?: string;
  }
  export interface ResolveResult {
    readonly url: string;
    readonly format?: string | null;
    readonly shortCircuit?: boolean;
  }
  export interface LoadContext {
    readonly format?: string | null;
  }
  export interface LoadResult {
    readonly format?: string | null;
    readonly source?: string | ArrayBuffer | Uint8Array | null;
    readonly shortCircuit?: boolean;
  }
  export interface Hooks {
    resolve?: (
      specifier: string,
      context: ResolveContext,
      nextResolve: (specifier: string, context?: ResolveContext) => ResolveResult,
    ) => ResolveResult;
    load?: (url: string, context: LoadContext, nextLoad: (url: string, context?: LoadContext) => LoadResult) => LoadResult;
  }
  export function registerHooks(hooks: Hooks): { deregister(): void };
  /** Experimental in Node; "strip" mode replaces types with spaces, so positions stay. */
  export function stripTypeScriptTypes(code: string, options: { mode: "strip" }): string;
  /** The module compile cache (`compile-cache.ts`): never throws; `status` says whether it is on. */
  export function enableCompileCache(options: { readonly directory: string; readonly readOnly?: boolean }): { readonly status: number; readonly message?: string; readonly directory?: string };
  export function flushCompileCache(): void;
  /** The folder of this Node version and flags inside the compile cache folder, `undefined` when it is off. */
  export function getCompileCacheDir(): string | undefined;
  /** A CommonJS `require` resolving from `path` (a file URL or path): `view-parse.ts` loads Vue's parser with it on the first view. */
  export function createRequire(path: string | URL): (id: string) => unknown;
  export const constants: { readonly compileCacheStatus: { readonly FAILED: number; readonly ENABLED: number; readonly ALREADY_ENABLED: number; readonly DISABLED: number } };
}

declare module "node:process" {
  interface Stream {
    write(text: string, done?: () => void): boolean;
  }
  const process: {
    readonly argv: readonly string[];
    readonly env: Readonly<Record<string, string | undefined>>;
    readonly execPath: string;
    readonly versions: { readonly node: string };
    readonly version: string;
    readonly pid: number;
    /** The user id of the process; absent on Windows. */
    readonly getuid?: () => number;
    exitCode: number | undefined;
    emitWarning: (warning: string | Error, ...rest: unknown[]) => void;
    cwd(): string;
    exit(code?: number): never;
    kill(pid: number, signal: string): boolean;
    /** A built-in module by its `node:` name; undefined when this Node has none by that name (or a flag turned it off). */
    getBuiltinModule(id: string): unknown;
    on(event: "uncaughtException" | "unhandledRejection", listener: (error: unknown) => void): void;
    on(event: "exit", listener: () => void): void;
    removeListener(event: "uncaughtException" | "unhandledRejection", listener: (error: unknown) => void): void;
    readonly stdin: AsyncIterable<string> & {
      setEncoding(encoding: "utf8"): void;
      on(event: "data", listener: (chunk: string) => void): void;
      on(event: "end", listener: () => void): void;
      on(event: "error", listener: (error: Error) => void): void;
      /** Stop keeping the process alive for it; a pipe has it, a file does not. */
      unref?: () => void;
    };
    readonly stdout: Stream;
    readonly stderr: Stream;
  };
  export default process;
}

declare module "node:util" {
  export const types: {
    /** Whether `value` is a Proxy, answered without running any of its traps. */
    isProxy(value: unknown): boolean;
  };
}

declare module "node:test" {
  export function test(name: string, fn: () => void | Promise<void>): void;
  export function test(name: string, options: { readonly skip: boolean }, fn: () => void | Promise<void>): void;
}

declare module "node:assert/strict" {
  interface Assert {
    (value: unknown, message?: string): asserts value;
    ok(value: unknown, message?: string): asserts value;
    equal<T>(actual: unknown, expected: T, message?: string): asserts actual is T;
    deepEqual<T>(actual: unknown, expected: T, message?: string): asserts actual is T;
    notEqual(actual: unknown, expected: unknown, message?: string): void;
    match(value: string, pattern: RegExp, message?: string): void;
    throws(fn: () => unknown, expected?: RegExp | ((error: unknown) => boolean), message?: string): void;
    rejects(
      fn: () => Promise<unknown>,
      expected?: RegExp | ((error: unknown) => boolean),
      message?: string,
    ): Promise<void>;
  }
  const assert: Assert;
  export default assert;
}

declare module "node:stream" {
  interface StreamClass {
    readonly prototype: object;
  }
  export const Stream: StreamClass;
  export const Readable: StreamClass;
  export const Writable: StreamClass;
  export const Duplex: StreamClass;
  export const Transform: StreamClass;
  export const PassThrough: StreamClass;
}

declare module "node:events" {
  export const EventEmitter: { readonly prototype: object };
}

declare module "node:timers" {
  export function setImmediate(callback: () => void): unknown;
}

declare module "node:perf_hooks" {
  export const performance: { now(): number };
}

declare module "node:v8" {
  export function getHeapStatistics(): { readonly total_allocated_bytes: number; readonly heap_size_limit: number };
}

declare module "node:worker_threads" {
  /** The parse of a view file runs in one (`view-parse.ts`), bounded in time and heap. */
  export class MessagePort {
    postMessage(value: unknown): void;
    on(event: "message", listener: (value: unknown) => void): this;
    close(): void;
  }
  export class MessageChannel {
    readonly port1: MessagePort;
    readonly port2: MessagePort;
  }
  export interface ResourceLimits {
    readonly maxOldGenerationSizeMb?: number;
    readonly maxYoungGenerationSizeMb?: number;
    readonly codeRangeSizeMb?: number;
    readonly stackSizeMb?: number;
  }
  export interface WorkerOptions {
    readonly workerData?: unknown;
    readonly transferList?: readonly MessagePort[];
    readonly resourceLimits?: ResourceLimits;
    readonly execArgv?: readonly string[];
    readonly env?: Readonly<Record<string, string | undefined>>;
  }
  export class Worker {
    constructor(file: string | URL, options?: WorkerOptions);
    on(event: "error", listener: (error: unknown) => void): this;
    unref(): void;
    terminate(): Promise<number>;
  }
  export const isMainThread: boolean;
  export const workerData: unknown;
  /** The next message queued on `port`, read without waiting; `undefined` when there is none. */
  export function receiveMessageOnPort(port: MessagePort): { readonly message: unknown } | undefined;
}

declare module "node:buffer" {
  /** V8's longest string, in UTF-16 units: what one parser answer is decoded into (`shadow.ts`, #921). */
  export const constants: { readonly MAX_STRING_LENGTH: number };
}
