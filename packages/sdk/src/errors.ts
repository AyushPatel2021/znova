// Errors raised while a module is defined or built. Each one says what is wrong and, where there is one,
// the concrete fix, so a person or a coding agent can act on it without guessing. Build failures that a
// tool reacts to carry a stable code from docs/error-codes.md.

import { P } from "./primordials.ts";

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
  /** A `model()` / `extend()` section or field chain is malformed (decisions 4 "Module authoring"). */
  authoring: "ZN-M047",
  /** A condition lambda did not record a condition, or used a form the filter AST cannot hold. */
  condition: "ZN-M048",
  /** A `uses` lambda did not record field paths, or a path does not exist. */
  paths: "ZN-M049",
  /** A user-facing field, check or action has no help. */
  help: "ZN-M050",
  /** A compute reaches code that runs only on the server, so it cannot run in the browser too. */
  impureCompute: "ZN-M051",
  /** A function read a path its `uses` does not declare (dev-mode tracking in tests). */
  undeclaredRead: "ZN-M052",
  /** The definition uses a part of the authoring contract the engine does not run yet. */
  notYet: "ZN-M053",
  /** `--frozen` and the generated model registry (`.gen/models.d.ts`) would change. */
  registryStale: "ZN-M054",
  /** An action wrote what it may not: a computed or unknown field, one its writes leaves out, a bad value (read-only fields: the server). */
  writeRecord: "ZN-M055",
  /** A recorded lambda (condition, formula, uses) holds something outside its grammar, or uses an object the SDK did not make. */
  recordedCall: "ZN-M092",
  /** A formula reads a field named like a member of a formula value (`ast`, `plus`, `round`, ...). */
  formulaMember: "ZN-M093",
  /** A file of the module folder the definitions load is not a `.ts` ES module (a `.cts`, `.mts`, `.js` or `.json` file, or a `.ts` file Node would run as CommonJS). */
  moduleFormat: "ZN-M094",
  /** A `mail(...)` definition is malformed: id, options or a combination the stream refuses. */
  mail: "ZN-M105",
  /** The `mail/` folder is not one folder per definition holding `<name>.ts`, `<name>.html` and `<name>.css`. */
  mailFiles: "ZN-M106",
  /** A `mailbox(...)` definition or `mailboxes.ts` is malformed. */
  mailbox: "ZN-M107",
  /** `ctx.after.mail` was called with a mail the action's `sends` leaves out, or a malformed target or option. */
  sendMail: "ZN-M108",
  /** A module name the framework reserves: `zn`, `zn_*`, `pg` or `pg_*`. */
  reservedModuleName: "ZN-M165",
  /** A warning, never an error: a `get` compute is only arithmetic on its `uses`, so a `formula` would run in SQL. */
  arithmeticGet: "ZN-M111",
  /** The folders of one build cannot be ordered: a folder given twice, two folders of one module, or a dependency cycle among them. */
  buildOrder: "ZN-M120",
  /** A module depends on one that is neither among the folders being built nor built on the module path. */
  dependencyMissing: "ZN-M121",
  /** A zn-build setting (`ZN_BUILD_SANDBOXES`, `ZN_BUILD_CHECK_BATCH_*`, `ZN_BUILD_COPY_BYTES`, `ZN_BUILD_SANDBOX_*`, `ZN_BUILD_RESULT_BYTES`, `ZN_BUILD_VIEW_*`, `ZN_BUILD_CACHE`) is out of its range. */
  setting: "ZN-M122",
  /** A warning, never an error: the build cache could not be read or written, so modules are built instead of skipped. */
  cache: "ZN-M123",
  /** A module file names an identifier starting with `__zn`, which the logic bundle keeps for its own bindings. */
  reservedName: "ZN-M135",
  /** A module file binds a global of the logic runtime (`WeakMap`, `Object`, ...), or assigns one by name, which the bundle's libraries resolve through the scope module code shares. */
  runtimeGlobal: "ZN-M136",
  /** A field is named like a member every record or action draft has (`set`, `constructor`), so its accessor and the member would collide. */
  recordMember: "ZN-M146",
  /** A compute names something its file neither declares nor imports, a global that reaches past the file (`globalThis`, `Function`, `host`), or loads code at run time. */
  computeName: "ZN-M170",
  /** A model file uses `model` or `extend` other than as `const X = model("<id>", { ... })` at its top level, so its computes are out of sight. */
  computeNotInline: "ZN-M171",
  /** A compute reaches a name whose value the purity check cannot follow: destructured, assigned elsewhere, a class, a value built at run time, a property of a function or an import. */
  computeUnfollowed: "ZN-M172",
  /** A compute reaches a lib file that is not in the module or does not parse. */
  computeUnread: "ZN-M173",
  /** A template file is over its size limit, not UTF-8, or holds a byte the template reader refuses (decisions 7.24 part 3). */
  templateMarkup: "ZN-E495",
  /** The `partials/` folder is not `<name>.html` files, or a partial is malformed. */
  partial: "ZN-E497",
  /** The `patches/` folder is not `<name>.html` files, or a patch is malformed. */
  templatePatch: "ZN-E498",
  /** A `report(...)` definition or the `reports/` folder is malformed (decisions 7.24 part 3). */
  report: "ZN-E499",
  /** A malformed volume generator recipe (decisions 7.26 part 5), or an `fn` recipe naming a function its `generators/` file does not export. */
  recipe: "ZN-E505",
  /** A malformed `generator(...)` or `extendGenerator(...)` definition or `generators/` file, a generator for a model the module does not define, or an `extendGenerator` for one it does not extend. */
  generator: "ZN-E509",
  /** The module folder, its `dist/` or an output path in them is not a real folder or regular file zn-build may write. */
  outputUnsafe: "ZN-E525",
  /** A view root's kind key is malformed (decisions 4.2 part 11.2): a size that is not a plain decimal from 1 to 10,000, a `start` or `end` that is not a field name. */
  viewKey: "ZN-E517",
  /** A view root's default grouping (`group-by`) is malformed, holds more than 8 terms or one twice, or uses a bucket or an axis before the group route takes them. */
  viewGroup: "ZN-E518",
  /** A view file or the `views/` folder is malformed: the folder, the blocks, the root, a template past its bounds or holding a form rule 3 refuses. */
  view: "ZN-E519",
  /** A view root's `label` is blank. */
  blank: "ZN-E119",
  /** The element policy of a view's markup (decisions 4.4 part 5): an element, attribute, URL, directive, argument or modifier refused, a name outside its grammar, two forms of one key. */
  viewPolicy: "ZN-E530",
  /** An explicit id of a view's markup is malformed, bound, or written twice in one file (decisions 4.4 part 4). */
  viewId: "ZN-E533",
  /** A view patch file is malformed (decisions 4.4 part 6): its root, blocks, ops, op attributes, target grammar, place and index, counts, set keys, wrap content. */
  viewPatch: "ZN-E535",
  /** A caller check reads past the written row: another model, a `ref_many` or `children` field, or a computed field. */
  callerRead: "ZN-M200",
  /** A caller check's condition names none of `me.user`, `me.company` and `me.companies`, or names `me.tenant`. */
  callerContext: "ZN-M201",
  /** A caller check's `field` is not an editable field of the model its condition names. */
  callerField: "ZN-M202",
  /** A condition compares `$ctx companies` with an operator other than `in` or `not_in`, or holds it inside a list. */
  ctxCompanies: "ZN-M174",
  /** A formula cuts to the currency, but its money field's currency reference does not reach the model that declares the currency capability among the module and its dependencies (decisions 7.20 part 5). */
  currencyRef: "ZN-E473",
  /** The source table the build would write to `dist/sources.json` names a file the check did not read, a line past a file's end or a column past a line's end, or does not match its schema: a bug of the build (C1, decisions 4 "Source positions"). */
  sourcePosition: "ZN-M205",
  /** A window names a dotted path or the same field as its start and end, or reaches the engine before it compiles one (#603 PR 1). */
  window: "ZN-F217",
  /** A window inside a declared filter: a record rule, a check, an `immutable_when` or a schedule's filter (a window belongs to a screen's read). */
  windowDeclared: "ZN-F219",
  /** An action's `target` names something that is not a target (decisions 4.5; mirror of `ZN-E564`). */
  targetName: "ZN-M221",
  /** An action's `target` is neither a target nor a non-empty list of targets, or names one twice (mirror of `ZN-E565`). */
  targetsSet: "ZN-M222",
  /** An element of a view picks a target its action, one of this module, does not declare, or binds it (decisions 4.5 part 3; mirror of `ZN-E566`). */
  viewTarget: "ZN-M223",
  /** An attribute on a view's root that is neither the root's own nor an option its kind declares (decisions 4.2 part 12; mirror of `ZN-E571`). */
  viewAttribute: "ZN-M225",
  /** A view option's attribute that does not parse, or whose value or device class the option does not take (mirror of `ZN-E572` and `ZN-E573`). */
  viewOption: "ZN-M226",
  /** A view sets a retired option: a warning that names its replacement (mirror of `ZN-E574`). */
  viewOptionRetired: "ZN-M227",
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
// The recorders catch it and test `instanceof DefinitionError` while module code runs in the same
// realm: frozen like the other SDK classes on the recording path (`condition.ts`, `formula.ts`).
P.freeze(DefinitionError);
P.freeze(DefinitionError.prototype);

/** `snake_case`: a lowercase letter, then lowercase letters, digits and single underscores. */
export const SNAKE = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;

/** Bytes of a view's file name before `.vue` (4 "Names"), but a generated view's name (`isViewName`). */
export const VIEW_NAME_BYTES = 63;

/**
 * A view's file name before `.vue` (decisions 4.2 part 11.1): `snake_case` of at most 63 bytes, or up to 70
 * when it is a generated view's name, `<entity>_list`, `_form` or `_search` with a name of at most 63 bytes
 * before it, so the owner can always write that view.
 */
export function isViewName(name: string): boolean {
  if (!SNAKE.test(name)) return false;
  if (name.length <= VIEW_NAME_BYTES) return true;
  const generated = /^(.+)_(?:list|form|search)$/.exec(name);
  return generated?.[1] !== undefined && generated[1].length <= VIEW_NAME_BYTES;
}

/** `<module>:<entity>`, both parts `snake_case`. */
export const MODEL_ID = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*:[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;

const DOUBLE_UNDERSCORE_FIX = 'use single underscores: "__" separates the parts of physical names (sales_order__customer__fk)';

export function requireSnake(what: string, name: string): void {
  // A string first: a method of anything else (`includes`, `toString`) would be module code.
  if (typeof name !== "string") throw new DefinitionError(`${what} is not a string`);
  if (name.includes("__")) {
    throw new DefinitionError(`${what} ${JSON.stringify(name)} contains "__"`, DOUBLE_UNDERSCORE_FIX);
  }
  if (!SNAKE.test(name)) {
    throw new DefinitionError(`${what} ${JSON.stringify(name)} is not snake_case`, "use lowercase letters, digits and single underscores, starting with a letter");
  }
}

export function requireModelId(what: string, id: string): void {
  if (typeof id !== "string") throw new DefinitionError(`${what} is not a string`);
  if (id.includes("__")) {
    throw new DefinitionError(`${what} ${JSON.stringify(id)} contains "__"`, DOUBLE_UNDERSCORE_FIX);
  }
  if (!MODEL_ID.test(id)) {
    throw new DefinitionError(`${what} ${JSON.stringify(id)} is not a model id`, 'write it as "<module>:<entity>", e.g. "sales:order_line"');
  }
}

export function requireText(what: string, text: unknown): asserts text is string {
  if (typeof text !== "string" || BLANK.test(text)) {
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

/**
 * An advisory finding of the build (ZN-M111 is the first): printed on stderr by `zn-build`
 * (`cli/build.ts`), never a change to the manifest or the exit status.
 */
export interface BuildWarning {
  readonly code: Code;
  /** The module file (relative to the module folder) and 1-based line; absent for a note on the whole folder. */
  readonly file?: string;
  readonly line?: number;
  /** Plain words, without the code or the place. */
  readonly message: string;
}

/**
 * Blank text: only Unicode White_Space, the set of Rust's `char::is_whitespace` that `zn check` trims for
 * `ZN-E119`, so both sides call the same text blank (JavaScript's `trim()` differs: it strips U+FEFF and keeps
 * U+0085; decisions 4.2 part 11.1).
 */
export const BLANK = /^\p{White_Space}*$/u;

/** The fix of an error that is a bug of the build, never of the module (ZN-M205, a malformed answer of the build's own parser, ZN-M036). */
export const BUILD_BUG_FIX = "this is a bug of the build, not of the module: report it with the module folder";
