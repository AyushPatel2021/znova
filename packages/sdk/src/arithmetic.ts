// The hint of ZN-M111: a `get` compute whose body is only arithmetic on its declared `uses` fields could
// be a `formula` compute, which is rendered to SQL and never calls the sandbox (decisions 2.1: exact
// decimal arithmetic is the biggest measured logic cost). It runs in the parser process of the ZN-M092
// check (`shadow-parse.ts`), on the same TypeScript syntax tree (types already stripped), and reads it by
// an allowlist of node kinds: anything the allowlist does not name is not flagged, because a false hint
// is worse than a missed one.
//
// Flagged: `computes: { name: { uses: (o) => [o.a, o.b], get: (o) => <E> } }` inside `model(...)` or
// `extend(...)` (both plain imports from `@znova/sdk`), where `get` is an arrow function, a function
// expression or a method with one plain parameter and a body that is one expression or one `return`,
// and <E> is made only of
//   - a read `o.field` of a field `uses` names directly (one hop, not a member name of a formula value),
//   - a whole-number literal, or a decimal string literal ("0.21"),
//   - `+`, `-`, `*` between two such expressions, and parentheses,
//   - the calls `add`, `sub`, `mul`, `div`, `round` of `@znova/sdk/decimal` (plain named imports) with a
//     scale that is a whole number from 0 to 255 and a rounding mode that is a string literal.
// Not flagged: `/` (a bigint division cuts to a whole number and a decimal string takes no operator, so no
// formula is equal), a literal on the left of `-` or as both operands (a formula method needs a field
// first), any other call, property, statement, condition, template, spread or non-null shape, a ref read
// outside `uses`, and a `computes` entry with any key besides `uses` and `get`.

import type { Node } from "typescript/unstable/ast";
import { SyntaxKind } from "typescript/unstable/ast";
import {
  isArrayLiteralExpression,
  isArrowFunction,
  isBinaryExpression,
  isBlock,
  isCallExpression,
  isFunctionExpression,
  isIdentifier,
  isImportDeclaration,
  isImportSpecifier,
  isMethodDeclaration,
  isNamedImports,
  isNumericLiteral,
  isObjectLiteralExpression,
  isParenthesizedExpression,
  isPropertyAccessExpression,
  isPropertyAssignment,
  isReturnStatement,
  isStringLiteral,
} from "typescript/unstable/ast/is";

import { FORMULA_METHODS, MAX_FORMULA_SCALE, ROUNDINGS } from "./formula.ts";

/** A `get` compute that a formula could replace. */
export interface ArithmeticHint {
  /** Offset and 1-based line of the `get` in the file text. */
  readonly at: number;
  readonly line: number;
  /** The computed field. */
  readonly field: string;
  /** The formula lambda that says the same, as it would be written. */
  readonly formula: string;
}

const DECIMAL_HELPERS: ReadonlySet<string> = new Set(["add", "sub", "mul", "div", "round"]);
const MODEL_CALLS: ReadonlySet<string> = new Set(["model", "extend"]);
/** Names a formula value has itself (ZN-M093): a field named so cannot be read in a formula. */
const FORMULA_NAMES: ReadonlySet<string> = new Set([...FORMULA_METHODS, "ast"]);
/** An expression this deep is not read (a formula is small; this bounds the recursion). */
const MAX_DEPTH = 32;
const WHOLE = /^(?:0|[1-9][0-9]{0,14})$/;
const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;

/** The hints of one parsed file: `statements` are its top-level nodes, `lineOf` maps an offset to a line. */
export function arithmeticHints(
  statements: readonly Node[],
  startOf: (node: Node) => number,
  lineOf: (at: number) => number,
  maxDepth: number,
): ArithmeticHint[] {
  const sdk = plainImports(statements, "@znova/sdk", MODEL_CALLS);
  const decimal = plainImports(statements, "@znova/sdk/decimal", DECIMAL_HELPERS);
  const found: ArithmeticHint[] = [];
  if (sdk.size === 0) return found;
  const visit = (node: Node, depth: number): void => {
    if (depth > maxDepth) return;
    if (isCallExpression(node) && isIdentifier(node.expression) && sdk.has(node.expression.text)) {
      for (const argument of node.arguments) if (isObjectLiteralExpression(argument)) computesOf(argument, decimal, startOf, lineOf, found);
    }
    node.forEachChild((child) => visit(child, depth + 1));
  };
  for (const statement of statements) visit(statement, 1);
  return found;
}

/** The names `statements` import plainly (no alias, not type-only) from `source`, among `wanted`. */
function plainImports(statements: readonly Node[], source: string, wanted: ReadonlySet<string>): Set<string> {
  const names = new Set<string>();
  for (const statement of statements) {
    if (!isImportDeclaration(statement) || statement.importClause?.phaseModifier !== undefined) continue;
    if (!isStringLiteral(statement.moduleSpecifier) || statement.moduleSpecifier.text !== source) continue;
    const bindings = statement.importClause?.namedBindings;
    if (bindings === undefined || !isNamedImports(bindings)) continue;
    for (const spec of bindings.elements) {
      if (isImportSpecifier(spec) && !spec.isTypeOnly && spec.propertyName === undefined && wanted.has(spec.name.text)) names.add(spec.name.text);
    }
  }
  return names;
}

/** The text of a property name written as an identifier or a string. */
function keyOf(name: Node): string | undefined {
  return isIdentifier(name) || isStringLiteral(name) ? name.text : undefined;
}

/** Each entry of the `computes` section of the model literal `model` that is only arithmetic. */
function computesOf(model: Node, decimal: ReadonlySet<string>, startOf: (node: Node) => number, lineOf: (at: number) => number, out: ArithmeticHint[]): void {
  if (!isObjectLiteralExpression(model)) return;
  for (const section of model.properties) {
    if (!isPropertyAssignment(section) || keyOf(section.name) !== "computes" || !isObjectLiteralExpression(section.initializer)) continue;
    for (const entry of section.initializer.properties) {
      if (!isPropertyAssignment(entry) || !isObjectLiteralExpression(entry.initializer)) continue;
      const field = keyOf(entry.name);
      const hint = field === undefined ? undefined : entryHint(entry.initializer, decimal);
      if (field === undefined || hint === undefined) continue;
      const at = startOf(hint.get);
      out.push({ at, line: lineOf(at), field, formula: hint.formula });
    }
  }
}

/** The `get` and the formula it equals, for a compute entry of exactly `uses` and `get`. */
function entryHint(entry: Node, decimal: ReadonlySet<string>): { readonly get: Node; readonly formula: string } | undefined {
  if (!isObjectLiteralExpression(entry) || entry.properties.length !== 2) return undefined;
  let uses: Node | undefined;
  let get: Node | undefined;
  for (const property of entry.properties) {
    if (isPropertyAssignment(property) && keyOf(property.name) === "uses") uses = property.initializer;
    else if (isPropertyAssignment(property) && keyOf(property.name) === "get") get = property;
    else if (isMethodDeclaration(property) && keyOf(property.name) === "get") get = property;
    else return undefined;
  }
  if (uses === undefined || get === undefined) return undefined;
  const fields = usedFields(uses);
  const lambda = lambdaOf(get);
  if (fields === undefined || lambda === undefined) return undefined;
  const text = arithmetic(lambda.body, { param: lambda.param, fields, decimal }, 1);
  if (text === undefined || text.kind !== "value") return undefined;
  return { get, formula: `(${lambda.param}) => ${text.text}` };
}

/** The fields a `uses` lambda `(o) => [o.a, o.b.c]` names directly (one hop), or `undefined` when it is another shape. */
function usedFields(uses: Node): Set<string> | undefined {
  if (!isArrowFunction(uses) || uses.parameters.length !== 1) return undefined;
  const parameter = uses.parameters[0];
  if (parameter === undefined || !isIdentifier(parameter.name) || parameter.dotDotDotToken !== undefined || parameter.initializer !== undefined) return undefined;
  const root = parameter.name.text;
  const body = uses.body;
  if (!isArrayLiteralExpression(body)) return undefined;
  const fields = new Set<string>();
  for (const element of body.elements) {
    // A path `o.a` or `o.a.b`: only the one-hop path names a field the expression may read as `o.a`.
    let at: Node = element;
    let hops = 0;
    while (isPropertyAccessExpression(at) && hops < MAX_DEPTH) {
      at = at.expression;
      hops += 1;
    }
    if (hops === 0 || !isIdentifier(at) || at.text !== root) return undefined;
    if (hops === 1 && isPropertyAccessExpression(element) && isIdentifier(element.name)) fields.add(element.name.text);
  }
  return fields;
}

/** The single parameter name and the returned expression of a `get` (arrow, function expression or method), or `undefined`. */
function lambdaOf(get: Node): { readonly param: string; readonly body: Node } | undefined {
  const fn = isPropertyAssignment(get) ? get.initializer : get;
  if (!isArrowFunction(fn) && !isFunctionExpression(fn) && !isMethodDeclaration(fn)) return undefined;
  // Not async, not a generator, one plain parameter.
  if (fn.asteriskToken !== undefined || fn.modifiers?.some((m) => m.kind === SyntaxKind.AsyncKeyword) === true || fn.parameters.length !== 1) return undefined;
  const parameter = fn.parameters[0];
  if (parameter === undefined || !isIdentifier(parameter.name) || parameter.dotDotDotToken !== undefined || parameter.initializer !== undefined) return undefined;
  const body = fn.body;
  if (body === undefined) return undefined;
  if (!isBlock(body)) return { param: parameter.name.text, body };
  const only = body.statements.length === 1 ? body.statements[0] : undefined;
  return only !== undefined && isReturnStatement(only) && only.expression !== undefined ? { param: parameter.name.text, body: only.expression } : undefined;
}

interface Scope {
  readonly param: string;
  readonly fields: ReadonlySet<string>;
  readonly decimal: ReadonlySet<string>;
}

/** What an expression prints as in a formula: a `field` read, a `value` (a result of arithmetic) or a `literal`; a method can be called on a field or a value. */
interface Printed {
  readonly kind: "field" | "value" | "literal";
  readonly text: string;
}

function value(text: string): Printed {
  return { kind: "value", text };
}

/** The formula spelling of the expression `node`, or `undefined` when the allowlist does not admit it. */
function arithmetic(node: Node, scope: Scope, depth: number): Printed | undefined {
  if (depth > MAX_DEPTH) return undefined;
  if (isParenthesizedExpression(node)) return arithmetic(node.expression, scope, depth + 1);
  if (isNumericLiteral(node)) return WHOLE.test(node.text) ? { kind: "literal", text: node.text } : undefined;
  if (isStringLiteral(node)) return DECIMAL.test(node.text) ? { kind: "literal", text: JSON.stringify(node.text) } : undefined;
  if (isPropertyAccessExpression(node)) {
    const name = node.name;
    const ok = node.questionDotToken === undefined && isIdentifier(node.expression) && node.expression.text === scope.param && isIdentifier(name) && scope.fields.has(name.text) && !FORMULA_NAMES.has(name.text);
    return ok ? { kind: "field", text: `${scope.param}.${name.text}` } : undefined;
  }
  if (isBinaryExpression(node)) {
    const method = node.operatorToken.kind === SyntaxKind.PlusToken ? "plus" : node.operatorToken.kind === SyntaxKind.MinusToken ? "minus" : node.operatorToken.kind === SyntaxKind.AsteriskToken ? "times" : undefined;
    if (method === undefined) return undefined;
    return combine(method, arithmetic(node.left, scope, depth + 1), arithmetic(node.right, scope, depth + 1), "");
  }
  if (isCallExpression(node)) return helper(node, scope, depth);
  return undefined;
}

/** A call of a decimal helper: `add(a, b)`, `sub(a, b)`, `mul(a, b, scale[, mode])`, `div(a, b, scale[, mode])`, `round(a, scale[, mode])`. */
function helper(node: Node, scope: Scope, depth: number): Printed | undefined {
  if (!isCallExpression(node) || node.questionDotToken !== undefined || node.typeArguments !== undefined || !isIdentifier(node.expression)) return undefined;
  const name = node.expression.text;
  if (!scope.decimal.has(name) || name === scope.param) return undefined;
  const args = node.arguments;
  const operand = (i: number): Printed | undefined => {
    const arg = args[i];
    return arg === undefined ? undefined : arithmetic(arg, scope, depth + 1);
  };
  const cut = (from: number): string | undefined => {
    const scale = args[from];
    const mode = args[from + 1];
    if (scale === undefined || !isNumericLiteral(scale) || !WHOLE.test(scale.text) || Number(scale.text) > MAX_FORMULA_SCALE) return undefined;
    if (args.length === from + 1) return scale.text;
    if (args.length !== from + 2 || mode === undefined || !isStringLiteral(mode) || !(ROUNDINGS as readonly string[]).includes(mode.text)) return undefined;
    return `${scale.text}, ${JSON.stringify(mode.text)}`;
  };
  if (name === "add" || name === "sub") return args.length === 2 ? combine(name === "add" ? "plus" : "minus", operand(0), operand(1), "") : undefined;
  if (name === "round") {
    const left = operand(0);
    const rest = cut(1);
    return left !== undefined && left.kind !== "literal" && rest !== undefined && args.length <= 3 ? value(`${left.text}.round(${rest})`) : undefined;
  }
  // mul and div: two operands, then the scale (and mode).
  const rest = cut(2);
  return rest === undefined || args.length > 4 ? undefined : combine(name === "mul" ? "times" : "div", operand(0), operand(1), `, ${rest}`);
}

/**
 * `left.method(right<suffix>)`. A formula method is called on a field or a result, so a literal on the
 * left is swapped to the right for `plus` and `times` (they commute: the same exact value) and refused for
 * the rest, and two literals are refused.
 */
function combine(method: string, left: Printed | undefined, right: Printed | undefined, suffix: string): Printed | undefined {
  if (left === undefined || right === undefined) return undefined;
  if (left.kind === "literal") {
    if (right.kind === "literal" || suffix !== "" || (method !== "plus" && method !== "times")) return undefined;
    return value(`${right.text}.${method}(${left.text})`);
  }
  return value(`${left.text}.${method}(${right.text}${suffix})`);
}
