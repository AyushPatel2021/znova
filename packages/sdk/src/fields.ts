// Field builders: `f.string({ help, pii })`, `f.ref({ target, help })`, ... Each returns a field whose type
// carries what filters and defaults may do with it. Every field needs `help`; string-like, json, file,
// date and datetime fields must say whether they hold personal data (`pii`), as `zn check` requires.

import { type Base, chains, type FieldChain } from "./chain.ts";
import { type Code, CODES, DefinitionError, requireFunction, requireModelId, requireSnake, requireText, SNAKE } from "./errors.ts";
import type { CtxList, CtxValue, DateValue, EqOp, ListOp, LooseFields, Op, OrderOp } from "./filter.ts";
import type { ManifestFormulaJson } from "./formula.ts";
import type { ComputeJson, FieldTypeJson, Json, OnDelete, SequenceJson, SubjectJson } from "./manifest.ts";

declare const traitsKey: unique symbol;

/** What filters and defaults may do with a field. Compile-time only. */
export interface Traits {
  /** The value compared in filters. */
  readonly value: unknown;
  /** Operators the field accepts. */
  readonly ops: Op;
  /** Placeholders accepted in place of one value. */
  readonly scalarExtra: unknown;
  /** Placeholders accepted in place of a list. */
  readonly listExtra: unknown;
  /** Whether dotted paths continue through the field (references). */
  readonly traverse: boolean;
}

export interface FieldDef<T extends Traits = Traits> {
  readonly type: FieldTypeJson;
  readonly label?: string;
  readonly help: string;
  readonly required?: true;
  readonly readonly?: true;
  readonly index?: true;
  readonly pii?: boolean;
  readonly secret?: true;
  readonly sensitive?: true;
  readonly lookup?: true;
  readonly erase?: Json;
  readonly ai?: true;
  readonly subject?: SubjectJson;
  readonly default?: Json;
  readonly compute?: ComputeJson;
  readonly defaultFunction?: string;
  /** The framework numbers the record (decisions 7.17), declared with `.sequence({...})`. */
  readonly sequence?: SequenceJson;
  /** Holds text from outside the tenant's people (decisions 7.19 part 6). */
  readonly untrusted?: true;
  readonly [traitsKey]?: T;
}

export type AnyFields = { readonly [name: string]: FieldDef } | LooseFields;

export type TraitsOf<D> = D extends FieldDef<infer T> ? T : never;

interface Shape<V, O extends Op, S = never, L = never, R extends boolean = false> extends Traits {
  readonly value: V;
  readonly ops: O;
  readonly scalarExtra: S;
  readonly listExtra: L;
  readonly traverse: R;
}

type TextTraits = Shape<string, Op>;
type NumberTraits<V> = Shape<V, EqOp | OrderOp | ListOp>;
type DateTraits = Shape<string, EqOp | OrderOp | ListOp, DateValue>;
type RefTraits = Shape<number, EqOp | ListOp, CtxValue, CtxList, true>;
/** Only `= null` / `!= null` (has a value or not). */
type PresenceTraits<R extends boolean = false> = Shape<never, EqOp, never, never, R>;
/** A record id held in a system column: compared like a reference, but a path never continues past it. */
type IdTraits = Shape<number, EqOp | ListOp, CtxValue, CtxList>;

/**
 * The system columns a filter, a sort or a path may name besides the model's fields, by the class the
 * engine gives each (`SYSTEM` in `crates/zn-engine/src/compile/filter.rs`: `Class::Id`, `Int`,
 * `Datetime`), in table order; `tenant_id` is structural and never named. Every table has them, so they
 * are valid on every model, including a `modelRef`. `test/system-columns.test.ts` reads the engine's
 * lists, so a change on either side fails there.
 */
export const SYSTEM_COLUMN_CLASSES = Object.freeze({
  /** The record's own id: `cond("id", "in", ctx("companies"))` on a company model. */
  id: "id",
  /** Counts the record's writes. */
  version: "int",
  created_at: "datetime",
  updated_at: "datetime",
  /** The id of the user who created the record. */
  created_by: "id",
  /** The id of the user who last wrote the record. */
  updated_by: "id",
} as const);

/** A system column a filter, a sort or a path may name: `id`, `version`, `created_at`, ... */
export type SystemColumnName = keyof typeof SYSTEM_COLUMN_CLASSES;

/** The engine's class of a system column (`SYSTEM_COLUMN_CLASSES`). */
export type SystemColumnClass = (typeof SYSTEM_COLUMN_CLASSES)[SystemColumnName];

/** The names of `SYSTEM_COLUMN_CLASSES`, for the checks that accept a system column. */
export const SYSTEM_COLUMN_NAMES: readonly SystemColumnName[] = Object.freeze(Object.keys(SYSTEM_COLUMN_CLASSES) as SystemColumnName[]);

/** The filter traits of each class: an id compares like a reference, but a path never continues past it. */
interface ClassTraits {
  readonly id: IdTraits;
  readonly int: NumberTraits<number>;
  readonly datetime: DateTraits;
}

/** The system columns as fields, typed by their class (`SYSTEM_COLUMN_CLASSES`). */
export type SystemColumns = { readonly [K in SystemColumnName]: FieldDef<ClassTraits[(typeof SYSTEM_COLUMN_CLASSES)[K]]> };

/** Batch compute: an exported function of the module's logic and the field paths that trigger it. */
export interface ComputeOptions {
  readonly function: string;
  readonly depends: readonly string[];
  /** Write the result to a column, so it can be filtered and sorted on. */
  readonly store?: boolean;
  /** The recorded expression of a `formula` compute (`formula.ts`), which `function` evaluates. */
  readonly formula?: ManifestFormulaJson;
}

interface Common<D> {
  /** Defaults to the field name in sentence case. */
  readonly label?: string;
  /** What the field means, for users, docs and AI tools. */
  readonly help: string;
  readonly required?: boolean;
  readonly readonly?: boolean;
  readonly index?: boolean;
  /** Never returned, logged, exported, embedded or sent to a model provider. */
  readonly secret?: boolean;
  readonly default?: D;
  readonly compute?: ComputeOptions;
  /**
   * An exported logic function that gives new records their value when the create omits the field,
   * called once per batch of new rows with the call params (`now`, `today`, `user`, `company`, ...).
   * Exclusive with `default` and `compute`.
   */
  readonly defaultFunction?: string;
}

/** Whether the field holds personal data. Mandatory where it can. */
interface Pii {
  readonly pii: boolean;
}
interface MaybePii {
  readonly pii?: boolean;
}
/** On a kind that holds text (`TEXT_KINDS`): the value comes from outside the tenant's people. */
interface Untrusted {
  /** An AI tool that reads a non-null value taints its run (decisions 7.19 part 6). */
  readonly untrusted?: boolean;
}

type TextOptions = Common<string> & Pii & Untrusted;
type NoDefault = Omit<Common<never>, "default"> & MaybePii;
/** Kinds logic cannot return: no default of any source. */
type NoValueSource = Omit<Common<never>, "default" | "defaultFunction"> & MaybePii;
type NoDefaultPii = Omit<Common<never>, "default" | "defaultFunction"> & Pii;

export interface EnumOptions<K extends string> extends Common<NoInfer<K>>, MaybePii {
  /** `{ key: "Label" }` in display order; keys are `snake_case` and stored as text. */
  readonly values: { readonly [key in K]: string };
}

const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const ISO_DATETIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:\d{2})$/;

/** A manifest field of `type` from builder options; also behind every field chain (`chain.ts`). */
export function makeField<T extends Traits>(type: FieldTypeJson, options: Common<unknown> & MaybePii & PrivacyOptions & Untrusted & { readonly sequence?: SequenceJson }): FieldDef<T> {
  requireText("field help", options.help);
  if (options.label !== undefined) {
    requireText("field label", options.label);
  }
  if (options.secret === true) refuseSecret(type, options);
  const field: { -readonly [K in keyof FieldDef]: FieldDef[K] } = { type, help: options.help };
  if (options.label !== undefined) field.label = options.label;
  if (options.required === true) field.required = true;
  if (options.readonly === true) field.readonly = true;
  if (options.index === true) field.index = true;
  if (options.pii !== undefined) field.pii = options.pii;
  if (options.secret === true) field.secret = true;
  if (options.default !== undefined) field.default = checkDefault(type, options.default);
  if (options.compute !== undefined) {
    if (type.kind === "ref_many" || type.kind === "children" || type.kind === "file") {
      throw new DefinitionError(`logic cannot return a ${type.kind} value, so the field cannot be computed`, "compute a scalar field (text, number, date, enum, bool, ref or json)");
    }
    field.compute = computeJson(options.compute);
  }
  if (options.defaultFunction !== undefined) field.defaultFunction = checkDefaultFunction(type, options);
  Object.assign(field, privacyOf(type, options));
  if (options.sequence !== undefined) field.sequence = options.sequence;
  if (options.untrusted === true) {
    refuseUntrusted(type, options);
    field.untrusted = true;
  }
  return field as FieldDef<T>;
}

function checkDefaultFunction(type: FieldTypeJson, options: Common<unknown>): string {
  const name = options.defaultFunction;
  requireFunction("defaultFunction", name);
  const fix = "keep one source of the value: a literal default, a function default or a compute";
  if (options.default !== undefined) throw new DefinitionError(`a field has both default and defaultFunction ${name}`, fix);
  if (options.compute !== undefined) throw new DefinitionError(`a computed field cannot have defaultFunction ${name}`, fix);
  if (type.kind === "ref_many" || type.kind === "children" || type.kind === "file") {
    throw new DefinitionError(`logic cannot return a ${type.kind} value, so defaultFunction ${name} is not allowed`, fix);
  }
  return name;
}

function computeJson(compute: ComputeOptions): ComputeJson {
  requireFunction("compute function", compute.function);
  for (const path of compute.depends) {
    requireText("compute dependency", path);
  }
  return {
    function: compute.function,
    depends: [...compute.depends],
    ...(compute.store === true ? { store: true as const } : {}),
    ...(compute.formula === undefined ? {} : { formula: compute.formula }),
  };
}

function checkDefault(type: FieldTypeJson, value: unknown): Json {
  const bad = (expected: string): never => {
    throw new DefinitionError(`default ${JSON.stringify(value)} does not fit a field of kind ${type.kind}`, `use ${expected}`);
  };
  switch (type.kind) {
    case "bool":
      return typeof value === "boolean" ? value : bad("true or false");
    case "int":
      return Number.isSafeInteger(value) ? (value as number) : bad("a whole number");
    case "decimal":
    case "money":
      return typeof value === "string" && DECIMAL.test(value) ? value : bad('a decimal string such as "0.00"');
    case "date":
      return typeof value === "string" && ISO_DATE.test(value) ? value : bad('an ISO date such as "2026-01-31"');
    case "datetime":
      return typeof value === "string" && ISO_DATETIME.test(value) ? value : bad("an ISO date-time with an offset");
    case "enum":
      return typeof value === "string" && type.values.some((v) => v.key === value)
        ? value
        : bad(`one of ${type.values.map((v) => v.key).join(", ")}`);
    case "json":
      return value === null ? bad("a JSON value other than null (null means no default)") : (value as Json);
    case "string":
    case "text":
    case "rich_text":
    case "email":
    case "phone":
    case "url":
      return typeof value === "string" ? value : bad("a string");
    case "ref":
    case "ref_many":
    case "children":
    case "file":
      return bad("no default: this kind cannot have one");
  }
}

function positiveInt(what: string, value: number, max = Number.MAX_SAFE_INTEGER): void {
  if (!Number.isSafeInteger(value) || value < 1 || value > max) {
    throw new DefinitionError(`${what} must be a whole number from 1 to ${max}, got ${value}`);
  }
}

function target(id: string): string {
  requireModelId("reference target", id);
  return id;
}

const legacy = {
  string(options: TextOptions & { readonly max?: number }): FieldDef<TextTraits> {
    if (options.max !== undefined) positiveInt("string max", options.max, 0xffff_ffff);
    return makeField(options.max === undefined ? { kind: "string" } : { kind: "string", max: options.max }, options);
  },
  text(options: TextOptions): FieldDef<TextTraits> {
    return makeField({ kind: "text" }, options);
  },
  /** Sanitized HTML. */
  richText(options: TextOptions): FieldDef<TextTraits> {
    return makeField({ kind: "rich_text" }, options);
  },
  email(options: TextOptions): FieldDef<TextTraits> {
    return makeField({ kind: "email" }, options);
  },
  phone(options: TextOptions): FieldDef<TextTraits> {
    return makeField({ kind: "phone" }, options);
  },
  url(options: TextOptions): FieldDef<TextTraits> {
    return makeField({ kind: "url" }, options);
  },
  bool(options: Common<boolean> & MaybePii): FieldDef<Shape<boolean, EqOp>> {
    return makeField({ kind: "bool" }, options);
  },
  int(options: Common<number> & MaybePii): FieldDef<NumberTraits<number>> {
    return makeField({ kind: "int" }, options);
  },
  /** Exact decimal; values cross the API as strings such as "12.50". */
  decimal(options: Common<string> & MaybePii & { readonly precision: number; readonly scale: number }): FieldDef<NumberTraits<number | string>> {
    positiveInt("decimal precision", options.precision, 255);
    if (!Number.isSafeInteger(options.scale) || options.scale < 0 || options.scale > options.precision) {
      throw new DefinitionError(`decimal scale must be from 0 to the precision (${options.precision}), got ${options.scale}`);
    }
    return makeField({ kind: "decimal", precision: options.precision, scale: options.scale }, options);
  },
  /** An amount in the currency held by `currency`, a reference field on the same model. */
  money(options: Common<string> & MaybePii & { readonly currency: string }): FieldDef<NumberTraits<number | string>> {
    requireSnake("money currency field", options.currency);
    return makeField({ kind: "money", currency: options.currency }, options);
  },
  date(options: Common<string> & Pii): FieldDef<DateTraits> {
    return makeField({ kind: "date" }, options);
  },
  datetime(options: Common<string> & Pii): FieldDef<DateTraits> {
    return makeField({ kind: "datetime" }, options);
  },
  enum<const K extends string>(options: EnumOptions<K>): FieldDef<Shape<K, EqOp | ListOp>> {
    const values = Object.entries<string>(options.values).map(([key, label]) => {
      if (!SNAKE.test(key)) {
        throw new DefinitionError(`enum key ${JSON.stringify(key)} is not snake_case`);
      }
      requireText(`label of enum key ${key}`, label);
      return { key, label };
    });
    if (values.length === 0) {
      throw new DefinitionError("an enum needs at least one value");
    }
    return makeField({ kind: "enum", values }, options);
  },
  /** One record of `target`. `onDelete` says what happens when that record is deleted (default restrict). */
  ref(options: NoDefault & { readonly target: string; readonly onDelete?: OnDelete }): FieldDef<RefTraits> {
    const type: FieldTypeJson =
      options.onDelete === undefined || options.onDelete === "restrict"
        ? { kind: "ref", target: target(options.target) }
        : { kind: "ref", target: target(options.target), on_delete: options.onDelete };
    return makeField(type, options);
  },
  /** Many records of `target`, kept in a link table. */
  refMany(options: NoValueSource & { readonly target: string }): FieldDef<RefTraits> {
    return makeField({ kind: "ref_many", target: target(options.target) }, options);
  },
  /** The records of `target` whose reference `inverse` points here. Stores nothing itself. */
  children(options: NoValueSource & { readonly target: string; readonly inverse: string }): FieldDef<PresenceTraits<true>> {
    requireSnake("children inverse", options.inverse);
    return makeField({ kind: "children", target: target(options.target), inverse: options.inverse }, options);
  },
  /** Free-form JSON; may hold personal data, so `pii` is mandatory. */
  json(options: JsonOptions): FieldDef<PresenceTraits> {
    return makeField({ kind: "json" }, options);
  },
  /** An uploaded file; may hold personal data, so `pii` is mandatory. */
  file(options: FileOptions): FieldDef<PresenceTraits> {
    if (options.maxBytes !== undefined) positiveInt("file maxBytes", options.maxBytes);
    for (const mime of options.mime ?? []) requireText("file mime type", mime);
    const type: { kind: "file"; max_bytes?: number; mime?: readonly string[] } = { kind: "file" };
    if (options.maxBytes !== undefined) type.max_bytes = options.maxBytes;
    if (options.mime !== undefined && options.mime.length > 0) type.mime = [...options.mime];
    return makeField(type, options);
  },
} as const;

// ── Field chains or options: `f.string("Number")` starts a chain (chain.ts), `f.string({ help, pii })`
// is the options form kept for `defineModel` files until they move to `model()`. ──

type DecimalOptions = Common<string> & MaybePii & { readonly precision: number; readonly scale: number };
type MoneyOptions = Common<string> & MaybePii & { readonly currency: string };
type RefOptions = NoDefault & { readonly target: string; readonly onDelete?: OnDelete };
type ChildrenOptions = NoValueSource & { readonly target: string; readonly inverse: string };
type FileOptions = NoDefaultPii & Untrusted & { readonly maxBytes?: number; readonly mime?: readonly string[] };
type JsonOptions = Common<Json> & Pii & Untrusted;

function string(label: string): FieldChain<Base<"string">>;
function string(options: TextOptions & { readonly max?: number }): FieldDef<TextTraits>;
function string(arg: string | (TextOptions & { readonly max?: number })): FieldChain<Base<"string">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.string(arg) : legacy.string(arg);
}
function text(label: string): FieldChain<Base<"text">>;
function text(options: TextOptions): FieldDef<TextTraits>;
function text(arg: string | TextOptions): FieldChain<Base<"text">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.text(arg) : legacy.text(arg);
}
function richText(label: string): FieldChain<Base<"rich_text">>;
function richText(options: TextOptions): FieldDef<TextTraits>;
function richText(arg: string | TextOptions): FieldChain<Base<"rich_text">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.richText(arg) : legacy.richText(arg);
}
function email(label: string): FieldChain<Base<"email">>;
function email(options: TextOptions): FieldDef<TextTraits>;
function email(arg: string | TextOptions): FieldChain<Base<"email">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.email(arg) : legacy.email(arg);
}
function phone(label: string): FieldChain<Base<"phone">>;
function phone(options: TextOptions): FieldDef<TextTraits>;
function phone(arg: string | TextOptions): FieldChain<Base<"phone">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.phone(arg) : legacy.phone(arg);
}
function url(label: string): FieldChain<Base<"url">>;
function url(options: TextOptions): FieldDef<TextTraits>;
function url(arg: string | TextOptions): FieldChain<Base<"url">> | FieldDef<TextTraits> {
  return typeof arg === "string" ? chains.url(arg) : legacy.url(arg);
}
function bool(label: string): FieldChain<Base<"bool">>;
function bool(options: Common<boolean> & MaybePii): FieldDef<Shape<boolean, EqOp>>;
function bool(arg: string | (Common<boolean> & MaybePii)): FieldChain<Base<"bool">> | FieldDef<Shape<boolean, EqOp>> {
  return typeof arg === "string" ? chains.bool(arg) : legacy.bool(arg);
}
function int(label: string): FieldChain<Base<"int">>;
function int(options: Common<number> & MaybePii): FieldDef<NumberTraits<number>>;
function int(arg: string | (Common<number> & MaybePii)): FieldChain<Base<"int">> | FieldDef<NumberTraits<number>> {
  return typeof arg === "string" ? chains.int(arg) : legacy.int(arg);
}
/** Exact decimal; values cross the API as strings such as "12.50". */
function decimal(label: string, precision: number, scale: number): FieldChain<Base<"decimal">>;
function decimal(options: DecimalOptions): FieldDef<NumberTraits<number | string>>;
function decimal(arg: string | DecimalOptions, precision?: number, scale?: number): FieldChain<Base<"decimal">> | FieldDef<NumberTraits<number | string>> {
  return typeof arg === "string" ? chains.decimal(arg, precision ?? 0, scale ?? -1) : legacy.decimal(arg);
}
/** An amount in the currency of a `ref` field of the same model (`currency` unless `.currency(name)`). */
function money(label: string): FieldChain<Base<"money">>;
function money(options: MoneyOptions): FieldDef<NumberTraits<number | string>>;
function money(arg: string | MoneyOptions): FieldChain<Base<"money">> | FieldDef<NumberTraits<number | string>> {
  return typeof arg === "string" ? chains.money(arg) : legacy.money(arg);
}
function date(label: string): FieldChain<Base<"date">>;
function date(options: Common<string> & Pii): FieldDef<DateTraits>;
function date(arg: string | (Common<string> & Pii)): FieldChain<Base<"date">> | FieldDef<DateTraits> {
  return typeof arg === "string" ? chains.date(arg) : legacy.date(arg);
}
function datetime(label: string): FieldChain<Base<"datetime">>;
function datetime(options: Common<string> & Pii): FieldDef<DateTraits>;
function datetime(arg: string | (Common<string> & Pii)): FieldChain<Base<"datetime">> | FieldDef<DateTraits> {
  return typeof arg === "string" ? chains.datetime(arg) : legacy.datetime(arg);
}
function enumField<const K extends string>(label: string, values: { readonly [key in K]: string }): FieldChain<Base<"enum", never, K>>;
function enumField<const K extends string>(options: EnumOptions<K>): FieldDef<Shape<K, EqOp | ListOp>>;
function enumField<const K extends string>(
  arg: string | EnumOptions<K>,
  values?: { readonly [key in K]: string },
): FieldChain<Base<"enum", never, K>> | FieldDef<Shape<K, EqOp | ListOp>> {
  return typeof arg === "string" ? chains.enum<K>(arg, values ?? ({} as { readonly [key in K]: string })) : legacy.enum(arg);
}
/** One record of the model `target`, named by its id (never by importing its file). */
function ref<const T extends string>(target: T, label: string): FieldChain<Base<"ref", T>>;
function ref(options: RefOptions): FieldDef<RefTraits>;
function ref<const T extends string>(arg: T | RefOptions, label?: string): FieldChain<Base<"ref", T>> | FieldDef<RefTraits> {
  return typeof arg === "string" ? chains.ref(arg, label ?? "") : legacy.ref(arg);
}
function refMany<const T extends string>(target: T, label: string): FieldChain<Base<"ref_many", T>>;
function refMany(options: NoValueSource & { readonly target: string }): FieldDef<RefTraits>;
function refMany<const T extends string>(arg: T | (NoValueSource & { readonly target: string }), label?: string): FieldChain<Base<"ref_many", T>> | FieldDef<RefTraits> {
  return typeof arg === "string" ? chains.refMany(arg, label ?? "") : legacy.refMany(arg);
}
/** The records of `target` whose reference `.inverse(field)` points here. */
function children<const T extends string>(target: T, label: string): FieldChain<Base<"children", T>>;
function children(options: ChildrenOptions): FieldDef<PresenceTraits<true>>;
function children<const T extends string>(arg: T | ChildrenOptions, label?: string): FieldChain<Base<"children", T>> | FieldDef<PresenceTraits<true>> {
  return typeof arg === "string" ? chains.children(arg, label ?? "") : legacy.children(arg);
}
function json(label: string): FieldChain<Base<"json">>;
function json(options: JsonOptions): FieldDef<PresenceTraits>;
function json(arg: string | JsonOptions): FieldChain<Base<"json">> | FieldDef<PresenceTraits> {
  return typeof arg === "string" ? chains.json(arg) : legacy.json(arg);
}
function file(label: string): FieldChain<Base<"file">>;
function file(options: FileOptions): FieldDef<PresenceTraits>;
function file(arg: string | FileOptions): FieldChain<Base<"file">> | FieldDef<PresenceTraits> {
  return typeof arg === "string" ? chains.file(arg) : legacy.file(arg);
}

export const f = { string, text, richText, email, phone, url, bool, int, decimal, money, date, datetime, enum: enumField, ref, refMany, children, json, file } as const;

/** Whether `name` is a system column a filter, a sort or a path may name. */
export function isSystemColumnName(name: string): name is SystemColumnName {
  return (SYSTEM_COLUMN_NAMES as readonly string[]).includes(name);
}

// ── Privacy declarations (decisions 7.11 part 1): `.pii({ sensitive, lookup, erase, ai })` and `.subject()` ──

/** The privacy declarations of a field, set by a chain's `.pii({...})` and `.subject(...)` (`chain.ts`). */
export interface PrivacyOptions {
  /** Stored sealed; implies `pii`. */
  readonly sensitive?: boolean;
  /** An equality hash beside the sealed value (string, email, phone and url only). */
  readonly lookup?: boolean;
  /** The value an anonymisation writes. */
  readonly erase?: unknown;
  /** AI paths may see the personal value. */
  readonly ai?: boolean;
  /** On a `ref`: what erasing the person it points at does to the record. */
  readonly subject?: SubjectJson;
}

/** Kinds a sensitive field may have: every kind but a file, a reference, a link and children. Mirrors `FieldKind::can_be_sensitive`. */
export const SENSITIVE_KINDS: ReadonlySet<string> = new Set(["string", "text", "rich_text", "email", "phone", "url", "json", "date", "datetime", "int", "decimal", "money", "enum", "bool"]);

/** Kinds a sensitive field may hash for `lookup`. Mirrors `FieldKind::can_lookup`. */
export const LOOKUP_KINDS: ReadonlySet<string> = new Set(["string", "email", "phone", "url"]);

/** The privacy keys of a manifest field, refused here where `zn check` would (`ZN-E260`, `E261`, `E262`, `E264`, `E266`, `E268`). */
function privacyOf(type: FieldTypeJson, options: Common<unknown> & MaybePii & PrivacyOptions): Partial<Pick<FieldDef, "sensitive" | "lookup" | "erase" | "ai" | "subject">> {
  const out: { -readonly [K in "sensitive" | "lookup" | "erase" | "ai" | "subject"]?: FieldDef[K] } = {};
  const personal = options.pii === true;
  const refuse = (code: string, reason: string, fix: string): never => {
    throw new DefinitionError(`${reason} (zn check ${code})`, fix, CODES.authoring);
  };
  if (options.sensitive === true) {
    if (!SENSITIVE_KINDS.has(type.kind)) refuse("ZN-E260", `a ${type.kind} field cannot be sensitive`, "remove sensitive; a file's bytes get the filestore's own encryption");
    if (options.secret === true) refuse("ZN-E260", "a secret field cannot also be sensitive", "keep one: secret for a value nobody reads back, sensitive for personal data people read");
    if (options.compute !== undefined && options.compute.store !== true) refuse("ZN-E260", "a computed field that is not stored cannot be sensitive", "store the compute, or remove sensitive");
    if (!personal) refuse("ZN-E260", "a sensitive field holds personal data", "declare it with .pii({ sensitive: true })");
    if (options.index === true) refuse("ZN-E262", "a sensitive field cannot be indexed", "remove .index(); with lookup the field gets an equality index on its hash");
    out.sensitive = true;
  }
  if (options.lookup === true) {
    if (options.sensitive !== true) refuse("ZN-E261", "lookup is for sensitive fields", "add sensitive: true, or remove lookup");
    if (!LOOKUP_KINDS.has(type.kind)) refuse("ZN-E261", `a ${type.kind} field cannot have lookup: a hash would not hide its few likely values`, "remove lookup; only string, email, phone and url fields can have it");
    out.lookup = true;
  }
  if (options.erase !== undefined) {
    if (!personal) refuse("ZN-E266", "erase is for personal fields", "declare the field with .pii({ erase })");
    if (type.kind === "ref" || type.kind === "ref_many" || type.kind === "children" || type.kind === "file") refuse("ZN-E266", `a ${type.kind} field has no erase value: an anonymisation sets it to null`, "remove erase");
    if (options.compute !== undefined) refuse("ZN-E266", "a computed field has no erase value: an anonymisation recomputes it", "remove erase");
    out.erase = checkErase(type, options.erase);
  }
  if (options.ai === true) {
    if (!personal) refuse("ZN-E268", "ai is for personal fields: AI paths see every other field already", "remove ai");
    if (options.sensitive === true || options.secret === true) refuse("ZN-E268", "a sensitive or secret field never reaches an AI path", "remove ai");
    out.ai = true;
  }
  if (options.subject !== undefined) {
    if (type.kind !== "ref") refuse("ZN-E264", `a ${type.kind} field has no subject: an erasure walks ref fields only`, "remove .subject()");
    if (type.kind === "ref" && type.on_delete === "cascade" && options.subject !== "delete") {
      refuse("ZN-E264", "a cascade ref's records are deleted with the record it points at, so an erasure cannot anonymise or retain them", 'answer .subject("delete") or leave it out, or make the reference restrict or set_null');
    }
    out.subject = options.subject;
  }
  return out;
}

/** An erase literal checked like a default of the kind. */
function checkErase(type: FieldTypeJson, value: unknown): Json {
  try {
    return checkDefault(type, value);
  } catch (error) {
    const fix = error instanceof DefinitionError && error.fix !== undefined ? error.fix : "use a value of the field's kind";
    throw new DefinitionError(`erase value ${JSON.stringify(value)} does not fit a field of kind ${type.kind} (zn check ZN-E266)`, fix, CODES.authoring);
  }
}

/**
 * Refuses a path of `what` that continues past a system column (`created_by.name`, `id.x`): the SDK and
 * `zn check` end a path at one. A field never takes a system column's name (`SYSTEM_COLUMNS`), so any
 * step but the last that has one is the column, also after a reference (`owner.id.x`).
 */
export function requireEndAtSystemColumn(what: string, path: string, code?: Code): void {
  const column = path.split(".").slice(0, -1).find(isSystemColumnName);
  if (column !== undefined) {
    throw new DefinitionError(`${what} uses ${path}: a path ends at a system column`, `end the path at ${column}`, code);
  }
}

/**
 * Refuses a secret field `zn check` would (`ZN-E139`): a kind other than string, text and json, or one with
 * an index, a default or a function default. At definition, so `zn-build` never writes the literal default of
 * a secret into `dist/manifest.json`.
 */
function refuseSecret(type: FieldTypeJson, options: Common<unknown>): void {
  if (type.kind !== "string" && type.kind !== "text" && type.kind !== "json") {
    throw new DefinitionError(`only string, text and json fields can be secret, not ${type.kind} (zn check ZN-E139)`, "store the secret in a string, text or json field", CODES.authoring);
  }
  if (options.index === true || options.default !== undefined || options.defaultFunction !== undefined) {
    throw new DefinitionError("a secret field cannot be indexed or have a default (zn check ZN-E139)", "remove index, default and defaultFunction from the secret field", CODES.authoring);
  }
}

// ── The AI contract's untrusted flag (decisions 7.19 part 6): `.untrusted()` and `untrusted: true` ──

/** The kinds that hold text, so a field of one may be untrusted. Mirrors `FieldKind::holds_text`. */
export const TEXT_KINDS: ReadonlySet<string> = new Set(["string", "text", "rich_text", "email", "phone", "url", "json", "file"]);

/** A kind of `TEXT_KINDS`, for the types of `.untrusted()`. */
export type TextKind = "string" | "text" | "rich_text" | "email" | "phone" | "url" | "json" | "file";

/** The fix of `ZN-E251`, shared with the chain. */
export const UNTRUSTED_KIND_FIX = "remove untrusted; only a field that holds text from outside the tenant's people can carry instructions";

/**
 * Refuses `untrusted` where `zn check` would, one reason per field and the kind first: a kind that holds
 * no text (`ZN-E251`), else a value that module code or the framework gives: a secret, a compute, a
 * function default or a sequence (`ZN-E450`).
 */
function refuseUntrusted(type: FieldTypeJson, options: Common<unknown> & { readonly sequence?: SequenceJson }): void {
  const refuse = (code: string, reason: string, fix: string): never => {
    throw new DefinitionError(`${reason} (zn check ${code})`, fix, CODES.authoring);
  };
  if (!TEXT_KINDS.has(type.kind)) refuse("ZN-E251", `a ${type.kind} field holds no text, so it cannot be untrusted`, UNTRUSTED_KIND_FIX);
  const source =
    options.secret === true
      ? "a secret field never reaches an AI path"
      : options.compute !== undefined
        ? "a computed field's value comes from module code, not from outside"
        : options.defaultFunction !== undefined
          ? "a field with a function default gets its value from module code, not from outside"
          : options.sequence !== undefined
            ? "a numbered field's value comes from the framework, never from outside"
            : undefined;
  if (source !== undefined) refuse("ZN-E450", `${source}, so it cannot be untrusted`, "remove untrusted; flag the field that holds the text as it arrived from outside");
}
