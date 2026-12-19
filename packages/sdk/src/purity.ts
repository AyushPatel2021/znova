// Compute purity (ZN-M051, ZN-M170 to ZN-M173): computes run in the browser too, where code that runs only
// on the server (a `lib/*.server.ts` file, a logic file) is missing, so a compute may reach none of it.
// Read in the parser process of the ZN-M092 check (`shadow-parse.ts`), on the same TypeScript syntax trees
// (types already stripped, so only what reaches the JavaScript counts), before any module code runs: one
// parse serves both checks.
//
// An allowlist over names, never a token scan. Every model file names `model` and `extend` (plain imports
// from `@znova/sdk`) only as `const X = model("<id>", { ... })` at its top level (ZN-M171), so the sections
// of every definition are in sight. What the analysis follows (a root) is every property of a definition
// literal that is or could be `computes`: the `computes` section, a spread, a computed key, or the whole
// definition when it is not a literal. Inside a root every identifier read is resolved with JavaScript's
// own scoping (function scopes with their parameters and hoisted `var`s, block scopes with `let`, `const`,
// `class` and, in a module, function declarations):
// - a local (a parameter or a binding inside the root) is fine: its value comes from the record or from
//   expressions read the same way;
// - a top-level binding of the file is followed, and its value must be one the analysis can prove: a
//   function (declared, or a `const` arrow or function expression, whose body is read the same way), a
//   `const` naming another binding (`const run = lookup`, resolved in turn), a
//   constant of primitive value, or an `Object.freeze` literal of those (nested literals frozen too). A
//   destructured binding, a class, any other value, a name declared twice, a `let`, `var` or function a
//   file of the module assigns by name, or a property read of a function or an import is ZN-M172;
// - an import is followed into the `lib/` file it names (the same rules, and the name must be declared and
//   exported there), an SDK name or library is fine, and an import from `lib/*.server.ts` is ZN-M051;
// - a global of the logic runtime is fine, except `globalThis`, `Function` and `host`, which reach past the
//   file; any other name is ZN-M170: the bundle joins every lib, model and logic file in one module scope,
//   so a name a file neither declares nor imports could be another file's server-only function;
// - `import()` and `import.meta` are ZN-M170; a lib file the analysis must read but cannot (missing, or it
//   does not parse) is ZN-M173.
// Each binding is followed once (a work list, no recursion across bindings), so the time is linear in the
// size of the files a compute reaches. Values that reach a compute by being stored at run time are closed
// by the rules above: a followed function or import has no property read, a followed constant is primitive
// or deeply frozen, a followed name is never assigned, and the runtime freezes each definition's sections
// and entries (`runtime.ts`), so no file swaps a compute's `get` after `model()`.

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
  isClassStaticBlockDeclaration,
  isConstructorDeclaration,
  isContinueStatement,
  isElementAccessExpression,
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

/** A parsed file of the module folder and the line of an offset in it. */
export interface ParsedFile {
  readonly file: SourceFile;
  readonly lineOf: (at: number) => number;
}

/** Globals of the logic runtime a compute may not name: they reach past the file (the global object, code from text, the host bridge). */
export const DENIED_GLOBALS: ReadonlySet<string> = new Set(["globalThis", "Function", "host"]);
/** The SDK's own specifiers: `@znova/sdk` (the names the bundle binds) and its libraries. */
const SDK = /^@znova\/sdk(?:\/[a-z]+)?$/;
/** A model file the bundle reads: directly in `models/`, snake_case. */
const MODEL_FILE = /^models\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts$/;
const MODEL_CALLS: ReadonlySet<string> = new Set(["model", "extend"]);

const SERVER_FIX = "computes also run in the browser: move the server-only work into an action or a check";
const UNKNOWN_FIX = "import what the compute uses from a lib file or an SDK library, or declare it in the file; a compute reads its record, its own helpers and the runtime's plain globals";
const INLINE_FIX = 'write export const X = model("<module>:<entity>", { ... }) (or extend) at the top of the file, with the sections written inline';
const UNFOLLOWED_FIX = "let the compute name plain functions and constants directly: a function declaration or a const arrow function, a const of a string, number or boolean, or an Object.freeze literal of those; no destructuring, reassignment, class or value built elsewhere";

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

/** A binding to read: in which file, by which name, the names that led to it, and where the compute names the first. */
interface Visit {
  readonly file: string;
  readonly name: string;
  readonly trail: readonly string[];
  readonly at: number;
}

/**
 * The first refusal among the model files of `files` (name relative to the module folder, to its parse,
 * or `undefined` when it did not strip or parse), in their order, keyed by its model file; empty when
 * every compute is pure. `globals` are the logic runtime's globals. Model files share what was read: a
 * binding an earlier model file reached was read to the end without a refusal (the first refusal ends the
 * check), so a later one skips it, and the whole check stays linear in what the computes reach.
 */
export function findImpureComputes(files: ReadonlyMap<string, ParsedFile | undefined>, globals: ReadonlySet<string>): Map<string, PurityFinding> {
  const infos = new Map<string, FileInfo>();
  const infoOf = (name: string, parsed: ParsedFile): FileInfo => {
    let info = infos.get(name);
    if (info === undefined) {
      info = fileInfo(parsed.file);
      infos.set(name, info);
    }
    return info;
  };
  let written: ReadonlySet<string> | undefined;
  const writes = (): ReadonlySet<string> => {
    written ??= writtenNames(files);
    return written;
  };
  const visited = new Set<string>();
  for (const [name, parsed] of files) {
    if (!MODEL_FILE.test(name) || parsed === undefined) continue;
    const finding = checkModelFile(name, parsed, { files, infoOf, writes, globals, queue: [], visited });
    if (finding !== undefined) return new Map([[name, finding]]);
  }
  return new Map();
}

/** The first refusal of one model file, or `undefined`. */
function checkModelFile(name: string, parsed: ParsedFile, ctx: WalkContext): PurityFinding | undefined {
  const { file, lineOf } = parsed;
  const finding = (at: number, what: string, fix: string, code: PurityCode): PurityFinding => ({ at, line: lineOf(at), what, fix, code });
  const calls = modelCalls(file);
  if (calls.size === 0) return undefined;
  // Every reference to `model` / `extend`: the callee of a top-level `const X = model(...)`, nothing else.
  const roots: Node[] = [];
  let refused: PurityFinding | undefined;
  const scan = (node: Node): void => {
    if (refused !== undefined) return;
    if (isIdentifier(node) && calls.has(node.text) && isReference(node)) {
      const def = definitionOf(node);
      if (def === undefined) {
        refused = finding(node.getStart(file), `uses ${node.text} other than as const X = ${node.text}("<id>", { ... }) at the top of the file, so the check cannot see the computes`, INLINE_FIX, PURITY_CODES.notInline);
        return;
      }
      roots.push(...computeRoots(def));
    }
    node.forEachChild(scan);
  };
  file.forEachChild(scan);
  if (refused !== undefined) return refused;
  const { files, infoOf, queue } = ctx;
  let head = 0;
  for (const root of roots) {
    const found = walk(root, name, parsed, [], undefined, ctx);
    if (found !== undefined) return finding(found.at, found.what, found.fix, found.code);
  }
  while (head < queue.length) {
    const next = queue[head];
    head += 1;
    if (next === undefined) break;
    const target = files.get(next.file);
    if (target === undefined) continue;
    const binding = infoOf(next.file, target).top.get(next.name);
    const body = binding === undefined ? undefined : bodyOf(binding);
    if (body === undefined) continue;
    const found = walk(body, next.file, target, next.trail, next.at, ctx);
    if (found !== undefined) return finding(found.at, found.what, found.fix, found.code);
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

/** What of a definition the analysis reads: each property that is or could be `computes`, or all of it when it is not a literal. */
function computeRoots(def: Node | null): Node[] {
  if (def === null) return [];
  if (!isObjectLiteralExpression(def)) return [def];
  const roots: Node[] = [];
  for (const property of def.properties) {
    const name = isPropertyAssignment(property) || isShorthandPropertyAssignment(property) || isMethodDeclaration(property) || isGetAccessorDeclaration(property) || isSetAccessorDeclaration(property) ? property.name : undefined;
    const key = name === undefined ? undefined : isIdentifier(name) || isStringLiteral(name) || isNumericLiteral(name) ? name.text : undefined;
    // A spread or a computed key could be `computes`: read it too.
    if (key === undefined || key === "computes") roots.push(property);
  }
  return roots;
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
function uses(chain: readonly string[]): string {
  const [first] = chain;
  if (first === undefined) return "a compute";
  return chain.length === 1 ? `a compute uses ${first}` : `a compute uses ${first} (${chain.join(" -> ")})`;
}

/**
 * Read every identifier of `root` (in `name`'s file) with its scopes; queue each top-level binding it
 * needs. `trail` are the names that led here and `reported` the offset in the model file of the first,
 * `undefined` while reading the model file's own roots (each refusal is reported where it is).
 */
function walk(root: Node, name: string, parsed: ParsedFile, trail: readonly string[], reported: number | undefined, ctx: WalkContext): Refusal | undefined {
  const { file } = parsed;
  const info = ctx.infoOf(name, parsed);
  const scopes: Set<string>[] = [];
  let found: Refusal | undefined;
  const at = (node: Node): number => reported ?? node.getStart(file);
  const refuse = (node: Node, what: string, fix: string, code: PurityCode): void => {
    found = { at: at(node), what, fix, code };
  };
  const local = (text: string): boolean => scopes.some((s) => s.has(text));
  const visit = (node: Node): void => {
    if (found !== undefined) return;
    if ((isCallExpression(node) && node.expression.kind === SyntaxKind.ImportKeyword) || (isMetaProperty(node) && node.keywordToken === SyntaxKind.ImportKeyword)) {
      refuse(node, `${trail.length > 0 ? `${uses(trail)}, which ` : "a compute "}loads code at run time (import() or import.meta)`, UNKNOWN_FIX, PURITY_CODES.unknown);
      return;
    }
    if (isIdentifier(node)) {
      if (isReference(node) && !local(node.text)) resolve(node);
      return;
    }
    const scope = scopeOf(node);
    if (scope !== undefined) scopes.push(scope);
    node.forEachChild(visit);
    if (scope !== undefined) scopes.pop();
  };
  const resolve = (id: Node & { readonly text: string }): void => {
    const text = id.text;
    const chain = [...trail, text];
    const binding = info.top.get(text);
    if (binding === undefined) {
      if (ctx.globals.has(text) && !DENIED_GLOBALS.has(text)) return;
      const why = ctx.globals.has(text) ? `${text} is a global a compute may not use: globalThis, Function and host reach past the file` : `${name} neither declares nor imports ${text}, so in the bundle, where every file shares one scope, it could be another file's server-only code`;
      refuse(id, `${uses(chain)}: ${why}`, UNKNOWN_FIX, PURITY_CODES.unknown);
      return;
    }
    const memberRead = isMemberObject(id);
    const unfollowed = (why: string): void => refuse(id, `${uses(chain)}: ${why}`, UNFOLLOWED_FIX, PURITY_CODES.unfollowed);
    switch (binding.kind) {
      case "pattern":
        return unfollowed(`${text} is bound by destructuring, which the check does not follow`);
      case "class":
        return unfollowed(`${text} is a class, whose members the check does not follow`);
      case "twice":
        return unfollowed(`${text} is declared more than once in ${name}`);
      case "import-other":
        return unfollowed(`${text} is imported in a form the check does not follow`);
      case "import": {
        if (memberRead) return unfollowed(`it reads a property of ${text}, an import: call it instead`);
        if (SDK.test(binding.source)) return;
        const target = libTarget(name, binding.source);
        if (target === undefined) return unfollowed(`${text} is imported from ${JSON.stringify(binding.source)}, which is not a lib file`);
        if (target.endsWith(".server.ts")) {
          refuse(id, `${uses(chain)}, which reaches server-only code (lib/*.server.ts): ${text} comes from ${target}`, SERVER_FIX, PURITY_CODES.server);
          return;
        }
        if (!ctx.files.has(target)) {
          refuse(id, `${uses(chain)}: ${text} is imported from ${target}, which is not a file of the module`, `add ${target}, or import ${text} from a file that exists`, PURITY_CODES.unread);
          return;
        }
        const parsedTarget = ctx.files.get(target);
        if (parsedTarget === undefined) {
          refuse(id, `${uses(chain)}: ${text} comes from ${target}, which does not parse, so the check cannot read it`, `fix the syntax of ${target}`, PURITY_CODES.unread);
          return;
        }
        const targetInfo = ctx.infoOf(target, parsedTarget);
        if (!targetInfo.top.has(binding.imported) || !targetInfo.exported.has(binding.imported)) {
          return unfollowed(`${text} is imported from ${target}, which does not declare and export ${binding.imported} as it is`);
        }
        enqueue(target, binding.imported, chain, id);
        return;
      }
      case "function":
        if (memberRead) return unfollowed(`it reads a property of ${text}, a function: call it instead`);
        if (ctx.writes().has(text)) return unfollowed(`${text} is assigned somewhere in the module, so it may not hold this function when the compute runs`);
        enqueue(name, text, chain, id);
        return;
      case "variable": {
        const value = binding.init === undefined ? undefined : unwrap(binding.init);
        if (!binding.constant && ctx.writes().has(text)) return unfollowed(`${text} is assigned somewhere in the module, so the check cannot tell what it holds when the compute runs`);
        // A function, or another name of one (`const run = lookup`), which the queue resolves in turn.
        const alias = value !== undefined && isIdentifier(value) && binding.constant;
        if (value !== undefined && (isArrowFunction(value) || isFunctionExpression(value) || alias)) {
          if (memberRead) return unfollowed(`it reads a property of ${text}, a function or another name: call it instead`);
          enqueue(name, text, chain, id);
          return;
        }
        if (value !== undefined && (isPrimitive(value) || isFrozenLiteral(value, ctx.globals, info))) return;
        return unfollowed(`${text} holds a value the check does not follow: a compute may reach functions, constants of a string, number, bigint or boolean, and Object.freeze literals of those`);
      }
    }
  };
  const enqueue = (target: string, binding: string, chain: readonly string[], id: Node): void => {
    const key = `${target}\u0000${binding}`;
    if (ctx.visited.has(key)) return;
    ctx.visited.add(key);
    ctx.queue.push({ file: target, name: binding, trail: chain, at: at(id) });
  };
  visit(root);
  return found;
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
  return value.properties.every((p) => isPropertyAssignment(p) && (isIdentifier(p.name) || isStringLiteral(p.name) || isNumericLiteral(p.name)) && inner(p.initializer));
}

/** Whether `id` is the object of a property read: `id.x`, `id?.x`, `id[k]`. */
function isMemberObject(id: Node): boolean {
  let at = id;
  while (isParenthesizedExpression(at.parent)) at = at.parent;
  const parent = at.parent;
  return (isPropertyAccessExpression(parent) || isElementAccessExpression(parent)) && parent.expression === at;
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

/** Whether `node` starts a function scope: its parameters, its own name and its hoisted `var`s. */
function isFunctionLike(node: Node): boolean {
  return (
    isFunctionDeclaration(node) ||
    isFunctionExpression(node) ||
    isArrowFunction(node) ||
    isMethodDeclaration(node) ||
    isGetAccessorDeclaration(node) ||
    isSetAccessorDeclaration(node) ||
    isConstructorDeclaration(node) ||
    isClassStaticBlockDeclaration(node)
  );
}

/** The names `node` binds for its children, or `undefined` when it opens no scope. */
function scopeOf(node: Node): Set<string> | undefined {
  if (isFunctionLike(node)) {
    const names = new Set<string>();
    const fn = node as Node & { readonly name?: Node; readonly parameters?: readonly Node[]; readonly body?: Node };
    // A function expression's own name is seen inside it; a declaration's is bound where it is declared.
    if (isFunctionExpression(node) && fn.name !== undefined && isIdentifier(fn.name)) names.add(fn.name.text);
    if (!isArrowFunction(node)) names.add("arguments");
    for (const parameter of fn.parameters ?? []) if (isParameterDeclaration(parameter)) bindingNames(parameter.name, names);
    if (fn.body !== undefined) {
      hoistedVars(fn.body, names);
      if (isBlock(fn.body)) lexical(fn.body.statements, names);
    }
    // A static block's statements are its body.
    if (isClassStaticBlockDeclaration(node)) {
      hoistedVars(node.body, names);
      lexical(node.body.statements, names);
    }
    return names;
  }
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
        const imported = spec.propertyName ?? spec.name;
        if (isIdentifier(imported)) add(spec.name.text, { kind: "import", node: spec, source, imported: imported.text });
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

/** Every name any file of `files` assigns as an identifier (`x = ...`, `x++`, a destructuring or for-in/of target). */
function writtenNames(files: ReadonlyMap<string, ParsedFile | undefined>): Set<string> {
  const names = new Set<string>();
  const visit = (node: Node): void => {
    if (isIdentifier(node)) {
      if (isAssigned(node)) names.add(node.text);
      return;
    }
    node.forEachChild(visit);
  };
  for (const parsed of files.values()) parsed?.file.forEachChild(visit);
  return names;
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
