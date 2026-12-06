// SDK libraries logic may import by value (`import { add } from "@znova/sdk/decimal"`). Logic loads nothing
// at run time, so zn-build inlines each library a bundle uses at its top (docs/decisions.md section 2.2):
//
//   const { add, mul } = (() => {// <the library's first line>
//   <the library, types stripped, `export` blanked: line and column kept>
//   return { add, mul };
//   })();
//
// The library keeps its own scope, so its private helpers never clash with the module's names; only the
// imported names enter the bundle's scope, where a logic file declaring the same name is a clash
// (ZN-M040). The manifest's `logic.files` lists the library under its specifier, first, so a stack
// position inside it maps back to the library's own line.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

/**
 * Specifier to the file in this folder; each is erasable TypeScript with no imports. The paths are
 * computed when this file loads: the sandbox bundles logic after module code ran, and a module could
 * have changed what `URL` answers by then had it not been frozen (`load.ts` `sealGlobals`).
 */
const LIBRARIES: ReadonlyMap<string, string> = new Map(
  [
    ["@znova/sdk/decimal", "decimal.ts"],
    // The runtime of authored model files (decisions 4 "Module authoring"): bound by the bundle, never
    // imported by name from module code.
    ["@znova/sdk/records", "records.ts"],
    ["@znova/sdk/runtime", "runtime.ts"],
    // Helpers for model tests (`zn test` inlines them in the test module only).
    ["@znova/sdk/testing", "testing.ts"],
  ].map(([specifier, file]) => [specifier ?? "", fileURLToPath(new URL(`./${file ?? ""}`, import.meta.url))]),
);

const EXPORT_FUNCTION = /^export (?:function|const) ([A-Za-z_$][A-Za-z0-9_$]*)/gm;

export interface Library {
  readonly specifier: string;
  /** The stripped text with every top-level `export ` blanked, ending in a line break. */
  readonly text: string;
  /** Its exported functions, sorted. */
  readonly exports: readonly string[];
}

/** Whether logic may import `specifier` by value. */
export function isLibrary(specifier: string): boolean {
  return LIBRARIES.has(specifier);
}

/** The library `specifier`, types stripped by `strip` (the bundle's own stripper). */
export function loadLibrary(specifier: string, strip: (source: string) => string): Library {
  const path = LIBRARIES.get(specifier);
  if (path === undefined) throw new Error(`${specifier} is not an SDK library`);
  const source = readFileSync(path, "utf8");
  const exports = [...source.matchAll(EXPORT_FUNCTION)].map((m) => m[1] ?? "").sort();
  const text = strip(source).replace(/^export /gm, "       ");
  // Our own file: anything else exported (a const, a class, `export {}`) would not survive the blanking.
  if (/^\s*export\b/m.test(text)) throw new Error(`${specifier} exports something other than functions`);
  return { specifier, text: text.endsWith("\n") ? text : `${text}\n`, exports };
}

/**
 * The library as the bundle's opening lines, binding only `names` in the bundle's scope; with a
 * `holder`, every export is kept on that one name (for the generated glue) and `names` come from it.
 */
export function prelude(library: Library, names: readonly string[], holder?: string): string {
  const list = [...names].sort().join(", ");
  if (holder === undefined) return `const { ${list} } = (() => {${library.text}return { ${list} };\n})();\n`;
  const all = library.exports.join(", ");
  return `const ${holder} = (() => {${library.text}return { ${all} };\n})();\n${names.length > 0 ? `const { ${list} } = ${holder};\n` : ""}`;
}
