// The logic bundle (docs/decisions.md section 2.2): every `logic/*.ts` file of a module joined into one
// ES module, which the runtime compiles once per module version. Runs inside the sandbox process,
// before any definition loads, so module code cannot change how its logic is bundled.
//
// 1. Types are stripped by Node's own stripper in "strip" mode, which replaces them with spaces, so
//    every line and column stays where it was in the TypeScript file.
// 2. The imports at the top of each file are blanked the same way. A logic file may import only named
//    functions of other logic files (`import { roundDiv } from "./money.ts"`), named functions of an
//    SDK library (`import { add } from "@znova/sdk/decimal"`, `libraries.ts`) and types. `import()` and
//    `import.meta` are found with the TypeScript scanner (`scan.ts`).
// 3. The libraries the files use open the bundle, then the files are concatenated, every file after
//    those it imports, and the bundle line each starts on is recorded, so a bundle position maps back
//    to `logic/<file>.ts` (or the library) line and column. The files share one module scope: their
//    top-level names, and the library functions they import, must differ, which evaluating the bundle
//    checks.
// 4. The bundle is evaluated once, imports refused, and its function exports are read off the
//    module namespace: the real engine decides what is exported, not a parser of ours.

import { existsSync, lstatSync, readdirSync, readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { join } from "node:path";
import process from "node:process";

import { CODES, DefinitionError } from "./errors.ts";
import { HARDENER, hardenerPrelude, isModuleLibrary, loadLibrary, prelude } from "./libraries.ts";
import { SDK_CODE_COMMENT } from "./notice.ts";
import { BUNDLED } from "./runtime.ts";
import type { LogicFileJson } from "./manifest.ts";
import { findLoads, type Reexport } from "./scan.ts";

export interface Bundle {
  readonly text: string;
  readonly files: readonly LogicFileJson[];
  /** Names each file imports from other logic files, for the export check. */
  readonly imports: readonly { readonly file: string; readonly names: readonly string[] }[];
}

export interface EvaluatedBundle {
  readonly text: string;
  readonly files: readonly LogicFileJson[];
  /** Exported functions, sorted. */
  readonly exports: readonly string[];
}

const FILE = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts$/;
/** A `lib/` file; `<name>.server.ts` runs only on the server, so computes may not reach it (ZN-M051). */
const LIB_FILE = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*(?:\.server)?\.ts$/;
const IDENT = /^[A-Za-z_$][A-Za-z0-9_$]*$/;
const IMPORT = /^import\s*\{([^}]*)\}\s*from\s*(["'])([^"'\r\n]*)\2[ \t]*;?/;
/** An import statement starting a line below the top of the file. */
const LATE_IMPORT = /^[ \t]*import\s*(?:[\w$*{][^\n;]*\bfrom\s*)?["'][^"'\n]*["']/m;
const IMPORT_FIX = 'import named functions of other logic files or SDK libraries at the top of the file: import { name } from "./file.ts", "@znova/sdk/decimal" or "@znova/sdk/date"; types with import type';
const DATA_URL = "data:text/javascript;charset=utf-8,";

const form = (reason: string, fix = IMPORT_FIX): DefinitionError => new DefinitionError(reason, fix, CODES.logicForm);
const load = (reason: string, fix?: string): DefinitionError => new DefinitionError(reason, fix, CODES.logicLoad);

/** Line (from 1) of offset `at` in `text`. */
function lineOf(text: string, at: number): number {
  let line = 1;
  for (let i = 0; i < at; i += 1) if (text.charCodeAt(i) === 10) line += 1;
  return line;
}

/** Spaces in place of every character but line breaks, so nothing after it moves. */
export function blank(text: string): string {
  return text.replace(/[^\r\n]/g, " ");
}

/** Offset of the first character after whitespace and comments from `at`. */
export function skipTrivia(text: string, at: number): number {
  let i = at;
  for (;;) {
    while (i < text.length && /\s/.test(text.charAt(i))) i += 1;
    if (text.startsWith("//", i)) {
      const end = text.indexOf("\n", i);
      i = end < 0 ? text.length : end + 1;
    } else if (text.startsWith("/*", i)) {
      const end = text.indexOf("*/", i + 2);
      i = end < 0 ? text.length : end + 2;
    } else {
      return i;
    }
  }
}

/**
 * Blank the imports at the top of one stripped file; the logic files it imports, and the names. An
 * import from a `disabled` file is a ZN-M038 that says so.
 */
export function splitImports(
  file: string,
  text: string,
  logicFiles: ReadonlySet<string>,
  disabled: ReadonlySet<string> = new Set(),
): { text: string; deps: string[]; names: string[]; libraries: Map<string, string[]>; sdk: string[] } {
  let out = text;
  let i = 0;
  const deps: string[] = [];
  const names: string[] = [];
  const libraries = new Map<string, string[]>();
  for (;;) {
    i = skipTrivia(out, i);
    if (!out.startsWith("import", i) || IDENT.test(out.charAt(i + 6))) break;
    const match = IMPORT.exec(out.slice(i));
    const where = `${file}:${lineOf(out, i)}`;
    if (match === null) throw form(`${where} imports in a form the logic bundle cannot keep${unkept(out.slice(i))}`);
    const [statement, list = "", , specifier = ""] = match;
    const imported = list.split(",").map((n) => n.trim()).filter((n) => n !== "");
    for (const name of imported) {
      if (!IDENT.test(name)) throw form(`${where} imports ${JSON.stringify(name)}: renaming imports (as) is not supported, logic files share one scope`);
    }
    if (specifier === "@znova/sdk") {
      if (imported.length > 0) throw form(`${where} imports ${imported.join(", ")} from @znova/sdk: logic runs without the SDK`, "import only types from @znova/sdk (import type { ... }); functions from an SDK library (@znova/sdk/decimal, @znova/sdk/date)");
    } else if (isModuleLibrary(specifier)) {
      // `import { type Rounding }` leaves no name: nothing to inline.
      if (imported.length > 0) libraries.set(specifier, [...(libraries.get(specifier) ?? []), ...imported]);
    } else {
      const target = /^\.\/([a-z][a-z0-9_]*)\.ts$/.exec(specifier)?.[1];
      if (target !== undefined && disabled.has(target)) {
        throw form(`${where} imports from logic/${target}.ts, which module.ts disables`, `take logic/${target}.ts off disabled, or disable ${file} too`);
      }
      if (target === undefined || !logicFiles.has(target) || `logic/${target}.ts` === file) {
        throw form(`${where} imports ${JSON.stringify(specifier)}, which is not another file in logic/`);
      }
      deps.push(target);
      names.push(...imported);
    }
    out = out.slice(0, i) + blank(statement) + out.slice(i + statement.length);
    i += statement.length;
  }
  const late = LATE_IMPORT.exec(out.slice(i));
  if (late !== null) throw form(`${file}:${lineOf(out, i + late.index)} imports after other statements`);
  const loads = findLoads(out);
  if (loads.dynamic >= 0) {
    throw form(`${file}:${lineOf(out, loads.dynamic)} uses import() or import.meta`, "logic loads nothing at run time: import named functions of other logic files at the top");
  }
  refuseReexport(file, out, loads.reexport);
  return { text: out, deps, names, libraries, sdk: [] };
}

/** What a bundle holds besides `logic/`: the authored model files and the generated glue. */
export interface BundleParts {
  /** The glue of the module's model files (`glue.ts`), the same text on both sides of the sandbox. */
  readonly glue?: string;
  /** Model files `module.ts` disables, by name: left out like disabled logic files. */
  readonly disabledModels?: ReadonlySet<string>;
}

type Folder = "lib" | "models" | "logic";
const FOLDERS: readonly Folder[] = ["lib", "models", "logic"];
const RUNTIME = "@znova/sdk/runtime";
const RECORDS = "@znova/sdk/records";
const DECIMAL = "@znova/sdk/decimal";
/** The path the generated glue maps to in `logic.files`. */
export const GLUE_PATH = "@znova/sdk/glue";

/** The stripped `.ts` files of one folder (tests and `off` names left out), by name. */
function readFolder(dir: string, folder: Folder, off: ReadonlySet<string>): Map<string, string> {
  const at = join(dir, folder);
  const out = new Map<string, string>();
  if (!existsSync(at)) return out;
  for (const name of readdirSync(at).sort()) {
    if (name.endsWith(".test.ts") || off.has(name.slice(0, -".ts".length))) continue;
    if (lstatSync(join(at, name)).isDirectory()) throw form(`${folder}/${name} is a folder`, `keep files directly in ${folder}/`);
    if (!(folder === "lib" ? LIB_FILE : FILE).test(name)) throw form(`${folder}/${name} is not a snake_case .ts file`, `name files after their entity, e.g. ${folder}/order_line.ts${folder === "lib" ? ", or <name>.server.ts for server-only helpers" : ""}`);
    const source = readFileSync(join(at, name), "utf8");
    try {
      out.set(name.slice(0, -3), stripQuietly(source));
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      throw load(`${folder}/${name} cannot be stripped to JavaScript: ${reason}`, "use erasable TypeScript only: no enum, namespace or parameter properties");
    }
  }
  return out;
}

/**
 * Bundle the module in `dir` (decisions 2.2 and 4 "Module authoring"): `lib/*.ts`, the model files
 * (`models/*.ts`, less `parts.disabledModels`), `logic/*.ts` (less the `disabled` names), each after the
 * files it imports, then `parts.glue`. Model files import from `@znova/sdk` the names of `runtime.ts`,
 * which the bundle binds; `undefined` when nothing is left. Every model file is a `model()` or `extend()`
 * file (`load.ts` refuses any other), so none is left out: an import the bundle cannot keep (renamed,
 * namespace, default, a re-export) is a ZN-M038, with or without glue, never a file missing from the
 * bundle that the glue still calls (#928).
 */
export function bundleLogic(dir: string, disabled: ReadonlySet<string> = new Set(), parts: BundleParts = {}): Bundle | undefined {
  const sources = new Map<string, { readonly folder: Folder; readonly text: string }>();
  const glueText = parts.glue ?? "";
  for (const folder of FOLDERS) {
    const off = folder === "logic" ? disabled : folder === "models" ? (parts.disabledModels ?? new Set<string>()) : new Set<string>();
    for (const [name, text] of readFolder(dir, folder, off)) sources.set(`${folder}/${name}`, { folder, text });
  }
  const names = (folder: Folder): Set<string> => new Set([...sources.keys()].filter((k) => k.startsWith(`${folder}/`)).map((k) => k.slice(folder.length + 1)));
  const known = { logic: names("logic"), lib: names("lib") };
  const parsed = new Map<string, ReturnType<typeof splitImports>>();
  for (const [key, source] of sources) {
    const entry = source.folder === "logic" ? prefixed(splitImports(`${key}.ts`, source.text, known.logic, disabled), "logic") : splitAuthored(`${key}.ts`, source.text, source.folder, known.lib);
    // Model files with no section function run nothing: without glue the bundle is logic/ alone, but every
    // file's imports were read above, so a form the bundle cannot keep is refused with logic or without (#928).
    if (glueText !== "" || source.folder === "logic") parsed.set(key, entry);
  }
  if (parsed.size === 0 && glueText === "") return undefined;
  const order: string[] = [];
  const state = new Map<string, "visiting" | "done">();
  const visit = (key: string, path: readonly string[]): void => {
    if (state.get(key) === "done") return;
    if (state.get(key) === "visiting") {
      const cycle = [...path, key];
      const logicOnly = cycle.every((n) => n.startsWith("logic/"));
      const shown = cycle.map((n) => `${logicOnly ? n.slice("logic/".length) : n}.ts`).join(" -> ");
      throw form(`${logicOnly ? "logic files" : "files"} import each other in a cycle: ${shown}`, "move the shared functions into a file both import");
    }
    state.set(key, "visiting");
    for (const dep of [...(parsed.get(key)?.deps ?? [])].sort()) visit(dep, [...path, key]);
    state.set(key, "done");
    order.push(key);
  };
  for (const folder of FOLDERS) for (const key of [...parsed.keys()].filter((k) => k.startsWith(`${folder}/`)).sort()) visit(key, []);
  let text = "";
  let line = 1;
  const files: LogicFileJson[] = [];
  const imports: { file: string; names: string[] }[] = [];
  const add = (path: string, chunk: string): void => {
    files.push({ path, line });
    text += chunk;
    line += lineOf(chunk, chunk.length) - 1;
  };
  const wanted = libraryImports(parsed);
  const formulas = glueText.includes("__znDecimal");
  if (formulas && !wanted.some(([specifier]) => specifier === DECIMAL)) wanted.push([DECIMAL, []]);
  wanted.sort(([a], [b]) => (a < b ? -1 : 1));
  const sdk = [...new Set([...parsed.values()].flatMap((p) => p.sdk))].sort();
  // The licence comment opens the same line, so a bundle holding SDK code says so and no line moves (notice.ts).
  // Once, before every library: each hardens what it returns, the runtime and records what they make.
  if (wanted.length > 0 || sdk.length > 0 || glueText !== "") add(HARDENER, `${SDK_CODE_COMMENT}${hardenerPrelude(stripQuietly)}`);
  for (const [specifier, used] of wanted) {
    const library = loadLibrary(specifier, stripQuietly);
    for (const [file, name] of used) {
      if (!library.exports.includes(name)) throw form(`${file}.ts imports ${name} from ${specifier}, which exports ${library.exports.join(", ")}`);
    }
    add(specifier, prelude(library, [...new Set(used.map(([, name]) => name))], specifier === DECIMAL && formulas ? "__znDecimal" : undefined));
  }
  if (sdk.length > 0 || glueText !== "") add(RUNTIME, prelude(loadLibrary(RUNTIME, stripQuietly), sdk, "__znRuntime"));
  if (glueText !== "") add(RECORDS, prelude(loadLibrary(RECORDS, stripQuietly), [], "__znRecords"));
  for (const key of order) {
    const entry = parsed.get(key);
    if (entry === undefined) continue;
    add(`${key}.ts`, entry.text.endsWith("\n") ? entry.text : `${entry.text}\n`);
    imports.push({ file: `${key}.ts`, names: entry.names });
  }
  if (glueText !== "") add(GLUE_PATH, glueText.endsWith("\n") ? glueText : `${glueText}\n`);
  return { text, files, imports };
}

/** A logic file's parse with its dependencies keyed like the bundle's sources (`logic/<name>`). */
function prefixed(parsed: ReturnType<typeof splitImports>, folder: Folder): ReturnType<typeof splitImports> {
  return { ...parsed, deps: parsed.deps.map((d) => `${folder}/${d}`) };
}

/**
 * Blank the imports at the top of a model file or `lib/` file. A model file imports `lib/` files
 * (`../lib/<name>.ts`), SDK libraries, and from `@znova/sdk` the names the bundle binds (`runtime.ts`)
 * plus types; never another model file (models name each other by id). A `lib/` file imports other
 * `lib/` files (`./<name>.ts`), SDK libraries and types.
 */
export function splitAuthored(file: string, text: string, folder: "lib" | "models", libFiles: ReadonlySet<string>): ReturnType<typeof splitImports> {
  let out = text;
  let i = 0;
  const deps: string[] = [];
  const names: string[] = [];
  const sdk: string[] = [];
  const libraries = new Map<string, string[]>();
  for (;;) {
    i = skipTrivia(out, i);
    if (!out.startsWith("import", i) || IDENT.test(out.charAt(i + 6))) break;
    const match = IMPORT.exec(out.slice(i));
    const where = `${file}:${lineOf(out, i)}`;
    if (match === null) throw form(`${where} imports in a form the logic bundle cannot keep${unkept(out.slice(i))}`, AUTHORED_FIX);
    const [statement, list = "", , specifier = ""] = match;
    const imported = list.split(",").map((n) => n.trim()).filter((n) => n !== "");
    for (const name of imported) {
      if (!IDENT.test(name)) throw form(`${where} imports ${JSON.stringify(name)}: renaming imports (as) is not supported, the files share one scope`, AUTHORED_FIX);
    }
    if (specifier === "@znova/sdk") {
      const refused = imported.filter((n) => !(BUNDLED as readonly string[]).includes(n));
      if (refused.length > 0 && folder === "models") throw form(`${where} imports ${refused.join(", ")} from @znova/sdk, which the bundle does not have`, `model files import ${BUNDLED.join(", ")} and types from @znova/sdk`);
      if (imported.length > 0 && folder === "lib") throw form(`${where} imports ${imported.join(", ")} from @znova/sdk: lib files run without the SDK`, "import only types from @znova/sdk (import type { ... })");
      sdk.push(...imported);
    } else if (isModuleLibrary(specifier)) {
      if (imported.length > 0) libraries.set(specifier, [...(libraries.get(specifier) ?? []), ...imported]);
    } else {
      const pattern = folder === "models" ? /^\.\.\/lib\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/ : /^\.\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/;
      const target = pattern.exec(specifier)?.[1];
      if (target === undefined || !libFiles.has(target) || `lib/${target}.ts` === file) {
        const hint = /^\.\/[a-z]/.test(specifier) && folder === "models" ? "; models never import each other, they name models by id (f.ref(\"sales:order\", ...))" : "";
        throw form(`${where} imports ${JSON.stringify(specifier)}, which is not a file in lib/${hint}`, AUTHORED_FIX);
      }
      deps.push(`lib/${target}`);
      names.push(...imported);
      // Computes reaching server-only code are refused before any module code runs (`purity.ts`).
      if (target.endsWith(".server") && folder === "lib" && !file.endsWith(".server.ts")) {
        throw new DefinitionError(`${where} imports from lib/${target}.ts, which runs only on the server`, `name the file ${file.replace(/\.ts$/, ".server.ts")}: what uses server-only code is server-only too`, CODES.impureCompute);
      }
    }
    out = out.slice(0, i) + blank(statement) + out.slice(i + statement.length);
    i += statement.length;
  }
  const late = LATE_IMPORT.exec(out.slice(i));
  if (late !== null) throw form(`${file}:${lineOf(out, i + late.index)} imports after other statements`, AUTHORED_FIX);
  const loads = findLoads(out);
  if (loads.dynamic >= 0) throw form(`${file}:${lineOf(out, loads.dynamic)} uses import() or import.meta`, "logic loads nothing at run time: import named functions at the top");
  refuseReexport(file, out, loads.reexport);
  return { text: out, deps, names, libraries, sdk };
}

const AUTHORED_FIX = 'import at the top: { model, f } from "@znova/sdk", helpers from "../lib/<file>.ts", { add } from "@znova/sdk/decimal", { addDays } from "@znova/sdk/date"; types with import type';

/** Per SDK library the files use, sorted by specifier: each `[file, name]` imported from it. */
function libraryImports(parsed: ReadonlyMap<string, ReturnType<typeof splitImports>>): [string, [string, string][]][] {
  const found = new Map<string, [string, string][]>();
  for (const [file, entry] of parsed) {
    for (const [specifier, names] of entry.libraries) {
      found.set(specifier, [...(found.get(specifier) ?? []), ...names.map((name): [string, string] => [file, name])]);
    }
  }
  return [...found].sort(([a], [b]) => (a < b ? -1 : 1));
}

/**
 * Node's stripper, without its one-time "experimental" warning on stderr: the build runs it in its own
 * process too (`sandbox.ts` rebuilds the bundle to check the sandbox's report), where no flag hides it.
 */
export function stripQuietly(source: string): string {
  // In a sandbox the seal pins `emitWarning` (`seal.ts` `sealProcess`) and `--disable-warning` already hides the warning.
  if (Object.getOwnPropertyDescriptor(process, "emitWarning")?.writable === false) return stripTypeScriptTypes(source, { mode: "strip" });
  const emit = process.emitWarning;
  process.emitWarning = (warning: string | Error, ...rest: unknown[]): void => {
    if (!String(warning instanceof Error ? warning.message : warning).includes("stripTypeScriptTypes")) emit.call(process, warning, ...rest);
  };
  try {
    return stripTypeScriptTypes(source, { mode: "strip" });
  } finally {
    process.emitWarning = emit;
  }
}

/** Where a bundle line comes from: `logic/<file>.ts:<line>`. */
export function sourceOf(files: readonly LogicFileJson[], line: number): string {
  let found: LogicFileJson | undefined;
  for (const file of files) if (file.line <= line) found = file;
  return found === undefined ? `bundle line ${line}` : `${found.path}:${line - found.line + 1}`;
}

let guarded = false;

/** Any import made by the bundle (a data: module) is a ZN-M038; the hook stays for the process. */
function guardBundleImports(): void {
  if (guarded) return;
  guarded = true;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (context.parentURL?.startsWith("data:") === true) {
        throw form(`a logic file imports ${JSON.stringify(specifier)} after other statements or in a form the bundle cannot keep`);
      }
      return nextResolve(specifier, context);
    },
  });
}

/** Evaluate the bundle once and read its exported functions. */
export async function evaluateBundle(bundle: Bundle): Promise<EvaluatedBundle> {
  guardBundleImports();
  let namespace: Record<string, unknown>;
  try {
    namespace = (await import(DATA_URL + encodeURIComponent(bundle.text))) as Record<string, unknown>;
  } catch (error) {
    throw describeLoad(error, bundle.files);
  }
  const keys = Object.keys(namespace);
  if (keys.includes("default")) throw form("a logic file has export default", "export named functions: export function confirmOrders(batch, params) { ... }");
  for (const { file, names } of bundle.imports) {
    for (const name of names) if (!keys.includes(name)) throw form(`${file} imports ${name}, which no logic file exports`);
  }
  const exports = keys
    .filter((key) => {
      const value = namespace[key];
      return typeof value === "function" && !Function.prototype.toString.call(value).startsWith("class");
    })
    .sort();
  return { text: bundle.text, files: bundle.files, exports };
}

function describeLoad(error: unknown, files: readonly LogicFileJson[]): DefinitionError {
  if (error instanceof DefinitionError) return error;
  const name = error instanceof Error ? error.name : "Error";
  const message = error instanceof Error ? error.message : String(error);
  if (name === "SyntaxError") {
    const clash = /already been declared|Duplicate export/.test(message);
    return load(
      `the logic bundle does not compile: ${message}`,
      clash ? "logic files share one scope: rename one of the two declarations, or import it from the other file" : undefined,
    );
  }
  const stack = error instanceof Error ? String(error.stack) : "";
  const frames = stack
    .split("\n")
    .filter((l) => l.includes("data:text/javascript"))
    .map((l) => /:(\d+):(\d+)\)?$/.exec(l.trim()))
    .filter((m) => m !== null);
  const frame = frames[0];
  const at = frame === undefined ? "" : ` at ${sourceOf(files, Number(frame[1]))}:${frame[2] ?? "?"}`;
  // The glue resolves every entry at the top level once the model files ran (#950): a throw it reaches means a
  // file kept a definition other than the one the build recorded.
  const glue = frames.some((m) => sourceOf(files, Number(m[1])).startsWith(`${GLUE_PATH}:`));
  const fix = glue
    ? "build each definition from literals and the SDK's builders only: its model file runs again in the bundle and must declare the same entries the build recorded"
    : "logic files declare functions; keep top-level code to constants";
  return load(`the top-level code of the logic threw${at}: ${name}: ${message}`, fix);
}

// ── Import forms named in refusals | #928 ──

/**
 * Which form an import the bundle does not keep has (`text` starts at its `import`), for the message: the
 * files share one scope and the bundle binds the SDK's names itself, so it keeps no other binding of them.
 */
function unkept(text: string): string {
  const head = /^import\s*([^"'`;]*?)\s*(?:\bfrom\s*)?["']/.exec(text)?.[1];
  if (head === undefined) return "";
  if (head === "") return ": a side-effect import";
  if (head.startsWith("*")) return ": a namespace import (import * as name)";
  // A phase word only when a binding follows it: `import defer from` and `import source from` are default imports.
  if (/^defer\s*\*/.test(head)) return ": a deferred namespace import (import defer * as name)";
  if (/^source\s+[A-Za-z_$]/.test(head)) return ": a source phase import (import source name)";
  return /^[A-Za-z_$]/.test(head) ? ": a default import" : "";
}

/** A re-export (`export * from`, `export { a } from`): the bundle keeps no import below the top, so the file is refused where it says it. */
function refuseReexport(file: string, text: string, found: Reexport | undefined): void {
  if (found === undefined) return;
  // Node's strip leaves `export {  } from` of `export { type A } from`: say so, the source shows a name.
  const typeOnly = found.empty ? "; a type-only re-export is written export type { A } from, which leaves nothing in the bundle" : "";
  throw form(`${file}:${lineOf(text, found.at)} re-exports from another module (export ... from)`, `import the names at the top of the file that uses them; a file exports only what it declares${typeOnly}`);
}
