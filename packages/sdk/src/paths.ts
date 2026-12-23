// Recording typed path lambdas at build time: `uses: (o) => [o.lines.amount, o.customer]` is parsed
// (`grammar.ts`) and interpreted (`interpret.ts`) into the dotted paths `["lines.amount", "customer"]`,
// which become the manifest's `depends` (computes, logic constraints) and `reads` (actions). The lambda
// is never called, at build time or at run time.

import { type Code, CODES, DefinitionError } from "./errors.ts";
import { isSystemColumnName, requireEndAtSystemColumn, SYSTEM_COLUMN_NAMES } from "./fields.ts";
import { type Lambda, MAX_LAMBDA_SOURCE, parseRecordedLambda, type RecordingGrammar, tooLong } from "./grammar.ts";
import { interpret, type Recorder } from "./interpret.ts";
import { P } from "./primordials.ts";
import { findRecordingOperator } from "./scan.ts";

const PATH = /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$/;
const USES_FIX = "list the paths it reads and nothing else: (o) => [o.total, o.lines.amount]";
/** A `uses` lambda calls nothing: it lists paths. */
const PATH_GRAMMAR: RecordingGrammar = { methods: new Set(), lambdas: new Set(), free: new Set(), shifted: new Set(), params: 1 };

/** A path the interpretation of a `uses` lambda reached; `""` is the record itself. */
class FieldPath {
  readonly path: string;

  constructor(path: string) {
    this.path = path;
    P.freeze(this);
  }
}
P.freeze(FieldPath);
P.freeze(FieldPath.prototype);

const PATH_RECORDER: Recorder = {
  read: (of, field) => {
    if (!(of instanceof FieldPath)) throw new DefinitionError(`a uses lambda reads .${field} on a value`, USES_FIX, CODES.paths);
    return new FieldPath(of.path === "" ? field : `${of.path}.${field}`);
  },
  call: (_of, method) => {
    throw new DefinitionError(`a uses lambda calls .${method}()`, "uses only names paths: (o) => [o.lines.amount]", CODES.paths);
  },
  free: (name) => {
    throw new DefinitionError(`a uses lambda calls ${name}()`, "uses only names paths: (o) => [o.lines.amount]", CODES.paths);
  },
  literal: (value) => value,
};

/**
 * The paths of a `uses` lambda of `what`, in order, without repeats. Each must start at one of
 * `fields` or a system column (any field when `undefined`, for an extension) and may end at a system
 * column but never continue past one; deeper steps are checked by `zn check` and the build's glue
 * against the manifests.
 */
export function recordPaths(what: string, uses: unknown, fields: readonly string[] | undefined): string[] {
  if (typeof uses !== "function") {
    throw new DefinitionError(`${what} has no uses lambda`, "declare what it reads: uses: (o) => [o.total, o.customer.credit_limit]", CODES.paths);
  }
  const lambda = parseRecorded(`the uses lambda of ${what}`, uses as (...args: never[]) => unknown, CODES.paths, USES_FIX, PATH_GRAMMAR);
  const result = interpreted(lambda, [new FieldPath("")], PATH_RECORDER, (reason) => `the uses lambda of ${what} failed: ${reason}`, CODES.paths, "return a list of field paths and nothing else: (o) => [o.total]");
  if (!P.isArray(result)) {
    throw new DefinitionError(`the uses lambda of ${what} did not return a list`, "return a list of field paths: (o) => [o.total]", CODES.paths);
  }
  const paths: string[] = [];
  for (const item of result) {
    const path = item instanceof FieldPath ? item.path : undefined;
    if (path === undefined || path === "") {
      throw new DefinitionError(`the uses lambda of ${what} returned ${describe(item)}, not a field path`, "list fields of the record: (o) => [o.total, o.lines.amount]", CODES.paths);
    }
    if (!PATH.test(path)) throw new DefinitionError(`${what} uses ${JSON.stringify(path)}, which is not a field path`, "use snake_case field names", CODES.paths);
    requireEndAtSystemColumn(what, path, CODES.paths);
    const head = path.split(".")[0] ?? path;
    if (fields !== undefined && !isSystemColumnName(head) && !fields.includes(head)) {
      throw new DefinitionError(`${what} uses ${path}, but ${head} is not a field of the model`, `use one of ${[...fields, ...SYSTEM_COLUMN_NAMES].join(", ")}`, CODES.paths);
    }
    if (!paths.includes(path)) paths.push(path);
  }
  return paths;
}

function describe(value: unknown): string {
  if (typeof value === "string") return `the string ${JSON.stringify(value)}`;
  if (value === null || value === undefined) return String(value);
  return `a ${typeof value}`;
}

// ── Operators (shared by conditions, formulas and uses) ──

/**
 * The parse of a recorded lambda (`grammar.ts`), which the recorder interprets instead of calling it.
 * Refuses a source that holds an operator that would act on the recording instead of the record
 * (`scan.ts` `findRecordingOperator`): `&&`, `||`, `??`, a ternary, `!`, comparisons, with `code`. Then
 * refuses one outside the recorded-lambda grammar of `grammar` (ZN-M092, or the grammar's own code for
 * a member name). Fail closed: what the grammar does not name is refused, never recorded.
 */
export function parseRecorded(what: string, lambda: (...args: never[]) => unknown, code: Code, fix: string, grammar: RecordingGrammar): Lambda {
  // The intrinsic captured at load (`primordials.ts`), never the function's own `toString` or a
  // rebound global `Function`.
  const source = P.sourceOf(lambda);
  // Fail closed: a bound, native or Proxy-wrapped function shows no source to parse (V8 prints it as
  // native code, and reads none of the function's own properties to do so).
  if (/\[native code\]\s*\}\s*$/.test(source)) {
    throw new DefinitionError(
      `${what} is a bound, native or wrapped function, whose source cannot be read`,
      "pass the lambda itself: where: (o) => o.state.is(\"draft\"), never fn.bind(...) or a wrapper",
      CODES.recordedCall,
    );
  }
  // Bounded before the operator scan reads it (rule 18).
  const found = source.length > MAX_LAMBDA_SOURCE ? undefined : findRecordingOperator(source);
  if (found !== undefined) {
    throw new DefinitionError(`${what} uses the operator ${found.operator}, which a recorded lambda cannot hold: it would act on the recording, not on the record`, fix, code);
  }
  const parsed = source.length > MAX_LAMBDA_SOURCE ? { refused: tooLong() } : parseRecordedLambda(source, grammar);
  if ("lambda" in parsed) return parsed.lambda;
  const refused = parsed.refused;
  const members = grammar.members;
  if (refused.code !== undefined && members !== undefined && refused.code === members.code) {
    throw new DefinitionError(`${what} reads ${refused.what}`, members.fix, refused.code);
  }
  throw new DefinitionError(
    `${what} holds ${refused.what}: a recorded lambda is read, never run, so only field paths, literals, builder methods and the SDK functions are in it`,
    `write the rule inline from field paths, literals and builder methods (${[...grammar.methods].slice(0, 6).join(", ") || "field paths only"}); share it as a whole lambda (where: isDraft), not as a helper called inside one`,
    CODES.recordedCall,
  );
}

/**
 * `interpret` of `lambda`; an internal failure (never a module's code: none runs) is reported as `code`
 * with `reason`, a `DefinitionError` of a builder as itself.
 */
export function interpreted(lambda: Lambda, params: readonly unknown[], recorder: Recorder, reason: (text: string) => string, code: Code, fix: string): unknown {
  try {
    return interpret(lambda, params, recorder);
  } catch (error) {
    if (error instanceof DefinitionError) throw error;
    throw new DefinitionError(reason(error instanceof Error ? error.message : "an internal error"), fix, code);
  }
}

/** What a recording proxy or value answers for `Symbol.toPrimitive`: arithmetic, comparisons and text on it throw. */
export function refusePrimitive(what: string, code: Code, fix: string): () => never {
  return () => {
    throw new DefinitionError(`${what} is used with an operator or as text; it is a recording, not a value`, fix, code);
  };
}

/**
 * `value` with every plain object and array in it frozen, so a reference kept to a recorded AST cannot
 * change it. Frozen parts are not walked again.
 */
export function frozen<T>(value: T): T {
  if (typeof value !== "object" || value === null || P.isFrozen(value)) return value;
  for (const key of P.keys(value)) frozen((value as Record<string, unknown>)[key]);
  return P.freeze(value);
}
