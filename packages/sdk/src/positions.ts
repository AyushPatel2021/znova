// Source positions of a module's declarations (C1, decisions 4 "Source positions"): where in a module file each
// declaration the manifest holds was written, read from the syntax tree the check of the module files
// (`shadow-parse.ts`) already has, in its child process, so no module code runs while they are taken and no new
// process or limit is needed. The build joins them to manifest pointers (`sources.ts`) and writes
// `dist/sources.json`.
//
// Recorded: each call of `defineModule`, `defineRoles`, `model` or `extend` imported from `@znova/sdk` (a plain
// import, an alias `import { model as m }` or a namespace `import * as sdk`; a local function of the same name
// without the import is not the SDK's and records nothing), at the position of its first argument; then, through
// the object literal it is given (the first argument of `defineModule` and `defineRoles`, the second of `model`
// and `extend`), the position of every property key, by its key path: `["model", "sales:order", "fields",
// "customer"]`. Only an object literal written as a property's value is walked further; a key whose value is
// anything else (a call chain, a function, a name) records the key alone. A spread or a computed key records
// nothing below it: the nearest recorded parent answers a lookup there. A `model` or `extend` whose first
// argument is not a string literal records nothing, since its id cannot be known without running it.
//
// A key's position is the first character of its token (`getStart`, which skips the comments and blank lines
// before it), as a 1-based line and a 1-based column counted in UTF-16 code units, as TypeScript and editors
// count them. The text is the file stripped of its types in strip mode, whose offsets are the source's own.

import type { Node, SourceFile } from "typescript/ast";
import {
  isCallExpression,
  isIdentifier,
  isImportDeclaration,
  isMethodDeclaration,
  isGetAccessorDeclaration,
  isNamedImports,
  isNamespaceImport,
  isNoSubstitutionTemplateLiteral,
  isNumericLiteral,
  isObjectLiteralExpression,
  isParenthesizedExpression,
  isPropertyAccessExpression,
  isPropertyAssignment,
  isSetAccessorDeclaration,
  isShorthandPropertyAssignment,
  isStringLiteral,
} from "typescript/ast/is";

/** Where one declaration was written: its key path, its 1-based line and its 1-based column in UTF-16 code units. */
export interface Position {
  readonly path: readonly string[];
  readonly line: number;
  readonly column: number;
}

/** The SDK functions whose calls are recorded, to the first segment of their key paths. */
export const DEFINERS: ReadonlyMap<string, string> = new Map([
  ["defineModule", "module"],
  ["defineRoles", "roles"],
  ["model", "model"],
  ["extend", "extend"],
]);

/** The definers whose first argument is the declared id and whose second is the sections object. */
const BY_ID: ReadonlySet<string> = new Set(["model", "extend"]);

/** The module the definers are imported from. */
const SDK = "@znova/sdk";

/**
 * Every recorded position of `file` (a parsed, type-stripped module file), in source order. `maxDepth` bounds
 * the walk as the check's own walk is bounded: a file deeper than it was refused before this runs.
 */
export function positionsOf(file: SourceFile, maxDepth: number): Position[] {
  const { names, namespaces } = sdkImports(file);
  const found: Position[] = [];
  const at = (node: Node, path: readonly string[]): void => {
    const { line, character } = file.getLineAndCharacterOfPosition(node.getStart(file));
    found.push({ path, line: line + 1, column: character + 1 });
  };
  const visit = (node: Node, depth: number): void => {
    if (depth > maxDepth) return;
    if (isCallExpression(node)) {
      const kind = definerOf(node.expression, names, namespaces);
      if (kind !== undefined) recordCall(kind, node.arguments, at);
    }
    node.forEachChild((child) => visit(child, depth + 1));
  };
  file.forEachChild((child) => visit(child, 1));
  return found;
}

/** The local names bound to a definer by a plain import from the SDK (`model`, or `m` for `model as m`), and the namespace imports of the SDK. */
function sdkImports(file: SourceFile): { readonly names: Map<string, string>; readonly namespaces: Set<string> } {
  const names = new Map<string, string>();
  const namespaces = new Set<string>();
  for (const statement of file.statements) {
    if (!isImportDeclaration(statement) || statement.importClause?.phaseModifier !== undefined) continue;
    if (!isStringLiteral(statement.moduleSpecifier) || statement.moduleSpecifier.text !== SDK) continue;
    const bindings = statement.importClause?.namedBindings;
    if (bindings === undefined) continue;
    if (isNamespaceImport(bindings)) {
      namespaces.add(bindings.name.text);
      continue;
    }
    if (!isNamedImports(bindings)) continue;
    for (const spec of bindings.elements) {
      if (spec.isTypeOnly) continue;
      const imported = spec.propertyName === undefined ? spec.name.text : spec.propertyName.text;
      const kind = DEFINERS.get(imported);
      if (kind !== undefined) names.set(spec.name.text, kind);
    }
  }
  return { names, namespaces };
}

/** The definer `callee` names (`model`, an alias of it, or `sdk.model` through a namespace import), or `undefined`. */
function definerOf(callee: Node, names: ReadonlyMap<string, string>, namespaces: ReadonlySet<string>): string | undefined {
  if (isIdentifier(callee)) return names.get(callee.text);
  if (isPropertyAccessExpression(callee) && isIdentifier(callee.expression) && namespaces.has(callee.expression.text) && isIdentifier(callee.name)) {
    return DEFINERS.get(callee.name.text);
  }
  return undefined;
}

/** The positions of one definer call: its first argument, then every key of the sections object it is given. */
function recordCall(kind: string, args: readonly Node[], at: (node: Node, path: readonly string[]) => void): void {
  const first = args[0];
  if (first === undefined) return;
  let root: readonly string[];
  let sections: Node | undefined;
  if (BY_ID.has(kind)) {
    const id = unwrapped(first);
    if (!isStringLiteral(id) && !isNoSubstitutionTemplateLiteral(id)) return;
    root = [kind, id.text];
    sections = args[1];
  } else {
    root = [kind];
    sections = first;
  }
  at(first, root);
  if (sections !== undefined) recordKeys(unwrapped(sections), root, at);
}

/** Every key of the object literal `node` under `path`, and below each key whose value is an object literal. */
function recordKeys(node: Node, path: readonly string[], at: (node: Node, path: readonly string[]) => void): void {
  if (!isObjectLiteralExpression(node)) return;
  for (const property of node.properties) {
    if (!(isPropertyAssignment(property) || isShorthandPropertyAssignment(property) || isMethodDeclaration(property) || isGetAccessorDeclaration(property) || isSetAccessorDeclaration(property))) continue;
    const key = keyText(property.name);
    if (key === undefined) continue;
    const below = [...path, key];
    at(property.name, below);
    if (isPropertyAssignment(property)) recordKeys(unwrapped(property.initializer), below, at);
  }
}

/** The text of a property name: an identifier, a string or a number; `undefined` for a computed or private name. */
function keyText(name: Node): string | undefined {
  if (isIdentifier(name) || isStringLiteral(name) || isNoSubstitutionTemplateLiteral(name)) return name.text;
  if (isNumericLiteral(name)) return String(Number(name.text));
  return undefined;
}

/** `node` without the parentheses around it. */
function unwrapped(node: Node): Node {
  let inner = node;
  while (isParenthesizedExpression(inner)) inner = inner.expression;
  return inner;
}

/**
 * What the check read of one module folder for its source positions: each file the parser was sent, to the length
 * of each of its lines in UTF-16 code units (counted by the build from the text it sent, never by the parser,
 * with the line breaks TypeScript counts: CR, LF, CRLF, U+2028 and U+2029), and the positions of each file
 * without a finding that has any, in file order.
 */
export interface SourcePositions {
  readonly lines: ReadonlyMap<string, readonly number[]>;
  readonly found: readonly (readonly [string, readonly Position[]])[];
}

/** No file, no position: a folder the parser did not read. */
export const NO_POSITIONS: SourcePositions = { lines: new Map(), found: [] };

// ── The compact form the parser answers (#921) ──

/**
 * One folder's source positions as the parser answers them: every key path once, as the index of its parent path
 * (-1 for a path of one segment, and always an earlier entry) and its last segment, and each file's positions as
 * `[path index, line, column]`. A key path repeats every segment of its parents, so the plain form took about 94
 * bytes a position and stopped near 45,000 declared keys under the old fixed answer cap; this one takes one table
 * entry per distinct key and a few numbers per position.
 */
export interface CompactPositions {
  readonly paths: readonly (readonly [number, string])[];
  readonly files: readonly (readonly [string, readonly (readonly [number, number, number])[]])[];
}

/** `files` (each file's positions, in file order) in the {@link CompactPositions} form: paths numbered as first met. */
export function compactPositions(files: readonly (readonly [string, readonly Position[]])[]): CompactPositions {
  const paths: [number, string][] = [];
  // Each parent's children by segment, to their index (-1: the root).
  const children = new Map<number, Map<string, number>>();
  const indexOf = (path: readonly string[]): number => {
    let at = -1;
    for (const segment of path) {
      let below = children.get(at);
      if (below === undefined) {
        below = new Map();
        children.set(at, below);
      }
      let next = below.get(segment);
      if (next === undefined) {
        next = paths.length;
        paths.push([at, segment]);
        below.set(segment, next);
      }
      at = next;
    }
    return at;
  };
  return { paths, files: files.map(([name, positions]) => [name, positions.map((p): [number, number, number] => [indexOf(p.path), p.line, p.column])]) };
}
