// Comments blanked in library text (decisions 4 "Comments blanked in library text"): every token keeps its line
// and its column, text inside strings, templates and regular expressions is never read as a comment, and
// every SDK library parses to the same syntax tree, node by node at the same line and column, before and after.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import type { Node, SourceFile } from "typescript/ast";
import { API } from "typescript/async";

import { stripQuietly } from "../src/bundle.ts";
import { hardenerPrelude, loadLibrary, prelude } from "../src/libraries.ts";
import { blankComments } from "../src/scan.ts";
import { sourcesOnly } from "../src/shadow-host.ts";
import { REPO } from "./helpers.ts";

const SRC = join(REPO, "packages/sdk/src");
/** Every file `libraries.ts` inlines into a bundle or a test module. */
const LIBRARIES: readonly string[] = ["harden", "decimal", "date", "records", "runtime", "testing"];

test("comments go, every token stays on its line and column", () => {
  const cases: readonly [string, string][] = [
    ["const a = 1; // the answer\nconst b = 2;\n", "const a = 1;\nconst b = 2;\n"],
    ["/** Docs. */\nfunction f() {}\n", "\nfunction f() {}\n"],
    ["const a = /* inline */ 1;", "const a =              1;"],
    ["const a = 1/**/+2;", "const a = 1    +2;"],
    ["/* one\n   two\n   three */ x();\n", "\n\n            x();\n"],
    ["a(); /* \r\n */ b();\r\n// c\r\nd();", "a();\r\n    b();\r\n\r\nd();"],
    ["a(); /* \u2028 */ b();", "a();\u2028    b();"],
    ["a(); /* \r */ b();\r// c\rd();", "a();\r    b();\r\rd();"],
    ["a(); // c\u2029  b();", "a();\u2029  b();"],
    ["const a = 1;    \n\t\nconst b = 2;  ", "const a = 1;\n\nconst b = 2;"],
    ["function f(a        )         {\n  return a;\n}\n", "function f(a        )         {\n  return a;\n}\n"],
  ];
  for (const [text, want] of cases) assert.equal(blankComments(text), want, JSON.stringify(text));
});

test("strings, templates and regular expressions keep their comment-like text", () => {
  const cases: readonly [string, string][] = [
    ['const url = "https://example.com/a"; // a link', 'const url = "https://example.com/a";'],
    ["const s = 'no /* comment */ here'; /* one */", "const s = 'no /* comment */ here';"],
    ['const s = "a \\" // b"; // c', 'const s = "a \\" // b";'],
    ["const t = `a // b ${c /* real */} d /* e */ ${`f // ${g}`}`; // end", "const t = `a // b ${c           } d /* e */ ${`f // ${g}`}`;"],
    ["const t = `line one   \n// still the template   \n`; // end", "const t = `line one   \n// still the template   \n`;"],
    ["const r = /\\/\\//g; // two slashes", "const r = /\\/\\//g;"],
    ["const r = /[/*]+/; /* class */", "const r = /[/*]+/;"],
    ["const r = /a/.test(x) / 2; // division after a regular expression", "const r = /a/.test(x) / 2;"],
    ["if (a) /\\/\\*/.test(b); // a regular expression after if (...)", "if (a) /\\/\\*/.test(b);"],
    ["const q = a / b // c\n/ d;", "const q = a / b\n/ d;"],
    ["function f() { return /\\/\\/x/; } // c", "function f() { return /\\/\\/x/; }"],
    ["const x = {}/2; // an object divided", "const x = {}/2;"],
    ["x = typeof /'/; // a quote in a regular expression", "x = typeof /'/;"],
    ["export default /a//g; // a regular expression after default, then a division", "export default /a//g;"],
    ["const h = x.default / 2; // a property named default divides", "const h = x.default / 2;"],
  ];
  for (const [text, want] of cases) assert.equal(blankComments(text), want, JSON.stringify(text));
});

test("a slash only a parser could read, a stray character or an open literal is refused, never guessed", () => {
  assert.throws(() => blankComments("for (const x of /a/) y(x); // c"), /reads as a division or a regular expression only to a parser/);
  assert.throws(() => blankComments("const a = 'open // c\n"), /no token reads offset/);
  assert.throws(() => blankComments("const a = `open // c\n"), /no token reads offset/);
  assert.throws(() => blankComments("const a = 1; /* never closed"), /no token reads offset|holds text the scanner gave no token/);
  assert.throws(() => blankComments("#!/x\na();"), /holds text the scanner gave no token/);
});

/** What `blankComments(text)` gives in a child with a deadline and a small heap: the text, or the error's message. */
function blankInChild(text: string): string {
  const scan = pathToFileURL(join(SRC, "scan.ts")).href;
  const code = `import { blankComments } from ${JSON.stringify(scan)};\ntry {\n  process.stdout.write(blankComments(${JSON.stringify(text)}));\n} catch (error) {\n  process.stdout.write(\`threw: \${error.message}\`);\n}\n`;
  return execFileSync(process.execPath, ["--max-old-space-size=128", "--input-type=module", "--eval", code], { encoding: "utf8", timeout: 30_000 });
}

test("a refusal comes at once: no loop on a '#' with no name, no backtracking over a run of slashes", () => {
  // In a child, so a loop or a pattern that backtracks fails this test (timeout or out of memory, both thrown)
  // instead of the whole run. Strict scanning throws on the empty token a '#' with no name gives, before the
  // step over it that the other scans take.
  assert.equal(blankInChild("const a = 1 # 2;"), "threw: no token reads offset 12");
  // A conflict marker is trivia to the scanner but not to the gap check: the gap fails after 60 slashes,
  // which took exponential time (not done in 10 s) before each branch of the check matched one way only.
  assert.equal(blankInChild(`${"/".repeat(60)}\n<<<<<<< x\na();`), "threw: offset 0 holds text the scanner gave no token");
});

/** Each node of `file` as `kind start-line:column end-line:column` (and a leaf's text), in walk order. */
function nodes(file: SourceFile, text: string): string[] {
  const starts = [0];
  for (let m = /\r\n|[\n\r\u2028\u2029]/g, r = m.exec(text); r !== null; r = m.exec(text)) starts.push(r.index + r[0].length);
  const place = (at: number): string => {
    let line = 0;
    while ((starts[line + 1] ?? Number.POSITIVE_INFINITY) <= at) line += 1;
    return `${String(line)}:${String(at - (starts[line] ?? 0))}`;
  };
  const out: string[] = [];
  const visit = (node: Node): void => {
    let leaf = true;
    node.forEachChild((child) => {
      leaf = false;
      visit(child);
    });
    out.push(`${String(node.kind)} ${place(node.getStart(file))} ${place(node.end)}${leaf ? ` ${node.getText(file)}` : ""}`);
  };
  file.forEachChild(visit);
  return out;
}

test("every SDK library parses to the same syntax tree at the same lines and columns, with no comment left", async () => {
  const texts = new Map<string, string>();
  for (const name of LIBRARIES) {
    const stripped = stripQuietly(readFileSync(join(SRC, `${name}.ts`), "utf8"));
    const blanked = blankComments(stripped);
    assert.ok(blanked.length < stripped.length * 0.9, `${name}.ts loses its comments`);
    assert.equal(blankComments(blanked), blanked, `${name}.ts: nothing left to blank`);
    assert.ok(!/[ \t]$/m.test(blanked), `${name}.ts: no line ends in white space`);
    texts.set(`/zn-comments/${name}.mjs`, stripped);
    texts.set(`/zn-comments/${name}.blanked.mjs`, blanked);
  }
  // The parser's own file systems (`shadow-host.ts`): the sources and nothing else.
  const files = sourcesOnly(texts);
  const api = new API({ cwd: "/zn-comments", fs: files.host });
  try {
    const snapshot = await api.createSnapshot({ openFiles: [...texts.keys()], fileSystem: files.request });
    const parse = async (path: string): Promise<string[]> => {
      const program = (await snapshot.getDefaultProjectForFile(path))?.program;
      const file = await program?.getSourceFile(path);
      if (program === undefined || file === undefined) throw new Error(`the parser did not read ${path}`);
      assert.deepEqual(await program.getSyntacticDiagnostics(path), [], path);
      return nodes(file, texts.get(path) ?? "");
    };
    for (const name of LIBRARIES) {
      const before = await parse(`/zn-comments/${name}.mjs`);
      const after = await parse(`/zn-comments/${name}.blanked.mjs`);
      assert.ok(before.length > 100, name);
      assert.deepEqual(after, before, `${name}.ts: the same nodes at the same places`);
    }
  } finally {
    await api.close();
  }
});

test("a library line keeps its bundle line, and an error thrown in it keeps its line and column", async () => {
  const decimal = loadLibrary("@znova/sdk/decimal", stripQuietly);
  const source = readFileSync(join(SRC, "decimal.ts"), "utf8").split("\n");
  const hardener = hardenerPrelude(stripQuietly);
  const opening = hardener.split("\n").length - 1;
  const bundle = `${hardener}${prelude(decimal, ["parseDecimal"])}export { parseDecimal };\n`;
  const lines = bundle.split("\n");
  // Every line of the library sits at its own bundle line, every token at its own column. The first line opens
  // the library's scope and the empty one after the last line break holds its return.
  source.forEach((original, i) => {
    if (i === 0 || i === source.length - 1) return;
    const at = lines[opening + i] ?? "";
    assert.ok(at.length <= original.replace(/^export /, "       ").length, `decimal.ts:${String(i + 1)}`);
    for (let c = 0; c < at.length; c += 1) assert.ok(at[c] === " " || at[c] === original[c], `decimal.ts:${String(i + 1)}:${String(c + 1)}`);
  });
  const thrown = source.findIndex((l) => l.includes("is not a decimal string"));
  assert.ok(thrown > 0);
  const { parseDecimal } = (await import(`data:text/javascript;charset=utf-8,${encodeURIComponent(bundle)}`)) as { parseDecimal: (s: string) => unknown };
  let stack = "";
  try {
    parseDecimal("not a number");
  } catch (error) {
    stack = error instanceof Error ? (error.stack ?? "") : "";
  }
  const frame = /data:text\/javascript[^\n]*:(\d+):(\d+)\)?$/m.exec(stack);
  assert.ok(frame !== null, stack);
  const [, line = "", column = ""] = frame;
  assert.equal(Number(line) - opening, thrown + 1, "the line in decimal.ts");
  assert.equal(Number(column), (source[thrown] ?? "").indexOf("new RangeErrorOf") + 1, "the column in decimal.ts");
});
