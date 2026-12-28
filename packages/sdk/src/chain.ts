// Field chains, the authoring form of a field (decisions 4 "Module authoring"): one chain per field, the
// label first, then only what differs from the default.
//
//   number:   f.string("Number").help("Given when the order is created").required().readonly().max(32),
//   customer: f.ref("contacts:contact", "Customer").help("Contact the order is for").required(),
//   state:    f.enum("Status", { draft: "Quotation", confirmed: "Confirmed" }).help("...").default("draft"),
//
// A chain is immutable (every call returns a new chain) and carries a compile-time `Spec` of its field
// (kind, target, required, computed, ...), from which rows, paths and conditions are typed. `model()`
// turns each chain into the manifest field of `fields.ts` (`chainDef`), where a missing `.help()` is
// ZN-M050 and a missing money currency or children inverse is ZN-M047.

import { CODES, DefinitionError, requireModelId, requireSnake, requireText, SNAKE } from "./errors.ts";
import type { ComputeOptions, FieldDef, TextKind, Traits } from "./fields.ts";
import { makeField, TEXT_KINDS, UNTRUSTED_KIND_FIX } from "./fields.ts";
import type { CtxList, CtxValue, DateValue, EqOp, ListOp, Op, OrderOp } from "./filter.ts";
import type { FieldKindName, FieldTypeJson, Json, OnDelete, SequenceJson, SubjectJson } from "./manifest.ts";
import { parseFormat, SCOPE_MAX, showsPeriod, WHEN_MAX, widestOf } from "./testing.ts";

/** What the types know about one field. Compile-time only. */
export interface Spec {
  readonly kind: FieldKindName;
  /** The target model id of `ref`, `ref_many` and `children`; `never` otherwise. */
  readonly target: string;
  readonly required: boolean;
  /** Computed fields are read-only in actions and get a `computes` entry. */
  readonly computed: boolean;
  readonly readonly: boolean;
  /** Enum keys; `never` for other kinds. */
  readonly values: string;
}

export interface Base<K extends FieldKindName, T extends string = never, V extends string = never> extends Spec {
  readonly kind: K;
  readonly target: T;
  readonly required: false;
  readonly computed: false;
  readonly readonly: false;
  readonly values: V;
}

/** `S` with `key` set to `value`. */
export type With<S extends Spec, key extends "required" | "computed" | "readonly", value extends boolean> = {
  readonly [P in keyof Spec]: P extends key ? value : S[P];
};

interface Shape<V, O extends Op, X = never, L = never, R extends boolean = false> extends Traits {
  readonly value: V;
  readonly ops: O;
  readonly scalarExtra: X;
  readonly listExtra: L;
  readonly traverse: R;
}

/** The filter traits (`fields.ts`) of a kind, so `cond` keeps working on models written with chains. */
export type TraitsFor<S extends Spec> = S["kind"] extends "bool"
  ? Shape<boolean, EqOp>
  : S["kind"] extends "int"
    ? Shape<number, EqOp | OrderOp | ListOp>
    : S["kind"] extends "decimal" | "money"
      ? Shape<number | string, EqOp | OrderOp | ListOp>
      : S["kind"] extends "date" | "datetime"
        ? Shape<string, EqOp | OrderOp | ListOp, DateValue>
        : S["kind"] extends "enum"
          ? Shape<S["values"], EqOp | ListOp>
          : S["kind"] extends "ref" | "ref_many"
            ? Shape<number, EqOp | ListOp, CtxValue, CtxList, true>
            : S["kind"] extends "children"
              ? Shape<never, EqOp, never, never, true>
              : S["kind"] extends "json" | "file"
                ? Shape<never, EqOp>
                : Shape<string, Op>;

/** The literal default a kind accepts. */
export type DefaultOf<S extends Spec> = S["kind"] extends "bool"
  ? boolean
  : S["kind"] extends "int"
    ? number
    : S["kind"] extends "enum"
      ? S["values"]
      : S["kind"] extends "json"
        ? Json
        : S["kind"] extends "ref" | "ref_many" | "children" | "file"
          ? never
          : string;

declare const chainKey: unique symbol;

/** What a chain holds; `model()` reads it through `chainDef`. */
interface Held {
  readonly type: FieldTypeJson;
  readonly label: string;
  readonly help?: string;
  readonly required?: true;
  readonly readonly?: true;
  readonly index?: true;
  readonly pii?: boolean;
  readonly secret?: true;
  readonly sensitive?: true;
  readonly lookup?: true;
  readonly erase?: unknown;
  readonly ai?: true;
  readonly subject?: SubjectJson;
  readonly default?: unknown;
  readonly computed?: { readonly store: boolean };
  readonly sequence?: SequenceJson;
  readonly untrusted?: true;
}

const held = new WeakMap<object, Held>();

/** One field being declared. Every method returns a new chain. */
export class FieldChain<S extends Spec = Spec> {
  declare readonly [chainKey]?: S;

  constructor(state: Held) {
    held.set(this, Object.freeze({ ...state }));
    Object.freeze(this);
  }

  /** What the field means, for users, docs and AI tools. Required on every user-facing field (ZN-M050). */
  help(text: string): FieldChain<S> {
    requireText("field help", text);
    return next(this, { help: text });
  }

  /** Every record must have a value. */
  required(): FieldChain<With<S, "required", true>> {
    return next(this, { required: true });
  }

  /** Users and actions cannot change the value. */
  readonly(): FieldChain<With<S, "readonly", true>> {
    return next(this, { readonly: true });
  }

  index(): FieldChain<S> {
    return next(this, { index: true });
  }

  /**
   * Whether the field holds personal data. Kinds that can (`PII_KINDS`: text, json, file, dates) must say;
   * others default to not. Options declare personal data and how it is kept (decisions 7.11):
   * `.pii({ sensitive: true, lookup: true })` stores it sealed with an equality hash, `.pii({ ai: true })`
   * lets AI paths see it, `.pii({ erase: "unknown" })` is what an anonymisation writes.
   */
  pii(holds: boolean | PiiOptions<S> = true): FieldChain<S> {
    const { sensitive: _s, lookup: _l, erase: _e, ai: _a, ...rest } = state(this);
    if (typeof holds === "boolean") return new FieldChain<S>({ ...rest, pii: holds });
    return new FieldChain<S>({
      ...rest,
      pii: true,
      ...(holds.sensitive === true ? { sensitive: true } : {}),
      ...(holds.lookup === true ? { lookup: true } : {}),
      ...(holds.ai === true ? { ai: true } : {}),
      ...(holds.erase === undefined ? {} : { erase: holds.erase }),
    });
  }

  /** Never returned, logged, exported, embedded or sent to a model provider. */
  secret(): FieldChain<S> {
    return next(this, { secret: true });
  }

  /** The value a new record gets when the create omits the field. */
  default(value: DefaultOf<S>): FieldChain<S> {
    return next(this, { default: value });
  }

  /**
   * The value comes from the model's `computes` section, by the field's name. Stored by default (it
   * can be filtered and sorted on); computed fields are read-only.
   */
  computed(options: { readonly store?: boolean } = {}): FieldChain<With<With<S, "computed", true>, "readonly", true>> {
    return next(this, { computed: { store: options.store ?? true }, readonly: true });
  }

  /** `string` only: the most characters the value may have. */
  max(this: FieldChain<S & { readonly kind: "string" }>, characters: number): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "string") throw misuse("max", type.kind, "string");
    positive("string max", characters, 0xffff_ffff);
    return next(this, { type: { kind: "string", max: characters } });
  }

  /** `money` only: the `ref` field of the same model holding the currency (default `currency`). */
  currency(this: FieldChain<S & { readonly kind: "money" }>, field: string): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "money") throw misuse("currency", type.kind, "money");
    requireSnake("money currency field", field);
    return next(this, { type: { kind: "money", currency: field } });
  }

  /** `ref` only: what happens when the target record is deleted (default `restrict`). */
  onDelete(this: FieldChain<S & { readonly kind: "ref" }>, mode: OnDelete): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "ref") throw misuse("onDelete", type.kind, "ref");
    return next(this, { type: mode === "restrict" ? { kind: "ref", target: type.target } : { kind: "ref", target: type.target, on_delete: mode } });
  }

  /** `children` only: the `ref` field of the target model that points back here. */
  inverse(this: FieldChain<S & { readonly kind: "children" }>, field: string): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "children") throw misuse("inverse", type.kind, "children");
    requireSnake("children inverse", field);
    return next(this, { type: { kind: "children", target: type.target, inverse: field } });
  }

  /** `file` only: the largest upload accepted. */
  maxBytes(this: FieldChain<S & { readonly kind: "file" }>, bytes: number): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "file") throw misuse("maxBytes", type.kind, "file");
    positive("file maxBytes", bytes, Number.MAX_SAFE_INTEGER);
    return next(this, { type: { ...type, max_bytes: bytes } });
  }

  /** `file` only: the media types accepted. */
  mime(this: FieldChain<S & { readonly kind: "file" }>, ...types: readonly string[]): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "file") throw misuse("mime", type.kind, "file");
    for (const mime of types) requireText("file mime type", mime);
    return next(this, { type: types.length === 0 ? { kind: "file", ...(type.max_bytes === undefined ? {} : { max_bytes: type.max_bytes }) } : { ...type, mime: [...types] } });
  }

  /**
   * `ref` only: what erasing the person this points at does to the record (decisions 7.11): `"anonymise"`,
   * `"delete"`, or `"retain"` with the reason it is kept. Required on a ref to a person model from a
   * model with personal fields (zn check ZN-E264).
   */
  subject(this: FieldChain<S & { readonly kind: "ref" }>, fate: "anonymise" | "delete"): FieldChain<S>;
  subject(this: FieldChain<S & { readonly kind: "ref" }>, fate: "retain", reason: string): FieldChain<S>;
  subject(this: FieldChain<S & { readonly kind: "ref" }>, fate: "anonymise" | "delete" | "retain", reason?: string): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "ref") throw misuse("subject", type.kind, "ref");
    if (fate === "retain") {
      requireText("the reason a retained record is kept", reason);
      return next(this, { subject: { retain: reason } });
    }
    if (fate !== "anonymise" && fate !== "delete") {
      throw new DefinitionError(`.subject(${JSON.stringify(fate)}) is not a subject`, 'use "anonymise", "delete" or "retain" with a reason', CODES.authoring);
    }
    if (reason !== undefined) throw new DefinitionError(`.subject("${fate}") takes no reason`, `only "retain" keeps a reason`, CODES.authoring);
    return next(this, { subject: fate });
  }

  /**
   * `string` only: the framework numbers the record (decisions 7.17), so logic does not write the field
   * (the write is refused once the draw lands, ZN-M055) and its unique index comes from the scope. Only
   * `format` is needed:
   *
   *   number: f.string("Number").help("...").readonly().index().max(32).sequence({
   *     format: "ORD-{yy}{month}-{n:4}", reset: "month", scope: ["company"], date: "quoted_on",
   *     assign: { when: { state: ["confirmed"] } },
   *   }),
   *
   * Defaults: `kind: "gapless"`, `reset: "never"`, `scope: []`, the tenant's today as the date,
   * `assign: "create"`, `start: 1`. The fields it names are checked by `zn check` (ZN-E433-ZN-E435).
   */
  sequence(this: FieldChain<S & { readonly kind: "string" }>, options: SequenceOptions): FieldChain<S> {
    const type = typeOf(this);
    if (type.kind !== "string") throw misuse("sequence", type.kind, "string");
    return next(this, { sequence: sequenceJson(options) });
  }

  /**
   * Text-holding kinds only (`TEXT_KINDS`): the value comes from outside the tenant's people (inbound
   * mail, what a call writes), so an AI tool that reads a non-null value taints its run (decisions 7.19
   * part 6). Never on a secret, computed, function-defaulted or numbered field (zn check ZN-E450).
   */
  untrusted(this: FieldChain<S & { readonly kind: TextKind }>): FieldChain<S> {
    const type = typeOf(this);
    if (!TEXT_KINDS.has(type.kind)) {
      throw new DefinitionError(`a ${type.kind} field holds no text, so it cannot be untrusted (zn check ZN-E251)`, UNTRUSTED_KIND_FIX, CODES.authoring);
    }
    return next(this, { untrusted: true });
  }
}

function state(chain: FieldChain): Held {
  const found = held.get(chain);
  if (found === undefined) throw new DefinitionError("a field chain was not made by f", "declare fields with f.string(...), f.ref(...), ...", CODES.authoring);
  return found;
}

function typeOf(chain: FieldChain): FieldTypeJson {
  return state(chain).type;
}

function next<S extends Spec>(chain: FieldChain, change: Partial<Held>): FieldChain<S> {
  return new FieldChain<S>({ ...state(chain), ...change });
}

function misuse(method: string, kind: string, expected: string): DefinitionError {
  return new DefinitionError(`.${method}() is for ${expected} fields, not ${kind}`, `remove .${method}()`, CODES.authoring);
}

function positive(what: string, value: number, max: number): void {
  if (!Number.isSafeInteger(value) || value < 1 || value > max) {
    throw new DefinitionError(`${what} must be a whole number from 1 to ${max}, got ${value}`);
  }
}

/** Whether `value` is a field chain. */
export function isChain(value: unknown): value is FieldChain {
  return typeof value === "object" && value !== null && held.has(value);
}

/** The label a chain was given. */
export function chainLabel(chain: FieldChain): string {
  return state(chain).label;
}

/**
 * Kinds that can hold personal data, so a chain of one must say whether it does (`zn check` ZN-E125 on
 * the manifest). Every other kind is not personal unless `.pii()` says so (a salary is a decimal), and
 * the manifest then leaves `pii` out (decisions 4 "Module authoring").
 */
export const PII_KINDS: ReadonlySet<string> = new Set(["string", "text", "rich_text", "email", "phone", "url", "json", "file", "date", "datetime"]);

/** The kind a chain declares. */
export function chainType(chain: FieldChain): FieldTypeJson {
  return state(chain).type;
}

/** Whether `.computed()` was called, and whether the value is stored. */
export function chainComputed(chain: FieldChain): { readonly store: boolean } | undefined {
  return state(chain).computed;
}

/**
 * The manifest field of `chain`, field `name` of `owner`: compute and function default from the
 * model's sections. Missing help is ZN-M050; the per-kind checks are those of the option builders.
 */
export function chainDef(owner: string, name: string, chain: FieldChain, sources: { readonly compute?: ComputeOptions; readonly defaultFunction?: string } = {}): FieldDef {
  const s = state(chain);
  if (s.help === undefined) {
    throw new DefinitionError(`field ${owner}.${name} has no help`, `add .help("...") saying what the field means; it feeds tooltips, docs and AI tools`, CODES.help);
  }
  if (s.pii === undefined && PII_KINDS.has(s.type.kind)) {
    throw new DefinitionError(
      `field ${owner}.${name} is a ${s.type.kind} field, which can hold personal data, and does not say whether it does`,
      "add .pii() when it can hold personal data, .pii(false) when it cannot",
      CODES.help,
    );
  }
  return makeField(s.type, {
    label: s.label,
    help: s.help,
    ...(s.required === true ? { required: true } : {}),
    ...(s.readonly === true ? { readonly: true } : {}),
    ...(s.index === true ? { index: true } : {}),
    ...(s.pii === undefined ? {} : { pii: s.pii }),
    ...(s.secret === true ? { secret: true } : {}),
    ...(s.sensitive === true ? { sensitive: true } : {}),
    ...(s.lookup === true ? { lookup: true } : {}),
    ...(s.erase === undefined ? {} : { erase: s.erase }),
    ...(s.ai === true ? { ai: true } : {}),
    ...(s.subject === undefined ? {} : { subject: s.subject }),
    ...(s.default === undefined ? {} : { default: s.default }),
    ...(sources.compute === undefined ? {} : { compute: sources.compute }),
    ...(sources.defaultFunction === undefined ? {} : { defaultFunction: sources.defaultFunction }),
    ...(s.sequence === undefined ? {} : { sequence: numbered(owner, name, s, sources) }),
    ...(s.untrusted === true ? { untrusted: true } : {}),
  });
}

function start<S extends Spec>(type: FieldTypeJson, label: string): FieldChain<S> {
  requireText("field label", label);
  return new FieldChain<S>({ type, label });
}

function target(id: string): string {
  requireModelId("reference target", id);
  return id;
}

/** The chain constructors behind `f.string("Label")` and the others (`fields.ts` dispatches). */
export const chains = {
  string: (label: string) => start<Base<"string">>({ kind: "string" }, label),
  text: (label: string) => start<Base<"text">>({ kind: "text" }, label),
  richText: (label: string) => start<Base<"rich_text">>({ kind: "rich_text" }, label),
  email: (label: string) => start<Base<"email">>({ kind: "email" }, label),
  phone: (label: string) => start<Base<"phone">>({ kind: "phone" }, label),
  url: (label: string) => start<Base<"url">>({ kind: "url" }, label),
  bool: (label: string) => start<Base<"bool">>({ kind: "bool" }, label),
  int: (label: string) => start<Base<"int">>({ kind: "int" }, label),
  decimal(label: string, precision: number, scale: number): FieldChain<Base<"decimal">> {
    positive("decimal precision", precision, 255);
    if (!Number.isSafeInteger(scale) || scale < 0 || scale > precision) {
      throw new DefinitionError(`decimal scale must be from 0 to the precision (${precision}), got ${scale}`);
    }
    return start({ kind: "decimal", precision, scale }, label);
  },
  /** The currency is the `currency` field of the model unless `.currency(name)` says otherwise. */
  money: (label: string) => start<Base<"money">>({ kind: "money", currency: "currency" }, label),
  date: (label: string) => start<Base<"date">>({ kind: "date" }, label),
  datetime: (label: string) => start<Base<"datetime">>({ kind: "datetime" }, label),
  enum<const K extends string>(label: string, values: { readonly [key in K]: string }): FieldChain<Base<"enum", never, K>> {
    const list = Object.entries<string>(values).map(([key, text]) => {
      if (!SNAKE.test(key)) throw new DefinitionError(`enum key ${JSON.stringify(key)} is not snake_case`);
      requireText(`label of enum key ${key}`, text);
      return { key, label: text };
    });
    if (list.length === 0) throw new DefinitionError("an enum needs at least one value");
    return start({ kind: "enum", values: list }, label);
  },
  ref: <const T extends string>(model: T, label: string) => start<Base<"ref", T>>({ kind: "ref", target: target(model) }, label),
  refMany: <const T extends string>(model: T, label: string) => start<Base<"ref_many", T>>({ kind: "ref_many", target: target(model) }, label),
  /** Name the target's back reference with `.inverse(field)`; required. */
  children: <const T extends string>(model: T, label: string) => start<Base<"children", T>>({ kind: "children", target: target(model), inverse: "" }, label),
  json: (label: string) => start<Base<"json">>({ kind: "json" }, label),
  file: (label: string) => start<Base<"file">>({ kind: "file" }, label),
} as const;

// ── Privacy options of `.pii({...})` (decisions 7.11 part 1) ──

/** Kinds `.pii({ sensitive: true })` accepts: every kind but a file, a reference, a link and children (`SENSITIVE_KINDS`). */
type SensitiveKind = "string" | "text" | "rich_text" | "email" | "phone" | "url" | "json" | "date" | "datetime" | "int" | "decimal" | "money" | "enum" | "bool";
/** Kinds a sensitive field may hash for `lookup` (`LOOKUP_KINDS`). */
type LookupKind = "string" | "email" | "phone" | "url";
/** The literal an anonymisation may write to a field of the kind: none for files and links. */
type EraseOf<S extends Spec> = S["kind"] extends "ref" | "ref_many" | "children" | "file" ? never : DefaultOf<S>;

/** Personal data kept as it is: AI paths may see it with `ai: true`. */
interface PlainPii<S extends Spec> {
  readonly sensitive?: false;
  readonly lookup?: never;
  /** AI paths (prompts, tool results, embeddings) may see the value; without it, it will be masked there once the AI path is built. */
  readonly ai?: boolean;
  /** What an anonymisation writes; null, or the kind's placeholder on a required field, without it. */
  readonly erase?: EraseOf<S>;
}

/** Personal data stored sealed: compared only for equality, and only with `lookup`. Never seen by AI. */
interface SealedPii<S extends Spec> {
  readonly sensitive: true;
  /** An equality hash beside the sealed value, so `=`, `in` and a unique rule work on it. */
  readonly lookup?: S["kind"] extends LookupKind ? boolean : never;
  readonly ai?: false;
  readonly erase?: EraseOf<S>;
}

/** The options of `.pii({...})`, typed by the field's kind (decisions 7.11 part 1). */
export type PiiOptions<S extends Spec> = PlainPii<S> | (S["kind"] extends SensitiveKind ? SealedPii<S> : never);

// ── Sequences: `.sequence({...})` (decisions 7.17 part 2) ──

/** The options of `.sequence({...})`; `format` is the only one needed. */
export interface SequenceOptions {
  /** `gapless` (default): no gap, drawn inside the write; `fast`: may leave gaps, never waits on another write. */
  readonly kind?: "gapless" | "fast";
  /** Literal text, `{year}` `{yy}` `{month}` `{day}`, and the counter `{n}` or `{n:W}` once; `{{` and `}}` write a brace. */
  readonly format: string;
  /** When a series starts again at `start` (default `never`); the format must show the period. */
  readonly reset?: "never" | "year" | "month" | "day";
  /**
   * Up to 4 stored fields of the model without a compute whose values pick the series (a company, a kind of
   * document); a reference among them keeps the default restrict or cascades, never sets null.
   */
  readonly scope?: readonly string[];
  /**
   * A stored date field of the model dating the series; without it, the tenant's today. The write that
   * numbers a record fills a null date with the tenant's today, so a field whose null means something
   * (a quotation not yet quoted) is not the series date: name another date field, or none.
   */
  readonly date?: string;
  /** `"create"` (default), or `{ when: { <enum field>: [values] } }`: numbered when the field reaches a value (gapless only). */
  readonly assign?: "create" | { readonly when: { readonly [field: string]: readonly string[] } };
  /** The first number of every new series (default 1). */
  readonly start?: number;
}

const SEQUENCE_KEYS: ReadonlySet<string> = new Set(["kind", "format", "reset", "scope", "date", "assign", "start"]);
const RESETS: ReadonlySet<string> = new Set(["never", "year", "month", "day"]);

function refuseSequence(code: string, reason: string, fix: string): never {
  throw new DefinitionError(`${reason} (zn check ${code})`, fix, CODES.authoring);
}

/** The manifest `sequence` of `.sequence(options)`, every key filled; what one declaration shows on its own is checked here. */
function sequenceJson(options: SequenceOptions): SequenceJson {
  if (typeof options !== "object" || options === null || Array.isArray(options)) {
    refuseSequence("ZN-E430", ".sequence() takes an object", 'pass the options, e.g. .sequence({ format: "INV-{n:5}" })');
  }
  for (const key of Object.keys(options)) {
    if (!SEQUENCE_KEYS.has(key)) refuseSequence("ZN-E430", `.sequence() has no option ${JSON.stringify(key)}`, `use: ${[...SEQUENCE_KEYS].join(", ")}`);
  }
  const kind = options.kind ?? "gapless";
  if (kind !== "gapless" && kind !== "fast") refuseSequence("ZN-E430", `${JSON.stringify(kind)} is not a sequence kind`, 'use "gapless" or "fast"');
  const start = options.start ?? 1;
  if (!Number.isSafeInteger(start) || start < 1) {
    refuseSequence("ZN-E430", `start ${String(start)} is not a whole number from 1`, `start at a whole number from 1 to ${Number.MAX_SAFE_INTEGER}`);
  }
  if (typeof options.format !== "string") refuseSequence("ZN-E431", "a sequence needs a format", 'give one, e.g. format: "INV-{n:5}"');
  const parsed = parseFormat(options.format);
  if ("problem" in parsed) {
    refuseSequence("ZN-E431", `format ${JSON.stringify(options.format)}: ${parsed.reason}`, "write literal text with {n} or {n:W} once, and {year}, {yy}, {month} or {day}; {{ and }} write a brace");
  }
  const reset = options.reset ?? "never";
  if (!RESETS.has(reset)) refuseSequence("ZN-E432", `${JSON.stringify(reset)} is not a reset period`, 'use "never", "year", "month" or "day"');
  if (!showsPeriod(parsed.parts, reset)) {
    refuseSequence(
      "ZN-E432",
      `the format ${JSON.stringify(options.format)} does not show the period a ${reset} reset starts again in, so two periods would issue the same text`,
      "add the period's parts to the format (year: {year} or {yy}; month: also {month}; day: also {day}), or reset never",
    );
  }
  const scope = options.scope ?? [];
  if (!Array.isArray(scope) || scope.length > SCOPE_MAX) {
    refuseSequence("ZN-E433", `a sequence's scope lists at most ${SCOPE_MAX} fields`, `pick the series by at most ${SCOPE_MAX} fields of the model`);
  }
  scope.forEach((field, k) => {
    if (typeof field !== "string" || !SNAKE.test(field)) refuseSequence("ZN-E433", `scope entry ${JSON.stringify(field)} is not a field name`, "name fields of the model in snake_case");
    if (scope.indexOf(field) !== k) refuseSequence("ZN-E433", `${field} is named twice in the scope`, "name each scope field once");
  });
  if (options.date !== undefined && (typeof options.date !== "string" || !SNAKE.test(options.date))) {
    refuseSequence("ZN-E434", `date ${JSON.stringify(options.date)} is not a field name`, "name a stored date field of the model, or leave date out for the tenant's today");
  }
  const assign = assignJson(options.assign ?? "create", kind);
  if (assign !== "create") {
    const [when] = Object.keys(assign.when);
    if (when !== undefined && scope.includes(when)) {
      refuseSequence(
        "ZN-E433",
        `${when} picks the series and also numbers the record (assign when), so a numbered record could never change it again`,
        "pick the series by another field than the one assign: { when } names",
      );
    }
  }
  return Object.freeze({
    kind,
    format: options.format,
    reset,
    scope: Object.freeze([...scope]),
    date: options.date ?? null,
    assign,
    start,
  });
}

function assignJson(assign: unknown, kind: "gapless" | "fast"): SequenceJson["assign"] {
  if (assign === "create") return "create";
  const fix = `use assign: "create", or { when: { <enum field>: [1 to ${WHEN_MAX} of its values] } }`;
  const when = typeof assign === "object" && assign !== null && Object.keys(assign).length === 1 ? (assign as { readonly when?: unknown }).when : undefined;
  if (typeof when !== "object" || when === null || Array.isArray(when)) refuseSequence("ZN-E435", `assign ${JSON.stringify(assign)} is neither "create" nor { when: {...} }`, fix);
  const entries = Object.entries(when);
  const [entry] = entries;
  if (entry === undefined || entries.length !== 1) refuseSequence("ZN-E435", `when names ${entries.length} fields; it names exactly one`, fix);
  const [field, values] = entry;
  if (!SNAKE.test(field)) refuseSequence("ZN-E435", `when field ${JSON.stringify(field)} is not a field name`, fix);
  if (!Array.isArray(values) || values.length < 1 || values.length > WHEN_MAX || new Set(values).size !== values.length || values.some((v) => typeof v !== "string" || !SNAKE.test(v))) {
    refuseSequence("ZN-E435", `when ${field} lists ${JSON.stringify(values)}; it lists 1 to ${WHEN_MAX} distinct values of the enum`, fix);
  }
  if (kind === "fast") {
    refuseSequence("ZN-E435", "a fast sequence draws while the write is rendered, so it can only number at create", 'use assign: "create", or kind: "gapless"');
  }
  return Object.freeze({ when: Object.freeze({ [field]: Object.freeze([...(values as string[])]) }) });
}

/**
 * The sequence of field `name` of `owner` against the rest of its chain: what the framework fills is
 * never declared beside it (ZN-E437), and its maximum holds the widest number (ZN-E436).
 */
function numbered(owner: string, name: string, s: Held, sources: { readonly compute?: ComputeOptions; readonly defaultFunction?: string }): SequenceJson {
  const sequence = s.sequence;
  if (sequence === undefined) throw new DefinitionError(`field ${owner}.${name} is not numbered`);
  const also = [
    s.default !== undefined ? ".default()" : "",
    sources.defaultFunction !== undefined ? "a defaults entry" : "",
    s.computed !== undefined || sources.compute !== undefined ? ".computed()" : "",
    s.required === true ? ".required()" : "",
    s.pii === true ? ".pii()" : "",
    s.sensitive === true ? "sensitive" : "",
    s.lookup === true ? "lookup" : "",
  ].filter((what) => what !== "");
  if (also.length > 0) {
    refuseSequence("ZN-E437", `field ${owner}.${name} is numbered by the framework and also declares ${also.join(", ")}`, "remove them: the framework fills the number, and a number identifies a document, not a person");
  }
  const parsed = parseFormat(sequence.format);
  const widest = "problem" in parsed ? 0 : widestOf(parsed.parts);
  if (s.type.kind === "string" && s.type.max !== undefined && s.type.max < widest) {
    refuseSequence("ZN-E436", `field ${owner}.${name} holds at most ${s.type.max} characters and its widest number has ${widest}`, `raise .max() to at least ${widest}, or remove it`);
  }
  return sequence;
}

// ── Caller checks' field (decisions 2.2 "Caller checks") ──

/**
 * Why a write cannot set the field `chain` declares, or `undefined` when it can: computed, numbered by a
 * sequence, or `.readonly()`. A caller check points a failure at an editable field only.
 */
export function chainLock(chain: FieldChain): "computed" | "numbered" | "readonly" | undefined {
  const s = state(chain);
  if (s.computed !== undefined) return "computed";
  if (s.sequence !== undefined) return "numbered";
  return s.readonly === true ? "readonly" : undefined;
}
