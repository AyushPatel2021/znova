// Token scans of module and logic files with the TypeScript scanner (the `typescript` package the
// workspace already uses), so text in strings, comments, template literals and regular expressions
// mostly never counts, and `import/**/(` or `import\n.meta` is still caught. A scanner sees tokens, not
// grammar: a `/` starts a regular expression unless the token before it ends an expression, and a `}`
// closes a template substitution when one is open at that brace depth (`lex`). That reading is a
// heuristic, and these scans are early, readable refusals only, never the guard itself:
// - `findDynamicImport`: logic and tests load nothing at run time and have no module URL
//   (docs/decisions.md section 2.2); the runtime has no module loader either.
// - `findLoads`: the same scan and the re-exports of a bundled file, in one pass over its tokens: a bundled
//   file exports only what it declares, and the bundle keeps no import below the top of a file (#928).
// - `findRecordingOperator`: recorded lambdas are then parsed by `grammar.ts`, which refuses every form
//   outside its grammar.
// The checks that must be exact (today, always and never keep the SDK's meaning, ZN-M092; computes reach
// no server-only code, ZN-M051, `purity.ts`) read the real syntax tree instead (`shadow.ts`).
// `blankComments` (comments blanked in the SDK libraries a bundle inlines, decisions 4 "Comments blanked in
// library text") must be exact too, and is, for the texts it accepts: it reads `lex` strictly, which refuses a
// `/` only a parser could read, a character no token starts with and an open literal instead of guessing, and
// it refuses text between tokens that is not white space or a comment; `comments.test.ts` parses every SDK
// library with TypeScript's parser before and after and compares every node's kind, line and column.

import { createScanner, SyntaxKind, tokenIsIdentifierOrKeyword } from "typescript/ast";

/** Keywords an expression follows: a `/` after them starts a regular expression. */
const BEFORE_EXPRESSION: ReadonlySet<SyntaxKind> = new Set([
  SyntaxKind.ReturnKeyword,
  SyntaxKind.TypeOfKeyword,
  SyntaxKind.InstanceOfKeyword,
  SyntaxKind.InKeyword,
  SyntaxKind.NewKeyword,
  SyntaxKind.DeleteKeyword,
  SyntaxKind.VoidKeyword,
  SyntaxKind.ThrowKeyword,
  SyntaxKind.CaseKeyword,
  SyntaxKind.DoKeyword,
  SyntaxKind.ElseKeyword,
  SyntaxKind.YieldKeyword,
  SyntaxKind.AwaitKeyword,
  SyntaxKind.ExtendsKeyword,
  SyntaxKind.DefaultKeyword,
]);

/** Other tokens after which a `/` divides: they end an expression. */
const ENDS_EXPRESSION: ReadonlySet<SyntaxKind> = new Set([
  SyntaxKind.PrivateIdentifier,
  SyntaxKind.NumericLiteral,
  SyntaxKind.BigIntLiteral,
  SyntaxKind.StringLiteral,
  SyntaxKind.RegularExpressionLiteral,
  SyntaxKind.NoSubstitutionTemplateLiteral,
  SyntaxKind.TemplateTail,
  SyntaxKind.CloseParenToken,
  SyntaxKind.CloseBracketToken,
  SyntaxKind.CloseBraceToken,
  SyntaxKind.PlusPlusToken,
  SyntaxKind.MinusMinusToken,
]);

/** Whether a `/` after `kind` divides; `undefined` is the start of the text. */
function endsExpression(kind: SyntaxKind | undefined): boolean {
  if (kind === undefined) return false;
  return ENDS_EXPRESSION.has(kind) || (tokenIsIdentifierOrKeyword(kind) && !BEFORE_EXPRESSION.has(kind));
}

/** One token: its kind, where it starts, its text and its cooked value (a name with escapes resolved). */
interface Token {
  readonly kind: SyntaxKind;
  readonly start: number;
  readonly text: string;
  readonly value: string;
}

/** The tokens of `text`, regular expressions and template parts read in their lexer context. */
function tokens(text: string): Token[] {
  return lex(text);
}

/** What a `/` right after a closing `)` or `}` is: a regular expression, a division, or not known. */
type After = "regex" | "divide" | "unknown";

/** Keywords whose parenthesised head is followed by a statement: `if (x) /re/` starts a regular expression. */
const STATEMENT_HEADS: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.IfKeyword, SyntaxKind.WhileKeyword, SyntaxKind.ForKeyword, SyntaxKind.WithKeyword]);
/** Keywords whose parenthesised head is followed by a block: `catch (e) {`, `switch (x) {`. */
const BLOCK_HEADS: ReadonlySet<SyntaxKind> = new Set([...STATEMENT_HEADS, SyntaxKind.CatchKeyword, SyntaxKind.SwitchKeyword]);
/** Tokens a block follows (`else {`, `; {`): its `}` ends a statement. */
const BEFORE_BLOCK: ReadonlySet<SyntaxKind> = new Set([
  SyntaxKind.ElseKeyword,
  SyntaxKind.TryKeyword,
  SyntaxKind.FinallyKeyword,
  SyntaxKind.DoKeyword,
  SyntaxKind.SemicolonToken,
  SyntaxKind.OpenBraceToken,
  SyntaxKind.CloseBraceToken,
]);
/** Punctuation after which a `{` is not an object literal, or cannot be told to be one. */
const NOT_BEFORE_OBJECT: ReadonlySet<SyntaxKind> = new Set([
  SyntaxKind.CloseParenToken,
  SyntaxKind.CloseBracketToken,
  SyntaxKind.CloseBraceToken,
  SyntaxKind.SemicolonToken,
  SyntaxKind.EqualsGreaterThanToken,
  SyntaxKind.ColonToken,
  SyntaxKind.DotToken,
  SyntaxKind.QuestionDotToken,
  SyntaxKind.OpenBraceToken,
]);

/**
 * The tokens of `text` with the lexer context JavaScript uses (see the file header); a `/` whose reading
 * cannot be told apart without a parser is read as a division. `strict` (the comment blanking of
 * `blankComments`, which must be exact) refuses such a `/`, a character no token starts with and an
 * unterminated literal instead.
 */
function lex(text: string, strict = false): Token[] {
  const scanner = createScanner(true, undefined, text);
  /** Brace depths at which an open template substitution `${` resumes its template. */
  const templates: number[] = [];
  /** The open parentheses: the keyword before each (`for`, `if`, ...), or `undefined`. */
  const parens: (SyntaxKind | undefined)[] = [];
  /** The open braces: what a `/` after each one's `}` is. */
  const braces: After[] = [];
  /** What a `/` after the last `)` or `}` closed is, and the keyword before the last `(` closed. */
  let closed: After = "divide";
  let head: SyntaxKind | undefined;
  const out: Token[] = [];
  for (let kind = scanner.scan(); kind !== SyntaxKind.EndOfFile; kind = scanner.scan()) {
    if (scanner.getTokenEnd() === scanner.getTokenStart()) {
      // A `#` before no name: the scanner answers an empty token without moving, so scanning on would never
      // end. Not JavaScript; step over the character.
      if (strict) throw new Error(`no token reads offset ${String(scanner.getTokenStart())}`);
      scanner.resetTokenState(scanner.getTokenStart() + 1);
      continue;
    }
    const previous = out.at(-1)?.kind;
    if (kind === SyntaxKind.SlashToken || kind === SyntaxKind.SlashEqualsToken) {
      const reading = previous === SyntaxKind.CloseParenToken || previous === SyntaxKind.CloseBraceToken ? closed : slashAfter(out);
      if (strict && reading === "unknown") throw new Error(`a / at offset ${String(scanner.getTokenStart())} reads as a division or a regular expression only to a parser`);
      if (reading === "regex") kind = scanner.reScanSlashToken();
    } else if (kind === SyntaxKind.CloseBraceToken && templates.at(-1) === braces.length) {
      kind = scanner.reScanTemplateToken(false);
      if (kind === SyntaxKind.TemplateTail) templates.pop();
    } else if (kind === SyntaxKind.OpenBraceToken) {
      braces.push(braceKind(out, head));
    } else if (kind === SyntaxKind.CloseBraceToken) {
      closed = braces.pop() ?? "unknown";
    } else if (kind === SyntaxKind.TemplateHead) {
      templates.push(braces.length);
    } else if (kind === SyntaxKind.OpenParenToken) {
      const before = previous === SyntaxKind.AwaitKeyword && out.at(-2)?.kind === SyntaxKind.ForKeyword ? SyntaxKind.ForKeyword : previous;
      parens.push(before !== undefined && BLOCK_HEADS.has(before) && !isProperty(out, out.length - 1) ? before : undefined);
    } else if (kind === SyntaxKind.CloseParenToken) {
      head = parens.pop();
      closed = head !== undefined && STATEMENT_HEADS.has(head) ? "regex" : "divide";
    }
    if (strict && (kind === SyntaxKind.Unknown || scanner.isUnterminated())) throw new Error(`no token reads offset ${String(scanner.getTokenStart())}`);
    out.push({ kind, start: scanner.getTokenStart(), text: scanner.getTokenText(), value: scanner.getTokenValue() });
  }
  return out;
}

/** Whether the token at `i` is a property name (`a.in`, `a?.return`), whatever word it is. */
function isProperty(list: readonly Token[], i: number): boolean {
  const before = list[i - 1]?.kind;
  return before === SyntaxKind.DotToken || before === SyntaxKind.QuestionDotToken;
}

/** What a `/` after the last token of `list` (not a `)` or `}`) is. */
function slashAfter(list: readonly Token[]): After {
  const last = list.length - 1;
  const kind = list[last]?.kind;
  if (kind === undefined) return "regex";
  if (tokenIsIdentifierOrKeyword(kind) && isProperty(list, last)) return "divide";
  // `for (x of /re/)` against a name `of` divided: no parser, so not known.
  if (kind === SyntaxKind.OfKeyword) return "unknown";
  return endsExpression(kind) ? "divide" : "regex";
}

/** What a `/` after the `}` of a `{` opened after the last token of `list` is (`head`: of the last `(...)`). */
function braceKind(list: readonly Token[], head: SyntaxKind | undefined): After {
  const last = list.length - 1;
  const kind = list[last]?.kind;
  if (kind === undefined || kind === SyntaxKind.EqualsGreaterThanToken || BEFORE_BLOCK.has(kind)) return "regex";
  if (kind === SyntaxKind.CloseParenToken) return head !== undefined ? "regex" : "unknown";
  if (tokenIsIdentifierOrKeyword(kind)) return BEFORE_EXPRESSION.has(kind) && !isProperty(list, last) ? "divide" : "unknown";
  // Punctuation an expression follows (`(`, `,`, `=`, `?`, an operator): an object literal.
  const punctuation = kind >= SyntaxKind.FirstPunctuation && kind <= SyntaxKind.LastPunctuation;
  return punctuation && !NOT_BEFORE_OBJECT.has(kind) ? "divide" : "unknown";
}

/** Offset of the first `import(` or `import.meta` in `text` (comments between count as nothing), or -1. */
export function findDynamicImport(text: string): number {
  const list = tokens(text);
  for (let i = 0; i < list.length; i += 1) if (isDynamicImport(list, i)) return list[i]?.start ?? -1;
  return -1;
}

/** Whether the token at `i` starts an `import(` or an `import.meta`. */
function isDynamicImport(list: readonly Token[], i: number): boolean {
  const before = list[i - 1]?.kind;
  const next = list[i + 1]?.kind;
  return list[i]?.kind === SyntaxKind.ImportKeyword && before !== SyntaxKind.DotToken && before !== SyntaxKind.QuestionDotToken && (next === SyntaxKind.OpenParenToken || next === SyntaxKind.DotToken);
}

// ── Operators in recorded lambdas (ZN-M047, ZN-M048, ZN-M049) ──

/**
 * JavaScript operators a recorded lambda (a condition, a formula, a `uses` list) may not hold. A
 * lambda is run once on recording proxies, so an operator would act on the recording, not on record
 * values: `a && b` records only `b`, `a || b`, `a ?? b` and a ternary drop a branch, `!a` gives a
 * plain `false`, and comparisons compare objects. Methods say what is meant (`.and()`, `.or()`,
 * `.not()`, `.is()`, `.gt()`, `.plus()`).
 */
const RECORDING_OPERATORS: ReadonlyMap<SyntaxKind, string> = new Map([
  [SyntaxKind.AmpersandAmpersandToken, "&&"],
  [SyntaxKind.AmpersandAmpersandEqualsToken, "&&="],
  [SyntaxKind.BarBarToken, "||"],
  [SyntaxKind.BarBarEqualsToken, "||="],
  [SyntaxKind.QuestionQuestionToken, "??"],
  [SyntaxKind.QuestionQuestionEqualsToken, "??="],
  [SyntaxKind.QuestionToken, "?"],
  [SyntaxKind.ExclamationToken, "!"],
  [SyntaxKind.EqualsEqualsToken, "=="],
  [SyntaxKind.EqualsEqualsEqualsToken, "==="],
  [SyntaxKind.ExclamationEqualsToken, "!="],
  [SyntaxKind.ExclamationEqualsEqualsToken, "!=="],
  [SyntaxKind.LessThanToken, "<"],
  [SyntaxKind.LessThanEqualsToken, "<="],
  // The scanner reads `>=` as `>` then `=` (the parser rescans it); either way it is refused here.
  [SyntaxKind.GreaterThanToken, ">"],
  [SyntaxKind.GreaterThanEqualsToken, ">="],
]);

/** The first operator of `text` (a function's source) a recorded lambda may not hold, or `undefined`. */
export function findRecordingOperator(text: string): { readonly operator: string; readonly at: number } | undefined {
  const list = tokens(text);
  for (let i = 0; i < list.length; i += 1) {
    const t = list[i];
    const operator = t === undefined ? undefined : RECORDING_OPERATORS.get(t.kind);
    if (t === undefined || operator === undefined) continue;
    const next = list[i + 1];
    const joined = t.kind === SyntaxKind.GreaterThanToken && next?.kind === SyntaxKind.EqualsToken && next.start === t.start + 1;
    return { operator: joined ? ">=" : operator, at: t.start };
  }
  return undefined;
}

// ── Comments blanked in library text (SDK-4) ──

/** The line terminators JavaScript counts, `\r\n` as one: a line or a column depends on each. */
const LINE_BREAKS = /(\r\n|[\n\r\u2028\u2029])/;
/**
 * What may lie between two tokens: white space, line breaks and comments, nothing else. Each branch matches
 * one way only (a line comment runs to its line's end, a block comment to its first `*` + `/`), so a gap that
 * does not match fails in linear time instead of backtracking through every split of a run of slashes.
 */
const TRIVIA = /^(?:\s|\/\/[^\n\r\u2028\u2029]*(?![^\n\r\u2028\u2029])|\/\*(?:[^*]|\*(?!\/))*\*\/)*$/;

/**
 * `text` (JavaScript, such as an SDK library with its types stripped) with its comments blanked and the
 * white space at the end of each line dropped, so every token keeps its line and its column: a comment or
 * white space that ends a line goes, one before a token on its line becomes as many spaces, and every line
 * break stays (decisions 4 "Comments blanked in library text"). Tokens come from the TypeScript scanner in
 * the strict reading of `lex`, so `//` or `/*` inside a string, a template or a regular expression is text,
 * never a comment, and a `/` only a parser could read is refused rather than guessed; text between two
 * tokens that is not white space or a comment is refused too. The tests check every SDK library against
 * TypeScript's parser: the same syntax tree, each node on the same line and column.
 */
export function blankComments(text: string): string {
  let out = "";
  let at = 0;
  for (const token of lex(text, true)) {
    if (!text.startsWith(token.text, token.start)) throw new Error(`the token at offset ${String(token.start)} is not the text there`);
    out += gap(text, at, token.start, true) + token.text;
    at = token.start + token.text.length;
  }
  return out + gap(text, at, text.length, false);
}

/** The trivia from `start` to `end` of `text`: line breaks kept, the last line's part as spaces when a token follows. */
function gap(text: string, start: number, end: number, beforeToken: boolean): string {
  const trivia = text.slice(start, end);
  if (start > end || !TRIVIA.test(trivia)) throw new Error(`offset ${String(start)} holds text the scanner gave no token`);
  const parts = trivia.split(LINE_BREAKS);
  // Odd indexes are the line breaks; the last part is what stands before the token on its line.
  return parts.map((part, i) => (i % 2 === 1 ? part : i === parts.length - 1 && beforeToken ? " ".repeat(part.length) : "")).join("");
}

// ── Re-exports in bundled files | #928 ──

/**
 * A re-export: where it starts, and whether its braces are empty. Node's strip turns a type-only name in a
 * value re-export (`export { type A } from "./x.ts"`) into nothing, leaving `export {  } from "./x.ts"`.
 */
export interface Reexport {
  readonly at: number;
  readonly empty: boolean;
}

/**
 * In one pass over the tokens of `text` (a bundled file reads both): the offset of the first `import(` or
 * `import.meta` (-1 when none), and the first `export * from`, `export * as name from` or `export { ... }
 * from`.
 */
export function findLoads(text: string): { readonly dynamic: number; readonly reexport: Reexport | undefined } {
  const list = tokens(text);
  let dynamic = -1;
  let reexport: Reexport | undefined;
  for (let i = 0; i < list.length && (dynamic < 0 || reexport === undefined); i += 1) {
    if (dynamic < 0 && isDynamicImport(list, i)) dynamic = list[i]?.start ?? -1;
    if (reexport === undefined) reexport = reexportAt(list, i);
  }
  return { dynamic, reexport };
}

/** The re-export the token at `i` starts, or `undefined`. */
function reexportAt(list: readonly Token[], i: number): Reexport | undefined {
  const t = list[i];
  if (t?.kind !== SyntaxKind.ExportKeyword || isProperty(list, i)) return undefined;
  const next = list[i + 1]?.kind;
  if (next === SyntaxKind.AsteriskToken) return { at: t.start, empty: false };
  if (next !== SyntaxKind.OpenBraceToken) return undefined;
  let close = i + 2;
  while (close < list.length && list[close]?.kind !== SyntaxKind.CloseBraceToken) close += 1;
  if (list[close + 1]?.kind !== SyntaxKind.FromKeyword || list[close + 2]?.kind !== SyntaxKind.StringLiteral) return undefined;
  return { at: t.start, empty: close === i + 2 };
}
