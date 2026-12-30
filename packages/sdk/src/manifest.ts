// The compiled manifest as JSON: a mirror of `crates/zn-engine/src/manifest.rs`, which is the contract.
// Keys are listed in the Rust field order; optional keys are omitted when they hold the default, exactly as
// the Rust serializer writes them, so a manifest round-trips through the engine unchanged.

import type { FilterJson } from "./filter.ts";
import type { ManifestFormulaJson } from "./formula.ts";

export const MANIFEST_FORMAT = 1;

export type Json = null | boolean | number | string | readonly Json[] | { readonly [key: string]: Json };

export interface ManifestJson {
  readonly format: number;
  readonly module: ModuleInfoJson;
  readonly models?: readonly ModelJson[];
  readonly extensions?: readonly ModelExtensionJson[];
  readonly roles?: readonly RoleJson[];
  readonly access?: readonly ModelAccessJson[];
  readonly rules?: readonly RecordRuleJson[];
  readonly principal?: PrincipalJson;
  /** From `schedules.ts`, sorted by name. */
  readonly schedules?: readonly ScheduleJson[];
  /** From `mail/<name>/<name>.ts`, sorted by id. */
  readonly mails?: readonly MailJson[];
  /** From `mailboxes.ts`, sorted by id. */
  readonly mailboxes?: readonly MailboxJson[];
  /** From `reports/<name>/<name>.ts`, sorted by id; the build adds each layout and asset list. */
  readonly reports?: readonly ReportJson[];
  /** From `partials/<name>.html`, sorted by id, written by the build. */
  readonly partials?: readonly TemplateFileJson[];
  /** From `patches/<name>.html`, sorted by id, written by the build. */
  readonly patches?: readonly TemplateFileJson[];
  /** From `views/<name>.vue`, each root's declaration, sorted by id, written by the build (decisions 4.2 part 11). */
  readonly views?: readonly ViewJson[];
  /** From `views/<name>.vue` files whose root is `<patch>`, sorted by id, written by the build (decisions 4.4). */
  readonly view_patches?: readonly ViewPatchJson[];
  /** Written by the build from `logic/*.ts`, never by definitions. */
  readonly logic?: LogicJson;
}

export interface ModuleInfoJson {
  readonly name: string;
  readonly version: string;
  readonly framework: string;
  readonly label: string;
  readonly summary: string;
  readonly depends?: readonly string[];
  readonly bridge?: true;
  /** Module files switched off for debugging (`models/<file>.ts`, `logic/<file>.ts`), sorted. */
  readonly disabled?: readonly string[];
  /** The BCP 47 tag of the language the labels are written in; absent is `en` (decisions 7.20 part 8). */
  readonly language?: string;
}

export interface ModelJson {
  readonly id: string;
  readonly stable_id: number;
  readonly label: string;
  readonly help: string;
  readonly fields: readonly FieldJson[];
  readonly order?: readonly OrderTermJson[];
  readonly display?: string;
  readonly capabilities?: CapabilitiesJson;
  readonly constraints?: readonly ConstraintJson[];
  readonly actions?: readonly ActionJson[];
  /** A `ref` field of the model: its rows are reachable exactly when the parent row is (`access.follow`). */
  readonly follow?: string;
  /** The model represents a person: an erasure starts at one of its records (decisions 7.11). */
  readonly person?: true;
  readonly retention?: RetentionJson;
}

export interface ModelExtensionJson {
  readonly target: string;
  readonly fields: readonly FieldJson[];
  /** Logic and caller checks of the target this module switches off, by name, sorted. */
  readonly disable?: readonly string[];
  /** Actions this module adds to the target, run by its own logic. */
  readonly actions?: readonly ActionJson[];
}

export interface FieldJson {
  readonly name: string;
  readonly stable_id: number;
  readonly label: string;
  readonly help: string;
  readonly type: FieldTypeJson;
  readonly required?: true;
  readonly readonly?: true;
  readonly index?: true;
  readonly pii?: boolean;
  readonly secret?: true;
  /** Personal data stored sealed (decisions 7.11); implies `pii`. */
  readonly sensitive?: true;
  /** A sensitive field with an equality hash: filtered with `=`, `in` and null tests, unique through it. */
  readonly lookup?: true;
  /** The value an anonymisation writes to this personal field. */
  readonly erase?: Json;
  /** A personal field AI paths may see; without it, the field will be masked there once the AI path is built (decisions 7.11 part 7). */
  readonly ai?: true;
  /** Holds text from outside the tenant's people: an AI tool that reads a value taints its run (decisions 7.19 part 6). */
  readonly untrusted?: true;
  /** On a `ref`: what erasing the person it points at does to this record. */
  readonly subject?: SubjectJson;
  readonly default?: Json;
  readonly compute?: ComputeJson;
  readonly default_function?: string;
  /** The framework numbers the record (decisions 7.17); every key written. */
  readonly sequence?: SequenceJson;
}

/** What an erasure does to a record whose `ref` points at the person: `{ retain: reason }` keeps it. */
export type SubjectJson = "anonymise" | "delete" | { readonly retain: string };

/** A model's retention policy: records whose `field` is older than `after` days go (`zn maintain`). */
export interface RetentionJson {
  readonly field: string;
  /** Days. */
  readonly after: number;
  readonly action: "delete" | "anonymise";
  /** The least period in days a tenant may set; `after` when left out. */
  readonly min?: number;
}

export type OnDelete = "restrict" | "cascade" | "set_null";

export type FieldTypeJson =
  | { readonly kind: "string"; readonly max?: number }
  | { readonly kind: "text" | "rich_text" | "email" | "phone" | "url" }
  | { readonly kind: "bool" | "int" | "date" | "datetime" | "json" }
  | { readonly kind: "decimal"; readonly precision: number; readonly scale: number }
  | { readonly kind: "money"; readonly currency: string }
  | { readonly kind: "enum"; readonly values: readonly EnumValueJson[] }
  | { readonly kind: "ref"; readonly target: string; readonly on_delete?: "cascade" | "set_null" }
  | { readonly kind: "ref_many"; readonly target: string }
  | { readonly kind: "children"; readonly target: string; readonly inverse: string }
  | { readonly kind: "file"; readonly max_bytes?: number; readonly mime?: readonly string[] };

export type FieldKindName = FieldTypeJson["kind"];

/** Every field kind the manifest knows, in the Rust declaration order. */
export const FIELD_KINDS: readonly FieldKindName[] = [
  "string",
  "text",
  "rich_text",
  "email",
  "phone",
  "url",
  "bool",
  "int",
  "decimal",
  "money",
  "date",
  "datetime",
  "enum",
  "ref",
  "ref_many",
  "children",
  "json",
  "file",
];

export interface EnumValueJson {
  readonly key: string;
  readonly label: string;
}

export interface ComputeJson {
  readonly function: string;
  readonly depends: readonly string[];
  readonly store?: true;
  /** A `formula` compute's recorded expression; `function` is the bundle's evaluation of it. */
  readonly formula?: ManifestFormulaJson;
}

export interface OrderTermJson {
  readonly field: string;
  readonly desc?: true;
}

export interface CapabilitiesJson {
  readonly history?: true;
  readonly timeline?: TimelineJson;
  readonly search?: readonly string[];
  readonly embed?: readonly string[];
  readonly files?: true;
  readonly analytics?: true;
  readonly immutable_when?: FilterJson;
  /** The company model's logo and colours for templates (decisions 7.24 part 8). */
  readonly brand?: BrandJson;
  /** The model that holds currencies: its code, decimals and symbol fields (decisions 7.20 part 2). */
  readonly currency?: CurrencyCapabilityJson;
}

/** `capabilities.currency`: field names of the model. */
export interface CurrencyCapabilityJson {
  /** A required `string` field with a unique constraint on it alone. */
  readonly code: string;
  /** A required `int` field that is not computed. */
  readonly decimals: string;
  /** A `string` field. */
  readonly symbol?: string;
}

/** `capabilities.brand`: field names of the model. */
export interface BrandJson {
  /** A `file` field. */
  readonly logo: string;
  /** A `string` field holding a six-digit hex colour. */
  readonly color: string;
  /** A `string` field holding a six-digit hex colour. */
  readonly accent: string;
}

export type ConstraintJson =
  | { readonly kind: "unique"; readonly name: string; readonly fields: readonly string[]; readonly message: string }
  | { readonly kind: "check"; readonly name: string; readonly filter: FilterJson; readonly message: string }
  | { readonly kind: "logic"; readonly name: string; readonly function: string; readonly depends: readonly string[]; readonly message: string }
  /** A condition on the written row that may name the caller, judged at write time (decisions 2.2 "Caller checks"). */
  | { readonly kind: "caller"; readonly name: string; readonly filter: FilterJson; readonly message: string; readonly field?: string };

export interface RoleJson {
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly implies?: readonly string[];
}

export interface ModelAccessJson {
  readonly model: string;
  readonly role: string;
  readonly read?: true;
  readonly create?: true;
  readonly update?: true;
  readonly delete?: true;
}

export interface RecordRuleJson {
  readonly name: string;
  readonly model: string;
  readonly roles?: readonly string[];
  readonly filter: FilterJson;
  readonly ops: RuleOpsJson;
}

export interface RuleOpsJson {
  readonly read?: true;
  readonly create?: true;
  readonly update?: true;
  readonly delete?: true;
}

/** What AI may do with an action: apply it, dry-run it for confirmation, or never touch it. */
export type AiMode = "auto" | "confirm" | "never";

/** How many records an action runs on; `none` is a model-level action with an empty batch. */
export type RecordsMode = "one" | "many" | "none";

export interface ActionJson {
  readonly name: string;
  readonly label: string;
  readonly help: string;
  readonly function: string;
  readonly ai: AiMode;
  readonly records: RecordsMode;
  readonly roles?: readonly string[];
  readonly reads?: readonly string[];
  readonly params?: readonly ParamJson[];
  /** The records the action applies to; it is refused on any other. */
  readonly when?: FilterJson;
  /** The fields of its records the action sets, sorted; it may set no other. */
  readonly writes?: readonly string[];
  /** The mails the action may send (`ctx.after.mail`), sorted; it may send no other. */
  readonly sends?: readonly string[];
  /** Where a screen the action opens may appear, the default first (decisions 4.5); left out: `["current"]`. */
  readonly targets?: readonly string[];
}

/** One argument of an action: a value of a field kind, never stored. */
export interface ParamJson {
  readonly name: string;
  readonly label: string;
  readonly help: string;
  readonly type: FieldTypeJson;
  readonly required?: true;
  readonly pii?: boolean;
  readonly default?: Json;
}

/** The bundle file, relative to the module folder; the only value `logic.file` takes. */
export const LOGIC_FILE = "dist/logic.js";

export interface LogicJson {
  readonly file: string;
  readonly sha256: string;
  readonly exports: readonly string[];
  readonly files: readonly LogicFileJson[];
}

export interface LogicFileJson {
  /** `logic/<name>.ts`, or `@znova/sdk/<library>` for an SDK library inlined into the bundle. */
  readonly path: string;
  /** Bundle line of the file's first line, from 1. */
  readonly line: number;
}

export interface PrincipalJson {
  readonly model: string;
  readonly login: string;
  readonly active: string;
  /** `<ref_many field>.<key field of the role model>`. */
  readonly roles: string;
  readonly company: string;
  readonly companies: string;
  readonly tz?: string;
  /** Where a user's language is read (decisions 7.20 part 8). */
  readonly language?: PrincipalLanguageJson;
}

/** `principal.language`: a model of the module with one row per user, and the path to the tag. */
export interface PrincipalLanguageJson {
  readonly model: string;
  /** Required `ref` field to the principal model, unique on its own. */
  readonly user: string;
  /** At most two `ref` hops, then a `string` field holding a BCP 47 tag (`language.code`). */
  readonly path: string;
}

/** Logic run on a timetable (`schedules.ts`), each firing a job run as `run_as`. */
export interface ScheduleJson {
  readonly name: string;
  readonly label: string;
  readonly help: string;
  /** Five fields, read in UTC: minute hour day-of-month month day-of-week. */
  readonly cron: string;
  readonly function: string;
  readonly run_as: string;
  readonly model?: string;
  readonly filter?: FilterJson;
  readonly reads?: readonly string[];
}

/** `capabilities.timeline`: messages, notes and threads on each record. */
export interface TimelineJson {
  /** The role that may post; without it, the model's update right. */
  readonly post?: string;
  /** The role that sees and writes internal notes. */
  readonly internal?: string;
}

export type MailStream = "transactional" | "campaign";

/** Who a mail is from: the company's address, the caller's, or an email field of the record. */
export type MailFromJson = "company" | "user" | { readonly path: string };

/** A mail a module sends (`mail/<name>/<name>.ts`). Keys in the Rust field order. */
export interface MailJson {
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly model: string;
  readonly records: "one" | "many";
  readonly stream: MailStream;
  readonly to: readonly string[];
  readonly language?: string;
  readonly company?: string;
  /** Left out for `"company"`, the default. */
  readonly from?: MailFromJson;
  readonly replies?: "anyone" | "recipients";
  readonly roles: readonly string[];
  readonly extra?: readonly string[];
  readonly subject: string;
  readonly reads?: readonly string[];
  readonly data?: string;
  readonly list?: string;
  readonly expires_s?: number;
  readonly timeline?: true;
  readonly ai: AiMode;
  /** Roles that may save a tenant's override, besides account-wide administrators. */
  readonly customize?: readonly string[];
  /** `<name>.html`, added by the build. */
  readonly html: string;
  /** `<name>.css`, added by the build. */
  readonly css: string;
  /** `<name>.txt` when the folder has one, added by the build. */
  readonly text?: string;
}

/** A report a module prints (`reports/<name>/<name>.ts`, decisions 7.24 part 3). Keys in the Rust field order. */
export interface ReportJson {
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly model: string;
  readonly roles: readonly string[];
  readonly records: "one" | "many";
  readonly language?: string;
  readonly filename?: string;
  readonly data?: string;
  readonly reads?: readonly string[];
  readonly customize?: readonly string[];
  readonly ai: "never";
  /** `<name>.html`, added by the build. */
  readonly layout: string;
  /** The file names of `assets/`, sorted, added by the build. */
  readonly assets?: readonly string[];
}

/** A partial or a patch of templates: its id and the file's text, both written by the build. */
export interface TemplateFileJson {
  readonly id: string;
  readonly source: string;
}

/**
 * A view's root declaration (`views/<name>.vue`, decisions 4.2 part 11.3). Keys in the Rust field order;
 * the optional keys are written only when the author wrote them.
 */
export interface ViewJson {
  /** `<module>:<file name>`. */
  readonly id: string;
  /** The kind the root's tag names (`board`, a module's `mail:timeline`); `zn check` knows which exist. */
  readonly kind: string;
  readonly model: string;
  readonly label?: string;
  /** The default grouping as the query model's `group_by` takes it; never written empty. */
  readonly group_by?: readonly GroupTermJson[];
  readonly page?: number;
  readonly columns?: number;
  readonly lanes?: number;
  readonly lane_page?: number;
  readonly rows?: number;
  readonly start?: string;
  readonly end?: string;
  /** The kind's options the author set (decisions 4.2 part 12), by manifest name, sorted; never written empty. */
  readonly options?: Readonly<Record<string, OptionValueJson>>;
  /** The root's children (decisions 4.4 part 1); left out when the root has none, never written empty. */
  readonly template?: readonly ViewNodeJson[];
}

/** A date bucket of a group term. */
export type BucketJson = "day" | "week" | "month" | "quarter" | "year";

/**
 * A term of a view's default grouping: a field name for a plain term, else the object with its bucket or
 * its axis (rows when absent, so only `columns` is written); never an object with neither.
 */
export type GroupTermJson =
  | string
  | { readonly field: string; readonly bucket: BucketJson; readonly axis?: "columns" }
  | { readonly field: string; readonly bucket?: BucketJson; readonly axis: "columns" };

/** One value of a view option: a whole number, a yes or no, or a word. */
export type OptionScalar = number | boolean | string;

/**
 * A view option as written: one value for every device, else a value per device class with the general one, when
 * there is one, under `all`; never an empty object, never `all` alone.
 */
export type OptionValueJson = OptionScalar | Readonly<Record<string, OptionScalar>>;

export type MailAccept = "anyone" | "known" | "aligned";

/** An inbound handler (`mailboxes.ts`). */
export interface MailboxJson {
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly model: string;
  readonly role: string;
  /** Left out for `"anyone"`, the default. */
  readonly accept?: MailAccept;
  readonly create: string;
  readonly reply?: string;
  readonly acknowledge?: string;
  readonly writes: readonly string[];
}

/** A numbered field's `sequence` (decisions 7.17 part 2), every key filled by `.sequence({...})`. */
export interface SequenceJson {
  /** `gapless` draws inside the write (no gap); `fast` from a block reserved before it. */
  readonly kind: "gapless" | "fast";
  /** Literal text, `{year}` `{yy}` `{month}` `{day}`, and the counter `{n}` or `{n:W}` once. */
  readonly format: string;
  readonly reset: "never" | "year" | "month" | "day";
  /** Fields of the model whose values pick the series, in order. */
  readonly scope: readonly string[];
  /** A stored date field dating the series; null: the tenant's today. */
  readonly date: string | null;
  /** Numbered by the create, or by the write that leaves the enum field at one of the values. */
  readonly assign: "create" | { readonly when: { readonly [field: string]: readonly string[] } };
  /** The first number of every new series. */
  readonly start: number;
}

// ── a view's template tree and a module's view patches | views pipeline contract (#710) ──

/**
 * One node of a view's template tree (decisions 4.4 part 1): exactly one of an element, a text or an
 * interpolation, each with the line it starts on. Keys in the Rust field order, written only when they apply;
 * an optional list or map is left out when empty, never written empty.
 */
export type ViewNodeJson = ViewElementJson | ViewTextJson | ViewInterpolationJson;

/** An HTML element, a component or a `<template>`. */
export interface ViewElementJson {
  /** As written: lowercase HTML, kebab-case components. */
  readonly tag: string;
  readonly line: number;
  /** Static attributes, sorted by key; a bare attribute is `""`. */
  readonly attributes?: { readonly [key: string]: string };
  /** In written order. */
  readonly directives?: readonly ViewDirectiveJson[];
  readonly children?: readonly ViewNodeJson[];
}

/** Text as Vue's template compile sees it: entities decoded, white space condensed. */
export interface ViewTextJson {
  readonly text: string;
  readonly line: number;
}

/** The expression of `{{ }}`. */
export interface ViewInterpolationJson {
  readonly interpolation: string;
  readonly line: number;
}

/**
 * A directive as Vue's parser decided its parts: `:x` is `bind`, `@x` is `on`, `#x` is `slot`; a same-name
 * shorthand carries the expression Vue compiles for it (the camelized argument).
 */
export interface ViewDirectiveJson {
  /** Without `v-`: `if`, `bind`, `on`, `slot`. */
  readonly name: string;
  readonly argument?: string;
  /** In written order. */
  readonly modifiers?: readonly string[];
  readonly expression?: string;
  readonly line: number;
}

/** A patch file of a module (decisions 4.4 part 6). */
export interface ViewPatchJson {
  /** `<module>:<file name>`. */
  readonly id: string;
  /** The view it patches, `<module>:<name>`. */
  readonly view: string;
  readonly line: number;
  /** In file order; always written. */
  readonly ops: readonly ViewOpJson[];
}

/** The six ops, in our own words (4 "Views"). */
export type ViewOpKindJson = "add" | "swap" | "remove" | "set" | "move" | "wrap";

/** Where an add or a move puts its content. */
export type ViewPlaceJson = "above" | "below" | "start" | "end" | "index";

/**
 * One op of a patch: one flat set of keys in the Rust field order, written only when they apply (which keys fit
 * which op is `zn check`'s, `ZN-E535`).
 */
export interface ViewOpJson {
  readonly op: ViewOpKindJson;
  /** `step (" > " step)*`, a step `id` or `tag:id`. */
  readonly target: string;
  /** A move's destination. */
  readonly to?: string;
  /** An add's or a move's place. */
  readonly place?: ViewPlaceJson;
  /** With the `index` place, 0-based. */
  readonly index?: number;
  /** A set's static keys, sorted. */
  readonly attributes?: { readonly [key: string]: string };
  /** A set's directive keys. */
  readonly directives?: readonly ViewDirectiveJson[];
  /** The keys a set drops. */
  readonly unset?: readonly string[];
  /** What an add puts in or a swap puts in place; always written on those ops. */
  readonly content?: readonly ViewNodeJson[];
  /** A wrap's one element, with an explicit id and no children. */
  readonly with?: ViewElementJson;
  readonly line: number;
}
