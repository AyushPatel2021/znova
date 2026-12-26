// Evaluates a module folder's definitions. Runs only inside the sandbox process (`evaluate.ts`), which
// Node's permission model already confines; the guards here are a second layer that turns any attempt at
// I/O into a clear ZN-M034 error instead of a raw access-denied failure.

import { createHash, createHmac, createSecretKey } from "node:crypto";
import { EventEmitter } from "node:events";
import { existsSync, lstatSync, readdirSync } from "node:fs";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import process from "node:process";
import { Duplex, PassThrough, Readable, Stream, Transform, Writable } from "node:stream";
import { pathToFileURL } from "node:url";

import { disabledNames } from "./disabled.ts";
import type { ModuleParts } from "./emit.ts";
import { type Code, CODES, DefinitionError } from "./errors.ts";
import { importHooks } from "./hooks.ts";
import { P } from "./primordials.ts";
import type { Extension, Model } from "./model.ts";
import type { Module } from "./module.ts";
import type { Roles } from "./roles.ts";
import type { Schedule } from "./schedule.ts";
import type { Mail } from "./mail.ts";
import { mailFolders } from "./mail-files.ts";
import type { Mailbox } from "./mailbox.ts";
import type { Report } from "./report.ts";
import { type Generator, generatorFile } from "./generator.ts";
import { reportFolders } from "./template-files.ts";
import type { CheckedFiles } from "./shadow.ts";
import type { Security } from "./security.ts";
import { viewOf } from "./snapshot.ts";

// Computed when the SDK loads, before any module code runs (`hooks.ts`).
/** `@znova/sdk`, and the SDK libraries a model file may import by value (pure code, the same the bundle inlines). */
const SDK_URLS: ReadonlyMap<string, string> = new Map([
  ["@znova/sdk", new URL("./index.ts", import.meta.url).href],
  ["@znova/sdk/decimal", new URL("./decimal.ts", import.meta.url).href],
]);
/** The SDK's sources and the `typescript` package (the scanner `scan.ts` uses): code the hooks trust. */
const TRUSTED: readonly string[] = [new URL(".", import.meta.url).href, new URL(".", import.meta.resolve("typescript/package.json")).href];
/** `bundle.ts`, the one importer of a `data:` module: the logic bundle. */
const BUNDLE = { parent: new URL("./bundle.ts", import.meta.url).href, prefix: "data:text/javascript;charset=utf-8," };
const PURE_FIX = "module definitions are pure data: declare fields, filters and rules, and do the work in logic files";

let loading = false;
/**
 * Files of the module folder `module.ts` disables, relative to it; set once module.ts is evaluated, so
 * an import made by module.ts itself is not refused (module.ts only declares the module).
 */
let refusedImports: ReadonlySet<string> = new Set();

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
  for (const name of ["getBuiltinModule", "binding", "_linkedBinding", "dlopen", "loadEnvFile", "chdir", "kill", "abort", "_debugProcess", "_debugEnd"]) {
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

/**
 * Evaluate `module.ts`, every `models/*.ts` it does not list in `disabled`, `roles.ts`, `security.ts`,
 * `schedules.ts`, `mailboxes.ts`, the mail and report folders and every `generators/*.ts` of `dir`. What it returns are views (`snapshot.ts` `viewOf`): copies of what each
 * definition was when it was made, which no module code holds.
 * `afterModule` runs once `module.ts` is evaluated, before any model file (the sandbox bundles the logic
 * there, leaving out disabled logic files). One evaluation at a time.
 */
export async function loadModule(dir: string, checked: CheckedFiles, afterModule?: (module: Module) => Promise<void>): Promise<ModuleParts> {
  if (loading) {
    throw new DefinitionError("loadModule is already evaluating a module in this process", "evaluate one module per sandbox process", CODES.evaluation);
  }
  loading = true;
  const root = resolve(dir);
  // Every file loadModule imports, as URL strings, before any module code runs: later code only looks
  // them up, so a patched `URL` cannot point an import elsewhere.
  const modelFiles = modelFolder(root);
  const mailNames = mailFolders(root);
  const reportNames = reportFolders(root);
  const generatorFiles = generatorFolder(root);
  const named = [
    "module.ts",
    "security.ts",
    "roles.ts",
    "schedules.ts",
    "mailboxes.ts",
    ...modelFiles.map((f) => `models/${f}`),
    ...mailNames.map((n) => `mail/${n}/${n}.ts`),
    ...reportNames.map((n) => `reports/${n}/${n}.ts`),
    ...generatorFiles.map((f) => `generators/${f}`),
  ];
  const urls: ReadonlyMap<string, string> = new Map(named.map((file) => [file, pathToFileURL(join(root, file)).href]));
  const present = new Set(named.filter((file) => existsSync(join(root, file))));
  // Never removed: definition code may still run (promise callbacks) after loading returns, and the
  // process evaluates nothing else.
  guardImports(root, new Set(urls.values()), checked);
  const entry = (file: string): string => {
    const url = urls.get(file);
    if (url === undefined) throw new DefinitionError(`${file} was not listed before the definitions ran`, undefined, CODES.evaluation);
    return url;
  };
  try {
    if (!present.has("module.ts")) {
      throw new DefinitionError(`${root} has no module.ts`, "create module.ts with `export default defineModule({ ... })`");
    }
    const module = viewOf(expectKind<Module>(await importDefault(entry("module.ts")), "module", "module.ts", "export default defineModule({ ... })"), "the default export of module.ts");
    requireDisabledFiles(root, module.name, module.disabled);
    // From here on, an import of a disabled file is refused: a listed file is never evaluated.
    refusedImports = new Set(module.disabled);
    await afterModule?.(module);
    const models: Model[] = [];
    const extensions: Extension[] = [];
    const off = disabledNames(module.disabled, "models");
    for (const file of modelFiles.filter((f) => !off.has(f.slice(0, -".ts".length)))) {
      const definition = await importDefinition(entry(`models/${file}`), file);
      if (definition.kind === "model") {
        expectFile(file, definition.id.slice(definition.id.indexOf(":") + 1), definition.id);
        models.push(definition);
      } else {
        expectFile(file, definition.target.replace(":", "_"), `the extension of ${definition.target}`);
        extensions.push(definition);
      }
    }
    const security = present.has("security.ts")
      ? viewOf(expectKind<Security>(await importDefault(entry("security.ts")), "security", "security.ts", "export default defineSecurity({ ... })"), "the default export of security.ts")
      : undefined;
    const roles = present.has("roles.ts")
      ? viewOf(expectKind<Roles>(await importDefault(entry("roles.ts")), "roles", "roles.ts", "export default defineRoles({ ... })"), "the default export of roles.ts")
      : undefined;
    const schedules = present.has("schedules.ts") ? await importSchedules(entry("schedules.ts")) : [];
    const mails: Mail[] = [];
    for (const name of mailNames) mails.push(await importMail(entry(`mail/${name}/${name}.ts`), module.name, name));
    const mailboxes = present.has("mailboxes.ts") ? await importMailboxes(entry("mailboxes.ts")) : [];
    const reports: Report[] = [];
    for (const name of reportNames) reports.push(await importReport(entry(`reports/${name}/${name}.ts`), module.name, name));
    const generators: Generator[] = [];
    for (const file of generatorFiles) generators.push(await importGenerator(entry(`generators/${file}`), `generators/${file}`));
    return { module, models, extensions, security, roles, schedules, mails, mailboxes, reports, generators };
  } finally {
    loading = false;
  }
}

/** Import the module file at `url`, a string `loadModule` computed before any module code ran. */
async function importModule(url: string): Promise<Record<string, unknown>> {
  return (await import(url)) as Record<string, unknown>;
}

async function importDefault(url: string): Promise<unknown> {
  return (await importModule(url))["default"];
}

/** A file in `models/` exports exactly one `defineModel` or `extendModel` result. */
async function importDefinition(url: string, file: string): Promise<Model | Extension> {
  const exported = Object.values(await importModule(url)).filter(
    (value): value is Model | Extension => isKind(value, "model") || isKind(value, "extension"),
  );
  // The same definition exported under two names is still one definition.
  const found = [...new Set(exported)];
  if (found.length !== 1 || found[0] === undefined) {
    throw new DefinitionError(`models/${file} exports ${found.length} model definitions`, "export exactly one defineModel or extendModel result per file");
  }
  return viewOf(found[0], `the definition models/${file} exports`);
}

function expectFile(file: string, entity: string, what: string): void {
  if (file !== `${entity}.ts`) {
    throw new DefinitionError(`${what} is defined in models/${file}`, `move it to models/${entity}.ts`);
  }
}

function expectKind<T>(value: unknown, kind: string, file: string, fix: string): T {
  if (!isKind(value, kind)) {
    throw new DefinitionError(`${file} has no default export of a ${kind} definition`, fix);
  }
  return value as T;
}

function isKind(value: unknown, kind: string): boolean {
  return typeof value === "object" && value !== null && (value as { kind?: unknown }).kind === kind;
}

/**
 * Files inside `root` may import only `@znova/sdk` and other `.ts` files inside `root`; every file of
 * `root` loads as an ES module (ZN-M094: a `.ts` file with no import or export would run as CommonJS,
 * whose `module.constructor._load` reaches every built-in module, and a `.cts` or `.js` file the same);
 * only the SDK and the `typescript` package import anything else, and only built-ins, each other and
 * `entries` (`hooks.ts`), and a file loads only when its bytes hash as `hashes` says (the SHA-256 the
 * parent took when it checked the file, `shadow.ts`). Registered before any module code runs, from
 * strings computed before it.
 * Whether a file gives `today`, `always` or `never` another meaning was decided before the sandbox
 * started (`shadow.ts`, ZN-M092).
 */
function guardImports(root: string, entries: ReadonlySet<string>, checked: CheckedFiles): void {
  registerHooks(
    importHooks({
      rootUrl: pathToFileURL(root).href + "/",
      trusted: TRUSTED,
      entries,
      hashes: checked.hashes,
      unreadable: checked.unreadable,
      sdk: SDK_URLS,
      bundle: BUNDLE,
      refused: () => refusedImports,
      impure,
    }),
  );
}

/** Every `disabled` entry names an existing file of the module folder `dir`; a typo is ZN-M041 listing the files there. */
export function requireDisabledFiles(dir: string, module: string, disabled: readonly string[]): void {
  for (const entry of disabled) {
    const path = join(dir, entry);
    if (existsSync(path) && lstatSync(path).isFile()) continue;
    const folder = entry.slice(0, entry.indexOf("/"));
    const extension = folder === "views" ? ".vue" : ".ts";
    const files = existsSync(join(dir, folder))
      ? readdirSync(join(dir, folder))
          .filter((f) => f.endsWith(extension) && !f.endsWith(".test.ts"))
          .sort()
          .map((f) => `${folder}/${f}`)
      : [];
    throw new DefinitionError(
      `disabled of ${module} names ${entry}, which is not a file of the module`,
      `name one of: ${files.join(", ") || `(no files in ${folder}/)`}`,
      CODES.disabledEntry,
    );
  }
}

/**
 * Every `models/*.ts` file of the real folder `dir` either produced its model or extension in the
 * template the sandbox reported, or is disabled; anything else in `models/` is refused (`modelFolder`). Run by the parent, which trusts neither the reported
 * list nor the reported definitions: a file that silently vanished would have its lockfile entry
 * retired. A mismatch is ZN-M036.
 */
export function requireModelFiles(
  dir: string,
  template: { readonly name: string; readonly models: readonly { readonly id: string }[]; readonly extensions: readonly { readonly target: string }[]; readonly disabled: readonly string[] },
): void {
  const files = modelFolder(dir);
  const produced = new Set([...template.models.map((m) => m.id.slice(template.name.length + 1)), ...template.extensions.map((e) => e.target.replace(":", "_"))]);
  const off = disabledNames(template.disabled, "models");
  const missing = files
    .map((f) => f.slice(0, -".ts".length))
    .filter((name) => !produced.has(name) && !off.has(name));
  if (missing.length > 0) {
    throw new DefinitionError(
      `the sandbox reported no definition for ${missing.map((n) => `models/${n}.ts`).join(", ")}, which module.ts does not disable`,
      "a definition changed what the build reports; remove the code that does it",
      CODES.evaluation,
    );
  }
}

/** Every `defineSchedule` result `schedules.ts` exports, sorted by name; the same one twice counts once. */
async function importSchedules(path: string): Promise<Schedule[]> {
  const found = [...new Set(Object.values(await importModule(path)).filter((value): value is Schedule => isKind(value, "schedule")))].map((s) => viewOf(s, "a schedule schedules.ts exports"));
  if (found.length === 0) {
    throw new DefinitionError("schedules.ts exports no schedule", "export each schedule: export const nightly = defineSchedule({ ... })");
  }
  const names = found.map((s) => s.json.name);
  const twice = names.find((name, i) => names.indexOf(name) !== i);
  if (twice !== undefined) throw new DefinitionError(`schedule ${twice} is defined twice in schedules.ts`, "give each schedule its own name");
  return found.sort((a, b) => (a.json.name < b.json.name ? -1 : 1));
}

/** `mail/<name>/<name>.ts` exports exactly one `mail(...)` result, whose id is `<module>:<name>`. */
async function importMail(url: string, module: string, name: string): Promise<Mail> {
  const file = `mail/${name}/${name}.ts`;
  const found = [...new Set(Object.values(await importModule(url)).filter((value): value is Mail => isKind(value, "mail")))];
  if (found.length !== 1 || found[0] === undefined) {
    throw new DefinitionError(`${file} exports ${found.length} mail definitions`, "export exactly one mail(...) result per mail folder", CODES.mailFiles);
  }
  const mail = viewOf(found[0], `the mail ${file} exports`);
  if (mail.json.id !== `${module}:${name}`) {
    throw new DefinitionError(`${file} defines ${mail.json.id}`, `name it ${module}:${name}, or move it to mail/${mail.json.id.slice(mail.json.id.indexOf(":") + 1)}/`, CODES.mailFiles);
  }
  return mail;
}

/** Every `mailbox(...)` result `mailboxes.ts` exports, sorted by id; the same one twice counts once. */
async function importMailboxes(path: string): Promise<Mailbox[]> {
  const found = [...new Set(Object.values(await importModule(path)).filter((value): value is Mailbox => isKind(value, "mailbox")))].map((b) => viewOf(b, "a mailbox mailboxes.ts exports"));
  if (found.length === 0) {
    throw new DefinitionError("mailboxes.ts exports no mailbox", 'export each mailbox: export const Support = mailbox("<module>:support", { ... })', CODES.mailbox);
  }
  const ids = found.map((b) => b.json.id);
  const twice = ids.find((id, i) => ids.indexOf(id) !== i);
  if (twice !== undefined) throw new DefinitionError(`mailbox ${twice} is defined twice in mailboxes.ts`, "give each mailbox its own name", CODES.mailbox);
  return found.sort((a, b) => (a.json.id < b.json.id ? -1 : 1));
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

// ── Reports (decisions 7.24 part 3) ──

/** `reports/<name>/<name>.ts` exports exactly one `report(...)` result, whose id is `<module>:<name>`. */
async function importReport(url: string, module: string, name: string): Promise<Report> {
  const file = `reports/${name}/${name}.ts`;
  const found = [...new Set(Object.values(await importModule(url)).filter((value): value is Report => isKind(value, "report")))];
  if (found.length !== 1 || found[0] === undefined) {
    throw new DefinitionError(`${file} exports ${found.length} report definitions`, "export exactly one report(...) result per report folder", CODES.report);
  }
  const report = viewOf(found[0], `the report ${file} exports`);
  if (report.json.id !== `${module}:${name}`) {
    throw new DefinitionError(`${file} defines ${report.json.id}`, `name it ${module}:${name}, or move it to reports/${report.json.id.slice(report.json.id.indexOf(":") + 1)}/`, CODES.report);
  }
  return report;
}

// ── Volume generators (decisions 7.26 part 5) ──

const GENERATOR_FOLDER_FIX = "keep one generators/<entity>.ts (or generators/<owner>_<entity>.ts) file per model directly in generators/, tests as <name>.test.ts";

/**
 * The definition files of `dir`'s `generators/` folder (its `.test.ts` files left out), sorted; none without the
 * folder. Anything else there (a folder, a link, a file that is not a snake_case `.ts` file) is ZN-E509, so a
 * recipe never vanishes quietly from `dist/generators.json`. Run on both sides: the sandbox on its copy, the
 * parent on the real folder (`requireGeneratorFiles`).
 */
function generatorFolder(dir: string): string[] {
  return definitionFolder(dir, "generators", GENERATOR_FOLDER_FIX, CODES.generator);
}

/**
 * `file` (`generators/<name>.ts`) exports exactly one `generator(...)` or `extendGenerator(...)` result, in the file
 * its model names (`generatorFile`), and every function its `fn` recipes name is a function the file exports
 * (ZN-E505; the parent checks the rest again, `generator.ts` `readGenerators`). Malformed is ZN-E509.
 */
async function importGenerator(url: string, file: string): Promise<Generator> {
  const exports = await importModule(url);
  const found = [...new Set(Object.values(exports).filter((value): value is Generator => isKind(value, "generator") || isKind(value, "extend_generator")))];
  if (found.length !== 1 || found[0] === undefined) {
    throw new DefinitionError(`${file} exports ${found.length} generator definitions`, "export exactly one generator(...) or extendGenerator(...) result per generators/ file", CODES.generator);
  }
  const def = viewOf(found[0], `the generator ${file} exports`);
  const expected = generatorFile(def);
  if (expected !== file) {
    const what = def.kind === "generator" ? `the generator of ${def.json.model}` : `the extendGenerator of ${def.json.model}`;
    throw new DefinitionError(`${what} is defined in ${file}`, `move it to ${expected}`, CODES.generator);
  }
  for (const [field, recipe] of Object.entries(def.json.fields)) {
    if (recipe.kind !== "fn" || typeof exports[recipe.function] === "function") continue;
    throw new DefinitionError(
      `${file}: field ${field}: the fn recipe names ${recipe.function}, which ${file} does not export as a function`,
      `export function ${recipe.function}(batch) from ${file}`,
      CODES.recipe,
    );
  }
  return def;
}

/**
 * Every `generators/*.ts` file of the real folder `dir` (tests left out; anything else there is ZN-E509,
 * `generatorFolder`) is the file of exactly one of the
 * `generators` read back from the sandbox's report, and each of those is a file there. Run by the parent, which
 * trusts neither the reported list nor its files: a definition that silently vanished would leave recipes out of
 * `dist/generators.json`. A mismatch is ZN-M036, as for model files.
 */
export function requireGeneratorFiles(dir: string, generators: readonly Generator[]): void {
  const files = generatorFolder(dir).map((f) => `generators/${f}`);
  const reported = generators.map((g) => generatorFile(g));
  const missing = files.filter((f) => !reported.includes(f));
  const extra = reported.filter((f) => !files.includes(f));
  if (missing.length === 0 && extra.length === 0) return;
  throw new DefinitionError(
    missing.length > 0 ? `the sandbox reported no generator for ${missing.join(", ")}` : `the sandbox reported generators of no file: ${extra.join(", ")}`,
    "a definition changed what the build reports; remove the code that does it",
    CODES.evaluation,
  );
}

// ── Definition folders (#647) ──

/** A definition file or its test: `snake_case.ts`, `snake_case.test.ts`. */
const DEFINITION_FILE = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*(?:\.test)?\.ts$/;
const MODELS_FIX = "keep one models/<entity>.ts (or models/<owner>_<entity>.ts for an extension) file per model directly in models/, tests as <name>.test.ts";

/**
 * The model files of `dir`'s `models/` folder (tests left out), sorted; none without the folder. Anything
 * else there is ZN-M038 (`definitionFolder`). Run on both sides: the sandbox on its copy, the parent on the
 * real folder (`requireModelFiles`).
 */
function modelFolder(dir: string): string[] {
  return definitionFolder(dir, "models", MODELS_FIX, CODES.logicForm);
}

/**
 * The definition files of the folder `dir/folder` (its `.test.ts` files left out), sorted; none without the
 * folder. Anything else (`folder` not a folder, a nested folder, a link, a file that is not `snake_case.ts`)
 * is refused with `code`, so a definition never drops out of a build quietly.
 */
function definitionFolder(dir: string, folder: string, fix: string, code: Code): string[] {
  const at = join(dir, folder);
  const found = lstatSync(at, { throwIfNoEntry: false });
  if (found === undefined) return [];
  if (!found.isDirectory()) throw new DefinitionError(`${folder} is not a folder`, fix, code);
  const files: string[] = [];
  for (const name of readdirSync(at).sort()) {
    const stat = lstatSync(join(at, name));
    if (!stat.isFile()) throw new DefinitionError(`${folder}/${name} is ${stat.isDirectory() ? "a folder" : "not a regular file"}`, fix, code);
    if (!DEFINITION_FILE.test(name)) throw new DefinitionError(`${folder}/${name} is not a snake_case .ts file`, fix, code);
    if (!name.endsWith(".test.ts")) files.push(name);
  }
  return files;
}
