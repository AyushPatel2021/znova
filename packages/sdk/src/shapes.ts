// The shapes of the authoring contract (`shape.ts`): which options each definition and each field option object
// takes. Every shape is typed from the interface it belongs to, so an option added only to the interface, or only
// here, does not compile (`test/shapes.check.ts`), and neither does a nested object of options left as `"any"`.
// The types keep the table true; the build runs without them, so the table is what it checks.

import type { ActionEntry, Capabilities, ChainFields, CheckEntry, ComputeEntry, DefaultEntry, ExtendSections, ModelSections, RuleEntry, SuggestEntry } from "./define.ts";
import type { ComputedOptions, FieldChain, PiiOptions, SequenceOptions, Spec } from "./chain.ts";
import type { Condition } from "./condition.ts";
import type { AnyFields } from "./fields.ts";
import type { Filter, LooseFields, WindowDef } from "./filter.ts";
import type { RecipeJson, RecipeOptions } from "./generate-recipe.ts";
import type { ChildrenRecipe, ExtendGeneratorDef, GeneratorDef } from "./generator.ts";
import type { MailDef } from "./mail.ts";
import type { MailboxDef } from "./mailbox.ts";
import type { PrincipalOptions } from "./logic.ts";
import type { Fields } from "./model.ts";
import type { ModuleDef } from "./module.ts";
import type { ReportDef } from "./report.ts";
import type { RoleDef } from "./roles.ts";
import type { ScheduleDef } from "./schedule.ts";
import type { ModelRef, Role } from "./security.ts";
import type { ClosedShape, EachShape, FormsShape, Keys, Shape, TaggedShape } from "./shape.ts";
import { P } from "./primordials.ts";

// ── What the types ask of a shape ──

/** Values that are no object of options: plain values, lists, functions, and the objects the SDK makes. */
type NoOptions = string | number | boolean | bigint | symbol | null | undefined | readonly unknown[] | ((...args: never[]) => unknown) | FieldChain | Condition | Filter<AnyFields> | ModelRef<AnyFields> | Role;

/** The objects of options among the values of type `V`. */
type Options<V> = V extends NoOptions ? never : V;

/** The keys of every member of a union. */
type AllKeys<T> = T extends unknown ? keyof T & string : never;
/** The type of option `K` in the members of `T` that have it. */
type At<T, K extends string> = T extends unknown ? (K extends keyof T ? T[K] : never) : never;

/** The other values a place takes beside an object of options, which its shape names in `or`. */
type Or<V> = [Exclude<V, undefined | Options<V>>] extends [never] ? { readonly or?: never } : Exclude<V, undefined | Options<V>> extends boolean ? { readonly or: "boolean" } : { readonly or: "string" };

/** What the table holds for a value of type `V`: `"any"` exactly when no object of options fits there. */
export type Slot<V> = [Options<V>] extends [never] ? "any" : Nested<Options<V>> & Or<V>;

/** One object of options closes its keys; a map takes one shape for every name; a union is a `forms` or a `tagged`. */
type Nested<O> = [keyof O] extends [never] ? EachShape : string extends keyof O ? { readonly each: Slot<O[keyof O]> } : IsUnion<O> extends true ? FormsShape | TaggedShape : { readonly keys: KeysFor<O> };
type IsUnion<T, All = T> = T extends unknown ? ([All] extends [T] ? false : true) : never;

/** Every option of `T`, each with its slot. */
export type KeysFor<T> = { readonly [K in AllKeys<T>]-?: Slot<At<T, K>> };

/** `S` with no key, at any level, that the shape `W` lacks; a `forms` or a `tagged` was held to its own type when it was made. */
type Only<S, W> = [FormsShape] extends [W] ? S : S extends string ? S : { readonly [P in keyof S]: P extends keyof W ? Only<S[P], W[P]> : never };

/** The shape of one object of options: every option of `T`, of all members when `T` is a union, and no other. */
export const closed =
  <T>() =>
  <const S extends KeysFor<T>>(keys: S & Only<S, KeysFor<T>>): { readonly keys: KeysFor<T> } => ({ keys: keys as KeysFor<T> });

/** The members of `T` that have the option `K`, which names the form. */
type Arm<T, K extends string> = T extends unknown ? (K extends keyof T ? T : never) : never;
/** The members of `T` none of the forms `K` names. */
type Unnamed<T, K extends string> = T extends unknown ? ([K & keyof T] extends [never] ? T : never) : never;

/** The shape of a union whose members differ by one option: every form of `T`, each with exactly its options. */
export const forms =
  <T>() =>
  <const K extends string>(of: { readonly [F in K]: KeysFor<Arm<T, F>> } & ([Unnamed<T, K>] extends [never] ? unknown : "a form is missing")): FormsShape => {
    const all: Record<string, Shape> = {};
    for (const form of Object.values<Keys>(of as { readonly [form: string]: Keys })) for (const key of P.keys(form)) all[key] = form[key] ?? "any";
    return { forms: of as { readonly [form: string]: Keys }, all };
  };

/** The member of `T` whose option `G` may be `V`. */
type Tagged<T, G extends string, V> = T extends unknown ? (V extends At<T, G> ? T : never) : never;

/** The shape of a union whose members name themselves in the option `G`: every member, each with exactly its options. */
export const tagged =
  <T, G extends string>(tag: G) =>
  (of: { readonly [V in At<T, G> & string]: KeysFor<Tagged<T, G, V>> }): TaggedShape => ({ tag, of: of as { readonly [value: string]: Keys } });

// ── Models ──

type F = ChainFields;

const COMPUTE = forms<ComputeEntry<F, string>>()({ formula: { formula: "any" }, get: { uses: "any", get: "any" } });
const DEFAULT = closed<DefaultEntry<F, string>>()({ get: "any" });
const CHECK = forms<CheckEntry<F>>()({
  unique: { unique: "any", message: "any" },
  where: { where: "any", message: "any" },
  caller: { caller: "any", message: "any", field: "any" },
  test: { uses: "any", test: "any", message: "any", field: "any" },
  batch: { uses: "any", batch: "any", message: "any", field: "any" },
});
const SUGGEST = closed<SuggestEntry<F>>()({ uses: "any", get: "any" });
const ACTION_BASE = { label: "any", help: "any", ai: "any", records: "any", roles: "any", uses: "any", writes: "any", sends: "any", params: { each: "any" }, when: "any", target: "any" } as const;
const ACTION = forms<ActionEntry<F>>()({ run: { ...ACTION_BASE, run: "any" }, batch: { ...ACTION_BASE, batch: "any" } });
const RULE = closed<RuleEntry<F>>()({ roles: "any", restrict: "any", ops: "any", where: "any" });
const FIELD_ACCESS = { each: { keys: { read: "any", write: "any" } } } as const;
const CAPABILITIES = closed<Capabilities<F>>()({
  history: "any",
  timeline: { keys: { post: "any", internal: "any" }, or: "boolean" },
  search: "any",
  embed: "any",
  files: "any",
  analytics: "any",
  immutableWhen: "any",
  brand: { keys: { logo: "any", color: "any", accent: "any" } },
  currency: { keys: { code: "any", decimals: "any", symbol: "any" } },
});
const PRINCIPAL = closed<PrincipalOptions<Fields>>()({
  login: "any",
  active: "any",
  roles: "any",
  company: "any",
  companies: "any",
  tz: "any",
  language: { keys: { model: "any", user: "any", path: "any" } },
});

const MODEL = closed<ModelSections<F>>()({
  label: "any",
  help: "any",
  display: "any",
  order: "any",
  fields: { each: "any" },
  capabilities: CAPABILITIES,
  principal: PRINCIPAL,
  computes: { each: COMPUTE },
  defaults: { each: DEFAULT },
  checks: { each: CHECK },
  suggest: { each: SUGGEST },
  actions: { each: ACTION },
  access: { keys: { can: { each: "any" }, rules: { each: RULE }, follow: "any", fields: FIELD_ACCESS } },
  person: "any",
  retention: { keys: { field: "any", after: "any", action: "any", min: "any" } },
});

const EXTENSION = closed<ExtendSections<F, string>>()({
  fields: { each: "any" },
  computes: { each: COMPUTE },
  defaults: { each: DEFAULT },
  checks: { each: "any" },
  access: { keys: { can: { each: "any" }, rules: { each: RULE }, fields: FIELD_ACCESS } },
  actions: { each: ACTION },
});

// ── The module, its roles, schedules, mail and reports ──

const MODULE = closed<ModuleDef>()({ name: "any", version: "any", framework: "any", label: "any", summary: "any", depends: "any", bridge: "any", disabled: "any", language: "any" });
const ROLES: EachShape = { each: closed<RoleDef>()({ label: "any", help: "any", implies: "any" }) };
const SCHEDULE = closed<ScheduleDef<AnyFields>>()({ name: "any", label: "any", help: "any", cron: "any", function: "any", runAs: "any", model: "any", filter: "any", reads: "any" });
const MAIL = closed<MailDef>()({
  label: "any",
  help: "any",
  model: "any",
  records: "any",
  stream: "any",
  to: "any",
  language: "any",
  company: "any",
  from: { keys: { path: "any" }, or: "string" },
  replies: "any",
  roles: "any",
  extra: "any",
  subject: "any",
  reads: "any",
  data: "any",
  list: "any",
  expires: "any",
  timeline: "any",
  ai: "any",
  customize: "any",
});
const MAILBOX = closed<MailboxDef>()({ label: "any", help: "any", model: "any", role: "any", accept: "any", create: "any", reply: "any", acknowledge: "any", writes: "any" });
const REPORT = closed<ReportDef>()({ label: "any", help: "any", model: "any", roles: "any", records: "any", language: "any", filename: "any", data: "any", reads: "any", customize: "any", ai: "any" });

// ── Volume generators ──

const SPAN = { kind: "any", null_bp: "any", min: "any", max: "any" } as const;
const DAYS = { kind: "any", null_bp: "any", from: "any", to: "any" } as const;
/** One recipe, as `recipe.*` writes it or as an author writes it by hand. */
export const RECIPE = tagged<RecipeJson, "kind">("kind")({
  int: { ...SPAN, dist: "any" },
  decimal: { ...SPAN, dist: "any" },
  money: { ...SPAN, dist: "any" },
  date: DAYS,
  instant: DAYS,
  enum: { kind: "any", null_bp: "any", weights: "any" },
  bool: { kind: "any", null_bp: "any", share_bp: "any" },
  text: SPAN,
  pick: { kind: "any", null_bp: "any", dist: "any" },
  pattern: { kind: "any", null_bp: "any", pattern: "any" },
  fake: { kind: "any", null_bp: "any", fake: "any" },
  fn: { kind: "any", null_bp: "any", function: "any" },
});
const CHILDREN = { each: closed<ChildrenRecipe>()({ min: "any", max: "any", dist: "any" }) };
const GENERATOR = closed<GeneratorDef>()({ fields: { each: RECIPE }, children: CHILDREN, trashed: "any" });
const GENERATOR_EXTENSION = closed<ExtendGeneratorDef>()({ fields: { each: RECIPE }, children: CHILDREN });

// ── What the functions of the public entry and the methods of a field chain take ──

/** The functions of `@znova/sdk` that take a definition or an object of options, each with its shape. */
export const DEFINITIONS = {
  defineModule: MODULE,
  defineRoles: ROLES,
  defineSchedule: SCHEDULE,
  extend: EXTENSION,
  extendGenerator: GENERATOR_EXTENSION,
  generator: GENERATOR,
  mail: MAIL,
  mailbox: MAILBOX,
  model: MODEL,
  report: REPORT,
  within: closed<WindowDef<LooseFields>>()({ start: "any", end: "any", from: "any", to: "any" }),
} as const satisfies { readonly [name: string]: Shape };

/** The methods of a field chain that take an object of options. */
export const CHAIN_OPTIONS = {
  pii: { ...closed<PiiOptions<Spec>>()({ sensitive: "any", lookup: "any", ai: "any", erase: "any" }), or: "boolean" },
  computed: closed<ComputedOptions>()({ store: "any" }),
  sequence: closed<SequenceOptions>()({
    kind: "any",
    format: "any",
    reset: "any",
    scope: "any",
    date: "any",
    assign: { keys: { when: { each: "any" } }, or: "string" },
    start: "any",
  }),
} as const satisfies { readonly [method: string]: ClosedShape };

/** The options of the recipe builders: with a distribution where one applies, else the null share alone. */
export const RECIPE_OPTIONS = {
  drawn: closed<RecipeOptions>()({ dist: "any", null: "any" }),
  plain: closed<Omit<RecipeOptions, "dist">>()({ null: "any" }),
} as const satisfies { readonly [name: string]: ClosedShape };
