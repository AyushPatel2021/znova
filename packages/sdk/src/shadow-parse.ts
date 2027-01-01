// The parsing half of the ZN-M092 check (`shadow.ts`): a child process of the build, started once per
// build, so the build can bound it (time, output) and stop it with the TypeScript compiler it starts.
// Reads `{"files": [[name, text], ...]}`, one line on stdin (`shadow-request.ts`, which also ends this process and the
// compiler when the build goes), and writes `{"found": [[name, shadow or null], ...],
// "hints": [[name, arithmetic hints], ...], "more": n, "positions": {"paths": [[parent, segment], ...], "files":
// [[name, [[path, line, column], ...]], ...]}}` on stdout (`positions.ts` `CompactPositions`, #921), then
// exits. A build of many module folders sends `{"groups": [[[name, text], ...], ...]}`, one group per folder, and
// gets `{"groups": [{found, hints, more, positions}, ...]}` in the same order: one compiler reads them all, which costs
// about one compiler start instead of one per folder. The hints (ZN-M111, `arithmetic.ts`) are read from
// the same syntax tree of each file that has no finding, at most MAX_HINTS per folder (`more` counts the
// rest), so the answer stays small whatever the files hold. The compute check (ZN-M051, ZN-M170 to
// ZN-M173, `purity.ts`) reads the same trees once every file of a folder is parsed: the walk below notes
// what it needs on its way, and its first refusal is the finding of the file it names. The source positions of
// the declarations (C1, `positions.ts`) are read from the same tree of each file that has no finding, so they
// count toward the same output bound, which grows with the folder's source (`shadow.ts` `answerBytes`); the build
// joins them to the manifest (`sources.ts`).
//
// Each file is first stripped of its types by Node's own `stripTypeScriptTypes` in strip mode (types
// become spaces, so offsets and lines stay), exactly as Node does when it loads the file: the check
// reads the JavaScript V8 runs, so a class `extends (...)` or an instantiation `f<T>` is read as the code
// it is, and no type is skipped by a rule of ours. A file Node cannot strip is refused. The stripped
// text is parsed by TypeScript's own parser (the native compiler behind `typescript/async`) as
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
//
// Bounds of its own (#464): every request to the compiler has a deadline (`ZN_BUILD_CHECK_REQUEST_MS`, sent
// in the request as `requestMs`; the request for the batch's syntax trees gets it once per folder, and the
// batch's size allowance on top, `ZN_BUILD_CHECK_FILE_MS` per file and `ZN_BUILD_CHECK_MB_MS` per MB of source,
// sent as `sizeMs`, #920; each request about one file gets `ZN_BUILD_CHECK_MB_MS` per MB of that file on top, sent as
// `mbMs`; every deadline cut to Node's longest timer, `shadow.ts` TIMER_MAX_MS, #930). The
// compiler's client never answers a pending request when the compiler process exits, so a compiler that
// dies or stalls would otherwise hold the parser until the build's own timeout; at the deadline, or as soon
// as the client sees the connection lost, the parser says which request it was and exits with
// COMPILER_STALLED, and the build tries the batch once more with a new compiler. The
// parser marks each stage on its stderr (`STAGE_MARK`), so a parser stopped at any point is reported with
// the last thing it did.

import { readFileSync, utimesSync } from "node:fs";
import { flushCompileCache, getCompileCacheDir, stripTypeScriptTypes } from "node:module";
import { performance } from "node:perf_hooks";
import process from "node:process";
import { fileURLToPath } from "node:url";

import type { ImportDeclaration, Node, SourceFile } from "typescript/ast";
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
} from "typescript/ast/is";
import { API } from "typescript/async";

import { type ArithmeticHint, arithmeticHints, MAX_HINTS } from "./arithmetic.ts";
import { compactPositions, type Position, positionsOf } from "./positions.ts";
import { type Facts, factsOf, findImpureComputes, isAssigned, note, type ParsedFile, PURITY_CODES, UNPARSED_BUNDLED } from "./purity.ts";
import { COMPILER_STALLED, fileDeadlineMs, MAX_SHADOW_DEPTH, SHADOW_CLOSE_MS, type Shadow, STAGE_MARK, timerMs, treesDeadlineMs, utf8Length } from "./shadow.ts";
import { CHECK_REQUEST_MS } from "./settings.ts";
import { sourcesOnly, SYNTAX_OPTIONS } from "./shadow-host.ts";
import { readRequest } from "./shadow-request.ts";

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
  /** The source positions of the declarations of each file without a finding that has any (`positions.ts`). */
  readonly positions: [string, Position[]][];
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

/**
 * Each group's files' findings (a group is one module folder), all read by one compiler; each compiler request answered
 * within `requestMs`, and the request for the syntax trees within `requestMs` per group and `sizeMs` (the batch's
 * size allowance, `shadow.ts` `sizeMs`).
 */
async function check(groups: readonly (readonly (readonly [string, string])[])[], requestMs: number, sizeMs: number, mbMs: number, compiler: string | undefined): Promise<Answer[]> {
  const answers: Answer[] = groups.map(() => ({ found: [], hints: [], more: 0, positions: [] }));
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
  mark(`stripped the types of ${String(virtual.size)} ${virtual.size === 1 ? "file" : "files"}`);
  if (virtual.size === 0) {
    computeFindings(parsed, unstripped, answers);
    return answers;
  }
  const listed = groups.map(() => 0);
  // The compiler reads these sources and nothing else, on the disk or anywhere (`shadow-host.ts`).
  const files = sourcesOnly(texts);
  const api = new API({ cwd: VIRTUAL_ROOT, fs: files.host, ...(compiler === undefined ? {} : { tsserverPath: compiler }) });
  const total = `${String(virtual.size)} ${virtual.size === 1 ? "file" : "files"}`;
  let read = 0;
  try {
    // The compiler starts with this request, so its deadline covers the start too. One program of every source
    // (#920): opening each file instead made the compiler place every opened file in a project, a cost that grew
    // with the square of the files (measured: 250 files 3.8 s, 500 files 12.8 s, 1000 files 44 s; one program of
    // 1000 files 0.3 s, of 20000 files 4 s; decisions 4 "The check's own bounds").
    mark(`started the compiler and asked it for the syntax trees of ${total}`);
    const treesMs = treesDeadlineMs(requestMs, groups.length, sizeMs);
    const snapshot = await answered("the syntax trees", api.createSnapshot({ createPrograms: [{ rootFiles: [...virtual.keys()], compilerOptions: SYNTAX_OPTIONS }], fileSystem: files.request }), treesMs, TREES_SETTINGS);
    // Typed as always there, but its client builds it with `?.`: a compiler that made no program is a clear error.
    const created = snapshot.operation.createdPrograms as typeof snapshot.operation.createdPrograms | undefined;
    const program = created?.[0];
    if (program === undefined) throw new Error("the TypeScript parser did not read the sources: the compiler made no program");
    mark("had the syntax trees");
    for (const [path, { group, name }] of virtual) {
      const answer = answers[group];
      // Never: every group index has an answer; the check only satisfies noUncheckedIndexedAccess.
      if (answer === undefined) throw new Error(`no answer for folder ${String(group)}`);
      const text = texts.get(path) ?? "";
      const which = `file ${String(read + 1)} of ${String(virtual.size)}`;
      // Each request about one file waits its share of the size allowance too, so a large file is not stopped for its size.
      const fileMs = fileDeadlineMs(requestMs, utf8Length(text), mbMs);
      const file = await answered(`the syntax tree of ${which}`, program.getSourceFile(path), fileMs, FILE_SETTINGS);
      if (file === undefined) throw new Error(`the TypeScript parser did not read ${name}`);
      const syntax = (await answered(`the syntax errors of ${which}`, program.getSyntacticDiagnostics(path), fileMs, FILE_SETTINGS))[0];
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
        const positions = positionsOf(file, MAX_SHADOW_DEPTH);
        if (positions.length > 0) answer.positions.push([name, positions]);
      }
      read += 1;
      mark(`read ${which}`);
    }
    computeFindings(parsed, unstripped, answers);
    // A file the compute check refused is no longer clean: its positions go, as the build reads none of a file with a finding.
    for (const answer of answers) {
      const refused = new Set(answer.found.flatMap(([name, shadow]) => (shadow === null ? [] : [name])));
      answer.positions.splice(0, answer.positions.length, ...answer.positions.filter(([name]) => !refused.has(name)));
    }
    mark("checked the computes");
  } finally {
    // Bounded: the build stops this process and the compiler anyway once it has the answer. A compiler
    // given up on is not waited for: the parser is exiting, and the build stops the compiler with it.
    if (stalled === undefined) await Promise.race([api.close(), new Promise<void>((done) => setTimeout(() => done(), SHADOW_CLOSE_MS))]);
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

// ── Stage marks and compiler deadlines (#464) ──

/**
 * Print a stage mark on stderr, with the milliseconds since this process started (`performance.now()`
 * counts from there, so the first mark shows how long Node took to start and load this file's imports):
 * the build keeps the last one to say where a stopped parser was.
 */
function mark(stage: string): void {
  process.stderr.write(`${STAGE_MARK}${String(Math.round(performance.now()))} ${stage}\n`);
}

/** Why the compiler was given up on (it stopped, or did not answer a request in time), once it was. */
let stalled: string | undefined;

/** A request that did not get its answer within its deadline. */
class Late extends Error {}

/**
 * Whether `error` says the compiler is gone: its client lost the connection (a JSON-RPC code from
 * MessageWriteError, -32099, to ConnectionInactive, -32096), it saw the connection close before a
 * request was sent (its ConnectionError Closed, 1), or the pipe to it broke.
 */
function compilerGone(error: unknown): boolean {
  if (typeof error !== "object" || error === null) return false;
  const code = (error as { readonly code?: unknown }).code;
  if (code === 1 && error.constructor.name === "ConnectionError") return true;
  return (typeof code === "number" && code >= -32099 && code <= -32096) || code === "EPIPE" || code === "ECONNRESET" || code === "ERR_STREAM_DESTROYED";
}

/**
 * Give the compiler up: say why on stderr, once, and exit with COMPILER_STALLED, so the build tries the
 * batch once more with a new compiler. Never resolves: nothing after it may run.
 */
function giveUp(why: string): Promise<never> {
  if (stalled === undefined) {
    stalled = why;
    process.stderr.write(`${why}\n`, () => process.exit(COMPILER_STALLED));
  }
  return new Promise<never>(() => undefined);
}

/** The settings a request's deadline comes from: ZN_BUILD_CHECK_REQUEST_MS, and for the syntax trees the size allowance's too. */
const REQUEST_SETTINGS = "ZN_BUILD_CHECK_REQUEST_MS";
const TREES_SETTINGS = "ZN_BUILD_CHECK_REQUEST_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS";
const FILE_SETTINGS = "ZN_BUILD_CHECK_REQUEST_MS and ZN_BUILD_CHECK_MB_MS";

/**
 * `pending`, a request to the compiler for `what`, answered within `ms` (from `settings`, which the error names);
 * otherwise the compiler is given up (`giveUp`). Its client rejects nothing when the compiler exits after a request
 * was sent, so this deadline is what ends a wait on a compiler that died; a lost connection the client does see gives
 * up at once.
 */
async function answered<T>(what: string, pending: Promise<T>, wanted: number, settings = REQUEST_SETTINGS): Promise<T> {
  // Within Node's timers, whatever the caller computed (`shadow.ts` TIMER_MAX_MS).
  const ms = timerMs(wanted);
  let timer: unknown;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Late()), ms);
  });
  try {
    return await Promise.race([pending, late]);
  } catch (error) {
    if (error instanceof Late) return await giveUp(`the TypeScript compiler did not answer the request for ${what} within ${String(ms / 1000)} s (${settings})`);
    if (compilerGone(error)) return await giveUp(`the TypeScript compiler stopped during the request for ${what} (${error instanceof Error ? error.message : String(error)})`);
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

// The compiler's client also throws a failed write where nothing awaits it: a compiler gone is given up
// like a late one; anything else ends the process as Node would.
process.on("unhandledRejection", (error) => {
  if (compilerGone(error)) {
    void giveUp(`the TypeScript compiler stopped (${error instanceof Error ? error.message : String(error)})`);
    return;
  }
  process.stderr.write(`${error instanceof Error ? (error.stack ?? error.message) : String(error)}\n`, () => process.exit(1));
});

// ── Entry ──

mark("loaded");
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(await readRequest()) as { readonly files?: Files; readonly groups?: readonly Files[]; readonly requestMs?: unknown; readonly sizeMs?: unknown; readonly mbMs?: unknown; readonly compiler?: unknown };
// The parent sends its setting; run alone (a test), the parser uses the default. `compiler` is a test seam
// of the parent (`shadow.ts` `AskBounds`): another program in place of the TypeScript compiler.
const requestMs = typeof request.requestMs === "number" && Number.isSafeInteger(request.requestMs) && request.requestMs > 0 ? request.requestMs : CHECK_REQUEST_MS.fallback;
const sizeMs = typeof request.sizeMs === "number" && Number.isSafeInteger(request.sizeMs) && request.sizeMs >= 0 ? request.sizeMs : 0;
const mbMs = typeof request.mbMs === "number" && Number.isSafeInteger(request.mbMs) && request.mbMs >= 0 ? request.mbMs : 0;
const compiler = typeof request.compiler === "string" ? request.compiler : undefined;
const folders = request.groups?.length ?? 1;
mark(`read the request (${String(folders)} ${folders === 1 ? "folder" : "folders"})`);
// Each folder's positions go out in their compact form (`positions.ts` `compactPositions`, #921).
const wire = (answer: Answer): object => ({ ...answer, positions: compactPositions(answer.positions) });
const answer = request.groups === undefined ? wire((await check([request.files ?? []], requestMs, sizeMs, mbMs, compiler))[0] ?? { found: [], hints: [], more: 0, positions: [] }) : { groups: (await check(request.groups, requestMs, sizeMs, mbMs, compiler)).map(wire) };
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
mark("answered");
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
