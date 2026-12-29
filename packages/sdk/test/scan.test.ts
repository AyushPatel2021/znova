// The dynamic-import scan reads tokens, so text never counts and comments never hide an import.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { findDynamicImport, findLoads } from "../src/scan.ts";
import { REPO } from "./helpers.ts";

test("import() and import.meta are found wherever tokens put them", () => {
  const found: readonly string[] = [
    'import("./b.ts")',
    'import/**/("./b.ts")',
    'import /* a comment */\n  ("./b.ts")',
    "import // a comment\n(x)",
    "import.meta.url",
    "import\n.meta",
    "const a = `${import(x)}`;",
    "const a = `x${`y${import(z)}`}`;",
    "const r = /\"/; import(x);",
    "const r = a / b; import(x);",
    "function f() { return /'/.test(s) && import(x); }",
    "if (a) { b(); }\nimport.meta;",
    'const y = type / 2; import("./x"); const z = 1 / 1;',
    "const a = of / 2; import(x); const b = 1 / 1;",
    "const a = number / async / get / undefined / this / 2; import(x); 1 / 1;",
    "function f() { return typeof /\"/ && import(x); }",
    "const a = b; x = void /'/; import(x);",
  ];
  for (const text of found) {
    const at = findDynamicImport(text);
    assert.ok(at >= 0, text);
    assert.equal(text.slice(at, at + 6), "import", text);
  }
});

test("strings, comments, templates, regular expressions and properties are not imports", () => {
  const clean: readonly string[] = [
    'const s = "import(x)";',
    "const s = 'import.meta';",
    "// import(x)\nconst a = 1;",
    "/* import(x) */ const a = 1;",
    "const t = `import(x) ${a} import.meta`;",
    "const r = /import\\(x\\)/;",
    "const r = [/import(/, 1];",
    "obj.import(x); obj?.import(y);",
    "const o = { import: 1 }; o.import;",
    "const importance = 1; important(x);",
    "const t = `${{ a: 1 }.a} import(`;",
    "export default /import(x)/;",
    "",
  ];
  for (const text of clean) assert.equal(findDynamicImport(text), -1, text);
});

test("a '#' with no name after it ends the scan", () => {
  // The scanner gave such a '#' back without moving, and the scan loop did not advance past it. A child with a deadline
  // and a small heap runs it, so a stuck loop fails this test (a timeout or an out-of-memory exit, both
  // thrown) instead of the whole run.
  const scan = pathToFileURL(join(REPO, "packages/sdk/src/scan.ts")).href;
  const code = `import { findDynamicImport } from ${JSON.stringify(scan)};\nprocess.stdout.write(String(findDynamicImport("const a = 1 # 2;")));\n`;
  assert.equal(execFileSync(process.execPath, ["--max-old-space-size=128", "--input-type=module", "--eval", code], { encoding: "utf8", timeout: 30_000 }), "-1");
});

// ── Re-exports | #928 ──

test("a re-export is found where it starts, and nothing else reads as one", () => {
  const found: readonly [string, number][] = [
    ['export * from "./b.ts";', 0],
    ['export * as kit from "@znova/sdk";', 0],
    ['const a = 1;\nexport { f, model } from "@znova/sdk";', 13],
    ['export {\n  f,\n  model as m,\n} from "@znova/sdk";', 0],
    ['export /* c */ { a } /* c */ from /* c */ "./b.ts";', 0],
  ];
  for (const [text, at] of found) assert.deepEqual(findLoads(text).reexport, { at, empty: false }, text);
  // What Node's strip leaves of `export { type A } from "./x.ts"`: empty braces, which the refusal explains.
  assert.deepEqual(findLoads('export {  } from "./x.ts";').reexport, { at: 0, empty: true });
  // One pass finds both, each at its first place, whichever comes first.
  assert.deepEqual(findLoads('export * from "./b.ts";\nconst a = import("./c.ts");\nexport * from "./d.ts";'), { dynamic: 34, reexport: { at: 0, empty: false } });
  assert.deepEqual(findLoads('const u = import.meta.url;\nexport { a } from "./b.ts";'), { dynamic: 10, reexport: { at: 27, empty: false } });
  const clean: readonly string[] = [
    "export { a };",
    "export { a as b };\nconst from = 1;",
    "export const x = 1;",
    "export function f() { return 1; }",
    'const s = "export * from \\"./b.ts\\"";',
    '// export * from "./b.ts"',
    "const t = `export { a } from \"./b.ts\"`;",
    "o.export * 2;",
  ];
  for (const text of clean) assert.deepEqual(findLoads(text), { dynamic: -1, reexport: undefined }, text);
});
