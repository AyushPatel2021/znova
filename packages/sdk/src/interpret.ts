// Recording interprets the parse (decisions 4 "Module authoring", ZN-M092): a condition, a formula or a
// `uses` list is built from the parse of its lambda's source (`grammar.ts`), by the SDK's own builders on
// values the SDK made. The lambda itself is never called, so no code of the module runs while a rule is
// recorded: a rebound global, a patched prototype or a shadowing `today` has nothing to act on.
//
// The grammar is small enough to interpret in full: literals, lists, names (parameters and earlier
// `const`s), field reads, builder method calls, a lambda as the argument of `.any()` or `.sum()`, and the
// SDK functions `today()`, `always()` and `never()`, which always mean the SDK's own (a module file must
// import them from `@znova/sdk` unaliased and never rebind them, `shadow.ts`).

import type { Expr, Lambda, LiteralValue, Shift } from "./grammar.ts";

/** A lambda argument (`.any((l) => ...)`), interpreted with `row` as its one parameter. */
export type Closure = (row: unknown) => unknown;

/** What one kind of recording does with the parse: each step is the SDK's own code. */
export interface Recorder {
  /** `of.field`. */
  read(of: unknown, field: string): unknown;
  /** `of.method(...args)`; a lambda argument arrives as a `Closure`. */
  call(of: unknown, method: string, args: readonly unknown[]): unknown;
  /** `today()`, `always()` or `never()`, shifted when `shift` is given. */
  free(name: string, shift: Shift | undefined): unknown;
  /** A literal of the source. */
  literal(value: LiteralValue): unknown;
}

/**
 * Interpret `lambda` with `params` as its parameters' values (by position), returning what it returns.
 * `outer` holds the names of the enclosing lambda (the parser lets a nested one use only its values and
 * its context, `me`).
 */
export function interpret(lambda: Lambda, params: readonly unknown[], recorder: Recorder, outer: ReadonlyMap<string, unknown> = new Map()): unknown {
  const scope = new Map<string, unknown>(outer);
  lambda.params.forEach((name, i) => scope.set(name, params[i]));
  for (const declared of lambda.consts) scope.set(declared.name, evaluate(declared.value, scope, recorder));
  return evaluate(lambda.result, scope, recorder);
}

function evaluate(expr: Expr, scope: ReadonlyMap<string, unknown>, recorder: Recorder): unknown {
  switch (expr.type) {
    case "literal":
      return recorder.literal(expr.value);
    case "list":
      return expr.items.map((item) => evaluate(item, scope, recorder));
    case "name":
      // The parser binds every name it lets through; a miss is an internal error, refused by the caller.
      if (!scope.has(expr.name)) throw new Error(`unbound name ${expr.name}`);
      return scope.get(expr.name);
    case "read":
      return recorder.read(evaluate(expr.of, scope, recorder), expr.field);
    case "call": {
      // The receiver first, then the arguments left to right, as JavaScript evaluates a call.
      const of = evaluate(expr.of, scope, recorder);
      const args = expr.args.map((arg) => (arg.type === "lambda" ? closure(arg.lambda, recorder, scope) : evaluate(arg, scope, recorder)));
      return recorder.call(of, expr.method, args);
    }
    case "lambda":
      throw new Error("a lambda outside the arguments of .any() or .sum()");
    case "free":
      return recorder.free(expr.name, expr.shift);
  }
}

/** The closures `interpret` made: a builder taking a lambda (`any`, `sum`) takes no other function. */
const closures = new WeakSet<Closure>();

/** Whether `value` is a lambda argument the interpreter made. */
export function isClosure(value: unknown): value is Closure {
  return typeof value === "function" && closures.has(value as Closure);
}

function closure(lambda: Lambda, recorder: Recorder, outer: ReadonlyMap<string, unknown>): Closure {
  // Its own parameter over the outer names: the parser lets it use only their values and `me`.
  const made: Closure = (row) => interpret(lambda, [row], recorder, outer);
  closures.add(made);
  return made;
}
