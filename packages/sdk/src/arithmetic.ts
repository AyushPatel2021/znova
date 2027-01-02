// The hint of ZN-M111: a `get` compute whose body is only decimal arithmetic on its declared `uses`
// fields could be a `formula` compute, which is rendered to SQL and never calls the sandbox (decisions
// 2.1: exact decimal arithmetic is the biggest measured logic cost). A false hint is worse than a missed
// one, so a hint is given only when two independent checks agree:
//
// 1. The syntax (`arithmeticHints`), in the parser process of the ZN-M092 check (`shadow-parse.ts`), on
//    the same TypeScript syntax tree (types already stripped), read by an allowlist of node kinds. Only
//    `export const X = model("<id>", { ... })` or `extend("<id>", { ... })` at the top level of a file is
//    read (the authoring contract), so no enclosing scope can rebind a helper or the builder;
//    `computes: { name: { uses: (o) => [o.a, o.b], get: (o) => <E> } }` inside it, where `get` is an
//    arrow function, a function expression or a method with one plain parameter and a body that is one
//    expression or one `return`, and <E> is a call of `add`, `sub`, `mul`, `div` or `round` of
//    `@znova/sdk/decimal` (plain named imports) whose operands are such calls again, reads `o.field` of a
//    field `uses` names directly, or decimal string literals ("0.21"); a number literal only as the
//    scale (0 to 255), a string literal only as the rounding mode. No operator: in a `get` a decimal is a
//    string and an int a bigint, so `+` concatenates and `*` throws on a mix, and no formula is equal.
// 2. The manifest (`arithmeticWarnings`, in the build once it has the manifest): the computed field and
//    every field read are `decimal` or `money` (an `int` is a bigint, which the helpers refuse), no field
//    read is a formula or a compute that logic runs on read, the printed formula records through the
//    SDK's own formula recording (`recordFormulaSource`), reads exactly those fields, and its result
//    scale fits the field the way `zn check` requires: for `decimal(p,s)` known and at most `s` (ZN-E270),
//    for `money` the currency's decimals or none (ZN-E471).
//
// Bounded (rule 18): at most MAX_HINTS hints per module folder (then one note with how many more), a
// printed formula of at most MAX_HINT_FORMULA_CHARS characters, an expression and a `uses` path at most
// MAX_HINT_DEPTH deep. The parser's answer is checked entry by entry (`readHint`): anything malformed is
// no hint, never a failed build.

import type { Node } from "typescript/ast";
import { NodeFlags, SyntaxKind } from "typescript/ast";
import {
  isArrayLiteralExpression,
  isArrowFunction,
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
  isVariableStatement,
} from "typescript/ast/is";

import { type BuildWarning, CODES, MODEL_ID, SNAKE } from "./errors.ts";
import { CURRENCY_SCALE, FORMULA_METHODS, type ManifestFormulaJson, formulaPaths, MAX_FORMULA_SCALE, recordFormulaSource, ROUNDINGS } from "./formula.ts";
import type { FieldJson, FieldTypeJson, ManifestJson } from "./manifest.ts";

/** Deepest expression node (the returned expression is 1) and longest `uses` path (in hops) a hint reads. */
export const MAX_HINT_DEPTH = 32;
/** Most hints one module folder gets; the rest are counted in one note. */
export const MAX_HINTS = 50;
/** Longest formula a hint prints (`(o) => ...`); a longer one is no hint. */
export const MAX_HINT_FORMULA_CHARS = 500;
/**
 * Most literals in one formula: a copy of `zn check`'s ZN-E271 limit, `MAX_FORMULA_LITERALS` in
 * zn-engine (`crates/zn-engine/src/check/formula.rs`); change both together.
 */
const MAX_FORMULA_LITERALS = 32;

/** A `get` compute that a formula could replace, as the parser found it. */
export interface ArithmeticHint {
  /** 1-based line of the `get` in the file. */
  readonly line: number;
  /** The model id `model()` names, or the model `extend()` extends. */
  readonly model: string;
  /** The computed field. */
  readonly field: string;
  /** The formula lambda that says the same, as it would be written. */
  readonly formula: string;
  /** The fields the expression reads, each once, in the order read. */
  readonly reads: readonly string[];
}

/** A hint and the module file it is in. */
export interface FileHint extends ArithmeticHint {
  readonly file: string;
}

/** The hints of one module folder: at most MAX_HINTS, and how many more there were. */
export interface HintList {
  readonly hints: readonly FileHint[];
  readonly more: number;
}

/** No hint. */
export const NO_HINTS: HintList = { hints: [], more: 0 };

const DECIMAL_HELPERS: ReadonlySet<string> = new Set(["add", "sub", "mul", "div", "round"]);
const MODEL_CALLS: ReadonlySet<string> = new Set(["model", "extend"]);
/** Names a formula value has itself (ZN-M093): a field named so cannot be read in a formula. */
const FORMULA_NAMES: ReadonlySet<string> = new Set([...FORMULA_METHODS, "ast"]);
/** A scale: a whole number of at most three digits (checked against MAX_FORMULA_SCALE too). */
const SCALE = /^(?:0|[1-9][0-9]{0,2})$/;
const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;
/** A parameter name printed into the formula: plain ASCII, so nothing odd reaches stderr. */
const PARAM = /^[A-Za-z_][A-Za-z0-9_]*$/;

/**
 * The hints of one parsed file (`statements` are its top-level nodes, `startOf` gives a node's offset and
 * `lineOf` an offset's line), at most `room` of them; `more` counts the rest.
 */
export function arithmeticHints(
  statements: readonly Node[],
  startOf: (node: Node) => number,
  lineOf: (at: number) => number,
  room: number,
): { readonly hints: ArithmeticHint[]; readonly more: number } {
  const sdk = plainImports(statements, "@znova/sdk", MODEL_CALLS);
  const decimal = plainImports(statements, "@znova/sdk/decimal", DECIMAL_HELPERS);
  const hints: ArithmeticHint[] = [];
  let more = 0;
  if (sdk.size === 0 || decimal.size === 0) return { hints, more };
  for (const statement of statements) {
    // Only `export const X = model(...)` / `extend(...)`: nothing encloses it but the module scope.
    if (!isVariableStatement(statement) || statement.modifiers?.some((m) => m.kind === SyntaxKind.ExportKeyword) !== true) continue;
    if ((statement.declarationList.flags & NodeFlags.Const) === 0) continue;
    for (const declaration of statement.declarationList.declarations) {
      const call = declaration.initializer;
      if (call === undefined || !isCallExpression(call) || call.questionDotToken !== undefined || !isIdentifier(call.expression) || !sdk.has(call.expression.text)) continue;
      const [id, def] = call.arguments;
      if (call.arguments.length !== 2 || id === undefined || !isStringLiteral(id) || !MODEL_ID.test(id.text) || def === undefined) continue;
      for (const found of computesOf(def, decimal)) {
        if (hints.length >= room) {
          more += 1;
          continue;
        }
        const at = startOf(found.get);
        hints.push({ line: lineOf(at), model: id.text, field: found.field, formula: found.formula, reads: found.reads });
      }
    }
  }
  return { hints, more };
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

/** The text of a property name written as an identifier or a string, when it is a snake_case name. */
function keyOf(name: Node): string | undefined {
  const text = isIdentifier(name) || isStringLiteral(name) ? name.text : undefined;
  return text !== undefined && SNAKE.test(text) ? text : undefined;
}

interface Found {
  readonly get: Node;
  readonly field: string;
  readonly formula: string;
  readonly reads: readonly string[];
}

/** Each entry of the `computes` section of the model literal `model` that is only arithmetic. */
function computesOf(model: Node, decimal: ReadonlySet<string>): Found[] {
  const out: Found[] = [];
  if (!isObjectLiteralExpression(model)) return out;
  for (const section of model.properties) {
    if (!isPropertyAssignment(section) || keyOf(section.name) !== "computes" || !isObjectLiteralExpression(section.initializer)) continue;
    for (const entry of section.initializer.properties) {
      if (!isPropertyAssignment(entry) || !isObjectLiteralExpression(entry.initializer)) continue;
      const field = keyOf(entry.name);
      const hint = field === undefined ? undefined : entryHint(entry.initializer, decimal);
      if (field !== undefined && hint !== undefined) out.push({ ...hint, field });
    }
  }
  return out;
}

/** The `get`, the formula it equals and the fields it reads, for a compute entry of exactly `uses` and `get`. */
function entryHint(entry: Node, decimal: ReadonlySet<string>): Omit<Found, "field"> | undefined {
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
  const scope: Scope = { param: lambda.param, fields, decimal, reads: new Set() };
  const text = arithmetic(lambda.body, scope, 1);
  if (text === undefined || text.kind !== "value") return undefined;
  const formula = `(${lambda.param}) => ${text.text}`;
  return formula.length > MAX_HINT_FORMULA_CHARS ? undefined : { get, formula, reads: [...scope.reads] };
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
    // A path `o.a` or `o.a.b`, at most MAX_HINT_DEPTH hops: only a one-hop path names a field the expression may read as `o.a`.
    let at: Node = element;
    let hops = 0;
    while (isPropertyAccessExpression(at) && hops < MAX_HINT_DEPTH) {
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
  if (parameter === undefined || !isIdentifier(parameter.name) || parameter.dotDotDotToken !== undefined || parameter.initializer !== undefined || !PARAM.test(parameter.name.text)) return undefined;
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
  /** The fields read so far, in order. */
  readonly reads: Set<string>;
}

/** What an expression prints as in a formula: a `field` read, a `value` (a helper's result) or a decimal `literal`. */
interface Printed {
  readonly kind: "field" | "value" | "literal";
  readonly text: string;
}

/** The formula spelling of the operand `node`, or `undefined` when the allowlist does not admit it. */
function arithmetic(node: Node, scope: Scope, depth: number): Printed | undefined {
  if (depth > MAX_HINT_DEPTH) return undefined;
  if (isParenthesizedExpression(node)) return arithmetic(node.expression, scope, depth + 1);
  if (isStringLiteral(node)) return DECIMAL.test(node.text) ? { kind: "literal", text: JSON.stringify(node.text) } : undefined;
  if (isPropertyAccessExpression(node)) {
    const name = node.name;
    const ok =
      node.questionDotToken === undefined &&
      isIdentifier(node.expression) &&
      node.expression.text === scope.param &&
      isIdentifier(name) &&
      SNAKE.test(name.text) &&
      scope.fields.has(name.text) &&
      !FORMULA_NAMES.has(name.text);
    if (!ok) return undefined;
    scope.reads.add(name.text);
    return { kind: "field", text: `${scope.param}.${name.text}` };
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
  // The scale (a number literal, the only place one is admitted) and an optional rounding mode.
  const cut = (from: number): string | undefined => {
    const scale = args[from];
    const mode = args[from + 1];
    if (scale === undefined || !isNumericLiteral(scale) || !SCALE.test(scale.text) || Number(scale.text) > MAX_FORMULA_SCALE) return undefined;
    if (args.length === from + 1) return scale.text;
    if (args.length !== from + 2 || mode === undefined || !isStringLiteral(mode) || !(ROUNDINGS as readonly string[]).includes(mode.text)) return undefined;
    return `${scale.text}, ${JSON.stringify(mode.text)}`;
  };
  if (name === "add" || name === "sub") return args.length === 2 ? combine(name === "add" ? "plus" : "minus", operand(0), operand(1), "") : undefined;
  if (name === "round") {
    const left = operand(0);
    const rest = cut(1);
    return left !== undefined && left.kind !== "literal" && rest !== undefined ? capped(`${left.text}.round(${rest})`) : undefined;
  }
  // mul and div: two operands, then the scale (and mode).
  const rest = cut(2);
  return rest === undefined ? undefined : combine(name === "mul" ? "times" : "div", operand(0), operand(1), `, ${rest}`);
}

/** A helper's result, or `undefined` once its text passes MAX_HINT_FORMULA_CHARS (so a long one costs no more). */
function capped(text: string): Printed | undefined {
  return text.length > MAX_HINT_FORMULA_CHARS ? undefined : { kind: "value", text };
}

/**
 * `left.method(right<suffix>)`. A formula method is called on a field or a result, so a literal on the
 * left is swapped to the right for `plus` without a cut (the same exact value) and refused for the rest,
 * and two literals are refused.
 */
function combine(method: string, left: Printed | undefined, right: Printed | undefined, suffix: string): Printed | undefined {
  if (left === undefined || right === undefined) return undefined;
  if (left.kind === "literal") {
    if (right.kind === "literal" || suffix !== "" || method !== "plus") return undefined;
    return capped(`${right.text}.${method}(${left.text})`);
  }
  return capped(`${left.text}.${method}(${right.text}${suffix})`);
}

/** One hint of the parser's answer when it has the shape the parser writes, else `undefined` (no hint, never a failure). */
export function readHint(raw: unknown): ArithmeticHint | undefined {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return undefined;
  const { line, model, field, formula, reads } = raw as Record<string, unknown>;
  if (typeof line !== "number" || !Number.isSafeInteger(line) || line < 1) return undefined;
  if (typeof model !== "string" || !MODEL_ID.test(model) || typeof field !== "string" || !SNAKE.test(field)) return undefined;
  if (typeof formula !== "string" || formula.length > MAX_HINT_FORMULA_CHARS) return undefined;
  if (!Array.isArray(reads) || reads.length > MAX_HINT_FORMULA_CHARS || !reads.every((r): r is string => typeof r === "string" && SNAKE.test(r))) return undefined;
  return { line, model, field, formula, reads: [...reads] };
}

/**
 * The ZN-M111 warnings of `list` that the manifest confirms (the second check of the file comment), and
 * one note when the folder had more hints than MAX_HINTS. Never throws: a hint that fails a check is
 * dropped.
 */
export function arithmeticWarnings(manifest: ManifestJson, list: HintList): BuildWarning[] {
  const out: BuildWarning[] = [];
  for (const hint of list.hints) {
    const fields = [...(manifest.models ?? []).filter((m) => m.id === hint.model), ...(manifest.extensions ?? []).filter((e) => e.target === hint.model)].flatMap((m) => m.fields);
    if (confirmed(hint, new Map(fields.map((f) => [f.name, f])))) out.push(arithmeticWarning(hint.file, hint));
  }
  if (list.more > 0) {
    out.push({ code: CODES.arithmeticGet, message: `${list.more} more get compute${list.more === 1 ? "" : "s"} may be only arithmetic; the build reads at most ${MAX_HINTS} per module folder` });
  }
  return out;
}

/** The ZN-M111 warning for one hint, in plain words. */
export function arithmeticWarning(file: string, hint: ArithmeticHint): BuildWarning {
  return {
    code: CODES.arithmeticGet,
    file,
    line: hint.line,
    message: `${hint.field} is only arithmetic on its uses; write it as a formula so it runs in SQL, not in the sandbox: ${hint.field}: { formula: ${hint.formula} } (the get fails on an empty operand or a zero divisor, where the formula gives an empty value)`,
  };
}

/** Whether a number field: in a `get` a decimal or money value is a decimal string, which the helpers take. */
function isDecimalKind(type: FieldTypeJson): boolean {
  return type.kind === "decimal" || type.kind === "money";
}

/** Whether the model's `fields` confirm `hint`: kinds, what is read, the recorded formula and its result scale. */
function confirmed(hint: ArithmeticHint, fields: ReadonlyMap<string, FieldJson>): boolean {
  const target = fields.get(hint.field);
  if (target === undefined || !isDecimalKind(target.type) || target.compute === undefined || target.compute.formula !== undefined) return false;
  for (const name of hint.reads) {
    const read = fields.get(name);
    if (read === undefined || name === hint.field || !isDecimalKind(read.type)) return false;
    // A column only: a formula read is inlined (its size and cycles are zn check's), and a compute logic runs on read has no column (ZN-E230).
    if (read.compute !== undefined && (read.compute.formula !== undefined || read.compute.store !== true)) return false;
  }
  let ast: ManifestFormulaJson;
  try {
    ast = recordFormulaSource(`${hint.model}.${hint.field}`, hint.formula, [...fields.keys()]);
  } catch {
    return false;
  }
  const paths = formulaPaths(ast);
  if (paths.length !== hint.reads.length || paths.some((p) => !hint.reads.includes(p)) || literals(ast) > MAX_FORMULA_LITERALS) return false;
  const scale = resultScale(ast, (path) => {
    const type = fields.get(path)?.type;
    return type?.kind === "decimal" ? type.scale : undefined;
  });
  // Into money only the currency's decimals or a whole number: a fixed number of decimals is ZN-E471.
  return target.type.kind === "decimal" ? typeof scale === "number" && scale <= target.type.scale : scale === CURRENCY_SCALE || scale === 0;
}

/** How many literals `ast` holds. */
function literals(ast: ManifestFormulaJson): number {
  if ("field" in ast) return 0;
  if ("value" in ast) return 1;
  if (ast.op === "sum") return literals(ast.of);
  return ast.args.reduce((n, arg) => n + literals(arg), 0);
}

/** A result scale: digits, the target's currency's decimals, or `undefined` for unknown. */
export type ResultScale = number | "currency" | undefined;

/**
 * The static result scale of `ast` as `zn check` works it out, `undefined` for unknown: a field what
 * `input` gives for its path (`lines.amount` inside a sum over `lines`; a `money` field in the target's
 * currency `"currency"`, any other unknown), a literal its decimals, `add` and `sub` the larger, an exact
 * `mul` the sum, a node with a `scale` that scale (a currency cut `"currency"`), `sum` its term's. `add`
 * and `sub` of `"currency"` with `"currency"` or 0, and an exact `mul` of `"currency"` by 0, give
 * `"currency"`; any other mix with it is unknown (decisions 7.20 part 5). An exact `mul` anywhere whose
 * scale passes MAX_FORMULA_SCALE makes the whole formula unknown, even under a cut. A copy of zn-engine `Formula::scale`
 * (`crates/zn-engine/src/manifest/formula.rs`): change both together. `test/arithmetic.test.ts` runs it
 * over every case of `spec/vectors/formula.json`, whose expected values carry the result scale.
 */
export function resultScale(ast: ManifestFormulaJson, input: (path: string) => ResultScale): ResultScale {
  let passed = false;
  const at = (node: ManifestFormulaJson, prefix: string): ResultScale => {
    if ("field" in node) return input(`${prefix}${node.field}`);
    if ("value" in node) {
      const dot = node.value.indexOf(".");
      const decimals = dot < 0 ? 0 : node.value.length - dot - 1;
      return decimals <= MAX_FORMULA_SCALE ? decimals : undefined;
    }
    if (node.op === "sum") return at(node.of, `${prefix}${node.path}.`);
    const scales = node.args.map((arg) => at(arg, prefix));
    if ("scale" in node && node.scale !== undefined) {
      if (node.scale === CURRENCY_SCALE) return CURRENCY_SCALE;
      return node.scale <= MAX_FORMULA_SCALE ? node.scale : undefined;
    }
    const [a, b] = scales;
    if (a === undefined || b === undefined) return undefined;
    if (a === CURRENCY_SCALE || b === CURRENCY_SCALE) {
      const other = a === CURRENCY_SCALE ? b : a;
      const additive = node.op === "add" || node.op === "sub";
      if (other === CURRENCY_SCALE) return additive ? CURRENCY_SCALE : undefined;
      return other === 0 && (additive || node.op === "mul") ? CURRENCY_SCALE : undefined;
    }
    if (node.op === "mul") {
      if (a + b > MAX_FORMULA_SCALE) passed = true;
      return passed ? undefined : a + b;
    }
    return node.op === "add" || node.op === "sub" ? Math.max(a, b) : undefined;
  };
  const scale = at(ast, "");
  return passed ? undefined : scale;
}
