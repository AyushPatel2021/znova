// Errors raised while a module is defined or built. Each one says what is wrong and, where there is one,
// the concrete fix, so a person or a coding agent can act on it without guessing. Build failures that a
// tool reacts to carry a stable code from docs/error-codes.md.

/** Stable codes of the SDK build (registered in docs/error-codes.md). */
export const CODES = {
  /** `--frozen` and schema.lock.json would change. */
  lockStale: "ZN-M030",
  /** A name vanished while another appeared in the same scope: rename or retire? */
  ambiguousChange: "ZN-M031",
  /** A `--rename` or `--retire` that cannot apply. */
  badDecision: "ZN-M032",
  /** schema.lock.json is not what the build writes. */
  lockMalformed: "ZN-M033",
  /** A definition tried I/O, a timer, or an import outside its module. */
  impure: "ZN-M034",
  /** An extended model is missing from its owner's schema.lock.json. */
  ownerUnknown: "ZN-M035",
  /** Evaluating the definitions crashed, timed out or returned malformed output. */
  evaluation: "ZN-M036",
  /** The module folder holds a symlink, a hard-linked or special file, or is too large to copy. */
  unsafeTree: "ZN-M037",
  /** A logic file imports or exports in a form the bundle cannot keep, or logic files import in a cycle. */
  logicForm: "ZN-M038",
  /** A function the manifest names is not exported by the module's logic. */
  notExported: "ZN-M039",
  /** The logic bundle does not load: unstrippable syntax, a syntax error, a name clash, a throw. */
  logicLoad: "ZN-M040",
  /** A `disabled` entry in module.ts is malformed, repeated, or names no file the build loads. */
  disabledEntry: "ZN-M041",
  /** Enabled definitions refer to a model or extension field whose file is disabled. */
  disabledReference: "ZN-M042",
} as const;

export type Code = (typeof CODES)[keyof typeof CODES];

export class DefinitionError extends Error {
  /** A concrete fix, e.g. the command to run or the valid names. */
  readonly fix: string | undefined;
  readonly code: Code | undefined;
  /** The message without code and fix, so the error can be rebuilt on the other side of the sandbox. */
  readonly reason: string;

  constructor(message: string, fix?: string, code?: Code) {
    const text = code === undefined ? message : `${code}: ${message}`;
    super(fix === undefined ? text : `${text}\n  fix: ${fix}`);
    this.name = "DefinitionError";
    this.fix = fix;
    this.code = code;
    this.reason = message;
  }
}

/** `snake_case`: a lowercase letter, then lowercase letters, digits and single underscores. */
export const SNAKE = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;

/** `<module>:<entity>`, both parts `snake_case`. */
export const MODEL_ID = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*:[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;

const DOUBLE_UNDERSCORE_FIX = 'use single underscores: "__" separates the parts of physical names (sales_order__customer__fk)';

export function requireSnake(what: string, name: string): void {
  if (name.includes("__")) {
    throw new DefinitionError(`${what} ${JSON.stringify(name)} contains "__"`, DOUBLE_UNDERSCORE_FIX);
  }
  if (!SNAKE.test(name)) {
    throw new DefinitionError(`${what} ${JSON.stringify(name)} is not snake_case`, "use lowercase letters, digits and single underscores, starting with a letter");
  }
}

export function requireModelId(what: string, id: string): void {
  if (id.includes("__")) {
    throw new DefinitionError(`${what} ${JSON.stringify(id)} contains "__"`, DOUBLE_UNDERSCORE_FIX);
  }
  if (!MODEL_ID.test(id)) {
    throw new DefinitionError(`${what} ${JSON.stringify(id)} is not a model id`, 'write it as "<module>:<entity>", e.g. "sales:order_line"');
  }
}

export function requireText(what: string, text: unknown): asserts text is string {
  if (typeof text !== "string" || text.trim() === "") {
    throw new DefinitionError(`${what} must be a non-empty string`);
  }
}

/** A JavaScript export name, as `zn check` accepts it for logic functions. */
export const FUNCTION_NAME = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

export function requireFunction(what: string, name: unknown): asserts name is string {
  if (typeof name !== "string" || !FUNCTION_NAME.test(name)) {
    throw new DefinitionError(`${what} ${JSON.stringify(name)} is not a function name`, "name a function exported by a file in logic/, e.g. confirmOrders");
  }
}
