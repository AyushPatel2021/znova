// The dynamic-import scan reads tokens, so text never counts and comments never hide an import.

import assert from "node:assert/strict";
import { test } from "node:test";

import { findDynamicImport } from "../src/scan.ts";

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
    "",
  ];
  for (const text of clean) assert.equal(findDynamicImport(text), -1, text);
});
