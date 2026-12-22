// The parsing half of the ZN-M092 check (`shadow.ts`): a child process of the build, started once per
// build, so the build can bound it (time, output) and stop it with the TypeScript compiler it starts.
// Reads `{"files": [[name, text], ...]}` on stdin and writes `{"found": [[name, shadow or null], ...],
// "hints": [[name, arithmetic hints], ...], "more": n}` on stdout, then exits. A build of many module
// folders sends `{"groups": [[[name, text], ...], ...]}`, one group per folder, and gets
// `{"groups": [{found, hints, more}, ...]}` in the same order: one compiler reads them all, which costs
// about one compiler start instead of one per folder. The hints (ZN-M111, `arithmetic.ts`) are read from
// the same syntax tree of each file that has no finding, at most MAX_HINTS per folder (`more` counts the
// rest), so the answer stays small whatever the files hold. The compute check (ZN-M051, ZN-M170 to
// ZN-M173, `purity.ts`) reads the same trees once every file of a folder is parsed: the walk below notes
// what it needs on its way, and its first refusal is the finding of the file it names.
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
//
// The same walk refuses every identifier that starts with `__zn` (ZN-M135): a binding, a use or a
// property name. The logic bundle joins every logic, model and lib file in one module scope with the glue
// and the SDK libraries it inlines, whose names start so; a module file that named one could read or
// change what the glue hands the engine (the formulas' syntax trees, `__znS`). Types are stripped first, so
// only names that reach the JavaScript count.
//
// It also refuses every binding of a name the logic runtime has as a global, or assignment of one by name
// (ZN-M136), at
// any depth: a variable, parameter, destructured name, function, class or import named `WeakMap`,
// `Object` or `BigInt`, or `Object = ...`. Only a binding at module scope (or an assignment to the global
// there) would change what the inlined libraries see, but refusing it at every depth needs no scope
// analysis (a `var` in a block or a `for` head binds at module scope too), and a nested binding named like
// a global gains nothing. A property (`ctx.Map`, `{ Error: 1 }`) or a use (`new Map()`) is fine. An
// assignment through the global object (`globalThis.TypeError = ...`, `Object.defineProperty(globalThis,
// ...)`, `Reflect.set`) is not refused: the runtime freezes the realm, every built-in and the global
// object, before the bundle is evaluated (decisions 2.1 "The realm is frozen before the bundle"), so such
// an assignment fails (it throws, or `Reflect.set` answers false); the libraries' captures of every
// global they call at load are the second line.

import { readFileSync, utimesSync } from "node:fs";
import { flushCompileCache, getCompileCacheDir, stripTypeScriptTypes } from "node:module";
import process from "node:process";
import { fileURLToPath } from "node:url";

import type { ImportDeclaration, Node, SourceFile } from "typescript/unstable/ast";
import {
  isBindingElement,
  isCallExpression,
  isClassDeclaration,
  isClassExpression,
  isFunctionDeclaration,
  isFunctionExpression,
  isGetAccessorDeclaration,
  isIdentifier,
  isImportClause,
  isImportDeclaration,
  isImportSpecifier,
  isMethodDeclaration,
  isNamedImports,
  isNamespaceImport,
  isParameterDeclaration,
  isPropertyAccessExpression,
  isSetAccessorDeclaration,
  isStringLiteral,
  isVariableDeclaration,
} from "typescript/unstable/ast/is";
import { API } from "typescript/unstable/async";
import { createVirtualFileSystem } from "typescript/unstable/fs";

import { type ArithmeticHint, arithmeticHints, MAX_HINTS } from "./arithmetic.ts";
import { type Facts, factsOf, findImpureComputes, isAssigned, note, type ParsedFile, PURITY_CODES, UNPARSED_BUNDLED } from "./purity.ts";
import { MAX_SHADOW_DEPTH, SHADOW_CLOSE_MS, type Shadow } from "./shadow.ts";

/** The SDK functions a recorded lambda may call by name; the recorder always takes them as the SDK's own. */
const BUILDERS: ReadonlySet<string> = new Set(["today", "always", "never"]);
/**
 * The prefix of the names the logic bundle binds in the scope module code shares (`glue.ts` `__znS`, the
 * library holders `__znRecords`, `__znRuntime`, `__znDecimal`; the test module's `__znH`, `__znFile0`):
 * no module file may name one (ZN-M135), so module code never reads or changes what the glue runs.
 */
const RESERVED_PREFIX = "__zn";
/**
 * The globals of the logic runtime (`runtime-globals.json`, exactly `zn_runtime::GLOBALS`, which a
 * zn-runtime test checks): no module file may bind one of these names, or assign one by name (ZN-M136). The SDK
 * libraries the bundle inlines resolve them through the module scope module code shares, and a function
 * declaration there is hoisted above the libraries, so `function WeakMap() {...}` would run inside
 * `records.ts` before it captured anything.
 */
const GLOBALS: ReadonlySet<string> = new Set(JSON.parse(readFileSync(fileURLToPath(new URL("./runtime-globals.json", import.meta.url)), "utf8")) as string[]);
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

/** What the parser answers for one folder's files. */
interface Answer {
  readonly found: [string, Shadow | null][];
  readonly hints: [string, ArithmeticHint[]][];
  more: number;
}

/**
 * Computes (ZN-M051, ZN-M170 to ZN-M173), on the same trees: the first refusal of each folder goes to the
 * file it is in, unless that file has a finding already. A bundled file the parser rejects keeps its parse
 * error but no longer as unreadable (which the build would let pass until something loads the file): the
 * compute check needs every bundled file, so it fails the build with ZN-M173. One Node cannot strip stays
 * unreadable: the bundle refuses it itself (ZN-M040) or leaves it out when disabled.
 */
function computeFindings(parsed: readonly Map<string, ParsedFile | undefined>[], unstripped: readonly Set<string>[], answers: readonly Answer[]): void {
  parsed.forEach((files, g) => {
    const answer = answers[g];
    for (const [name, { at, line, what, fix, code }] of findImpureComputes(files, GLOBALS, unstripped[g])) {
      const entry = answer?.found.find(([file]) => file === name);
      if (entry === undefined) continue;
      const before = entry[1];
      if (before === null) entry[1] = { at, line, what, fix, code };
      else if (before.unreadable === true && code === PURITY_CODES.unread) entry[1] = { at: before.at, line: before.line, what: `${before.what}, ${UNPARSED_BUNDLED}`, fix: before.fix, code };
    }
  });
}

/** Each group's files' findings (a group is one module folder), all read by one compiler. */
async function check(groups: readonly (readonly (readonly [string, string])[])[]): Promise<Answer[]> {
  const answers: Answer[] = groups.map(() => ({ found: [], hints: [], more: 0 }));
  // Each folder's files as parsed, in order (`undefined`: did not strip or parse), for the compute check.
  const parsed: Map<string, ParsedFile | undefined>[] = groups.map(() => new Map());
  // Each folder's files Node could not strip of their types (the bundle refuses those itself, ZN-M040).
  const unstripped: Set<string>[] = groups.map(() => new Set());
  const texts = new Map<string, string>();
  const virtual = new Map<string, { readonly group: number; readonly name: string }>();
  groups.forEach((files, g) => {
    files.forEach(([name, raw], i) => {
      const result = stripped(raw);
      if ("error" in result) {
        parsed[g]?.set(name, undefined);
        unstripped[g]?.add(name);
        answers[g]?.found.push([name, { at: 0, line: 1, unreadable: true, what: `cannot be stripped of its types as Node loads it (${result.error.split("\n")[0] ?? ""})`, fix: "use only TypeScript that Node strips: no enum, namespace or parameter property" }]);
        return;
      }
      // Virtual names by index: a module file name never becomes part of a parser path.
      const path = `${VIRTUAL_ROOT}/g${g}f${i}.mjs`;
      texts.set(path, result.text);
      virtual.set(path, { group: g, name });
      parsed[g]?.set(name, undefined);
    });
  });
  if (virtual.size === 0) {
    computeFindings(parsed, unstripped, answers);
    return answers;
  }
  const listed = groups.map(() => 0);
  const api = new API({ cwd: VIRTUAL_ROOT, fs: createVirtualFileSystem(Object.fromEntries(texts)) });
  try {
    const snapshot = await api.updateSnapshot({ openFiles: [...virtual.keys()] });
    for (const [path, { group, name }] of virtual) {
      const answer = answers[group];
      // Never: every group index has an answer; the check only satisfies noUncheckedIndexedAccess.
      if (answer === undefined) throw new Error(`no answer for folder ${String(group)}`);
      const text = texts.get(path) ?? "";
      const program = (await snapshot.getDefaultProjectForFile(path))?.program;
      const file = await program?.getSourceFile(path);
      if (program === undefined || file === undefined) throw new Error(`the TypeScript parser did not read ${name}`);
      const syntax = (await program.getSyntacticDiagnostics(path))[0];
      const lineOf = lineTable(text);
      const facts = factsOf(file);
      const shadow = syntax === undefined ? shadowIn(file, lineOf, facts) : unreadable(lineOf, syntax.pos, syntax.text);
      answer.found.push([name, shadow ?? null]);
      if (syntax === undefined) parsed[group]?.set(name, { file, lineOf, facts });
      if (shadow === undefined) {
        const found = arithmeticHints([...file.statements], (node) => node.getStart(file), lineOf, MAX_HINTS - (listed[group] ?? 0));
        listed[group] = (listed[group] ?? 0) + found.hints.length;
        answer.more += found.more;
        if (found.hints.length > 0) answer.hints.push([name, found.hints]);
      }
    }
    computeFindings(parsed, unstripped, answers);
  } finally {
    // Bounded: the build stops this process and the compiler anyway once it has the answer.
    await Promise.race([api.close(), new Promise<void>((done) => setTimeout(() => done(), SHADOW_CLOSE_MS))]);
  }
  return answers;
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
 * The first refused use of a builder name, or the first reserved name, in `file` (`lineOf` gives the
 * line of an offset in its stripped text), walking in source order; a node deeper than
 * {@link MAX_SHADOW_DEPTH} (the source file is depth 0, its statements 1) is refused before the walk goes
 * further, so no source can overflow the stack. Every node it visits is noted in `facts` for the compute
 * check (`purity.ts` `note`); a file with a finding is refused anyway, so its facts may stay short.
 */
function shadowIn(file: SourceFile, lineOf: (at: number) => number, facts: Facts): Shadow | undefined {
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
    // What the compute check needs of every node, noted on this walk so it walks no file again.
    note(node, facts);
    if (isIdentifier(node) && node.text.startsWith(RESERVED_PREFIX)) {
      const at = node.getStart(file);
      found = {
        at,
        line: lineOf(at),
        what: `names ${node.text}: names starting with ${RESERVED_PREFIX} belong to the logic bundle the build writes`,
        fix: `rename it so it does not start with ${RESERVED_PREFIX}`,
        reserved: true,
      };
      return;
    }
    if (isIdentifier(node) && GLOBALS.has(node.text)) {
      const what = globalBinding(node, node.text);
      if (what !== undefined) {
        const at = node.getStart(file);
        found = { at, line: lineOf(at), what, fix: `rename it: ${node.text} is a global of the logic runtime, which the bundle's own code relies on`, global: true };
        return;
      }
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

/** How the identifier `id` (named `name`, a runtime global) is bound or assigned, or `undefined` for a use or a property. */
function globalBinding(id: Node, name: string): string | undefined {
  const parent = id.parent;
  const binds =
    (isVariableDeclaration(parent) ||
      isBindingElement(parent) ||
      isParameterDeclaration(parent) ||
      isFunctionDeclaration(parent) ||
      isFunctionExpression(parent) ||
      isClassDeclaration(parent) ||
      isClassExpression(parent) ||
      isImportClause(parent) ||
      isImportSpecifier(parent) ||
      isNamespaceImport(parent)) &&
    parent.name === id;
  if (binds) return `binds ${name}, a global of the logic runtime`;
  return isAssigned(id) ? `assigns ${name}, a global of the logic runtime` : undefined;
}

// ── Entry ──

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
const answer = request.groups === undefined ? ((await check([request.files ?? []]))[0] ?? { found: [], hints: [], more: 0 }) : { groups: await check(request.groups) };
// The compile cache's entries (`compile-cache.ts`, on when the parent set NODE_COMPILE_CACHE) are written
// now: the parent stops this process group as soon as it has the answer, so nothing is written at exit.
// Its Node version folder is touched too, so pruning (`compile-cache.ts` `prune`) never removes one in use.
flushCompileCache();
const cacheUsed = getCompileCacheDir();
if (cacheUsed !== undefined) {
  try {
    utimesSync(cacheUsed, Date.now() / 1000, Date.now() / 1000);
  } catch {
    // Not writable now: the folder only ages sooner.
  }
}
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
