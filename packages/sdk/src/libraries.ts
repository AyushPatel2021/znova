// SDK libraries logic may import by value (`import { add } from "@znova/sdk/decimal"`). Logic loads nothing
// at run time, so zn-build inlines each library a bundle uses at its top (docs/decisions.md section 2.2):
//
//   const { add, mul } = (() => {// <the library's first line>
//   <the library, types stripped, comments and `export` blanked: line and column kept>
//   return __znHardener()({ add, mul });
//   })();
//
// The library keeps its own scope, so its private helpers never clash with the module's names; only the
// imported names enter the bundle's scope, where a logic file declaring the same name is a clash
// (ZN-M040). The manifest's `logic.files` lists the library under its specifier, after the hardener, so a
// stack position inside it maps back to the library's own line.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { blankComments } from "./scan.ts";

/**
 * Specifier to the file in this folder; each is erasable TypeScript with no imports. The paths are
 * computed when this file loads: the sandbox bundles logic after module code ran, and a module could
 * have changed what `URL` answers by then had it not been frozen (`seal.ts` `sealGlobals`).
 */
const LIBRARIES: ReadonlyMap<string, string> = new Map(
  [
    ["@znova/sdk/decimal", "decimal.ts"],
    ["@znova/sdk/date", "date.ts"],
    // The runtime of authored model files (decisions 4 "Module authoring"): bound by the bundle, never
    // imported by name from module code.
    ["@znova/sdk/records", "records.ts"],
    ["@znova/sdk/runtime", "runtime.ts"],
    // Helpers for model tests (`zn test` inlines them in the test module only).
    ["@znova/sdk/testing", "testing.ts"],
  ].map(([specifier, file]) => [specifier ?? "", fileURLToPath(new URL(`./${file ?? ""}`, import.meta.url))]),
);

const EXPORT_FUNCTION = /^export (?:function|const) ([A-Za-z_$][A-Za-z0-9_$]*)/gm;

/**
 * The hardener (`harden.ts`, decisions 4 "Compute purity is proven on the syntax tree"): inlined once, before
 * every library, as `const __znHardener = (() => {...return hardener;\n})();` (`hardenerPrelude`), and
 * listed in `logic.files` under `HARDENER`. A library may import it, the one import a library may have: in
 * the bundle that line becomes `const hardener = __znHardener;` on the same line, so every later line and
 * column stays. Each library's exports are hardened as it returns them (`prelude`).
 */
const HARDEN = fileURLToPath(new URL("./harden.ts", import.meta.url));
const HARDEN_IMPORT = /^import \{ hardener \} from "\.\/harden\.ts";$/m;
/** The path of the hardener in `logic.files`. */
export const HARDENER = "@znova/sdk/harden";

export interface Library {
  readonly specifier: string;
  /** The stripped text with every top-level `export ` blanked, ending in a line break. */
  readonly text: string;
  /** Its exported functions, sorted. */
  readonly exports: readonly string[];
  /** Whether it imports the hardener, which the bundle must then bind before it (`hardenerPrelude`). */
  readonly hardened: boolean;
}

/** The hardener as the bundle's opening lines (before every library), binding `__znHardener`. */
export function hardenerPrelude(strip: (source: string) => string): string {
  const text = blanked(HARDEN, strip(readFileSync(HARDEN, "utf8"))).replace(/^export /gm, "       ");
  if (/^\s*(?:import|export)\b/m.test(text)) throw new Error("harden.ts imports or exports something other than functions and types");
  return `const __znHardener = (() => {${text.endsWith("\n") ? text : `${text}\n`}return hardener;\n})();\n`;
}

/** Whether logic may import `specifier` by value. */
export function isLibrary(specifier: string): boolean {
  return LIBRARIES.has(specifier);
}

/** Libraries module code never imports: the bundle binds the runtime and the records itself; testing is for tests only. */
const INTERNAL: ReadonlySet<string> = new Set(["@znova/sdk/runtime", "@znova/sdk/records", "@znova/sdk/testing"]);

/** Whether a lib, model or logic file may import `specifier` by value: an SDK library that is not internal. */
export function isModuleLibrary(specifier: string): boolean {
  return LIBRARIES.has(specifier) && !INTERNAL.has(specifier);
}

/** The library `specifier`, types stripped by `strip` (the bundle's own stripper). */
export function loadLibrary(specifier: string, strip: (source: string) => string): Library {
  const path = LIBRARIES.get(specifier);
  if (path === undefined) throw new Error(`${specifier} is not an SDK library`);
  const source = readFileSync(path, "utf8");
  const exports = [...source.matchAll(EXPORT_FUNCTION)].map((m) => m[1] ?? "").sort();
  const stripped = blanked(path, strip(source));
  const hardened = HARDEN_IMPORT.test(stripped);
  const text = stripped.replace(HARDEN_IMPORT, "const hardener = __znHardener;").replace(/^export /gm, "       ");
  // Our own file: anything else exported (a const, a class, `export {}`) would not survive the blanking.
  if (/^\s*export\b/m.test(text)) throw new Error(`${specifier} exports something other than functions`);
  if (/^\s*import\b/m.test(text)) throw new Error(`${specifier} imports something other than the hardener`);
  return { specifier, text: text.endsWith("\n") ? text : `${text}\n`, exports, hardened };
}

/**
 * The library as the bundle's opening lines, binding only `names` in the bundle's scope; with a
 * `holder`, every export is kept on that one name (for the generated glue) and `names` come from it. The
 * exports are hardened, so they need `hardenerPrelude` before them.
 */
export function prelude(library: Library, names: readonly string[], holder?: string): string {
  const list = [...names].sort().join(", ");
  if (holder === undefined) return `const { ${list} } = (() => {${library.text}return __znHardener()({ ${list} });\n})();\n`;
  const all = library.exports.join(", ");
  return `const ${holder} = (() => {${library.text}return __znHardener()({ ${all} });\n})();\n${names.length > 0 ? `const { ${list} } = ${holder};\n` : ""}`;
}

// ── Comments blanked in library text (SDK-4) ──

/**
 * The last blanked text of each library file, by path (one entry per library, so it never grows): a build
 * of many folders inlines the same libraries into each bundle.
 */
const BLANKED = new Map<string, { readonly stripped: string; readonly text: string }>();

/**
 * The library at `path`, `stripped`, with its comments blanked (`scan.ts` `blankComments`, decisions 4
 * "Comments blanked in library text"): every line and column stays, so `logic.files` and error positions
 * still map.
 */
function blanked(path: string, stripped: string): string {
  const last = BLANKED.get(path);
  if (last?.stripped === stripped) return last.text;
  const text = blankComments(stripped);
  BLANKED.set(path, { stripped, text });
  return text;
}
