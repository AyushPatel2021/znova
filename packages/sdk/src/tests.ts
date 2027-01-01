// The test module `zn test` runs in the logic engine (docs/structure.md section 3: logic tests run inside
// the real engine). Built from a module's committed bundle and its test files, never by evaluating them
// here: Node.js only strips types. Test files sit beside what they test: `models/<model>.test.ts` imports
// the model's export from `./<model>.ts` and calls its sections (`Order.def.checks.x.test(row)`),
// `lib/<file>.test.ts` the helpers of `./<file>.ts`, `logic/<file>.test.ts` the functions of a logic file.
//
//   <dist/logic.js, unchanged>                      the code under test, as installed
//   const __znH = (() => {<test-engine.ts>return createHarness();
//   })();                                           node:test and node:assert/strict stand-ins
//   const __znLib0 = (() => {<an SDK library>return { ... };
//   })();                                           a library a test imports, in its own scope
//   function __znFile0(__zn) {<bindings of the file's imports>
//   <logic/a.test.ts, types stripped, imports blanked: every line where it was>
//   }
//   export function __znLoad() { ... }               registers every file's tests
//   export function __znCase(batch, params) { ... }  runs test number params.index
//
// Each test file runs inside its own function, so its names never clash with the bundle's or another
// file's; the functions it imports from `./<file>.ts` are the bundle's own (the import is blanked, the
// name already in scope), so the tests exercise exactly the code that is installed. `files` maps every
// line back to its source, like a manifest's `logic.files`, so failures point at `logic/<x>.test.ts`.

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { blank, skipTrivia, stripQuietly } from "./bundle.ts";
import { DefinitionError } from "./errors.ts";
import { HARDENER, hardenerPrelude, isLibrary, loadLibrary } from "./libraries.ts";
import type { LogicFileJson } from "./manifest.ts";
import { findDynamicImport } from "./scan.ts";

export interface TestBundle {
  /** The test module, an ES module for the engine. */
  readonly text: string;
  /** Its sources in order with the line each starts on (`logic.files` form). */
  readonly files: readonly LogicFileJson[];
  /** The test files, `logic/<name>.test.ts`, in run order. */
  readonly tests: readonly string[];
}

/** The path the harness's lines map to. */
export const HARNESS_PATH = "@znova/sdk/test";

const IDENT = /^[A-Za-z_$][A-Za-z0-9_$]*$/;
const IMPORT = /^import\s*(?:([A-Za-z_$][\w$]*)\s*,?\s*)?(?:\{([^}]*)\}\s*)?from\s*(["'])([^"'\r\n]*)\3[ \t]*;?/;
const NODE_TEST = new Set(["test", "it", "describe", "suite"]);
const ASSERTIONS = new Set([
  "ok", "equal", "notEqual", "strictEqual", "notStrictEqual", "deepEqual", "notDeepEqual", "deepStrictEqual",
  "notDeepStrictEqual", "throws", "doesNotThrow", "match", "doesNotMatch", "fail", "strict", "AssertionError",
]);
const FIX = 'import test, it, describe from "node:test", assert from "node:assert/strict", what "./<file>.ts" (or "../lib/<file>.ts" beside a model) exports, and SDK libraries such as "@znova/sdk/decimal" and "@znova/sdk/date"; types with import type';
/** The folders that hold tests, in run order. */
const TEST_FOLDERS = ["lib", "models", "logic"] as const;
type TestFolder = (typeof TEST_FOLDERS)[number];

const fail = (reason: string, fix: string = FIX): DefinitionError => new DefinitionError(reason, fix);

/** Line breaks in `text`. */
function breaks(text: string): number {
  let n = 0;
  for (let i = 0; i < text.length; i += 1) if (text.charCodeAt(i) === 10) n += 1;
  return n;
}

const withBreak = (text: string): string => (text === "" || text.endsWith("\n") ? text : `${text}\n`);

interface Manifest {
  readonly module: { readonly name: string; readonly disabled?: readonly string[] };
  readonly logic?: { readonly file: string; readonly exports: readonly string[]; readonly files: readonly LogicFileJson[] };
}

interface Parsed {
  readonly text: string;
  readonly bindings: string[];
  readonly libraries: Map<string, string[]>;
}

/** One `{ a, b as c }` list as [imported, local] pairs. */
function names(list: string, where: string): [string, string][] {
  return list
    .split(",")
    .map((n) => n.trim())
    .filter((n) => n !== "")
    .map((n): [string, string] => {
      const [imported = "", local = imported, ...extra] = n.split(/\s+as\s+/);
      if (!IDENT.test(imported) || !IDENT.test(local) || extra.length > 0) throw fail(`${where} imports ${JSON.stringify(n)}, which is not a name`);
      return [imported, local];
    });
}

const destructure = (pairs: readonly [string, string][], from: string): string =>
  pairs.length === 0 ? "" : `const { ${pairs.map(([i, l]) => (i === l ? i : `${i}: ${l}`)).join(", ")} } = ${from}; `;

/**
 * What a test file may import from a source file of its module: `specifier` resolved to the file and
 * the names it exports in the bundle, or why not.
 */
type Resolve = (specifier: string) => { readonly file: string; readonly exports: ReadonlySet<string> } | string;

/** Blanks the imports at the top of a stripped test file and says how to bind each name. */
function parseTest(file: string, text: string, resolve: Resolve): Parsed {
  let out = text;
  let i = 0;
  const bindings: string[] = [];
  const libraries = new Map<string, string[]>();
  for (;;) {
    i = skipTrivia(out, i);
    if (!out.startsWith("import", i) || IDENT.test(out.charAt(i + 6))) break;
    const where = `${file}:${breaks(out.slice(0, i)) + 1}`;
    const match = IMPORT.exec(out.slice(i));
    if (match === null) throw fail(`${where} imports in a form zn test cannot run (import * or a bare import)`);
    const [statement, defaultName, list = "", , specifier = ""] = match;
    const named = names(list, where);
    if (specifier === "node:test") {
      for (const [imported] of named) if (!NODE_TEST.has(imported)) throw fail(`${where} imports ${imported} from node:test, which the engine does not offer`, "use test, it, describe or suite");
      if (defaultName !== undefined) bindings.push(`const ${defaultName} = __zn.nodeTest.test; `);
      bindings.push(destructure(named, "__zn.nodeTest"));
    } else if (specifier === "node:assert/strict") {
      for (const [imported] of named) if (!ASSERTIONS.has(imported)) throw fail(`${where} imports ${imported} from node:assert/strict, which the engine does not offer`, [...ASSERTIONS].join(", "));
      if (defaultName !== undefined) bindings.push(`const ${defaultName} = __zn.assert; `);
      bindings.push(destructure(named, "__zn.assert"));
    } else if (specifier === "@znova/sdk") {
      if (defaultName !== undefined || named.length > 0) throw fail(`${where} imports values from @znova/sdk: tests run in the engine without the SDK`, "import only types from @znova/sdk (import type { ... })");
    } else if (isLibrary(specifier)) {
      if (defaultName !== undefined) throw fail(`${where} imports a default from ${specifier}`);
      libraries.set(specifier, [...(libraries.get(specifier) ?? [])]);
      bindings.push(destructure(named, `__znLib:${specifier}`));
      for (const [imported] of named) libraries.get(specifier)?.push(imported);
    } else {
      const source = resolve(specifier);
      if (typeof source === "string" || defaultName !== undefined) {
        throw fail(`${where} imports ${JSON.stringify(specifier)}, which ${typeof source === "string" ? source : "has no default export"}`);
      }
      for (const [imported, local] of named) {
        if (!source.exports.has(imported)) {
          throw fail(`${where} imports ${imported} from ${specifier}, which the built bundle does not export`, `export it from ${source.file} and rebuild with zn build`);
        }
        if (imported !== local) bindings.push(`const ${local} = ${imported}; `);
      }
    }
    out = out.slice(0, i) + blank(statement) + out.slice(i + statement.length);
    i += statement.length;
  }
  if (/^[ \t]*import[\s{*"']/m.test(out.slice(i))) throw fail(`${file} imports after other statements`);
  if (/^[ \t]*export\b/m.test(out)) throw fail(`${file} exports something; test files only declare tests`);
  if (findDynamicImport(out) >= 0) throw fail(`${file} uses import() or import.meta`);
  return { text: out, bindings: bindings.filter((b) => b !== ""), libraries };
}

/** The harness text, types stripped and `export` blanked. */
function harness(): string {
  const source = readFileSync(fileURLToPath(new URL("./test-engine.ts", import.meta.url)), "utf8");
  const text = stripQuietly(source).replace(/^export /gm, "       ");
  if (/^\s*export\b/m.test(text)) throw new Error("test-engine.ts exports something other than functions and classes");
  return withBreak(text);
}

/** The test module of the built module in `dir`. */
export function bundleTests(dir: string): TestBundle {
  const manifestPath = join(dir, "dist", "manifest.json");
  if (!existsSync(manifestPath)) throw fail(`${manifestPath} is missing`, "build the module first: zn build");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as Manifest;
  const disabled = new Set(manifest.module.disabled ?? []);
  const bundled = new Set((manifest.logic?.files ?? []).map((f) => f.path));
  const exports = new Set(manifest.logic?.exports ?? []);
  // A test of a disabled file is skipped with it.
  const tests = TEST_FOLDERS.flatMap((folder) => {
    const at = join(dir, folder);
    const present = existsSync(at) ? readdirSync(at).sort() : [];
    return present.filter((n) => n.endsWith(".test.ts") && !disabled.has(`${folder}/${n.slice(0, -".test.ts".length)}.ts`)).map((n) => ({ folder, file: `${folder}/${n}` }));
  });
  const parsed = tests.map(({ folder, file }) => {
    let stripped: string;
    try {
      stripped = stripQuietly(readFileSync(join(dir, file), "utf8"));
    } catch (error) {
      throw fail(`${file} cannot be stripped to JavaScript: ${error instanceof Error ? error.message : String(error)}`, "use erasable TypeScript only: no enum, namespace or parameter properties");
    }
    return { file, ...parseTest(file, stripped, resolver(dir, folder, bundled, exports, disabled)) };
  });
  const bundle = manifest.logic === undefined ? "" : withBreak(readFileSync(join(dir, manifest.logic.file), "utf8"));
  const files: LogicFileJson[] = [...(manifest.logic?.files ?? [])];
  let text = bundle;
  let line = breaks(bundle) + 1;
  const add = (path: string | undefined, chunk: string): void => {
    if (path !== undefined) files.push({ path, line });
    text += chunk;
    line += breaks(chunk);
  };
  add(HARNESS_PATH, `const __znH = (() => {${harness()}return createHarness();\n})();\n`);
  const holders = new Map<string, string>();
  const libraries = [...new Set(parsed.flatMap((p) => [...p.libraries.keys()]))].sort().map((specifier) => loadLibrary(specifier, stripQuietly));
  // A library that imports the hardener uses the one the bundle binds before its libraries; a bundle without any has none.
  if (libraries.some((l) => l.hardened) && !files.some((f) => f.path === HARDENER)) add(HARDENER, hardenerPrelude(stripQuietly));
  for (const library of libraries) {
    const specifier = library.specifier;
    for (const p of parsed) {
      for (const name of p.libraries.get(specifier) ?? []) {
        if (!library.exports.includes(name)) throw fail(`${p.file} imports ${name} from ${specifier}, which exports ${library.exports.join(", ")}`);
      }
    }
    const holder = `__znLib${holders.size}`;
    holders.set(specifier, holder);
    add(specifier, `const ${holder} = (() => {${library.text}return { ${library.exports.join(", ")} };\n})();\n`);
  }
  parsed.forEach((p, i) => {
    const bindings = p.bindings.map((b) => b.replace(/__znLib:([^;]+);/, (_, s: string) => `${holders.get(s) ?? "undefined"};`)).join("");
    add(undefined, `function __znFile${i}(__zn) {${bindings}\n`);
    add(p.file, withBreak(p.text));
    add(undefined, "}\n");
  });
  const list = parsed.map((p, i) => `[${JSON.stringify(p.file)}, __znFile${i}]`).join(", ");
  add(undefined, `export function __znLoad() { return __znH.load([${list}]); }\nexport function __znCase(batch, params) { return __znH.run(params.index); }\n`);
  return { text, files, tests: tests.map((t) => t.file) };
}

// ── What a test file may import | models/*.test.ts ──

const SOURCE = /^\.\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/;
const LIB_SOURCE = /^\.\.\/lib\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/;
/** Top-level names a model or lib file exports: `export const|function|class <name>`. */
const EXPORTED = /^export\s+(?:const|let|function|class)\s+([A-Za-z_$][\w$]*)/gm;

/**
 * The resolver of a test in `folder`: `./<file>.ts` beside it (a logic file: the bundle's function
 * exports; a model or lib file: its top-level exports, which share the bundle's scope), and from a
 * model test `../lib/<file>.ts`. The file must be enabled and in the built bundle.
 */
function resolver(dir: string, folder: TestFolder, bundled: ReadonlySet<string>, exports: ReadonlySet<string>, disabled: ReadonlySet<string>): Resolve {
  return (specifier) => {
    const local = SOURCE.exec(specifier)?.[1];
    const lib = folder === "models" ? LIB_SOURCE.exec(specifier)?.[1] : undefined;
    const file = local !== undefined ? `${folder}/${local}.ts` : lib !== undefined ? `lib/${lib}.ts` : undefined;
    if (file === undefined) return `is not a file of this module beside the test${folder === "models" ? ' or in lib/ ("../lib/<file>.ts")' : ""}`;
    if (disabled.has(file) || !existsSync(join(dir, file))) return `is not an enabled file of this module (${file})`;
    if (!bundled.has(file)) return `is not in the built bundle: ${file} runs nothing (rebuild with zn build)`;
    if (file.startsWith("logic/")) return { file, exports };
    const names = new Set([...readFileSync(join(dir, file), "utf8").matchAll(EXPORTED)].map((m) => m[1] ?? ""));
    return { file, exports: names };
  };
}
