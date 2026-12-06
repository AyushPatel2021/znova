// Token scans of module and logic files with the TypeScript scanner (the `typescript` package the
// workspace already uses), so text in strings, comments, template literals and regular expressions
// mostly never counts, and `import/**/(` or `import\n.meta` is still caught. A scanner sees tokens, not
// grammar: a `/` starts a regular expression unless the token before it ends an expression, and a `}`
// closes a template substitution when one is open at that brace depth (`lex`). That reading is a
// heuristic, and these scans are early, readable refusals only, never the guard itself:
// - `findDynamicImport`: logic and tests load nothing at run time and have no module URL
//   (docs/decisions.md section 2.2); the runtime has no module loader either.
// - `findServerUse`: computes run in the browser too, where server-only code is missing; the bundle
//   evaluated in QuickJS has no server code bound either.
// - `findRecordingOperator`: recorded lambdas are then parsed by `grammar.ts`, which refuses every form
//   outside its grammar.
// The check that must be exact (today, always and never keep the SDK's meaning, ZN-M092) reads the
// real syntax tree instead (`shadow.ts`).

import { createScanner, SyntaxKind, tokenIsIdentifierOrKeyword } from "typescript/unstable/ast";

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
 * cannot be told apart without a parser is read as a division.
 */
function lex(text: string): Token[] {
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
    const previous = out.at(-1)?.kind;
    if (kind === SyntaxKind.SlashToken || kind === SyntaxKind.SlashEqualsToken) {
      const reading = previous === SyntaxKind.CloseParenToken || previous === SyntaxKind.CloseBraceToken ? closed : slashAfter(out);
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
  for (let i = 0; i < list.length; i += 1) {
    const t = list[i];
    const before = list[i - 1]?.kind;
    const next = list[i + 1]?.kind;
    if (t?.kind === SyntaxKind.ImportKeyword && before !== SyntaxKind.DotToken && before !== SyntaxKind.QuestionDotToken && (next === SyntaxKind.OpenParenToken || next === SyntaxKind.DotToken)) {
      return t.start;
    }
  }
  return -1;
}

// ── Compute purity (ZN-M051) ──

const OPEN: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.OpenBraceToken, SyntaxKind.OpenParenToken, SyntaxKind.OpenBracketToken, SyntaxKind.TemplateHead]);
const CLOSE: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.CloseBraceToken, SyntaxKind.CloseParenToken, SyntaxKind.CloseBracketToken, SyntaxKind.TemplateTail]);
const DECLARES: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.FunctionKeyword, SyntaxKind.ConstKeyword, SyntaxKind.LetKeyword, SyntaxKind.VarKeyword, SyntaxKind.ClassKeyword]);

/** Index of the token closing the bracket opened at `open`. */
function closing(list: readonly Token[], open: number): number {
  let depth = 0;
  for (let i = open; i < list.length; i += 1) {
    const kind = list[i]?.kind;
    if (kind !== undefined && OPEN.has(kind)) depth += 1;
    else if (kind !== undefined && CLOSE.has(kind)) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return list.length - 1;
}

/**
 * The first name a `computes: { ... }` section of a model file uses that reaches server-only code:
 * one of `server` (imported from `lib/*.server.ts`), or a top-level name of the file whose declaration
 * uses one, however many declarations away. Computes also run in the browser, which never has the
 * server-only code. `undefined` when the computes are pure.
 */
export function findServerUse(text: string, server: ReadonlySet<string>): { readonly name: string; readonly at: number } | undefined {
  if (server.size === 0) return undefined;
  const list = tokens(text);
  // Top-level declarations: each spans from its keyword to the next top-level declaration.
  const decls: { name: string; from: number; to: number }[] = [];
  let depth = 0;
  for (let i = 0; i < list.length; i += 1) {
    const kind = list[i]?.kind;
    if (kind === undefined) continue;
    if (depth === 0 && DECLARES.has(kind) && list[i + 1]?.kind === SyntaxKind.Identifier) {
      const last = decls.at(-1);
      if (last !== undefined) last.to = i;
      decls.push({ name: list[i + 1]?.text ?? "", from: i, to: list.length });
    }
    if (OPEN.has(kind)) depth += 1;
    else if (CLOSE.has(kind)) depth -= 1;
  }
  const tainted = new Set(server);
  for (let changed = true; changed; ) {
    changed = false;
    for (const d of decls) {
      if (tainted.has(d.name)) continue;
      if (list.slice(d.from + 2, d.to).some((t) => t.kind === SyntaxKind.Identifier && tainted.has(t.text))) {
        tainted.add(d.name);
        changed = true;
      }
    }
  }
  for (let i = 0; i + 2 < list.length; i += 1) {
    const [name, colon, brace] = [list[i], list[i + 1], list[i + 2]];
    if (name?.text !== "computes" || colon?.kind !== SyntaxKind.ColonToken || brace?.kind !== SyntaxKind.OpenBraceToken) continue;
    const end = closing(list, i + 2);
    for (let j = i + 3; j < end; j += 1) {
      const t = list[j];
      if (t?.kind !== SyntaxKind.Identifier || !tainted.has(t.text)) continue;
      const before = list[j - 1]?.kind;
      // `o.lookup` is a property, and so is a key `{ lookup: ... }`; a shorthand `{ lookup }` is a use.
      if (before === SyntaxKind.DotToken || before === SyntaxKind.QuestionDotToken) continue;
      if (list[j + 1]?.kind === SyntaxKind.ColonToken && (before === SyntaxKind.OpenBraceToken || before === SyntaxKind.CommaToken)) continue;
      return { name: t.text, at: t.start };
    }
  }
  return undefined;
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
