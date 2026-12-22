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
import type { ComputeOptions, FieldDef, Traits } from "./fields.ts";
import { makeField } from "./fields.ts";
import type { CtxList, CtxValue, DateValue, EqOp, ListOp, Op, OrderOp } from "./filter.ts";
import type { FieldKindName, FieldTypeJson, Json, OnDelete, SubjectJson } from "./manifest.ts";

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
