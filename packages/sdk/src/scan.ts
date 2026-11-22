// Finds `import(...)` and `import.meta` in a stripped logic file with the TypeScript scanner (the
// `typescript` package the workspace already uses), so text in strings, comments, template literals and
// regular expressions never counts, and `import/**/(` or `import\n.meta` is still caught. Logic loads
// nothing at run time and has no module URL (docs/decisions.md section 2.2); the runtime has no module
// loader either, so this is the build's early, readable refusal, not the only guard.
//
// A scanner sees tokens, not grammar, so two places need the usual lexer context: a `/` starts a regular
// expression unless the token before it ends an expression, and a `}` closes a template substitution
// when one is open at that brace depth. Any name or keyword ends an expression (the scanner returns
// keywords for words such as `type`, `of` or `number` that logic uses as variable names) except the
// keywords an expression follows (`return`, `typeof`, ...). A `/` after `)` or `}` is read as division:
// a regular expression right after an `if (...)` or a block is the one form read wrongly, and it can
// only hide an import behind a quote inside that expression.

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

/** Offset of the first `import(` or `import.meta` in `text` (comments between count as nothing), or -1. */
export function findDynamicImport(text: string): number {
  const scanner = createScanner(true, undefined, text);
  /** Brace depths at which an open template substitution `${` resumes its template. */
  const templates: number[] = [];
  let depth = 0;
  let previous: SyntaxKind | undefined;
  for (let kind = scanner.scan(); kind !== SyntaxKind.EndOfFile; kind = scanner.scan()) {
    if ((kind === SyntaxKind.SlashToken || kind === SyntaxKind.SlashEqualsToken) && !endsExpression(previous)) {
      kind = scanner.reScanSlashToken();
    } else if (kind === SyntaxKind.CloseBraceToken && templates.at(-1) === depth) {
      kind = scanner.reScanTemplateToken(false);
      if (kind === SyntaxKind.TemplateTail) templates.pop();
    } else if (kind === SyntaxKind.OpenBraceToken) {
      depth += 1;
    } else if (kind === SyntaxKind.CloseBraceToken) {
      depth -= 1;
    } else if (kind === SyntaxKind.TemplateHead) {
      templates.push(depth);
    } else if (kind === SyntaxKind.ImportKeyword && previous !== SyntaxKind.DotToken && previous !== SyntaxKind.QuestionDotToken) {
      const next = scanner.lookAhead(() => scanner.scan());
      if (next === SyntaxKind.OpenParenToken || next === SyntaxKind.DotToken) return scanner.getTokenStart();
    }
    previous = kind;
  }
  return -1;
}
