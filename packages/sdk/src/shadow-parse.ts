// The parsing half of the ZN-M092 check (`shadow.ts`): a child process of the build, started per
// module folder, so the build can bound it (time, output) and stop it with the TypeScript compiler it
// starts. Reads `{"files": [[name, text], ...]}` on stdin and writes `{"found": [[name, shadow or
// null], ...], "hints": [[name, arithmetic hints], ...], "more": n}` on stdout, then exits. The hints
// (ZN-M111, `arithmetic.ts`) are read from the same syntax tree of each file that has no finding, at most
// MAX_HINTS over the folder (`more` counts the rest), so the answer stays small whatever the files hold.
//
// Each file is first stripped of its types by Node's own `stripTypeScriptTypes` in strip mode (types
// become spaces, so offsets and lines stay), exactly as Node does when it loads the file: the check
// reads the JavaScript V8 runs, so a class `extends (...)` or an instantiation `f<T>` is read as the code
// it is, and no type is skipped by a rule of ours. A file Node cannot strip is refused. The stripped
// text is parsed by TypeScript's own parser (the native compiler behind `typescript/unstable/async`) as
// an ES module (`.mjs`): JavaScript mode, so a leftover type is a syntax error and `a < b > (c)` is two
// comparisons, and module mode, so a file with no import or export reads `await /re/` as Node does.
// Any syntax diagnostic refuses the file.
//
// An allowlist over every identifier named `today`, `always` or `never`: a plain import from
// `@znova/sdk` (`import { always, f } from "@znova/sdk"`, no alias), a call of that import (`today()`,
// `today?.()`), and a property read (`ctx.today`) that is not assigned. Anything else is refused: a
// declaration, a parameter, a destructured binding, an alias, an import from elsewhere, an export, a
// property assignment (`globalThis.always = ...`), a method or key named so, a use as a value, or a call
// without the import (which would reach a global).

import { stripTypeScriptTypes } from "node:module";
import process from "node:process";

import type { ImportDeclaration, Node, SourceFile } from "typescript/unstable/ast";
import { SyntaxKind } from "typescript/unstable/ast";
import {
  isArrayLiteralExpression,
  isBinaryExpression,
  isCallExpression,
  isForInStatement,
  isForOfStatement,
  isFunctionDeclaration,
  isFunctionExpression,
  isGetAccessorDeclaration,
  isIdentifier,
  isImportDeclaration,
  isImportSpecifier,
  isMethodDeclaration,
  isNamedImports,
  isObjectLiteralExpression,
  isPostfixUnaryExpression,
  isPrefixUnaryExpression,
  isPropertyAccessExpression,
  isPropertyAssignment,
  isSetAccessorDeclaration,
  isShorthandPropertyAssignment,
  isSpreadAssignment,
  isSpreadElement,
  isStringLiteral,
} from "typescript/unstable/ast/is";
import { API } from "typescript/unstable/async";
import { createVirtualFileSystem } from "typescript/unstable/fs";

import { type ArithmeticHint, arithmeticHints, MAX_HINTS } from "./arithmetic.ts";
import { MAX_SHADOW_DEPTH, SHADOW_CLOSE_MS, type Shadow } from "./shadow.ts";

/** The SDK functions a recorded lambda may call by name; the recorder always takes them as the SDK's own. */
const BUILDERS: ReadonlySet<string> = new Set(["today", "always", "never"]);
/** Where the sources sit in the parser's virtual file system; nothing else is in it. */
const VIRTUAL_ROOT = "/zn-shadow";

/** `text` stripped as Node strips it when it loads the file, or why it cannot be. */
function stripped(text: string): { readonly text: string } | { readonly error: string } {
  try {
    return { text: stripTypeScriptTypes(text, { mode: "strip" }) };
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

/** Each of `files`' finding, read by one parser process. */
async function check(files: readonly (readonly [string, string])[]): Promise<{ found: [string, Shadow | null][]; hints: [string, ArithmeticHint[]][]; more: number }> {
  const out: [string, Shadow | null][] = [];
  const hints: [string, ArithmeticHint[]][] = [];
  let listed = 0;
  let more = 0;
  const texts = new Map<string, string>();
  const virtual = new Map<string, string>();
  files.forEach(([name, raw], i) => {
    const result = stripped(raw);
    if ("error" in result) {
      out.push([name, { at: 0, line: 1, unreadable: true, what: `cannot be stripped of its types as Node loads it (${result.error.split("\n")[0] ?? ""})`, fix: "use only TypeScript that Node strips: no enum, namespace or parameter property" }]);
      return;
    }
    // Virtual names by index: a module file name never becomes part of a parser path.
    const path = `${VIRTUAL_ROOT}/f${i}.mjs`;
    texts.set(path, result.text);
    virtual.set(path, name);
  });
  if (virtual.size === 0) return { found: out, hints, more };
  const api = new API({ cwd: VIRTUAL_ROOT, fs: createVirtualFileSystem(Object.fromEntries(texts)) });
  try {
    const snapshot = await api.updateSnapshot({ openFiles: [...virtual.keys()] });
    for (const [path, name] of virtual) {
      const text = texts.get(path) ?? "";
      const program = (await snapshot.getDefaultProjectForFile(path))?.program;
      const file = await program?.getSourceFile(path);
      if (program === undefined || file === undefined) throw new Error(`the TypeScript parser did not read ${name}`);
      const syntax = (await program.getSyntacticDiagnostics(path))[0];
      const lineOf = lineTable(text);
      const shadow = syntax === undefined ? shadowIn(file, lineOf) : unreadable(lineOf, syntax.pos, syntax.text);
      out.push([name, shadow ?? null]);
      if (shadow === undefined) {
        const found = arithmeticHints([...file.statements], (node) => node.getStart(file), lineOf, MAX_HINTS - listed);
        listed += found.hints.length;
        more += found.more;
        if (found.hints.length > 0) hints.push([name, found.hints]);
      }
    }
  } finally {
    // Bounded: the build stops this process and the compiler anyway once it has the answer.
    await Promise.race([api.close(), new Promise<void>((done) => setTimeout(() => done(), SHADOW_CLOSE_MS))]);
  }
  return { found: out, hints, more };
}

/**
 * The 1-based line of an offset in `text`: one table of line starts, built once per file, and a binary
 * search per question, so many questions about one large file stay cheap.
 */
function lineTable(text: string): (at: number) => number {
  const starts = [0];
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) starts.push(i + 1);
  return (at) => {
    // The last start at or before `at`.
    let low = 0;
    let high = starts.length - 1;
    while (low < high) {
      const mid = (low + high + 1) >>> 1;
      if ((starts[mid] ?? 0) <= at) low = mid;
      else high = mid - 1;
    }
    return low + 1;
  };
}

function unreadable(lineOf: (at: number) => number, at: number, message: string): Shadow {
  return {
    at,
    line: lineOf(at),
    unreadable: true,
    what: `does not parse (${message}), so the check of today, always and never cannot read it`,
    fix: "fix the syntax error, and use only TypeScript that Node strips (no enum, namespace or parameter property); every .ts file of the module folder must parse",
  };
}

/**
 * The first refused use of a builder name in `file` (`lineOf` gives the line of an offset in its
 * stripped text), walking in source order; a node deeper than {@link MAX_SHADOW_DEPTH} (the source file
 * is depth 0, its statements 1) is refused before the walk goes further, so no source can overflow the
 * stack.
 */
function shadowIn(file: SourceFile, lineOf: (at: number) => number): Shadow | undefined {
  const imported = plainImports(file);
  let found: Shadow | undefined;
  const visit = (node: Node, depth: number): void => {
    if (found !== undefined) return;
    if (depth > MAX_SHADOW_DEPTH) {
      const at = node.getStart(file);
      found = {
        at,
        line: lineOf(at),
        what: `nests deeper than ${MAX_SHADOW_DEPTH} levels, which the check of today, always and never does not read`,
        fix: "split the expression or the statement into named parts",
      };
      return;
    }
    if (isIdentifier(node) && BUILDERS.has(node.text)) {
      const what = refusal(node, node.text, imported);
      if (what !== undefined) {
        const at = node.getStart(file);
        found = {
          at,
          line: lineOf(at),
          what,
          fix: `import ${node.text} from "@znova/sdk" as it is (import { ${node.text} } from "@znova/sdk") and never bind, alias or assign the name: a recorded lambda's ${node.text}() is always the SDK's`,
        };
        return;
      }
    }
    node.forEachChild((child) => visit(child, depth + 1));
  };
  file.forEachChild((child) => visit(child, 1));
  return found;
}

/** The builder names `file` imports plainly from the SDK: `import { today } from "@znova/sdk"`. */
function plainImports(file: SourceFile): Set<string> {
  const names = new Set<string>();
  for (const statement of file.statements) {
    if (!isPlainSdkImport(statement)) continue;
    const bindings = statement.importClause?.namedBindings;
    if (bindings === undefined || !isNamedImports(bindings)) continue;
    for (const spec of bindings.elements) {
      if (!spec.isTypeOnly && spec.propertyName === undefined && BUILDERS.has(spec.name.text)) names.add(spec.name.text);
    }
  }
  return names;
}

function isPlainSdkImport(node: Node): node is ImportDeclaration {
  return isImportDeclaration(node) && node.importClause?.phaseModifier === undefined && isStringLiteral(node.moduleSpecifier) && node.moduleSpecifier.text === "@znova/sdk";
}

/** Why the identifier `id` (named `name`) is refused, or `undefined` when the allowlist admits it. */
function refusal(id: Node, name: string, imported: ReadonlySet<string>): string | undefined {
  const parent = id.parent;
  if (isImportSpecifier(parent) && parent.name === id && parent.propertyName === undefined && !parent.isTypeOnly) {
    const declaration = parent.parent.parent.parent;
    if (isPlainSdkImport(declaration)) return undefined;
  }
  if (isPropertyAccessExpression(parent) && parent.name === id) {
    return isAssigned(parent) ? `assigns the property .${name}` : undefined;
  }
  if (isCallExpression(parent) && parent.expression === id) {
    return imported.has(name) ? undefined : `calls ${name}() without importing it from @znova/sdk, so it would reach a global`;
  }
  if (isMethodDeclaration(parent) && parent.name === id) return `declares a method named ${name}`;
  if ((isFunctionDeclaration(parent) || isFunctionExpression(parent) || isGetAccessorDeclaration(parent) || isSetAccessorDeclaration(parent)) && parent.name === id) {
    return `declares a function or method named ${name}`;
  }
  return `binds or uses ${name} other than by calling the SDK's ${name}()`;
}

/** Whether `node` is written to: the target of an assignment, `++`/`--`, a destructuring target or a for-in/of head. */
function isAssigned(node: Node): boolean {
  let at = node;
  for (;;) {
    const parent = at.parent;
    if (
      parent.kind === SyntaxKind.ParenthesizedExpression ||
      parent.kind === SyntaxKind.NonNullExpression ||
      parent.kind === SyntaxKind.AsExpression ||
      parent.kind === SyntaxKind.SatisfiesExpression ||
      parent.kind === SyntaxKind.TypeAssertionExpression ||
      // A destructuring pattern is an assignment target only where it is assigned; climb to find out.
      isArrayLiteralExpression(parent) ||
      isObjectLiteralExpression(parent) ||
      isSpreadElement(parent) ||
      isSpreadAssignment(parent) ||
      isShorthandPropertyAssignment(parent) ||
      (isPropertyAssignment(parent) && parent.initializer === at)
    ) {
      at = parent;
      continue;
    }
    if (isBinaryExpression(parent)) {
      const op = parent.operatorToken.kind;
      return parent.left === at && op >= SyntaxKind.FirstAssignment && op <= SyntaxKind.LastAssignment;
    }
    if (isPrefixUnaryExpression(parent) || isPostfixUnaryExpression(parent)) {
      return parent.operator === SyntaxKind.PlusPlusToken || parent.operator === SyntaxKind.MinusMinusToken;
    }
    if (isForOfStatement(parent) || isForInStatement(parent)) return parent.initializer === at;
    return false;
  }
}

// ── Entry ──

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { readonly files: readonly (readonly [string, string])[] };
const answer = await check(request.files);
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
