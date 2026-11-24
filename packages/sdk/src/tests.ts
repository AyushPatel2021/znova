// The test module `zn test` runs in the logic engine (docs/structure.md section 3: logic tests run inside
// the real engine). Built from a module's committed bundle and its `logic/*.test.ts` files, never by
// evaluating them here: Node.js only strips types.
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
import { isLibrary, loadLibrary } from "./libraries.ts";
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
const FIX = 'import test, it, describe from "node:test", assert from "node:assert/strict", exported functions from "./<file>.ts" and SDK libraries such as "@znova/sdk/decimal"; types with import type';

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

/** Blanks the imports at the top of a stripped test file and says how to bind each name. */
function parseTest(file: string, text: string, logicFiles: ReadonlySet<string>, exports: ReadonlySet<string>): Parsed {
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
      const target = /^\.\/([a-z][a-z0-9_]*)\.ts$/.exec(specifier)?.[1];
      if (target === undefined || !logicFiles.has(target) || defaultName !== undefined) {
        throw fail(`${where} imports ${JSON.stringify(specifier)}, which is not a logic file of this module`);
      }
      for (const [imported, local] of named) {
        if (!exports.has(imported)) {
          throw fail(`${where} imports ${imported} from ${specifier}, which the built bundle does not export`, "export it from the logic file and rebuild with zn build");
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
  const logicDir = join(dir, "logic");
  const disabled = new Set(manifest.module.disabled ?? []);
  const present = existsSync(logicDir) ? readdirSync(logicDir).sort() : [];
  const logicFiles = new Set(
    present.filter((n) => n.endsWith(".ts") && !n.endsWith(".test.ts") && !disabled.has(`logic/${n}`)).map((n) => n.slice(0, -3)),
  );
  // A test of a disabled logic file is skipped with it.
  const tests = present.filter((n) => n.endsWith(".test.ts") && !disabled.has(`logic/${n.slice(0, -".test.ts".length)}.ts`)).map((n) => `logic/${n}`);
  const exports = new Set(manifest.logic?.exports ?? []);
  const parsed = tests.map((file) => {
    let stripped: string;
    try {
      stripped = stripQuietly(readFileSync(join(dir, file), "utf8"));
    } catch (error) {
      throw fail(`${file} cannot be stripped to JavaScript: ${error instanceof Error ? error.message : String(error)}`, "use erasable TypeScript only: no enum, namespace or parameter properties");
    }
    return { file, ...parseTest(file, stripped, logicFiles, exports) };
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
  for (const specifier of [...new Set(parsed.flatMap((p) => [...p.libraries.keys()]))].sort()) {
    const library = loadLibrary(specifier, stripQuietly);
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
  return { text, files, tests };
}
