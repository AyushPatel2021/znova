// The grammar of a recorded lambda (ZN-M092; decisions 4 "Module authoring"). A condition, a formula,
// a `uses` list and a lambda handed to `.any()` or `.sum()` are recorded at build time: a helper they
// call, or a branch they take, would stand for part of the rule only, and module code could act on the
// recorder. Their source (`Function.prototype.toString`) is parsed here against a strict grammar, and
// anything the grammar does not name is refused, so a form nobody thought of is refused too. The parse
// is the recording: `interpret.ts` builds the rule from it, and the lambda itself is never called.
//
//   lambda    = "(" [name {"," name} [","]] ")" "=>" body | name "=>" body
//             | "function" [name] "(" params ")" block | name "(" params ")" block   (top level only)
//               (a function's own name is bound as a value: never called, never today, always or never)
//   body      = expr | block
//   block     = "{" {"const" name "=" expr [";"]} "return" expr [";"] "}"
//   expr      = literal | "-" number | "[" [expr {"," expr} [","]] "]" | "(" expr ")" postfix
//             | name postfix                        (a parameter or an earlier const of this lambda)
//             | free "(" ")" [shift]                (today, always, never: the SDK functions)
//   postfix   = {"." field | "?." field (on the first name only) | "." method "(" args ")"}
//   args      = [expr {"," expr} [","]] | lambda    (a lambda only for .any() and .sum(): own parameter,
//                                                  the outer values and `me` seen, never an outer path)
//   shift     = "." ("plus" | "minus") "(" number "," string [","] ")"   (on today() only)
//   literal   = string | number | bigint | true | false | null           (no template; a number is
//                                                  finite, an integer one at most 2^53 - 1
//                                                  (Number.MAX_SAFE_INTEGER): else a bigint)
//
// A field is a snake_case name (never `constructor` or `prototype`, nor a name in `grammar.members`,
// which the recorded value answers itself: ZN-M093 for a formula); a method is a builder method of the
// recording (`grammar.methods`), and after a call only methods follow. No other operator, no object
// literal, spread, element access, template, `new`, `this`, `typeof`, `in`, `instanceof`, `let`, `var`,
// assignment, statement, nested function or class is part of it. Parameters and `const` names are
// plain names, never patterns, defaults or rest, never redeclared, and never `today`, `always`,
// `never` or a global (`undefined`, `globalThis`, `eval`, `arguments`, `Symbol`, ...). A free name is one
// of `grammar.free` only when called; the SDK cannot see which function it resolves to, so what the SDK
// functions return is branded (`condition.ts`) and anything else is refused where it is used.

import { createScanner, SyntaxKind, tokenIsIdentifierOrKeyword } from "typescript/unstable/ast";

import type { Code } from "./errors.ts";

/** What one kind of recorded lambda may hold beyond paths and literals. */
export interface RecordingGrammar {
  /** Builder methods a chain from a parameter, or from what one returned, may call. */
  readonly methods: ReadonlySet<string>;
  /** Of `methods`, those whose one argument is a lambda (`.any()`, `.sum()`), checked with one parameter. */
  readonly lambdas: ReadonlySet<string>;
  /** SDK functions called with no arguments (`today`, `always`, `never`). */
  readonly free: ReadonlySet<string>;
  /** Of `free`, those whose result takes one `.plus` or `.minus(<number>, <string>)`. */
  readonly shifted: ReadonlySet<string>;
  /** How many parameters the recorder hands the lambda. */
  readonly params: number;
  /** Names a field step may not have, because the recorded value answers them itself, refused with `code`. */
  readonly members?: { readonly names: ReadonlySet<string>; readonly code: Code; readonly fix: string };
}

/** What a recorded lambda holds outside the grammar, and where. */
export interface Refusal {
  readonly what: string;
  readonly at: number;
  /** A code of its own (a field named like a member); ZN-M092 when absent. */
  readonly code?: Code;
}

/** The longest recorded lambda source, in UTF-16 units (rule 18): checked before any scan reads it. */
export const MAX_LAMBDA_SOURCE = 65_536;
/** The most tokens one recorded lambda's source may hold (rule 18): far above any rule, refused above. */
export const MAX_LAMBDA_TOKENS = 4096;
/** The deepest nesting of brackets, arguments and lambdas one recorded lambda may hold (rule 18). */
export const MAX_LAMBDA_DEPTH = 32;

/** The SDK functions and globals a parameter or a `const` may not be named. */
const UNBINDABLE: ReadonlySet<string> = new Set(["today", "always", "never", "undefined", "globalThis", "eval", "arguments", "Symbol", "NaN", "Infinity", "Function", "Object", "Reflect", "Proxy"]);
/** Contextual keywords that are not plain names inside a recorded lambda. */
const NOT_NAMES: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.AsyncKeyword, SyntaxKind.AwaitKeyword, SyntaxKind.YieldKeyword]);
/** A field step: snake_case, as model fields and system columns are. */
const FIELD = /^[a-z][a-z0-9_]*$/;
/** Snake_case names that reach the JavaScript object model, not a field. */
const NOT_FIELDS: ReadonlySet<string> = new Set(["constructor", "prototype"]);
const SHIFTS: ReadonlySet<string> = new Set(["plus", "minus"]);
const LITERALS: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.StringLiteral, SyntaxKind.NumericLiteral, SyntaxKind.BigIntLiteral, SyntaxKind.TrueKeyword, SyntaxKind.FalseKeyword, SyntaxKind.NullKeyword]);
const NUMBERS: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.NumericLiteral, SyntaxKind.BigIntLiteral]);
/**
 * JavaScript's WhiteSpace (tab, vertical tab, form feed, space, no-break space, U+FEFF and the Zs
 * spaces) and the line terminators U+2028 and U+2029, which the scanner reads as whitespace.
 */
const JS_WHITESPACE = /^[\t\v\f\uFEFF\p{Zs}\u2028\u2029]+$/u;
/** JavaScript's LineTerminator. */
const LINE_TERMINATOR = /[\n\r\u2028\u2029]/u;
const TEMPLATES: ReadonlySet<SyntaxKind> = new Set([SyntaxKind.NoSubstitutionTemplateLiteral, SyntaxKind.TemplateHead]);

/**
 * What an expression stands for: a path of the recording (fields read, methods called), the caller's
 * context (`me`, a condition's second parameter: read like a path, and seen inside `.any()`), what a
 * builder method returned (only methods follow), a value (a literal, a list, an SDK function's result:
 * nothing follows), or the function's own name (never used).
 */
type Kind = "path" | "context" | "built" | "value" | "self";

/** A literal of the source, cooked: escapes resolved, numbers as JavaScript reads them. */
export type LiteralValue = string | number | bigint | boolean | null;

/**
 * The parse of a recorded lambda: all the recorder needs to build the rule without running any of the
 * module's code (`interpret.ts`).
 */
export type Expr =
  | { readonly type: "literal"; readonly value: LiteralValue }
  | { readonly type: "list"; readonly items: readonly Expr[] }
  /** A parameter or an earlier `const` of the same lambda. */
  | { readonly type: "name"; readonly name: string }
  | { readonly type: "read"; readonly of: Expr; readonly field: string }
  | { readonly type: "call"; readonly of: Expr; readonly method: string; readonly args: readonly Expr[] }
  /** The argument of `.any()` or `.sum()`. */
  | { readonly type: "lambda"; readonly lambda: Lambda }
  /** `today()`, `always()` or `never()`: always the SDK's own, whatever the name resolves to in the module. */
  | { readonly type: "free"; readonly name: string; readonly shift?: Shift };

/** `today().minus(30, "days")`: the method and its two literal arguments. */
export interface Shift {
  readonly method: string;
  readonly count: LiteralValue;
  readonly unit: LiteralValue;
}

/** A `const` of a lambda's block. */
export interface Const {
  readonly name: string;
  readonly value: Expr;
}

/** A parsed lambda: its parameter names, its `const`s in order, and what it returns. */
export interface Lambda {
  readonly params: readonly string[];
  readonly consts: readonly Const[];
  readonly result: Expr;
}

interface Body {
  readonly consts: readonly Const[];
  readonly result: Expr;
}

/** An expression and what it stands for. */
interface Parsed {
  readonly expr: Expr;
  readonly kind: Kind;
}

interface Token {
  readonly kind: SyntaxKind;
  readonly start: number;
  readonly text: string;
  /** The cooked text: an identifier's name with escapes resolved. */
  readonly value: string;
  /** A line break comes before it. */
  readonly line: boolean;
}

class Refused extends Error {
  readonly at: number;
  readonly code: Code | undefined;

  constructor(what: string, at: number, code?: Code) {
    super(what);
    this.at = at;
    this.code = code;
  }
}

/**
 * The first thing in `text` (a recorded lambda's source) outside the grammar, or `undefined` when all
 * of it is inside. Fail closed: a source that does not scan or parse is refused.
 */
export function checkRecordedLambda(text: string, grammar: RecordingGrammar): Refusal | undefined {
  const parsed = parseRecordedLambda(text, grammar);
  return "refused" in parsed ? parsed.refused : undefined;
}

/**
 * The parse of `text` (a recorded lambda's source), or the first thing in it outside the grammar. Fail
 * closed: a source that does not scan or parse is refused.
 */
export function parseRecordedLambda(text: string, grammar: RecordingGrammar): { readonly lambda: Lambda } | { readonly refused: Refusal } {
  if (text.length > MAX_LAMBDA_SOURCE) return { refused: tooLong() };
  try {
    const parser = new Parser(lex(text), text.length);
    const lambda = parser.lambda(grammar, true);
    parser.end();
    return { lambda };
  } catch (error) {
    if (error instanceof Refused) return { refused: error.code === undefined ? { what: error.message, at: error.at } : { what: error.message, at: error.at, code: error.code } };
    return { refused: { what: "a source the recorder cannot read", at: 0 } };
  }
}

/**
 * The tokens of `text`. Trivia is scanned, not skipped, so only what JavaScript also reads as trivia
 * passes: whitespace JavaScript knows, line terminators and comments. The scanner also takes merge
 * conflict markers and characters such as U+200B as trivia, passes over U+0085 and U+2028 without a
 * token, and reads a `#!` line as an unknown token, none of which JavaScript reads that way: every
 * character must be inside a token or trivia JavaScript knows, so the parser never reads a source
 * JavaScript would read otherwise.
 */
function lex(text: string): Token[] {
  const scanner = createScanner(false, undefined, text);
  const out: Token[] = [];
  let line = false;
  let end = 0;
  for (let kind = scanner.scan(); ; kind = scanner.scan()) {
    const start = scanner.getTokenStart();
    // What the scanner passed over without a token: only U+2028 and U+2029, read as line breaks.
    const skipped = text.slice(end, start);
    if (skipped !== "") {
      if (!/^[\u2028\u2029]+$/u.test(skipped)) throw new Refused("a character JavaScript does not read as whitespace (such as U+0085)", end);
      line = true;
    }
    if (kind === SyntaxKind.EndOfFile) break;
    const raw = scanner.getTokenText();
    end = scanner.getTokenEnd();
    if (kind === SyntaxKind.NewLineTrivia) {
      line = true;
      continue;
    }
    if (kind === SyntaxKind.WhitespaceTrivia) {
      if (!JS_WHITESPACE.test(raw)) throw new Refused("a character JavaScript does not read as whitespace (such as U+200B or U+0085)", start);
      if (LINE_TERMINATOR.test(raw)) line = true;
      continue;
    }
    if (kind === SyntaxKind.SingleLineCommentTrivia || kind === SyntaxKind.MultiLineCommentTrivia) {
      if (scanner.isUnterminated()) throw new Refused("an unterminated comment", start);
      if (LINE_TERMINATOR.test(raw)) line = true;
      continue;
    }
    if (kind === SyntaxKind.ConflictMarkerTrivia) throw new Refused("a merge conflict marker", start);
    // Any other trivia (a non-text marker) and what the scanner cannot read (a `#!` line, a stray `#`).
    if (kind <= SyntaxKind.LastTriviaToken || kind === SyntaxKind.NonTextFileMarkerTrivia) throw new Refused(`${JSON.stringify(raw.slice(0, 16))}, which the recorder cannot read`, start);
    // A template is refused at its first token: its parts scan only in a parser's context.
    if (TEMPLATES.has(kind)) throw new Refused("a template literal", start);
    // A token that reads nothing (a `#` at the end) would be scanned again and again.
    if (raw.length === 0) throw new Refused("a character the recorder cannot read", start);
    if (scanner.isUnterminated()) throw new Refused("an unterminated literal", start);
    if (out.length === MAX_LAMBDA_TOKENS) throw new Refused(`more than ${MAX_LAMBDA_TOKENS} tokens`, start);
    out.push({ kind, start, text: raw, value: scanner.getTokenValue(), line });
    line = false;
  }
  return out;
}

/** A recursive-descent parser of exactly the grammar above: it accepts and builds the tree, or refuses. */
class Parser {
  private i = 0;
  private depth = 0;
  private readonly list: readonly Token[];
  private readonly length: number;

  constructor(list: readonly Token[], length: number) {
    this.list = list;
    this.length = length;
  }

  /** One lambda; `top` also takes a method's own source (`where(o) { ... }`). */
  lambda(grammar: RecordingGrammar, top: boolean, seen: ReadonlyMap<string, Kind> = new Map()): Lambda {
    this.enter();
    // A nested lambda sees the outer values and context (`me`, a const holding a literal), never an
    // outer path: its paths are read from the related row.
    const scope = new Map<string, Kind>(seen);
    const params: string[] = [];
    const first = this.peek();
    let body: Body;
    if (first?.kind === SyntaxKind.FunctionKeyword) {
      this.i += 1;
      if (this.peek()?.kind === SyntaxKind.AsteriskToken) this.fail("a generator function");
      // Its own name binds the function itself inside it: bound so that any use of it is refused, and
      // a function named today, always or never is refused like any other binding of those names.
      if (this.isName(0)) {
        this.bind(scope, this.i, "self");
        this.i += 1;
      }
      this.params(scope, grammar, params);
      body = this.block(scope, grammar);
    } else if (first?.kind === SyntaxKind.OpenParenToken) {
      this.params(scope, grammar, params);
      this.expect(SyntaxKind.EqualsGreaterThanToken);
      body = this.body(scope, grammar);
    } else if (this.isName(0) && this.peek(1)?.kind === SyntaxKind.EqualsGreaterThanToken) {
      params.push(this.param(scope, grammar, 1));
      this.i += 1;
      body = this.body(scope, grammar);
    } else if (top && this.isName(0) && this.peek(1)?.kind === SyntaxKind.OpenParenToken) {
      this.i += 1;
      this.params(scope, grammar, params);
      body = this.block(scope, grammar);
    } else {
      this.fail("a source that is not one function expression");
    }
    this.depth -= 1;
    return { params, consts: body.consts, result: body.result };
  }

  /** Nothing follows the lambda. */
  end(): void {
    if (this.i < this.list.length) this.fail(this.describe());
  }

  private params(scope: Map<string, Kind>, grammar: RecordingGrammar, into: string[]): void {
    this.expect(SyntaxKind.OpenParenToken);
    for (let count = 1; this.peek()?.kind !== SyntaxKind.CloseParenToken; count += 1) {
      into.push(this.param(scope, grammar, count));
      if (this.peek()?.kind === SyntaxKind.CommaToken) this.i += 1;
      else if (this.peek()?.kind !== SyntaxKind.CloseParenToken) this.fail(this.describe("in a parameter list, which takes plain names only"));
    }
    this.i += 1;
  }

  /** Parameter number `count`: a plain name, at most `grammar.params` of them. */
  private param(scope: Map<string, Kind>, grammar: RecordingGrammar, count: number): string {
    if (!this.isName(0)) this.fail(this.describe("where a parameter is a plain name (no pattern, default or rest)"));
    if (count > grammar.params) this.fail(`more than ${grammar.params} parameter${grammar.params === 1 ? "" : "s"}`);
    const name = this.bind(scope, this.i, count === 1 ? "path" : "context");
    this.i += 1;
    return name;
  }

  /** Binds the name at token `at` (checked to be a plain name) to `kind`. */
  private bind(scope: Map<string, Kind>, at: number, kind: Kind): string {
    const t = this.list[at];
    const name = t?.value ?? "";
    const fail = (what: string): never => {
      throw new Refused(what, t?.start ?? 0);
    };
    if (UNBINDABLE.has(name)) fail(`a binding named ${name}, the name of an SDK function or a global`);
    if (scope.has(name)) fail(`${name} bound twice`);
    scope.set(name, kind);
    return name;
  }

  private body(scope: Map<string, Kind>, grammar: RecordingGrammar): Body {
    if (this.peek()?.kind === SyntaxKind.OpenBraceToken) return this.block(scope, grammar);
    return { consts: [], result: this.expr(scope, grammar).expr };
  }

  /** `{ const a = ...; return ...; }`: `const` declarations of one name each, then one `return`. */
  private block(scope: Map<string, Kind>, grammar: RecordingGrammar): Body {
    this.expect(SyntaxKind.OpenBraceToken);
    const consts: Const[] = [];
    for (;;) {
      const t = this.peek();
      if (t?.kind === SyntaxKind.ConstKeyword) {
        this.i += 1;
        const at = this.i;
        if (!this.isName(0)) this.fail(this.describe("where a const binds a plain name (no pattern)"));
        this.i += 1;
        this.expect(SyntaxKind.EqualsToken);
        // Bound after its value, so the value cannot name it.
        const value = this.expr(scope, grammar);
        consts.push({ name: this.bind(scope, at, value.kind), value: value.expr });
        this.semicolon();
      } else if (t?.kind === SyntaxKind.ReturnKeyword) {
        this.i += 1;
        // `return` then a line break returns nothing: the value after it is never evaluated.
        if (this.peek()?.line === true) this.fail("a return followed by a line break, which returns nothing");
        const result = this.expr(scope, grammar).expr;
        this.semicolon();
        this.expect(SyntaxKind.CloseBraceToken);
        return { consts, result };
      } else {
        this.fail(this.describe("where a block holds only const declarations and one return"));
      }
    }
  }

  private semicolon(): void {
    if (this.peek()?.kind === SyntaxKind.SemicolonToken) this.i += 1;
  }

  private expr(scope: Map<string, Kind>, grammar: RecordingGrammar): Parsed {
    this.enter();
    const parsed = this.primary(scope, grammar);
    this.depth -= 1;
    return parsed;
  }

  private primary(scope: Map<string, Kind>, grammar: RecordingGrammar): Parsed {
    const t = this.peek();
    if (t === undefined) this.fail("the end of the source where a value was expected");
    if (LITERALS.has(t.kind)) {
      this.i += 1;
      return this.nothingFollows({ type: "literal", value: literal(t, false) }, "a literal");
    }
    if (t.kind === SyntaxKind.MinusToken && NUMBERS.has(this.peek(1)?.kind ?? SyntaxKind.Unknown)) {
      const number = this.peek(1) as Token;
      this.i += 2;
      return this.nothingFollows({ type: "literal", value: literal(number, true) }, "a literal");
    }
    if (t.kind === SyntaxKind.OpenBracketToken) {
      this.i += 1;
      const items: Expr[] = [];
      while (this.peek()?.kind !== SyntaxKind.CloseBracketToken) {
        if (this.peek()?.kind === SyntaxKind.CommaToken) this.fail("a hole in a list");
        items.push(this.expr(scope, grammar).expr);
        if (this.peek()?.kind === SyntaxKind.CommaToken) this.i += 1;
        else if (this.peek()?.kind !== SyntaxKind.CloseBracketToken) this.fail(this.describe("in a list"));
      }
      this.i += 1;
      return this.nothingFollows({ type: "list", items }, "a list");
    }
    if (t.kind === SyntaxKind.OpenParenToken) {
      this.i += 1;
      const inner = this.expr(scope, grammar);
      this.expect(SyntaxKind.CloseParenToken);
      return inner.kind === "value" ? this.nothingFollows(inner.expr, "a value") : this.postfix(inner, scope, grammar, false);
    }
    if (!this.isName(0)) this.fail(this.describe());
    const name = t.value;
    const bound = scope.get(name);
    if (bound === "self") this.fail(`${name}, the function's own name`);
    if (bound !== undefined) {
      this.i += 1;
      const expr: Expr = { type: "name", name };
      return bound === "value" ? this.nothingFollows(expr, `${name}, which holds a value,`) : this.postfix({ expr, kind: bound }, scope, grammar, true);
    }
    if (this.peek(1)?.kind !== SyntaxKind.OpenParenToken) this.fail(`the name ${name}, which is not a parameter, a const of this lambda or an SDK function`);
    if (!grammar.free.has(name)) this.fail(`a call of ${name}(), which is not a builder method or an SDK function`);
    this.i += 2;
    if (this.peek()?.kind !== SyntaxKind.CloseParenToken) this.fail(`${name}() with arguments: it takes none`);
    this.i += 1;
    if (grammar.shifted.has(name) && this.peek()?.kind === SyntaxKind.DotToken && SHIFTS.has(this.peek(1)?.value ?? "") && this.peek(2)?.kind === SyntaxKind.OpenParenToken) {
      const method = this.peek(1)?.value ?? "";
      this.i += 3;
      const count = this.peek();
      const unit = this.peek(2);
      if (count?.kind !== SyntaxKind.NumericLiteral || this.peek(1)?.kind !== SyntaxKind.CommaToken || unit?.kind !== SyntaxKind.StringLiteral) {
        this.fail(`${name}().${method}() with arguments other than a number and a unit: ${name}().${method}(30, "days")`);
      }
      this.i += 3;
      if (this.peek()?.kind === SyntaxKind.CommaToken) this.i += 1;
      this.expect(SyntaxKind.CloseParenToken);
      return this.nothingFollows({ type: "free", name, shift: { method, count: literal(count, false), unit: literal(unit, false) } }, `what ${name}() returns`);
    }
    return this.nothingFollows({ type: "free", name }, `what ${name}() returns`);
  }

  /** Field reads and builder method calls after a path (`first`: right after its name). */
  private postfix(start: Parsed, scope: Map<string, Kind>, grammar: RecordingGrammar, first: boolean): Parsed {
    let { expr, kind } = start;
    for (let head = first; ; head = false) {
      const t = this.peek();
      const optional = t?.kind === SyntaxKind.QuestionDotToken;
      if (t?.kind === SyntaxKind.DotToken || optional) {
        const step = this.peek(1);
        if (step === undefined || !tokenIsIdentifierOrKeyword(step.kind)) this.fail(optional ? "?.( or ?.[ (an optional call or element access)" : this.describe("after a dot", 1));
        if (this.peek(2)?.kind === SyntaxKind.OpenParenToken) {
          if (optional) this.fail(`an optional call ?.${step.value}()`);
          if (!grammar.methods.has(step.value)) this.fail(`a call of .${step.value}(), which is not a builder method`);
          this.i += 3;
          expr = { type: "call", of: expr, method: step.value, args: this.args(step.value, scope, grammar) };
          kind = "built";
          continue;
        }
        const readable = kind === "path" || kind === "context";
        if (optional && (!head || !readable)) this.fail("an optional chain ?. after the first name");
        if (!readable) this.fail(`.${step.value} read on what a builder method returned: only its methods follow`);
        const members = grammar.members;
        if (members?.names.has(step.value) === true) {
          throw new Refused(`the field ${step.value}, a name a recorded value answers itself (.${step.value} is never a field)`, step.start, members.code);
        }
        if (!FIELD.test(step.value) || NOT_FIELDS.has(step.value)) this.fail(`.${step.value}, which is not a field name`);
        this.i += 2;
        expr = { type: "read", of: expr, field: step.value };
        continue;
      }
      this.noCallOrIndex(t);
      return { expr, kind };
    }
  }

  private args(method: string, scope: Map<string, Kind>, grammar: RecordingGrammar): Expr[] {
    if (grammar.lambdas.has(method)) {
      const t = this.peek();
      const inline = t?.kind === SyntaxKind.FunctionKeyword || t?.kind === SyntaxKind.OpenParenToken || (this.isName(0) && this.peek(1)?.kind === SyntaxKind.EqualsGreaterThanToken);
      if (!inline) this.fail(`${this.describe()} as the argument of .${method}(), which takes a lambda written inline`);
      // The lambda sees the outer values and context only: an outer path is a recording of another record.
      const seen = new Map([...scope].filter(([, kind]) => kind === "value" || kind === "context"));
      const lambda = this.lambda({ ...grammar, params: 1 }, false, seen);
      if (this.peek()?.kind === SyntaxKind.CommaToken) this.i += 1;
      this.expect(SyntaxKind.CloseParenToken);
      return [{ type: "lambda", lambda }];
    }
    const args: Expr[] = [];
    while (this.peek()?.kind !== SyntaxKind.CloseParenToken) {
      if (this.peek()?.kind === SyntaxKind.DotDotDotToken) this.fail("a spread ...");
      args.push(this.expr(scope, grammar).expr);
      if (this.peek()?.kind === SyntaxKind.CommaToken) this.i += 1;
      else if (this.peek()?.kind !== SyntaxKind.CloseParenToken) this.fail(this.describe(`in the arguments of .${method}()`));
    }
    this.i += 1;
    return args;
  }

  /** After a literal, a list or an SDK function's result: no member, call, element access or template. */
  private nothingFollows(expr: Expr, what: string): Parsed {
    const t = this.peek();
    if (t?.kind === SyntaxKind.DotToken || t?.kind === SyntaxKind.QuestionDotToken) this.fail(`a member of ${what}`);
    this.noCallOrIndex(t);
    return { expr, kind: "value" };
  }

  private noCallOrIndex(t: Token | undefined): void {
    if (t?.kind === SyntaxKind.OpenParenToken) this.fail("a call of a computed function");
    if (t?.kind === SyntaxKind.OpenBracketToken) this.fail("an element access [...]");
    if (t !== undefined && TEMPLATES.has(t.kind)) this.fail("a tagged template");
  }

  private enter(): void {
    this.depth += 1;
    if (this.depth > MAX_LAMBDA_DEPTH) this.fail(`nesting deeper than ${MAX_LAMBDA_DEPTH}`);
  }

  private peek(ahead = 0): Token | undefined {
    return this.list[this.i + ahead];
  }

  /** Whether the token `ahead` is a plain name: an identifier or a contextual keyword used as one. */
  private isName(ahead: number): boolean {
    const kind = this.peek(ahead)?.kind;
    if (kind === undefined) return false;
    if (kind === SyntaxKind.Identifier) return true;
    return tokenIsIdentifierOrKeyword(kind) && kind > SyntaxKind.LastFutureReservedWord && !NOT_NAMES.has(kind);
  }

  private expect(kind: SyntaxKind): void {
    if (this.peek()?.kind !== kind) this.fail(this.describe());
    this.i += 1;
  }

  /** The token `ahead` as a refusal names it. */
  private describe(where?: string, ahead = 0): string {
    const t = this.peek(ahead);
    const what = t === undefined ? "the end of the source" : TEMPLATES.has(t.kind) ? "a template literal" : `\`${t.text}\``;
    return where === undefined ? what : `${what} ${where}`;
  }

  private fail(what: string): never {
    throw new Refused(what, this.peek()?.start ?? this.length);
  }
}

/** The refusal of a source longer than `MAX_LAMBDA_SOURCE`. */
export function tooLong(): Refusal {
  return { what: `a source longer than ${MAX_LAMBDA_SOURCE} characters`, at: MAX_LAMBDA_SOURCE };
}

/** The value of a literal token as JavaScript reads it (`negative`: after a `-`). */
function literal(t: Token, negative: boolean): LiteralValue {
  switch (t.kind) {
    case SyntaxKind.StringLiteral:
      return t.value;
    case SyntaxKind.NumericLiteral: {
      // A legacy octal (`010`) reads differently in sloppy code and is a syntax error in modules.
      if (/^0[0-9_]/.test(t.text)) throw new Refused("a legacy octal literal", t.start);
      const value = Number(t.value);
      // Never a number JavaScript would round or overflow unseen (rule 18).
      if (!Number.isFinite(value)) throw new Refused(`the number ${t.text}, which is not finite: write a decimal as a string ("1e400" is too large for a number)`, t.start);
      if (Number.isInteger(value) && !Number.isSafeInteger(value)) {
        throw new Refused(`the integer ${t.text}, beyond 2^53, which a number cannot hold exactly: write it as a bigint (${t.text}n) or a string`, t.start);
      }
      return negative ? -value : value;
    }
    case SyntaxKind.BigIntLiteral: {
      const value = BigInt(t.value.slice(0, -1));
      return negative ? -value : value;
    }
    case SyntaxKind.TrueKeyword:
      return true;
    case SyntaxKind.FalseKeyword:
      return false;
    case SyntaxKind.NullKeyword:
      return null;
    default:
      throw new Refused(`\`${t.text}\`, which is not a literal`, t.start);
  }
}
