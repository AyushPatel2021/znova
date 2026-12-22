// Compute purity (ZN-M051, ZN-M170 to ZN-M173): computes run in the browser too, where code that runs only
// on the server (a `lib/*.server.ts` file, a logic file) is missing, so a compute may reach none of it.
// Read in the parser process of the ZN-M092 check (`shadow-parse.ts`), on the same TypeScript syntax trees
// (types already stripped, so only what reaches the JavaScript counts), before any module code runs: one
// parse serves both checks.
//
// An allowlist over a small grammar, never a token scan: what the grammar does not name is refused.
// - Definitions. Every model file names `model` and `extend` (plain imports from `@znova/sdk`) only as
//   `const X = model("<id>", { ... })` at its top level, and no file names them without importing them
//   (ZN-M171): the bundle binds both in the scope every file shares. The definition, its `computes`
//   section and each entry are object literals written inline (ZN-M171), with plain keys: no spread,
//   computed key, `__proto__`, accessor, or method among the sections (ZN-M172). Each property of an entry
//   is an arrow function, a function expression or a method written inline (ZN-M171), plain or async, never
//   a generator (ZN-M172), so nothing of a compute runs when the model file loads: only those functions are
//   made, and they are the roots.
// - Names. Every identifier read in a root is resolved with JavaScript's own scoping: a function's
//   parameters (and their defaults) see the parameters, the function's own name and `arguments`, its body
//   also the body's hoisted `var`s and its `let`, `const`, `class` and function declarations; blocks,
//   `for` heads, `catch` and class expressions open their own; a computed key and a decorator are read where
//   the function or class is made, outside its scopes. A local is fine (its value comes from the
//   record or from expressions read the same way), except a function expression's own name, which may
//   only be called. `this`, `super` and `arguments.callee` are refused (ZN-M172): they could reach the
//   function itself. A local holds the record or SDK values, which the runtime hardens all the way down
//   (`harden.ts`), so nothing a local reaches is a place another file could have stored a function.
// - Every top-level binding a compute reaches is admitted by one function (`admit`), in the model file and
//   in each lib file an import leads to (a re-export, `import { x } from "./b.ts"; export { x }`, is
//   followed into its file), and must be one of: a function declaration or a `const` arrow or function
//   expression of a kind on the list (`isPlainFunction`: plain or async, never a generator, no modifier but
//   `export`, `default` and `async`; its body read the same way), a `const` naming another binding (resolved
//   in turn), a `const` of primitive value, or an `Object.freeze` literal of those (nested literals frozen
//   too). Anything else is ZN-M172: a generator of any form (its result inherits from the function's own
//   `prototype`, which another file can store on), a destructured binding, a class, any other value, a name
//   declared twice, a `let` or `var` (another bundled file may declare a `var` again or assign either), a
//   function some bundled file assigns by name.
// - A followed function or import may appear only as the callee of a direct call, `name(...)`: never
//   read, passed on, aliased inside a function or stored (ZN-M172). A function is an object any bundled
//   file can add properties to, so a compute that reached one other than by calling it could reach what
//   another file stored there.
// - An import is followed into the `lib/` file it names (the same rules, and the name must be declared
//   and exported there), an import from `lib/*.server.ts` is ZN-M051, and the SDK is listed here, not left
//   to the bundle: in a model file a name the bundle binds from `@znova/sdk` (`BUNDLED`), anywhere a library
//   module code may use (`isModuleLibrary`); any other SDK import is ZN-M172.
// - A global of the logic runtime is fine, except `globalThis`, `Function` and `host`; any other name is
//   ZN-M170. Refusing `Function` and `globalThis` by name only gives a clearer message, it is no guard:
//   `(() => 0).constructor("...")` reaches `Function` without naming it, and what holds is the runtime's
//   (code from text throws: no parser, no `eval`) and the global scope holding no module binding. Any other
//   name is refused because the bundle joins every lib, model and logic file in one module scope, so a name
//   a file neither declares nor imports could be another file's server-only function.
// - `import()` and `import.meta` are ZN-M170; a file the analysis must read but cannot (a lib file that is
//   missing, any bundled file that does not parse, since its declarations and assignments share the
//   scope) is ZN-M173.
// Each binding is followed once (a work list, no recursion across bindings), and a name resolves in one
// map read whatever the nesting, so the time is linear in the size of the files a compute reaches. The
// runtime adds the run-time half: `model()` and `extend()` refuse a definition, section or entry that is
// not plain data and harden them (`runtime.ts`), so no file swaps a compute's `get` after `model()`, and every
// value the SDK hands to module code is hardened (`harden.ts`).

import type { Node, SourceFile } from "typescript/unstable/ast";
import { NodeFlags, SyntaxKind } from "typescript/unstable/ast";
import {
  isArrayLiteralExpression,
  isArrowFunction,
  isBinaryExpression,
  isBindingElement,
  isBlock,
  isBreakStatement,
  isCallExpression,
  isCaseBlock,
  isCatchClause,
  isClassDeclaration,
  isClassExpression,
  isComputedPropertyName,
  isContinueStatement,
  isDecorator,
  isEnumMember,
  isExportDeclaration,
  isExportSpecifier,
  isForInStatement,
  isForOfStatement,
  isForStatement,
  isFunctionDeclaration,
  isFunctionExpression,
  isGetAccessorDeclaration,
  isIdentifier,
  isImportClause,
  isImportDeclaration,
  isImportSpecifier,
  isLabeledStatement,
  isMetaProperty,
  isMethodDeclaration,
  isNamedExports,
  isNamedImports,
  isNamespaceImport,
  isNumericLiteral,
  isObjectLiteralExpression,
  isParameterDeclaration,
  isParenthesizedExpression,
  isPostfixUnaryExpression,
  isPrefixUnaryExpression,
  isPropertyAccessExpression,
  isPropertyAssignment,
  isPropertyDeclaration,
  isSetAccessorDeclaration,
  isShorthandPropertyAssignment,
  isSpreadAssignment,
  isSpreadElement,
  isStringLiteral,
  isVariableDeclaration,
  isVariableDeclarationList,
  isVariableStatement,
} from "typescript/unstable/ast/is";

import { CODES } from "./errors.ts";
import { isModuleLibrary } from "./libraries.ts";
import { BUNDLED } from "./runtime.ts";

/** The codes this check answers with. */
export const PURITY_CODES = {
  server: CODES.impureCompute,
  unknown: CODES.computeName,
  notInline: CODES.computeNotInline,
  unfollowed: CODES.computeUnfollowed,
  unread: CODES.computeUnread,
} as const;

export type PurityCode = (typeof PURITY_CODES)[keyof typeof PURITY_CODES];

/** The first refusal in a model file: where (offset and line in that file), what, how to fix it, and the code. */
export interface PurityFinding {
  readonly at: number;
  readonly line: number;
  readonly what: string;
  readonly fix: string;
  readonly code: PurityCode;
}

/** A parsed file of the module folder, the line of an offset in it, and what the ZN-M092 walk noted of it ({@link note}). */
export interface ParsedFile {
  readonly file: SourceFile;
  readonly lineOf: (at: number) => number;
  readonly facts: Facts;
}

/**
 * What one walk over every node of a file notes for this check (`shadow-parse.ts` walks each file once for
 * ZN-M092 and calls {@link note} on every node), so the check walks no file a second time to find them:
 * every identifier named `model` or `extend` (or a local name the file imports them as) that is a
 * reference, and every name the file assigns as an identifier.
 */
export interface Facts {
  readonly calls: ReadonlySet<string>;
  readonly refs: Node[];
  readonly writes: Set<string>;
}

/** Empty facts for `file`, which the walk fills with {@link note}. */
export function factsOf(file: SourceFile): Facts {
  return { calls: new Set([...MODEL_CALLS, ...modelCalls(file)]), refs: [], writes: new Set() };
}

/**
 * Note `node` in `facts`: a reference to `model` or `extend`, or the identifiers an assignment, `++`/`--`
 * or a for-in/of head writes (`x = ...`, `x += ...`, the targets of a destructuring assignment). Called on
 * every node of the file, in any order.
 */
export function note(node: Node, facts: Facts): void {
  const kind = node.kind;
  if (kind !== SyntaxKind.Identifier && kind !== SyntaxKind.BinaryExpression && kind !== SyntaxKind.PrefixUnaryExpression && kind !== SyntaxKind.PostfixUnaryExpression && kind !== SyntaxKind.ForInStatement && kind !== SyntaxKind.ForOfStatement) return;
  if (isIdentifier(node)) {
    if (facts.calls.has(node.text) && isReference(node)) facts.refs.push(node);
  } else if (isBinaryExpression(node) && node.operatorToken.kind >= SyntaxKind.FirstAssignment && node.operatorToken.kind <= SyntaxKind.LastAssignment) {
    writeTargets(node.left, facts.writes);
  } else if ((isPrefixUnaryExpression(node) || isPostfixUnaryExpression(node)) && (node.operator === SyntaxKind.PlusPlusToken || node.operator === SyntaxKind.MinusMinusToken)) {
    writeTargets(node.operand, facts.writes);
  } else if ((isForInStatement(node) || isForOfStatement(node)) && !isVariableDeclarationList(node.initializer)) {
    writeTargets(node.initializer, facts.writes);
  }
}

/** The identifiers an assignment target writes: itself, or a destructuring pattern's targets (with defaults). */
function writeTargets(node: Node, into: Set<string>): void {
  const at = unwrap(node);
  if (isIdentifier(at)) into.add(at.text);
  else if (isArrayLiteralExpression(at)) for (const element of at.elements) writeTargets(element, into);
  else if (isObjectLiteralExpression(at)) {
    for (const property of at.properties) {
      if (isPropertyAssignment(property)) writeTargets(property.initializer, into);
      else if (isShorthandPropertyAssignment(property)) writeTargets(property.name, into);
      else if (isSpreadAssignment(property)) writeTargets(property.expression, into);
    }
  } else if (isSpreadElement(at)) writeTargets(at.expression, into);
  // A default in a pattern: `[x = 1] = list`.
  else if (isBinaryExpression(at) && at.operatorToken.kind === SyntaxKind.EqualsToken) writeTargets(at.left, into);
}

/** Globals of the logic runtime a compute may not name: they reach past the file (the global object, code from text, the host bridge). */
export const DENIED_GLOBALS: ReadonlySet<string> = new Set(["globalThis", "Function", "host"]);
/** What a bundled file that does not parse adds to its parse error: why the compute check refuses it too. */
export const UNPARSED_BUNDLED = "and the compute check reads every lib, model and logic file, since the bundle joins them in one scope";
/** The names a model file may import from `@znova/sdk` by value: those the bundle binds (`runtime.ts`). */
const SDK_NAMES: ReadonlySet<string> = new Set(BUNDLED);
/** A model file the bundle reads: directly in `models/`, snake_case. */
const MODEL_FILE = /^models\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts$/;
/** A file the bundle may hold: directly in `lib/`, `models/` or `logic/`. */
const BUNDLED_FILE = /^(?:lib|models|logic)\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*(?:\.server)?\.ts$/;
const MODEL_CALLS: ReadonlySet<string> = new Set(["model", "extend"]);

const SERVER_FIX = "computes also run in the browser: move the server-only work into an action or a check";
const UNKNOWN_FIX = "import what the compute uses from a lib file or an SDK library, or declare it in the file; a compute reads its record, its own helpers and the runtime's plain globals";
const INLINE_FIX = 'write export const X = model("<module>:<entity>", { ... }) (or extend) at the top of the file, with the computes section and each entry written inline: computes: { total: { uses: (r) => [...], get: (r) => ... } }';
const UNFOLLOWED_FIX = "let the compute call plain functions and read plain constants directly: call a function declaration or a const arrow function by its name, read a const of a string, number or boolean, or an Object.freeze literal of those; no destructuring, let, var, class, this or value built elsewhere";
const SHAPE_FIX = "write the sections and entries as plain object literals: name: value with a plain key, no spread, computed key, __proto__, getter or setter";

/** A top-level binding of a file. */
type Binding =
  | { readonly kind: "function"; readonly node: Node }
  | { readonly kind: "variable"; readonly node: Node; readonly init: Node | undefined; readonly constant: boolean }
  | { readonly kind: "pattern"; readonly node: Node }
  | { readonly kind: "class"; readonly node: Node }
  | { readonly kind: "import"; readonly node: Node; readonly source: string; readonly imported: string }
  | { readonly kind: "import-other"; readonly node: Node }
  | { readonly kind: "twice"; readonly node: Node };

/** What a file declares and exports at its top level. */
interface FileInfo {
  readonly top: ReadonlyMap<string, Binding>;
  /** Local names it exports as they are (`export function x`, `export const x`, `export { x }`). */
  readonly exported: ReadonlySet<string>;
}

/** The names that led to a binding, last first: shared by every binding reached through it, so a long chain costs one link per name. */
interface Trail {
  readonly name: string;
  readonly before: Trail | undefined;
}

/** Most names a message shows of a chain: the first ones and the last ones, the rest elided. */
const CHAIN_SHOWN = 6;

/** A binding to read: in which file, by which name, the names that led to it, and where the compute names the first. */
interface Visit {
  readonly file: string;
  readonly name: string;
  readonly trail: Trail;
  readonly at: number;
}

/**
 * The first refusal among the files of `files` (name relative to the module folder, to its parse, or
 * `undefined` when it did not strip or parse), in their order, keyed by the file it is in; empty when
 * every compute is pure. `globals` are the logic runtime's globals. A bundled file the parser rejects is
 * refused first: its declarations and assignments share the scope every compute is read in, and the
 * bundle, which never parses it with this parser, could still hold it. `unstripped` are the files Node
 * could not strip of their types: the bundle refuses each it would hold with ZN-M040 (the same stripper)
 * and leaves out a disabled one, so neither reaches a compute. Model files share what was read: a binding
 * an earlier model file reached was read to the end without a refusal (the first refusal ends the
 * check), so a later one skips it, and the whole check stays linear in what the computes reach.
 */
export function findImpureComputes(files: ReadonlyMap<string, ParsedFile | undefined>, globals: ReadonlySet<string>, unstripped: ReadonlySet<string> = new Set()): Map<string, PurityFinding> {
  for (const [name, parsed] of files) {
    if (BUNDLED_FILE.test(name) && parsed === undefined && !unstripped.has(name)) {
      return new Map([[name, { at: 0, line: 1, what: `does not parse, ${UNPARSED_BUNDLED}`, fix: `fix the syntax of ${name}`, code: PURITY_CODES.unread }]]);
    }
  }
  const infos = new Map<string, FileInfo>();
  const infoOf = (name: string, parsed: ParsedFile): FileInfo => {
    let info = infos.get(name);
    if (info === undefined) {
      info = fileInfo(parsed.file);
      infos.set(name, info);
    }
    return info;
  };
  // Names assigned in any file the bundle may hold: they share one scope.
  const written = new Set<string>();
  for (const [name, parsed] of files) if (BUNDLED_FILE.test(name) && parsed !== undefined) for (const w of parsed.facts.writes) written.add(w);
  const writes = (): ReadonlySet<string> => written;
  const visited = new Set<string>();
  for (const [name, parsed] of files) {
    if (!BUNDLED_FILE.test(name) || parsed === undefined) continue;
    const free = freeModelCall(parsed, infoOf(name, parsed));
    if (free !== undefined) {
      const at = free.node.getStart(parsed.file);
      const what = `names ${free.name} without importing it, so in the bundle, where every file shares one scope, it would call the runtime's ${free.name}() out of sight of the compute check`;
      return new Map([[name, { at, line: parsed.lineOf(at), what, fix: INLINE_FIX, code: PURITY_CODES.notInline }]]);
    }
    if (!MODEL_FILE.test(name)) continue;
    const finding = checkModelFile(name, parsed, { files, infoOf, writes, globals, queue: [], visited });
    if (finding !== undefined) return new Map([[name, finding]]);
  }
  return new Map();
}

/**
 * The first reference to `model` or `extend` in `file` that neither a local nor a top-level binding of the
 * file holds (a model file's import of them is one). The bundle binds both in the scope every file shares,
 * so such a call (from a lib or logic file, or a model file that does not import them) would keep sections
 * the check never read.
 */
function freeModelCall(parsed: ParsedFile, info: FileInfo): { readonly node: Node; readonly name: string } | undefined {
  const { file, facts } = parsed;
  // Only a reference no top-level binding holds needs the scopes: walk the file only then.
  if (!facts.refs.some((ref) => isIdentifier(ref) && MODEL_CALLS.has(ref.text) && !info.top.has(ref.text))) return undefined;
  const scopes = new Scopes();
  let found: { readonly node: Node; readonly name: string } | undefined;
  const visit = (node: Node): void => {
    if (found !== undefined) return;
    if (isIdentifier(node)) {
      const text = node.text;
      if (MODEL_CALLS.has(text) && isReference(node) && !info.top.has(text) && scopes.lookup(text) === undefined) found = { node, name: text };
      return;
    }
    visitScoped(node, scopes, visit);
  };
  file.forEachChild(visit);
  return found;
}

/** Where a definition breaks the grammar, what, the fix and the code. */
interface ShapeRefusal {
  readonly node: Node;
  readonly what: string;
  readonly fix: string;
  readonly code: PurityCode;
}

/** The first refusal of one model file, or `undefined`. */
function checkModelFile(name: string, parsed: ParsedFile, ctx: WalkContext): PurityFinding | undefined {
  const { file, lineOf } = parsed;
  const finding = (at: number, what: string, fix: string, code: PurityCode): PurityFinding => ({ at, line: lineOf(at), what, fix, code });
  const calls = modelCalls(file);
  if (calls.size === 0) return undefined;
  // Every reference to `model` / `extend` (noted in source order): the callee of a top-level
  // `const X = model(...)`, nothing else.
  const roots: Node[] = [];
  for (const ref of parsed.facts.refs) {
    if (!isIdentifier(ref) || !calls.has(ref.text)) continue;
    const def = definitionOf(ref);
    if (def === undefined) {
      return finding(ref.getStart(file), `uses ${ref.text} other than as const X = ${ref.text}("<id>", { ... }) at the top of the file, so the check cannot see the computes`, INLINE_FIX, PURITY_CODES.notInline);
    }
    const refused = computeRoots(def, roots);
    if (refused !== undefined) return finding(refused.node.getStart(file), refused.what, refused.fix, refused.code);
  }
  const { files, infoOf, queue } = ctx;
  let head = 0;
  for (const root of roots) {
    const found = walk(root, name, parsed, undefined, undefined, ctx);
    if (found !== undefined) return finding(found.at, found.what, found.fix, found.code);
  }
  while (head < queue.length) {
    const next = queue[head];
    head += 1;
    if (next === undefined) break;
    const target = files.get(next.file);
    // Queued only once the file was found to parse and to declare the name: anything else fails closed.
    const binding = target === undefined ? undefined : infoOf(next.file, target).top.get(next.name);
    if (target === undefined || binding === undefined) return finding(next.at, `${uses(next.trail)}: ${next.name} is not declared in ${next.file}, which the check cannot read`, `fix ${next.file}`, PURITY_CODES.unread);
    // Every binding reached is admitted by the same rules, whichever file it is in and however it was reached
    // (review of #119, round 3: an import's target skipped them).
    const admitted = admit(binding, next.file, infoOf(next.file, target), next.name, true, next.trail, next.at, ctx);
    if (admitted === "walk") {
      const body = bodyOf(binding);
      const found = body === undefined ? undefined : walk(body, next.file, target, next.trail, next.at, ctx);
      if (found !== undefined) return finding(found.at, found.what, found.fix, found.code);
    } else if (admitted !== undefined) return finding(admitted.at, admitted.what, admitted.fix, admitted.code);
  }
  return undefined;
}

/** The local names of `model` and `extend` the file imports plainly from `@znova/sdk`. */
function modelCalls(file: SourceFile): Set<string> {
  const names = new Set<string>();
  for (const statement of file.statements) {
    if (!isImportDeclaration(statement) || !isStringLiteral(statement.moduleSpecifier) || statement.moduleSpecifier.text !== "@znova/sdk") continue;
    const bindings = statement.importClause?.namedBindings;
    if (bindings === undefined || !isNamedImports(bindings)) continue;
    for (const spec of bindings.elements) {
      const imported = (spec.propertyName ?? spec.name).text;
      if (MODEL_CALLS.has(imported)) names.add(spec.name.text);
    }
  }
  return names;
}

/** The definition argument of `const X = model(<id>, <def>)` at the top level when `id` is that callee, `null` when it has none, else `undefined`. */
function definitionOf(id: Node): Node | null | undefined {
  const call = id.parent;
  if (!isCallExpression(call) || call.expression !== id || call.questionDotToken !== undefined) return undefined;
  if (call.arguments.some((a) => isSpreadElement(a))) return undefined;
  const declaration = call.parent;
  if (!isVariableDeclaration(declaration) || declaration.initializer !== call || !isIdentifier(declaration.name)) return undefined;
  const list = declaration.parent;
  if (!isVariableDeclarationList(list) || (list.flags & NodeFlags.BlockScoped) !== NodeFlags.Const) return undefined;
  const statement = list.parent;
  if (!isVariableStatement(statement) || statement.parent.kind !== SyntaxKind.SourceFile) return undefined;
  return call.arguments[1] ?? null;
}

/**
 * The plain key of `property` (`name: value`, a shorthand, a method or an accessor named by an identifier,
 * a string or a number), or `undefined` for a spread or a computed key.
 */
function keyOf(property: Node): string | undefined {
  if (!isPropertyAssignment(property) && !isShorthandPropertyAssignment(property) && !isMethodDeclaration(property) && !isGetAccessorDeclaration(property) && !isSetAccessorDeclaration(property)) return undefined;
  const name = property.name;
  return isIdentifier(name) || isStringLiteral(name) || isNumericLiteral(name) ? name.text : undefined;
}

/**
 * Check the shape of one definition (`null`: none) and add its roots, each function of each compute entry,
 * to `roots`; the first break of the grammar (see the head of this file), or `undefined`.
 */
function computeRoots(def: Node | null, roots: Node[]): ShapeRefusal | undefined {
  if (def === null) return undefined;
  const literal = unwrap(def);
  if (!isObjectLiteralExpression(literal)) return { node: def, what: "passes a definition that is not an object literal written in the call, so the check cannot see its computes", fix: INLINE_FIX, code: PURITY_CODES.notInline };
  // The sections: plain data properties only, so none of them can be `computes` out of sight.
  for (const property of literal.properties) {
    const plain = plainProperty(property, "the definition");
    if (plain !== undefined) return plain;
    if (keyOf(property) !== "computes") continue;
    const section = isPropertyAssignment(property) ? unwrap(property.initializer) : undefined;
    if (section === undefined || !isObjectLiteralExpression(section)) return { node: property, what: "has a computes section that is not an object literal written in the definition, so the check cannot see its entries", fix: INLINE_FIX, code: PURITY_CODES.notInline };
    for (const entryProperty of section.properties) {
      const plainEntry = plainProperty(entryProperty, "the computes section");
      if (plainEntry !== undefined) return plainEntry;
      const entry = isPropertyAssignment(entryProperty) ? unwrap(entryProperty.initializer) : undefined;
      if (entry === undefined || !isObjectLiteralExpression(entry)) return { node: entryProperty, what: `has a compute ${keyOf(entryProperty) ?? ""} that is not an object literal written in the computes section, so the check cannot see its functions`, fix: INLINE_FIX, code: PURITY_CODES.notInline };
      for (const part of entry.properties) {
        const key = keyOf(part);
        if (key === undefined || key === "__proto__" || isGetAccessorDeclaration(part) || isSetAccessorDeclaration(part)) return { node: part, what: `has in compute ${keyOf(entryProperty) ?? ""} a spread, a computed key, __proto__, a getter or a setter, which the check does not follow`, fix: SHAPE_FIX, code: PURITY_CODES.unfollowed };
        const value = isMethodDeclaration(part) ? part : isPropertyAssignment(part) ? unwrap(part.initializer) : undefined;
        if (value === undefined || !(isMethodDeclaration(value) || isArrowFunction(value) || isFunctionExpression(value))) return { node: part, what: `has ${key} of compute ${keyOf(entryProperty) ?? ""} that is not a function written in the entry, so code would run when the model file loads`, fix: INLINE_FIX, code: PURITY_CODES.notInline };
        // The same list as a followed function: a compute's own functions are plain or async.
        if (!isPlainFunction(value)) return { node: part, what: `has ${key} of compute ${keyOf(entryProperty) ?? ""} that is a generator or a function of a kind the check does not follow`, fix: UNFOLLOWED_FIX, code: PURITY_CODES.unfollowed };
        roots.push(value);
      }
    }
  }
  return undefined;
}

/** Why `property` of `where` (the definition or its computes section) is not a plain `key: value`, or `undefined` when it is. */
function plainProperty(property: Node, where: string): ShapeRefusal | undefined {
  const key = keyOf(property);
  if (key === undefined || key === "__proto__" || isMethodDeclaration(property) || isGetAccessorDeclaration(property) || isSetAccessorDeclaration(property)) {
    return { node: property, what: `has in ${where} a spread, a computed key, __proto__, a method, a getter or a setter, which the check does not follow`, fix: SHAPE_FIX, code: PURITY_CODES.unfollowed };
  }
  return undefined;
}

/** What `walk` refuses: where in the model file, what, the fix and the code. */
interface Refusal {
  readonly at: number;
  readonly what: string;
  readonly fix: string;
  readonly code: PurityCode;
}

interface WalkContext {
  readonly files: ReadonlyMap<string, ParsedFile | undefined>;
  readonly infoOf: (name: string, parsed: ParsedFile) => FileInfo;
  readonly writes: () => ReadonlySet<string>;
  readonly globals: ReadonlySet<string>;
  readonly queue: Visit[];
  readonly visited: Set<string>;
}

/** "a compute uses a (a -> b -> c)" for the names that led here. */
function uses(trail: Trail | undefined): string {
  const chain: string[] = [];
  for (let at = trail; at !== undefined; at = at.before) chain.push(at.name);
  chain.reverse();
  const [first] = chain;
  if (first === undefined) return "a compute";
  const shown = chain.length <= CHAIN_SHOWN ? chain : [...chain.slice(0, CHAIN_SHOWN / 2), "...", ...chain.slice(-CHAIN_SHOWN / 2)];
  return chain.length === 1 ? `a compute uses ${first}` : `a compute uses ${first} (${shown.join(" -> ")})`;
}

/**
 * Read every identifier of `root` (in `name`'s file) with its scopes; queue each top-level binding it
 * needs. `trail` are the names that led here and `reported` the offset in the model file of the first,
 * `undefined` while reading the model file's own roots (each refusal is reported where it is).
 */
function walk(root: Node, name: string, parsed: ParsedFile, trail: Trail | undefined, reported: number | undefined, ctx: WalkContext): Refusal | undefined {
  const { file } = parsed;
  const info = ctx.infoOf(name, parsed);
  const scopes = new Scopes();
  let found: Refusal | undefined;
  const at = (node: Node): number => reported ?? node.getStart(file);
  const refuse = (node: Node, what: string, fix: string, code: PurityCode): void => {
    found = { at: at(node), what, fix, code };
  };
  // "a compute " or "a compute uses a (a -> b), which ", before what the code at hand does.
  const subject = trail !== undefined ? `${uses(trail)}, which ` : "a compute ";
  const visit = (node: Node): void => {
    if (found !== undefined) return;
    const kind = node.kind;
    if (kind === SyntaxKind.Identifier) {
      if (!isIdentifier(node) || !isReference(node)) return;
      const bound = scopes.lookup(node.text);
      if (bound === undefined) resolve(node);
      else if (bound === "self" && !isDirectCallee(node)) {
        refuse(node, `${subject}names ${node.text}, the function's own name, other than to call it: ${node.text}(...)`, UNFOLLOWED_FIX, PURITY_CODES.unfollowed);
      }
      return;
    }
    if (kind === SyntaxKind.ThisKeyword || kind === SyntaxKind.SuperKeyword) {
      refuse(node, `${subject}reads ${kind === SyntaxKind.ThisKeyword ? "this" : "super"}, which could reach the function itself and what another file stored on it`, UNFOLLOWED_FIX, PURITY_CODES.unfollowed);
      return;
    }
    if ((kind === SyntaxKind.CallExpression && isCallExpression(node) && node.expression.kind === SyntaxKind.ImportKeyword) || (kind === SyntaxKind.MetaProperty && isMetaProperty(node) && node.keywordToken === SyntaxKind.ImportKeyword)) {
      refuse(node, `${subject}loads code at run time (import() or import.meta)`, UNKNOWN_FIX, PURITY_CODES.unknown);
      return;
    }
    // Strict code throws on it anyway; refused here for a clearer message than the run's TypeError.
    if (kind === SyntaxKind.PropertyAccessExpression && isPropertyAccessExpression(node) && isIdentifier(node.expression) && node.expression.text === "arguments" && node.name.text === "callee" && scopes.lookup("arguments") !== undefined) {
      refuse(node, `${subject}reads arguments.callee, which would reach the function itself (and throws in strict code)`, UNFOLLOWED_FIX, PURITY_CODES.unfollowed);
      return;
    }
    visitScoped(node, scopes, visit);
  };
  const resolve = (id: Node & { readonly text: string }): void => {
    const text = id.text;
    const chain: Trail = { name: text, before: trail };
    const binding = info.top.get(text);
    if (binding === undefined) {
      if (ctx.globals.has(text) && !DENIED_GLOBALS.has(text)) return;
      const why = ctx.globals.has(text) ? `${text} is a global a compute may not use: globalThis, Function and host reach past the file` : `${name} neither declares nor imports ${text}, so in the bundle, where every file shares one scope, it could be another file's server-only code`;
      refuse(id, `${uses(chain)}: ${why}`, UNKNOWN_FIX, PURITY_CODES.unknown);
      return;
    }
    const admitted = admit(binding, name, info, text, isDirectCallee(id), chain, at(id), ctx);
    if (admitted === "walk") enqueue(ctx, name, text, chain, at(id));
    else if (admitted !== undefined) found = admitted;
  };
  visit(root);
  return found;
}

/**
 * Whether the top-level binding `text` of `file` may be reached, `called` or not, by the compute that `chain`
 * names (`at`: where in the model file): a refusal, `"walk"` when its value must be read in turn (a function,
 * or a `const` naming another binding), or `undefined` when it is fine as it is. An import of a lib file is
 * queued there, to be admitted by the same rules in that file. One function for every binding reached, the
 * model file's own and those of the lib files its imports lead to, so no path skips a rule.
 */
function admit(binding: Binding, file: string, info: FileInfo, text: string, called: boolean, chain: Trail, at: number, ctx: WalkContext): Refusal | "walk" | undefined {
  const refuse = (what: string, fix: string, code: PurityCode): Refusal => ({ at, what: `${uses(chain)}${what}`, fix, code });
  const unfollowed = (why: string): Refusal => refuse(`: ${why}`, UNFOLLOWED_FIX, PURITY_CODES.unfollowed);
  // A function is an object any bundled file can store on: reached other than by a call, it could lead anywhere.
  // Another name for it (`const run = helper; run()`) is refused too, inside a function or at the top: failing closed,
  // the message says how to write it instead (review 2026-12-21).
  const callOnly = (what: string): Refusal => unfollowed(`${text} is ${what}, which a compute may only call, ${text}(...), never read, pass on or store; another name for it is refused too, even when called (const run = ${text}; run(...)): call ${text}(...) by its own name, inside an arrow where a callback is needed (xs.map((x) => ${text}(x)))`);
  switch (binding.kind) {
    case "pattern":
      return unfollowed(`${text} is bound by destructuring, which the check does not follow`);
    case "class":
      return unfollowed(`${text} is a class, whose members the check does not follow`);
    case "twice":
      return unfollowed(`${text} is declared more than once in ${file}`);
    case "import-other":
      return unfollowed(`${text} is imported in a form the check does not follow`);
    case "import": {
      // An SDK name the bundle binds (a model file's import from @znova/sdk) or a library module code may use,
      // listed here rather than left to the bundle's own refusals (review of #119, round 4).
      if ((binding.source === "@znova/sdk" && MODEL_FILE.test(file) && SDK_NAMES.has(binding.imported)) || isModuleLibrary(binding.source)) return called ? undefined : callOnly("an import");
      const target = libTarget(file, binding.source);
      if (target === undefined) return unfollowed(`${text} is imported from ${JSON.stringify(binding.source)}, which is not a lib file`);
      if (target.endsWith(".server.ts")) return refuse(`, which reaches server-only code (lib/*.server.ts): ${text} comes from ${target}`, SERVER_FIX, PURITY_CODES.server);
      if (!ctx.files.has(target)) return refuse(`: ${text} is imported from ${target}, which is not a file of the module`, `add ${target}, or import ${text} from a file that exists`, PURITY_CODES.unread);
      const parsedTarget = ctx.files.get(target);
      if (parsedTarget === undefined) return refuse(`: ${text} comes from ${target}, which does not parse, so the check cannot read it`, `fix the syntax of ${target}`, PURITY_CODES.unread);
      const targetInfo = ctx.infoOf(target, parsedTarget);
      if (!targetInfo.top.has(binding.imported) || !targetInfo.exported.has(binding.imported)) {
        return unfollowed(`${text} is imported from ${target}, which does not declare and export ${binding.imported} as it is`);
      }
      if (!called) return callOnly("an import");
      // Admitted in the lib file in turn: a function some file assigns, a let, a re-export (review of #119, round 3).
      enqueue(ctx, target, binding.imported, chain, at);
      return undefined;
    }
    case "function":
      if (ctx.writes().has(text)) return unfollowed(`${text} is assigned somewhere in the module, so it may not hold this function when the compute runs`);
      if (!isPlainFunction(binding.node)) return unfollowed(NOT_PLAIN(text));
      return called ? "walk" : callOnly("a function");
    case "variable": {
      // Another bundled file may declare a `var` again or assign a `let`: only a `const` holds what it was given.
      if (!binding.constant) return unfollowed(`${text} is declared with let or var, which another file of the module may declare again or assign, so the check cannot tell what it holds when the compute runs`);
      const value = binding.init === undefined ? undefined : unwrap(binding.init);
      if (value !== undefined && (isArrowFunction(value) || isFunctionExpression(value))) {
        if (!isPlainFunction(value)) return unfollowed(NOT_PLAIN(text));
        return called ? "walk" : callOnly("a function");
      }
      // Another name (`const run = lookup`): its initializer is read in turn, under the same rules.
      if (value !== undefined && isIdentifier(value)) return "walk";
      if (value !== undefined && (isPrimitive(value) || isFrozenLiteral(value, ctx.globals, info))) return undefined;
      return unfollowed(`${text} holds a value the check does not follow: a compute may call functions and read constants of a string, number, bigint or boolean, and Object.freeze literals of those`);
    }
  }
}

/** Why the function `text` is not followed: its kind is not on the list of {@link isPlainFunction}. */
const NOT_PLAIN = (text: string): string => `${text} is a generator or a function of a kind the check does not follow: its results inherit from an object the module made, which another file could store on; a compute may call a plain or async function`;

/** The modifiers a followed function may carry: none changes what a call returns but `async`, whose result is the realm's Promise. */
const PLAIN_MODIFIERS: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.ExportKeyword, SyntaxKind.DefaultKeyword, SyntaxKind.AsyncKeyword]);

/**
 * Whether `node` is a function of a kind a compute may call: a function declaration, a function expression or
 * an arrow function, not a generator, with no modifier but `export`, `default` and `async`. An allowlist
 * (review of #119, round 4): a generator's result inherits from the function's own `prototype`, an object the
 * module made, so `gen().impl` read what a logic file stored with `gen.prototype.impl = ...`, a property write
 * the assignment facts never see. A plain call returns only what the body returns, which is read in turn, and
 * an async call the realm's Promise, which the realm freezes.
 */
function isPlainFunction(node: Node): boolean {
  if (!isFunctionDeclaration(node) && !isFunctionExpression(node) && !isArrowFunction(node) && !isMethodDeclaration(node)) return false;
  if ((node as { readonly asteriskToken?: Node }).asteriskToken !== undefined) return false;
  const modifiers = (node as { readonly modifiers?: readonly Node[] }).modifiers ?? [];
  return modifiers.every((m) => PLAIN_MODIFIERS.has(m.kind));
}

/** Queue the binding `binding` of `target` to be admitted and read, once per check. */
function enqueue(ctx: WalkContext, target: string, binding: string, chain: Trail, at: number): void {
  const key = `${target}\u0000${binding}`;
  if (ctx.visited.has(key)) return;
  ctx.visited.add(key);
  ctx.queue.push({ file: target, name: binding, trail: chain, at });
}

/** The node a binding's value is read from: a function, or a variable's initializer. */
function bodyOf(binding: Binding): Node | undefined {
  if (binding.kind === "function") return binding.node;
  if (binding.kind === "variable") return binding.init;
  return undefined;
}

/** The `lib/` file an import of `source` in `file` names (`../lib/x.ts` from a model file, `./x.ts` from a lib file), or `undefined`. */
function libTarget(file: string, source: string): string | undefined {
  const pattern = file.startsWith("models/") ? /^\.\.\/lib\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/ : /^\.\/([a-z][a-z0-9_]*(?:\.server)?)\.ts$/;
  const target = pattern.exec(source)?.[1];
  return target === undefined ? undefined : `lib/${target}.ts`;
}

/** The expression inside any parentheses. */
function unwrap(node: Node): Node {
  let at = node;
  while (isParenthesizedExpression(at)) at = at.expression;
  return at;
}

/** A literal of primitive value: a string, a template without substitutions, a number or bigint (signed), true, false or null. */
function isPrimitive(node: Node): boolean {
  const at = unwrap(node);
  if (at.kind === SyntaxKind.StringLiteral || at.kind === SyntaxKind.NoSubstitutionTemplateLiteral || at.kind === SyntaxKind.NumericLiteral || at.kind === SyntaxKind.BigIntLiteral) return true;
  if (at.kind === SyntaxKind.TrueKeyword || at.kind === SyntaxKind.FalseKeyword || at.kind === SyntaxKind.NullKeyword) return true;
  return isPrefixUnaryExpression(at) && (at.operator === SyntaxKind.MinusToken || at.operator === SyntaxKind.PlusToken) && (at.operand.kind === SyntaxKind.NumericLiteral || at.operand.kind === SyntaxKind.BigIntLiteral);
}

/**
 * `Object.freeze({ ... })` or `Object.freeze([ ... ])` whose values are primitive literals or such frozen
 * literals again: plain keys, no spread, method, accessor or hole. `Object` is the runtime's (a module file
 * may not bind it, ZN-M136; the file's own top level is checked here too).
 */
function isFrozenLiteral(node: Node, globals: ReadonlySet<string>, info: FileInfo): boolean {
  const at = unwrap(node);
  if (!isCallExpression(at) || at.questionDotToken !== undefined || at.arguments.length !== 1) return false;
  const callee = at.expression;
  if (!isPropertyAccessExpression(callee) || callee.questionDotToken !== undefined || !isIdentifier(callee.expression) || callee.expression.text !== "Object" || callee.name.text !== "freeze") return false;
  if (!globals.has("Object") || info.top.has("Object")) return false;
  const [value] = at.arguments;
  if (value === undefined) return false;
  const inner = (v: Node): boolean => isPrimitive(v) || isFrozenLiteral(v, globals, info);
  if (isArrayLiteralExpression(value)) return value.elements.every((e) => !isSpreadElement(e) && e.kind !== SyntaxKind.OmittedExpression && inner(e));
  if (!isObjectLiteralExpression(value)) return false;
  return value.properties.every((p) => isPropertyAssignment(p) && (isIdentifier(p.name) || isStringLiteral(p.name) || isNumericLiteral(p.name)) && p.name.text !== "__proto__" && inner(p.initializer));
}

/** Whether `id` is the callee of a direct call, `id(...)` or `(id)(...)`: the function runs and its object goes nowhere. */
function isDirectCallee(id: Node): boolean {
  let at = id;
  while (isParenthesizedExpression(at.parent)) at = at.parent;
  const parent = at.parent;
  return isCallExpression(parent) && parent.expression === at;
}

/**
 * Whether the identifier `id` reads or writes a binding. Only positions known to be no reference are
 * left out (a property name, a declared name, a label); any other position counts, so a position this
 * list forgets is read as a reference, which can only refuse more.
 */
export function isReference(id: Node): boolean {
  const parent = id.parent;
  if (isPropertyAccessExpression(parent)) return parent.name !== id;
  if (isPropertyAssignment(parent) || isMethodDeclaration(parent) || isGetAccessorDeclaration(parent) || isSetAccessorDeclaration(parent) || isPropertyDeclaration(parent) || isEnumMember(parent)) return parent.name !== id;
  if (isBindingElement(parent)) return parent.name !== id && parent.propertyName !== id;
  if (isVariableDeclaration(parent) || isParameterDeclaration(parent) || isFunctionDeclaration(parent) || isFunctionExpression(parent) || isClassDeclaration(parent) || isClassExpression(parent)) return parent.name !== id;
  if (isLabeledStatement(parent)) return parent.label !== id;
  if (isBreakStatement(parent) || isContinueStatement(parent)) return parent.label !== id;
  if (isMetaProperty(parent)) return false;
  if (isImportSpecifier(parent) || isImportClause(parent) || isNamespaceImport(parent) || isExportSpecifier(parent)) return false;
  return true;
}

// ── Scopes ──

/** How a name in scope is bound: a plain local, or a function expression's own name, which a compute may only call. */
type Bound = "local" | "self";

/**
 * The names in scope during a walk, each with a stack of its bindings, innermost last: a lookup is one map
 * read whatever the nesting, and a scope costs its own names to push and pop.
 */
class Scopes {
  readonly #bound = new Map<string, Bound[]>();
  readonly #frames: string[][] = [];

  /** Open a scope binding `locals`, and `self` (a function expression's own name) unless a local shadows it. */
  push(locals: ReadonlySet<string>, self?: string): void {
    const frame: string[] = [];
    const add = (name: string, how: Bound): void => {
      let stack = this.#bound.get(name);
      if (stack === undefined) {
        stack = [];
        this.#bound.set(name, stack);
      }
      stack.push(how);
      frame.push(name);
    };
    if (self !== undefined && !locals.has(self)) add(self, "self");
    for (const name of locals) add(name, "local");
    this.#frames.push(frame);
  }

  /** Close the innermost scope. */
  pop(): void {
    const frame = this.#frames.pop();
    if (frame !== undefined) for (const name of frame) this.#bound.get(name)?.pop();
  }

  /** How the innermost scope that binds `name` binds it, or `undefined` when no scope does. */
  lookup(name: string): Bound | undefined {
    const stack = this.#bound.get(name);
    return stack === undefined ? undefined : stack[stack.length - 1];
  }
}

/** Kinds that start a function scope: parameters, an own name and hoisted `var`s. */
const FUNCTION_KINDS: ReadonlySet<SyntaxKind> = new Set([
  SyntaxKind.FunctionDeclaration,
  SyntaxKind.FunctionExpression,
  SyntaxKind.ArrowFunction,
  SyntaxKind.MethodDeclaration,
  SyntaxKind.GetAccessor,
  SyntaxKind.SetAccessor,
  SyntaxKind.Constructor,
  SyntaxKind.ClassStaticBlockDeclaration,
]);
/** Kinds that may open a scope; every other node is passed by reading its kind once. */
const SCOPE_KINDS: ReadonlySet<SyntaxKind> = new Set([
  ...FUNCTION_KINDS,
  SyntaxKind.Block,
  SyntaxKind.CaseBlock,
  SyntaxKind.ForStatement,
  SyntaxKind.ForInStatement,
  SyntaxKind.ForOfStatement,
  SyntaxKind.CatchClause,
  SyntaxKind.ClassExpression,
]);

/** Whether `node` starts a function scope. */
function isFunctionLike(node: Node): boolean {
  return FUNCTION_KINDS.has(node.kind);
}

/**
 * Visit the children of `node` with the scopes it opens on `scopes`. A function opens two: its parameters
 * (and their defaults, evaluated before the body's bindings exist) see the parameters, its own name and
 * `arguments`; its body sees the body's own names as well. What JavaScript reads where the function or class
 * is made, a computed key (`{ [x](x) {} }` names the outer `x`) and the decorators, is read before either
 * scope opens: in the parameters' scope it would resolve to a parameter and the outer name would go unchecked.
 * (A parameter's decorator never gets here: the parser refuses it, and with it the file, ZN-M173.)
 */
function visitScoped(node: Node, scopes: Scopes, visit: (child: Node) => void): void {
  const kind = node.kind;
  if (!SCOPE_KINDS.has(kind)) {
    node.forEachChild(visit);
    return;
  }
  const outside = readOutside(node, visit);
  if (FUNCTION_KINDS.has(kind)) {
    const fn = node as Node & { readonly name?: Node; readonly parameters?: readonly Node[]; readonly body?: Node };
    const params = new Set<string>();
    if (!isArrowFunction(node) && kind !== SyntaxKind.ClassStaticBlockDeclaration) params.add("arguments");
    for (const parameter of fn.parameters ?? []) if (isParameterDeclaration(parameter)) bindingNames(parameter.name, params);
    // A function expression's own name is seen inside it; a declaration's is bound where it is declared.
    const self = isFunctionExpression(node) && fn.name !== undefined && isIdentifier(fn.name) ? fn.name.text : undefined;
    const body = fn.body;
    scopes.push(params, self);
    node.forEachChild((child) => {
      if (outside.has(child)) return;
      if (child !== body) {
        visit(child);
        return;
      }
      scopes.push(bodyNames(child));
      visit(child);
      scopes.pop();
    });
    scopes.pop();
    return;
  }
  const scope = scopeOf(node);
  if (scope !== undefined) scopes.push(scope);
  node.forEachChild(outside.size === 0 ? visit : (child) => {
    if (!outside.has(child)) visit(child);
  });
  if (scope !== undefined) scopes.pop();
}

/** The names a function body binds: its hoisted `var`s and, in a block, its own lexical declarations. */
function bodyNames(body: Node): Set<string> {
  const names = new Set<string>();
  hoistedVars(body, names);
  if (isBlock(body)) lexical(body.statements, names);
  return names;
}

/** The names a block-like `node` binds for its children, or `undefined` when it opens no scope (functions: {@link visitScoped}). */
function scopeOf(node: Node): Set<string> | undefined {
  if (isBlock(node)) {
    // A function body is read with its function.
    if (isFunctionLike(node.parent)) return undefined;
    const names = new Set<string>();
    lexical(node.statements, names);
    return names;
  }
  if (isCaseBlock(node)) {
    const names = new Set<string>();
    for (const clause of node.clauses) lexical(clause.statements, names);
    return names;
  }
  if (isForStatement(node) || isForInStatement(node) || isForOfStatement(node)) {
    const names = new Set<string>();
    const init = node.initializer;
    if (init !== undefined && isVariableDeclarationList(init) && (init.flags & NodeFlags.BlockScoped) !== 0) {
      for (const d of init.declarations) bindingNames(d.name, names);
    }
    return names;
  }
  if (isCatchClause(node)) {
    const names = new Set<string>();
    if (node.variableDeclaration !== undefined) bindingNames(node.variableDeclaration.name, names);
    return names;
  }
  if (isClassExpression(node) && node.name !== undefined) return new Set([node.name.text]);
  return undefined;
}

/** The names a binding name or pattern binds. */
function bindingNames(name: Node, into: Set<string>): void {
  if (isIdentifier(name)) {
    into.add(name.text);
    return;
  }
  name.forEachChild((child) => {
    if (isBindingElement(child) && child.name !== undefined) bindingNames(child.name, into);
  });
}

/** The `let`, `const`, `class` and function declarations directly among `statements` (block scoped in a module). */
function lexical(statements: readonly Node[], into: Set<string>): void {
  for (const statement of statements) {
    if (isVariableStatement(statement) && (statement.declarationList.flags & NodeFlags.BlockScoped) !== 0) {
      for (const d of statement.declarationList.declarations) bindingNames(d.name, into);
    } else if ((isFunctionDeclaration(statement) || isClassDeclaration(statement)) && statement.name !== undefined) {
      into.add(statement.name.text);
    }
  }
}

/** Every `var` name declared in `body`, not inside a nested function. */
function hoistedVars(body: Node, into: Set<string>): void {
  const visit = (node: Node): void => {
    if (isFunctionLike(node)) return;
    if (isVariableDeclarationList(node) && (node.flags & NodeFlags.BlockScoped) === 0) {
      for (const d of node.declarations) bindingNames(d.name, into);
    }
    node.forEachChild(visit);
  };
  if (isBlock(body)) for (const statement of body.statements) visit(statement);
  else visit(body);
}

// ── Files ──

/** The top-level bindings of `file` and what it exports as it is. */
function fileInfo(file: SourceFile): FileInfo {
  const top = new Map<string, Binding>();
  const exported = new Set<string>();
  const add = (name: string, binding: Binding): void => {
    top.set(name, top.has(name) ? { kind: "twice", node: binding.node } : binding);
  };
  const exportedHere = (node: Node): boolean => (node as { readonly modifiers?: readonly Node[] }).modifiers?.some((m) => m.kind === SyntaxKind.ExportKeyword) === true;
  const defaulted = (node: Node): boolean => (node as { readonly modifiers?: readonly Node[] }).modifiers?.some((m) => m.kind === SyntaxKind.DefaultKeyword) === true;
  for (const statement of file.statements) {
    if (isImportDeclaration(statement)) {
      const source = isStringLiteral(statement.moduleSpecifier) ? statement.moduleSpecifier.text : "";
      const clause = statement.importClause;
      if (clause === undefined) continue;
      if (clause.name !== undefined) add(clause.name.text, { kind: "import-other", node: clause });
      const bindings = clause.namedBindings;
      if (bindings === undefined) continue;
      if (isNamespaceImport(bindings)) {
        add(bindings.name.text, { kind: "import-other", node: bindings });
        continue;
      }
      for (const spec of bindings.elements) {
        // The bundle blanks imports, so a name means what the shared scope binds under it: an alias
        // (`import { a as b }`) would name another file's `b`, never the import.
        const imported = spec.propertyName ?? spec.name;
        if (isIdentifier(imported) && imported.text === spec.name.text) add(spec.name.text, { kind: "import", node: spec, source, imported: imported.text });
        else add(spec.name.text, { kind: "import-other", node: spec });
      }
    } else if (isFunctionDeclaration(statement) && statement.name !== undefined) {
      add(statement.name.text, { kind: "function", node: statement });
      if (exportedHere(statement) && !defaulted(statement)) exported.add(statement.name.text);
    } else if (isClassDeclaration(statement) && statement.name !== undefined) {
      add(statement.name.text, { kind: "class", node: statement });
    } else if (isVariableStatement(statement)) {
      const list = statement.declarationList;
      const constant = (list.flags & NodeFlags.BlockScoped) === NodeFlags.Const;
      for (const d of list.declarations) {
        if (isIdentifier(d.name)) {
          add(d.name.text, { kind: "variable", node: d, init: d.initializer, constant });
          if (exportedHere(statement)) exported.add(d.name.text);
        } else {
          const names = new Set<string>();
          bindingNames(d.name, names);
          for (const n of names) add(n, { kind: "pattern", node: d });
        }
      }
    } else if (isExportDeclaration(statement) && statement.moduleSpecifier === undefined && statement.exportClause !== undefined && isNamedExports(statement.exportClause)) {
      // `export { x }` exports the local x as it is; `export { x as y }` is not followed.
      for (const spec of statement.exportClause.elements) {
        if (spec.propertyName === undefined && isIdentifier(spec.name)) exported.add(spec.name.text);
      }
    }
  }
  return { top, exported };
}

/** Whether `node` is written to: the target of an assignment, `++`/`--`, a destructuring target or a for-in/of head. */
export function isAssigned(node: Node): boolean {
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

// ── Read outside the scopes ──

/** No node read outside a scope. */
const NONE: ReadonlySet<Node> = new Set();

/**
 * Read with `visit`, in the scopes as they are, the children of `node` that JavaScript evaluates where the
 * function or class is made: a computed name and the decorators. The children read, for the caller to skip.
 */
function readOutside(node: Node, visit: (child: Node) => void): ReadonlySet<Node> {
  const { name, modifiers } = node as Node & { readonly name?: Node; readonly modifiers?: readonly Node[] };
  let read: Set<Node> | undefined;
  const take = (child: Node): void => {
    read ??= new Set();
    read.add(child);
    visit(child);
  };
  for (const modifier of modifiers ?? []) if (isDecorator(modifier)) take(modifier);
  if (name !== undefined && isComputedPropertyName(name)) take(name);
  return read ?? NONE;
}
