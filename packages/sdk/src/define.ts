// One file per model (decisions 4 "Module authoring"): fields on top, behaviour below in named sections.
//
//   export const Order = model("sales:order", {
//     label: "Sales order", help: "...", display: "number", order: "ordered_at desc, number",
//     fields:   { number: f.string("Number").help("...").required(), lines: f.children("sales:order_line", "Lines").inverse("order"), ... },
//     computes: { total: { formula: (o) => o.lines.sum((l) => l.amount).round(2) } },
//     defaults: { quoted_on: { get: (ctx) => ctx.today } },
//     checks:   { number_unique: { unique: ["number"], message: "..." }, within_credit_limit: { uses, test(order) { ... }, message } },
//     actions:  { confirm: { label, help, ai: "confirm", uses: (o) => [o.state], run(order, ctx) { order.state = "confirmed"; } } },
//     access:   { can: { user: ["read", "create", "update"], manager: "all" }, rules: { own: { roles: ["user"], ops: ["read"], where: (o, me) => o.salesperson.is(me.user) } } },
//   });
//
//   export const ContactSales = extend("contacts:contact", { fields: { ... }, checks: { some_check: false } });
//
// Evaluated twice: at build time by `zn-build` in its sandbox (this file: sections recorded into the
// manifest and the behaviour report), and inside the logic bundle, where `@znova/sdk` is the small
// runtime of `runtime.ts` that keeps the functions for the generated batch glue.

import { chainComputed, chainDef, chainType, type FieldChain, isChain } from "./chain.ts";
import { type EntryJson, functionName } from "./behaviour.ts";
import { callerConstraint } from "./caller.ts";
import { type CallerConditionOf, type ConditionOf, isCondition, recordCondition } from "./condition.ts";
import { CODES, DefinitionError, requireModelId, requireSnake, requireText } from "./errors.ts";
import type { ComputeOptions, FieldDef } from "./fields.ts";
import type { FilterJson } from "./filter.ts";
import { type FormulaEntry, formulaPaths, recordFormula } from "./formula.ts";
import { action, logic, type PrincipalOptions } from "./logic.ts";
import type { ActionJson, AiMode, Json, ModelAccessJson, RecordRuleJson, RecordsMode, RuleOpsJson } from "./manifest.ts";
import { check, type Constraint, defineModel, type Extension, extendModel, type Fields, type Model, type ModelOptions, unique } from "./model.ts";
import { recordPaths } from "./paths.ts";
import { type CopyRules, isSealed, plainCopy, sealed } from "./snapshot.ts";
import type { Created, Draft, FieldsOf, FieldValue, InputOf, Paths, PathRef, Row, SpecOf, Values } from "./rows.ts";
import { DEFAULT_TARGET, isTarget, type Target, TARGET_NAMES } from "./targets.ts";

// ── Section types ──

/** The fields of a model file: one chain each. */
export type ChainFields = { readonly [name: string]: FieldChain };

type Names<F> = keyof F & string;
/** The fields a write sets: neither computed nor `.readonly()` (a numbered field is refused at authoring). */
type Editable<F> = { [K in Names<F>]: SpecOf<F[K]>["computed"] extends true ? never : SpecOf<F[K]>["readonly"] extends true ? never : K }[Names<F>];
type Uses<F> = (record: Paths<F>) => readonly PathRef[];

/** What computes receive besides the record: nothing that depends on who or when (decisions 2.1). */
export type ComputeEntry<F, K extends Names<F>> =
  | {
      /** Every path the compute reads; prefetched for the whole batch. */
      readonly uses: Uses<F>;
      get(record: Row<F>): FieldValue<SpecOf<F[K]>>;
    }
  | FormulaEntry<F>;

/** The call context of defaults, checks and actions (`Params` of decisions 2.1, ids as strings). */
export interface CallCtx {
  /** Epoch milliseconds (UTC) when the request started. */
  readonly now: number;
  /** Days since 1970-01-01 of `now` in the user's time zone. */
  readonly today: number;
  readonly tz: string;
  /** The calling user's id; null in a run as a role (a job) and for the framework's own writes. */
  readonly user: string | null;
  /**
   * The current company; null in a run as a role (it works in no company of its own) and for the
   * framework's own writes (shipped data).
   */
  readonly company: string | null;
  /**
   * The user's companies, lowest id first; `[]` in a run as a role, which works in every company of its
   * tenant without listing them (docs/decisions.md "Role runs in every company"). `null` when the user
   * has more than `ZN_COMPANIES_INLINE`, never a cut list: test membership with a condition on
   * `me.companies`, or page through them in an action (`ctx.moreCompanies()`). On a page call it holds
   * that page (docs/decisions.md 3 "No data caps").
   */
  readonly companies: readonly string[] | null;
  /** How many companies the user has, exactly; 0 in a run as a role. */
  readonly companiesCount: number;
  /**
   * The token of the next page of companies, or `null` when none follows: `ctx.moreCompanies()` in an action asks
   * for it. Defaults and checks see `"0"` above the bound too, but cannot use it: they run once.
   */
  readonly companiesNext: string | null;
}

export interface DefaultEntry<F, K extends Names<F>> {
  /** The value of one new record, as a write gives it (a `ref` takes an id); called for every record created together. */
  get(ctx: CallCtx): InputOf<SpecOf<F[K]>>;
}

/** One failing row of a `batch` check. */
export interface Failure<F> {
  readonly row: Row<F> | number;
  readonly message?: string;
  readonly field?: Names<F>;
}

export type CheckEntry<F> =
  /** No two records share these values (a database index). */
  | { readonly unique: readonly Names<F>[]; readonly message: string }
  /** Every record satisfies the condition (same-record fields only; a database check). */
  | { readonly where: ConditionOf<F>; readonly message: string }
  /**
   * Every row the caller creates, or updates in a field the condition names, satisfies the condition, judged
   * under the caller's context (decisions 2.2 "Caller checks"): the written row's own stored fields against
   * `me.user`, `me.company` or `me.companies`. A failure is refused with `message`.
   */
  | {
      readonly caller: CallerConditionOf<F>;
      readonly message: string;
      /** The field a failure points the user at: an editable field the condition names. */
      readonly field?: Editable<F>;
    }
  /** Run in the sandbox for each record: `true` passes, `false` fails with `message`, a string fails with it. */
  | {
      readonly uses: Uses<F>;
      test(record: Row<F>, ctx: CallCtx): boolean | string;
      readonly message: string;
      /** The field a failure points the user at. */
      readonly field?: Names<F>;
    }
  /** Run once over the rows together (set-level rules); returns the failing rows. */
  | {
      readonly uses: Uses<F>;
      batch(records: readonly Row<F>[], ctx: CallCtx): readonly Failure<F>[];
      readonly message: string;
      readonly field?: Names<F>;
    };

/** An effect an action declares; it runs after the transaction commits (decisions 4, "Effects"). */
export interface Effect {
  /** A job of this module or a dependency, enqueued in the action's transaction. */
  readonly job: string;
  readonly args?: Json;
}

/** Options of one mail send (`ctx.after.mail`). */
export interface SendOptions {
  /** Extra addresses, at most 50 over `to`, `cc` and `bcc`; only for a caller holding the mail's `extra` role. */
  readonly to?: readonly string[];
  readonly cc?: readonly string[];
  readonly bcc?: readonly string[];
  /** Idempotency key, 1 to 200 visible characters (no space or control character): a repeated key sends nothing new (`quote:${o.id}:${o.quoted_on}`: a revised quote re-sends). */
  readonly key?: string;
  /** Send not before this time, epoch milliseconds (UTC). */
  readonly at?: number;
}

/** A record of the action's batch: only those have `set`, so a related record or a child row is none. */
interface BatchRecord {
  readonly id: bigint;
  set(values: never): void;
}

/** Effects declared in an action, run after its transaction commits; a rolled-back action runs none. */
export interface AfterCtx {
  /**
   * Send the mail `id` (listed in the action's `sends`) about `record`: a record of the batch, one this
   * run created, or an id (`order.customer.id` for a mail about a related record). Composed after commit as
   * the caller (decisions 4 "Mail definitions").
   */
  mail(id: string, record: BatchRecord | Created | bigint, options?: SendOptions): void;
  /** A job of this module or a dependency, enqueued in the action's transaction (not built yet: ZN-M053). */
  job(effect: Effect): void;
}

/** What `ctx.open` may name besides the record or the filter (decisions 2.2, 4.5). */
interface OpenBase {
  /**
   * The model whose screen opens. Left out: a created record's own model, else the action's. A record of the batch
   * or a created record must be of the model named; any other record (a related record, a child row) needs it named.
   */
  readonly model?: string;
  /** A view of that model, `<module>:<name>`; left out, the client picks one (decisions 4.3 part 6). */
  readonly view?: string;
  /** One of the action's declared targets; left out, the client applies its order (decisions 4.5 part 4). */
  readonly target?: Target;
}

/**
 * The one screen an action opens once it has run: a record (`record`: a record of the batch, one this run
 * created, an id, or with `model` named a related record or a child row), the model's list under a filter
 * (`filter`: the filter JSON, `["state", "=", "draft"]`, at most 125 levels deep), or the model's list (neither).
 * Never both.
 */
export type OpenScreen = OpenBase &
  (
    | { readonly record: { readonly id: bigint } | Created | bigint; readonly filter?: never }
    | { readonly filter: FilterJson; readonly record?: never }
    | { readonly record?: never; readonly filter?: never }
  );

export interface ActionCtx<P> extends CallCtx {
  /** The caller's arguments, in the JSON encoding of write-set values. */
  readonly args: { readonly [K in keyof P]: Json };
  /** Create a record of any model the module may write; `values` like `set`. */
  create<T extends string>(model: T, values: Values<FieldsOf<T>>): Created<T>;
  /** Delete a record of the batch or one created in this run. */
  delete(record: BatchRecord | Created): void;
  /** Delete any other record, naming its model: a related record, a child row or an id. */
  delete<T extends string>(model: T, record: Row<FieldsOf<T>> | Draft<FieldsOf<T>> | Created<T> | bigint): void;
  /** Tell the caller something once the action has run. */
  message(text: string): void;
  /**
   * Run the action again with the next page of the user's companies in `ctx.companies`, once this call
   * is done (only while `ctx.companiesNext` is not null, else ZN-L620). The writes and messages of every
   * call join one write set, applied once; an action that never asks runs once.
   */
  moreCompanies(): void;
  /** Declare effects to run after commit: `ctx.after.mail(...)`. */
  readonly after: AfterCtx;
  /**
   * Open one screen once the action has run (decisions 4.5), at most once per run: a run over several records
   * opens one screen, so open from `batch`. A second call, a target the action's `target` leaves out, a record
   * with a filter, a record of another model than the one named (or none named for a record that is not of the
   * batch nor created by this run), or a filter that is not JSON data throws ZN-L633.
   */
  open(where: OpenScreen): void;
}

interface ActionBase<F, P> {
  readonly label: string;
  /** What the action does, for users, docs and AI tools. */
  readonly help: string;
  /** What AI may do: `auto` apply, `confirm` dry-run then ask, `never` keep away. */
  readonly ai: AiMode;
  /** `one`, `many` (the default) or `none` (a model-level action with an empty batch). */
  readonly records?: RecordsMode;
  /** Any of these roles may run it (`user` names this module's role; `base:user` another's). */
  readonly roles?: readonly string[];
  /** Fields the action reads besides `id`; prefetched for the batch. */
  readonly uses?: Uses<F>;
  /**
   * The fields of its records the action sets (assignments, `.set()`, relation `.add()`/`.remove()`);
   * setting any other is refused (ZN-M055). Declared, the action's write set and the computes it sets
   * off are known before it runs, so it is planned in 2 round trips (`zn check` suggests it, ZN-E235).
   */
  readonly writes?: readonly Names<F>[];
  /**
   * The mails the action may send with `ctx.after.mail` (`quote_sent` is this module's, `sales:quote_sent`
   * another's); sending any other is refused (ZN-M108). An action that sends is never `ai: "auto"`.
   */
  readonly sends?: readonly string[];
  /** Arguments the caller gives, as field chains. */
  readonly params?: P;
  /** Records it applies to; the action is refused on any other. */
  readonly when?: ConditionOf<F>;
  /**
   * Where a screen the action opens appears (decisions 4.5): one target, or several with the first as
   * the default (`["current", "pane"]`). Left out: `"current"`. Its answer may pick another only from this list.
   */
  readonly target?: Target | readonly [Target, ...Target[]];
}

/** An action returns nothing: a value or a promise is a type error, a call that gives nothing is a body (ZN-M055 at run time). */
export type ActionEntry<F, P extends ChainFields = ChainFields> =
  | (ActionBase<F, P> & { run(record: Draft<F>, ctx: ActionCtx<P>): undefined | void })
  | (ActionBase<F, P> & { batch(records: readonly Draft<F>[], ctx: ActionCtx<P>): undefined | void });

export interface SuggestEntry<F> {
  readonly uses: Uses<F>;
  /** Values to propose while the record is edited (held for the frontend). */
  get(record: Row<F>): Values<F>;
}

export type OpName = "read" | "create" | "update" | "delete";
export type OpList = "all" | readonly OpName[];

export interface RuleEntry<F> {
  /** Roles the rule grants rows to; a rule without roles restricts every role (`restrict: true`). */
  readonly roles?: readonly string[];
  readonly restrict?: true;
  /** Operations the rule covers; all four when left out. */
  readonly ops?: OpList;
  readonly where: ConditionOf<F>;
}

export interface AccessSection<F> {
  /** What each role may do on the model at all: `{ user: ["read", "create"], manager: "all" }`. */
  readonly can?: { readonly [role: string]: OpList };
  /** Which rows: grant rules OR together per role, restrict rules AND for every role. */
  readonly rules?: { readonly [name: string]: RuleEntry<F> };
  /** A child gets its parent's rules through this `ref` field: readable when the parent is, writable when the parent is updatable. */
  readonly follow?: Names<F>;
  /** Field-level access (not in the manifest yet: ZN-M053). */
  readonly fields?: { readonly [K in Names<F>]?: { readonly read?: readonly string[]; readonly write?: readonly string[] } };
}

export interface Capabilities<F> {
  readonly history?: boolean;
  /**
   * Messages, notes and threads on each record: `true`, or `{ post, internal }`: the role that may post
   * (default: the model's update right) and the role that sees internal notes (`user` is this module's).
   */
  readonly timeline?: boolean | { readonly post?: string; readonly internal?: string };
  readonly search?: readonly Names<F>[];
  readonly embed?: readonly string[];
  readonly files?: boolean;
  readonly analytics?: boolean;
  /**
   * Rows cannot change once this holds (posted entries): an update or a delete of one is refused with
   * `ZN-H449`. The row as it stood before the write decides, so the change that makes it hold passes, and
   * so does the rest of that write on the same row. A condition through a relation is judged in the order
   * of the write: change an entry's lines first and post the entry last. A create is not judged. Whoever
   * may read and write the row learns that it is locked, whatever the condition reads. A delete of
   * another record that would delete the row with it, or empty a reference of it, is refused with
   * `ZN-H417`. Not covered yet: lines of a locked record.
   */
  readonly immutableWhen?: ConditionOf<F>;
  /**
   * On the company model (the one the principal's `company` points to): the `file` field holding the
   * logo and the `string` fields holding the main and the accent colour, which mail and reports use
   * (decisions 7.24 part 8).
   */
  readonly brand?: { readonly logo: Names<F>; readonly color: Names<F>; readonly accent: Names<F> };
  /**
   * On the model that holds currencies: the required `string` field with the code (unique on its own),
   * the required `int` field with the decimals its amounts keep, and the optional symbol field
   * (decisions 7.20 part 2). One installed model declares it.
   */
  readonly currency?: { readonly code: Names<F>; readonly decimals: Names<F>; readonly symbol?: Names<F> };
}

type Computed<F> = { [K in Names<F>]: SpecOf<F[K]>["computed"] extends true ? K : never }[Names<F>];

export interface ModelSections<F extends ChainFields> {
  readonly label: string;
  readonly help: string;
  /** The field that shows a record in references and search results. */
  readonly display?: Names<F>;
  /** Default sort: `"ordered_at desc, number"`. */
  readonly order?: string;
  readonly fields: F;
  readonly capabilities?: Capabilities<F>;
  /** This model holds the users (decisions 7.1). */
  readonly principal?: PrincipalOptions<Fields & { readonly [K in Names<F>]: FieldDef }>;
  readonly computes?: { readonly [K in Computed<F>]: ComputeEntry<F, K> };
  readonly defaults?: { readonly [K in Names<F>]?: DefaultEntry<F, K> };
  readonly checks?: { readonly [name: string]: CheckEntry<F> };
  readonly suggest?: { readonly [K in Names<F>]?: SuggestEntry<F> };
  readonly actions?: { readonly [name: string]: ActionEntry<F> };
  readonly access?: AccessSection<F>;
  /** The model represents a person: an erasure starts at one of its records (decisions 7.11). */
  readonly person?: boolean;
  /** Records whose `field` is older than `after` days are deleted or anonymised by `zn maintain`. */
  readonly retention?: { readonly field: Names<F>; readonly after: number; readonly action: "delete" | "anonymise"; readonly min?: number };
}

export interface ExtendSections<F extends ChainFields, T extends string> {
  /** Fields added to the model. */
  readonly fields?: F;
  readonly computes?: { readonly [K in Computed<F>]: ComputeEntry<FieldsOf<T> & F, K> };
  readonly defaults?: { readonly [K in Names<F>]?: DefaultEntry<F, K> };
  /** `name: false` switches off a named logic or caller check of the model. */
  readonly checks?: { readonly [name: string]: false };
  readonly access?: Omit<AccessSection<FieldsOf<T> & F>, "follow">;
  /**
   * Actions added to the model, run by this module's logic and judged as this module sees the model;
   * a name is unique on the model across modules. Roles and mails are named by id (`"sales:user"`).
   */
  readonly actions?: { readonly [name: string]: ActionEntry<FieldsOf<T> & F> };
}

/** What the build keeps of a model file beyond the manifest model. */
export interface Authored {
  readonly entries: readonly EntryJson[];
  readonly access: readonly ModelAccessJson[];
  readonly rules: readonly RecordRuleJson[];
}

declare const fieldsKey: unique symbol;

export interface AuthoredModel<F extends ChainFields = ChainFields> extends Model {
  readonly authored: Authored;
  readonly follow?: string;
  /** The sections as written; tests call their functions directly. */
  readonly def: ModelSections<F>;
  readonly [fieldsKey]?: F;
}

export interface AuthoredExtension<F extends ChainFields = ChainFields, T extends string = string> extends Extension {
  readonly authored: Authored;
  /** Logic checks of the target switched off. */
  readonly disable: readonly string[];
  /** The actions added to the target, as the manifest holds them. */
  readonly actions: readonly ActionJson[];
  readonly def: ExtendSections<F, T>;
  readonly [fieldsKey]?: F;
}

// ── model() and extend() ──

const fail = (reason: string, fix?: string): DefinitionError => new DefinitionError(reason, fix, CODES.authoring);
const MODEL_KEYS = ["label", "help", "display", "order", "fields", "capabilities", "principal", "computes", "defaults", "checks", "suggest", "actions", "access", "person", "retention"];
const EXTEND_KEYS = ["fields", "computes", "defaults", "checks", "access", "actions"];
/** What the sections of `model()` and `extend()` may hold besides plain data. */
const SECTIONS: CopyRules = { functions: "keep", keep: (value) => isChain(value) || isCondition(value) || isSealed(value) };

/** A model owned by this module: `model("<module>:<entity>", { label, help, fields, ... })`. */
export function model<const F extends ChainFields>(id: string, input: ModelSections<F>): AuthoredModel<F> {
  requireModelId("model id", id);
  // Checked and recorded from one plain copy (`snapshot.ts`): lambdas, field chains, conditions and
  // other definitions are kept as they are, anything else must be plain data.
  const def = plainCopy(input, `model ${id}`, SECTIONS) as ModelSections<F>;
  sectionsOnly(id, def as object, MODEL_KEYS);
  requireText(`label of ${id}`, def.label);
  requireText(`help of ${id}`, def.help);
  const names = Object.keys(def.fields);
  const entries: EntryJson[] = [];
  const fields = fieldDefs(id, def.fields, def.computes, def.defaults, entries, true);
  const constraints = checksOf(id, def.fields, def.checks ?? {}, entries);
  const actions = actionsOf(id, names, def.actions ?? {}, entries, id.slice(0, id.indexOf(":")));
  suggestions(id, names, def.suggest ?? {}, entries);
  const caps = def.capabilities;
  const options: ModelOptions<Fields> = {
    ...(def.display === undefined ? {} : { display: def.display }),
    ...(def.order === undefined ? {} : { order: orderTerms(id, def.order) }),
    ...(caps === undefined ? {} : { capabilities: capabilities(id, names, caps as LooseCaps) }),
    ...(constraints.length > 0 ? { constraints } : {}),
    ...(actions.length > 0 ? { actions } : {}),
    ...(def.principal === undefined ? {} : { principal: def.principal }),
    ...(def.person === undefined ? {} : { person: def.person }),
    ...(def.retention === undefined ? {} : { retention: def.retention }),
  };
  // The old entry point holds every check of a model on its own (display, order, principal, ...).
  const built = defineModel(id, { label: def.label, help: def.help, fields }, options);
  const module = id.slice(0, id.indexOf(":"));
  const access = accessOf(module, id, names, def.access as LooseAccess | undefined, true);
  const follow = def.access?.follow;
  if (follow !== undefined && fields[follow]?.type.kind !== "ref") {
    throw fail(`access.follow of ${id} is ${JSON.stringify(follow)}, which is not a ref field of ${id}`, "name the ref field that points at the parent, e.g. follow: \"order\"");
  }
  // What the build reads is fixed now, and the result frozen deeply (`snapshot.ts`); `def`, the sections
  // as written, is for tests and is not read by the build.
  const result = { ...built, authored: { entries, access: access.access, rules: access.rules }, def, ...(follow === undefined ? {} : { follow }) };
  return sealed(result, `model ${id}`, { ...result, def: undefined });
}

/** Fields, computes, defaults, check switch-offs, access and actions added to another module's model. */
export function extend<const T extends string, const F extends ChainFields = {}>(target: T, input: ExtendSections<F, T>): AuthoredExtension<F, T> {
  requireModelId("extension target", target);
  const def = plainCopy(input, `the extension of ${target}`, SECTIONS) as ExtendSections<F, T>;
  sectionsOnly(`the extension of ${target}`, def as object, EXTEND_KEYS);
  const entries: EntryJson[] = [];
  const own = def.fields ?? ({} as F);
  const fields = fieldDefs(target, own, def.computes, def.defaults, entries, false);
  const disable = Object.entries(def.checks ?? {}).map(([name, off]) => {
    requireSnake(`check switched off on ${target}`, name);
    if (off !== false) {
      throw new DefinitionError(`the extension of ${target} declares check ${name}`, `an extension switches checks off (${name}: false); a new check on another module's model is not in the manifest yet`, CODES.notYet);
    }
    return name;
  });
  const access = accessOf("", target, undefined, def.access as LooseAccess | undefined, false);
  // The target's fields are in its owner's manifest only: paths and writes are judged by zn check.
  const actions = actionsOf(target, undefined, def.actions ?? {}, entries, "").map((a) => a.json);
  const hasFields = Object.keys(fields).length > 0;
  // extendModel refuses an extension without fields; switching checks off or adding access needs none.
  const built: Extension = hasFields ? extendModel(target, { fields }) : { kind: "extension", target, fields: {} };
  if (!hasFields && disable.length === 0 && access.access.length === 0 && access.rules.length === 0 && actions.length === 0) {
    throw fail(`the extension of ${target} adds nothing`, "add fields or actions, switch a check off, or add access");
  }
  const result = { ...built, authored: { entries, access: access.access, rules: access.rules }, disable, actions, def };
  return sealed(result, `the extension of ${target}`, { ...result, def: undefined });
}

function sectionsOnly(what: string, def: object, keys: readonly string[]): void {
  for (const key of Object.keys(def)) {
    if (!keys.includes(key)) throw fail(`${what} has an unknown section ${JSON.stringify(key)}`, `use ${keys.join(", ")}`);
  }
}

// ── fields, computes, defaults ──

function fieldDefs(
  owner: string,
  chains: ChainFields,
  computes: { readonly [name: string]: unknown } | undefined,
  defaults: { readonly [name: string]: unknown } | undefined,
  entries: EntryJson[],
  owned: boolean,
): { [name: string]: FieldDef } {
  // An extension's computes may read its target's fields, which only the manifests know.
  const names = owned ? Object.keys(chains) : undefined;
  const fields: { [name: string]: FieldDef } = {};
  for (const name of Object.keys(computes ?? {})) {
    if (!isChain(chains[name])) throw fail(`computes.${name} of ${owner} names no field of this file`, `add the field ${name} with .computed(), or remove the entry`);
  }
  for (const name of Object.keys(defaults ?? {})) {
    if (!isChain(chains[name])) throw fail(`defaults.${name} of ${owner} names no field of this file`, "add the field, or remove the entry");
  }
  for (const [name, chain] of Object.entries(chains)) {
    if (!isChain(chain)) throw fail(`field ${owner}.${name} is not a field chain`, `declare it with f: ${name}: f.string("Label").help("...")`);
    requireSnake(`field of ${owner}`, name);
    const type = chainType(chain);
    if (type.kind === "children" && type.inverse === "") throw fail(`children field ${owner}.${name} has no inverse`, `.inverse("<ref field of ${type.target}>")`);
    const computed = chainComputed(chain);
    const entry = computes?.[name];
    if ((computed === undefined) !== (entry === undefined)) {
      throw fail(
        computed === undefined ? `computes.${name} of ${owner} computes a field that is not .computed()` : `field ${owner}.${name} is .computed() but computes has no ${name}`,
        computed === undefined ? `add .computed() to the field ${name}` : `add computes: { ${name}: { uses, get } } or { formula }`,
      );
    }
    let compute: ComputeOptions | undefined;
    if (computed !== undefined && entry !== undefined) {
      const fn = functionFor(owner, "compute", name);
      // Each option read once: what is checked is what is recorded.
      const { formula: lambda, uses: usesLambda, get } = (typeof entry === "object" && entry !== null ? entry : {}) as { readonly formula?: unknown; readonly uses?: unknown; readonly get?: unknown };
      if (lambda !== undefined) {
        const formula = recordFormula(`computes.${name} of ${owner}`, lambda, names);
        entries.push({ kind: "formula", model: owner, name, formula });
        compute = { function: fn, depends: formulaPaths(formula), ...(computed.store ? { store: true } : {}), formula };
      } else {
        if (typeof get !== "function") throw fail(`computes.${name} of ${owner} has neither get nor formula`, "write { uses, get(record) { ... } } or { formula: (o) => ... }");
        plainFunction(`computes.${name} of ${owner}: get`, get);
        const uses = recordPaths(`computes.${name} of ${owner}`, usesLambda, names);
        if (uses.length === 0) throw fail(`computes.${name} of ${owner} uses no field`, "list the paths it reads; a change to one recomputes the record");
        entries.push({ kind: "compute", model: owner, name, uses });
        compute = { function: fn, depends: uses, ...(computed.store ? { store: true } : {}) };
      }
    }
    const fallback = defaults?.[name];
    let defaultFunction: string | undefined;
    if (fallback !== undefined) {
      if (typeof (fallback as { get?: unknown }).get !== "function") throw fail(`defaults.${name} of ${owner} has no get`, "write { get(ctx) { return ...; } }");
      plainFunction(`defaults.${name} of ${owner}: get`, (fallback as { get?: unknown }).get);
      defaultFunction = functionFor(owner, "default", name);
      entries.push({ kind: "default", model: owner, name });
    }
    fields[name] = chainDef(owner, name, chain, { ...(compute === undefined ? {} : { compute }), ...(defaultFunction === undefined ? {} : { defaultFunction }) });
  }
  return fields;
}

/** The exported batch function behind a section entry (`behaviour.ts`). */
function functionFor(model: string, kind: "compute" | "default" | "check" | "action", name: string): string {
  return functionName({ kind, model, name });
}

// ── checks ──

function checksOf(id: string, chains: ChainFields, checks: { readonly [name: string]: unknown }, entries: EntryJson[]): Constraint<Fields>[] {
  const names = Object.keys(chains);
  const out: Constraint<Fields>[] = [];
  for (const [name, raw] of Object.entries(checks)) {
    requireSnake(`check of ${id}`, name);
    // Each option read once: what is checked is what is recorded.
    const { message, unique: keys, where, caller, test, batch: batchFn, uses: usesLambda, field } = raw as Record<string, unknown>;
    requireText(`message of check ${name} of ${id}`, message);
    const given: Record<string, unknown> = { unique: keys, where, caller, test, batch: batchFn };
    const forms = Object.keys(given).filter((key) => given[key] !== undefined);
    if (forms.length !== 1) throw fail(`check ${name} of ${id} has ${forms.length === 0 ? "no form" : `${forms.join(" and ")}`}`, "give exactly one of unique, where, caller, test or batch");
    if (keys !== undefined) {
      out.push(unique<Fields>(name, keys as readonly string[], message));
    } else if (where !== undefined) {
      const filter = recordCondition(`check ${name} of ${id}`, where, names);
      out.push(check<Fields>(name, { ast: filter }, message));
    } else if (caller !== undefined) {
      out.push({ json: callerConstraint(id, name, caller, message, field, chains) });
    } else {
      const batch = batchFn !== undefined;
      if (typeof (batch ? batchFn : test) !== "function") throw fail(`check ${name} of ${id}: ${batch ? "batch" : "test"} is not a function`);
      plainFunction(`check ${name} of ${id}: ${batch ? "batch" : "test"}`, batch ? batchFn : test);
      const uses = recordPaths(`check ${name} of ${id}`, usesLambda, names);
      if (field !== undefined && (typeof field !== "string" || !names.includes(field))) throw fail(`check ${name} of ${id} points at ${String(field)}, which is not a field of ${id}`);
      entries.push({ kind: "check", model: id, name, uses, batch, ...(typeof field === "string" ? { field } : {}) });
      out.push(logic<Fields>(name, { function: functionFor(id, "check", name), depends: uses }, message));
    }
  }
  return out;
}

// ── actions ──

const DEFAULT_RECORDS: RecordsMode = "many";

/**
 * The actions of model `id` declared by `module`; `names` are the model's fields, `undefined` in an
 * extension (whose target's fields only the manifests know), where `module` is `""` and roles and mails
 * are named by id.
 */
function actionsOf(id: string, names: readonly string[] | undefined, actions: { readonly [name: string]: unknown }, entries: EntryJson[], module: string): ReturnType<typeof action>[] {
  return Object.entries(actions).map(([name, raw]) => {
    requireSnake(`action of ${id}`, name);
    // Each option read once: what is checked is what is recorded.
    const { run, batch: batchFn, uses: usesLambda, writes: writesList, sends: sendsList, params: args, label, help, ai, records, roles, when: whenLambda, target } = raw as ActionBase<unknown, ChainFields> & {
      readonly run?: unknown;
      readonly batch?: unknown;
    };
    const batch = batchFn !== undefined;
    if ((run === undefined) === (batchFn === undefined)) throw fail(`action ${name} of ${id} needs exactly one of run and batch`);
    if (typeof (batch ? batchFn : run) !== "function") throw fail(`action ${name} of ${id}: ${batch ? "batch" : "run"} is not a function`);
    plainFunction(`action ${name} of ${id}: ${batch ? "batch" : "run"}`, batch ? batchFn : run, "write a plain function: an action has nothing to wait for, and returns nothing");
    const uses = usesLambda === undefined ? [] : recordPaths(`action ${name} of ${id}`, usesLambda, names);
    const writes = writesList === undefined ? undefined : writesOf(`action ${name} of ${id}`, writesList, names);
    const sends = sendsList === undefined ? undefined : sendsOf(`action ${name} of ${id}`, module, sendsList, ai);
    const declared = target === undefined ? undefined : targetsOf(`action ${name} of ${id}`, target);
    // The default is never written, so a manifest without targets means what it meant (decisions 4.5).
    const targets = declared === undefined || (declared.length === 1 && declared[0] === DEFAULT_TARGET) ? undefined : declared;
    // The glue gets the targets exactly when the manifest does: an action declaring none opens at `current` only.
    entries.push({ kind: "action", model: id, name, uses, batch, ...(writes === undefined ? {} : { writes }), ...(sends === undefined ? {} : { sends }), ...(targets === undefined ? {} : { targets }) });
    const params: { [arg: string]: FieldDef } = {};
    for (const [arg, chain] of Object.entries(args ?? {})) {
      if (!isChain(chain)) throw fail(`argument ${arg} of action ${name} of ${id} is not a field chain`);
      params[arg] = chainDef(`action ${name} of ${id}`, arg, chain);
    }
    const built = action<Fields>({
      name,
      label,
      help,
      function: functionFor(id, "action", name),
      ai,
      records: records ?? DEFAULT_RECORDS,
      ...(roles === undefined ? {} : { roles: roles.map((r) => actionRole(`action ${name} of ${id}`, module, r)) }),
      ...(uses.length > 0 ? { reads: uses } : {}),
      ...(Object.keys(params).length > 0 ? { params } : {}),
    });
    const when = whenLambda === undefined ? undefined : recordCondition(`when of action ${name} of ${id}`, whenLambda, names);
    if (when === undefined && writes === undefined && sends === undefined && targets === undefined) return built;
    return {
      json: {
        ...built.json,
        ...(when === undefined ? {} : { when }),
        ...(writes === undefined ? {} : { writes }),
        ...(sends === undefined ? {} : { sends }),
        ...(targets === undefined ? {} : { targets }),
      },
    };
  });
}

function suggestions(id: string, names: readonly string[], suggest: { readonly [name: string]: unknown }, entries: EntryJson[]): void {
  for (const [name, raw] of Object.entries(suggest)) {
    if (!names.includes(name)) throw fail(`suggest.${name} of ${id} names no field of ${id}`);
    const { uses, get } = raw as { readonly uses?: unknown; readonly get?: unknown };
    if (typeof get !== "function") throw fail(`suggest.${name} of ${id} has no get`);
    entries.push({ kind: "suggest", model: id, name, uses: recordPaths(`suggest.${name} of ${id}`, uses, names) });
  }
}

// ── display, order, capabilities ──

const ORDER_TERM = /^([a-z][a-z0-9_]*)(?:\s+(asc|desc))?$/;

function orderTerms(id: string, order: string): { field: string; desc?: boolean }[] {
  return order.split(",").map((part) => {
    const match = ORDER_TERM.exec(part.trim());
    if (match === null || match[1] === undefined) throw fail(`order of ${id} has the term ${JSON.stringify(part.trim())}`, 'write "field", "field asc" or "field desc", joined by commas: "ordered_at desc, number"');
    return match[2] === "desc" ? { field: match[1], desc: true } : { field: match[1] };
  });
}

/** A section as the recorders read it, whatever model it was typed against. */
interface LooseCaps {
  readonly history?: boolean;
  readonly timeline?: unknown;
  readonly search?: readonly string[];
  readonly embed?: readonly string[];
  readonly files?: boolean;
  readonly analytics?: boolean;
  readonly immutableWhen?: unknown;
  readonly brand?: unknown;
  readonly currency?: unknown;
}

interface LooseAccess {
  readonly can?: { readonly [role: string]: OpList };
  readonly rules?: { readonly [name: string]: { readonly roles?: readonly string[]; readonly restrict?: true; readonly ops?: OpList; readonly where: unknown } };
  readonly follow?: string;
  readonly fields?: unknown;
}

function capabilities(id: string, names: readonly string[], caps: LooseCaps): NonNullable<ModelOptions<Fields>["capabilities"]> {
  // Each option read once: what is checked is what is recorded.
  const { history, timeline, search, embed, files, analytics, immutableWhen, brand, currency } = caps;
  const immutable = immutableWhen === undefined ? undefined : recordCondition(`immutableWhen of ${id}`, immutableWhen, names);
  return {
    ...(history === undefined ? {} : { history }),
    ...(timeline === undefined ? {} : { timeline: timelineOption(id, timeline) }),
    ...(search === undefined ? {} : { search }),
    ...(embed === undefined ? {} : { embed: embed as readonly never[] }),
    ...(files === undefined ? {} : { files }),
    ...(analytics === undefined ? {} : { analytics }),
    ...(immutable === undefined ? {} : { immutableWhen: { ast: immutable } }),
    ...(brand === undefined ? {} : { brand: brandOption(id, names, brand) }),
    ...(currency === undefined ? {} : { currency: currencyOption(id, names, currency) }),
  };
}

// ── access ──

const OPS: readonly OpName[] = ["read", "create", "update", "delete"];

/** `user` is this module's role `<module>:user`; an id with a colon is used as given. */
function roleId(module: string, role: string): string {
  const id = role.includes(":") ? role : `${module}:${role}`;
  requireModelId("role", id);
  return id;
}

function opsJson(what: string, ops: OpList | undefined): RuleOpsJson {
  const list: readonly OpName[] = ops === undefined || ops === "all" ? OPS : ops;
  if (typeof list !== "object" || list.length === 0) throw fail(`${what} allows no operation`, 'list operations: ["read", "update"], or "all"');
  const json: { -readonly [K in OpName]?: true } = {};
  for (const op of list) {
    if (!OPS.includes(op)) throw fail(`${what} names the operation ${JSON.stringify(op)}`, `use ${OPS.join(", ")} or "all"`);
    if (json[op] === true) throw fail(`${what} names ${op} twice`);
    json[op] = true;
  }
  // Rust field order, as the engine writes it.
  return Object.fromEntries(OPS.filter((op) => json[op] === true).map((op) => [op, true])) as RuleOpsJson;
}

/**
 * The model access entries and record rules of an `access` section. `module` is the declaring module;
 * an extension does not know its own, so its roles are full ids (`sales:user`).
 */
function accessOf(module: string, id: string, names: readonly string[] | undefined, access: LooseAccess | undefined, owned: boolean): { access: ModelAccessJson[]; rules: RecordRuleJson[] } {
  if (access === undefined) return { access: [], rules: [] };
  sectionsOnly(`access of ${id}`, access, owned ? ["can", "rules", "follow", "fields"] : ["can", "rules", "fields"]);
  if (access.fields !== undefined) {
    throw new DefinitionError(`access.fields of ${id}: field-level access is not in the manifest yet`, "remove access.fields; keep personal or restricted values in a model of their own with its own rules", CODES.notYet);
  }
  const role = (r: string): string => {
    if (module === "" && !r.includes(":")) throw fail(`access of the extension of ${id} names the role ${JSON.stringify(r)}`, `name roles of an extension by id: "<module>:${r}"`);
    return roleId(module, r);
  };
  const entries = Object.entries(access.can ?? {}).map(([r, ops]): ModelAccessJson => ({ model: id, role: role(r), ...opsJson(`access.can.${r} of ${id}`, ops) }));
  const rules = Object.entries(access.rules ?? {}).map(([name, rule]): RecordRuleJson => {
    requireSnake(`rule of ${id}`, name);
    const what = `rule ${name} of ${id}`;
    // Each option read once: what is checked is what is recorded.
    const { roles: named, restrict, where, ops: opList } = rule;
    const roles = (named ?? []).map(role);
    if (restrict === true && roles.length > 0) throw fail(`${what} both restricts and names roles`, "a restrict rule applies to every role: drop roles, or drop restrict to grant rows to the roles");
    if (restrict !== true && roles.length === 0) throw fail(`${what} names no roles`, "grant rows to roles (roles: [\"user\"]) or restrict every role (restrict: true)");
    const filter: FilterJson = recordCondition(what, where, names);
    const ops = opsJson(what, opList);
    return roles.length > 0 ? { name, model: id, roles, filter, ops } : { name, model: id, filter, ops };
  });
  return { access: entries, rules };
}

// ── Action writes (owner, 2026-11-25) ──

/** `writes` of an action, sorted: field names of its model (any name in an extension, `names` undefined), each once. */
function writesOf(what: string, writes: unknown, names: readonly string[] | undefined): string[] {
  if (!Array.isArray(writes)) throw fail(`writes of ${what} is not a list of field names`, 'list the fields it sets: writes: ["state", "cancel_reason"]');
  // An empty list would read as "sets nothing" here and as "not declared" in the manifest: refused.
  if (writes.length === 0) throw fail(`writes of ${what} is empty`, 'list the fields it sets, or leave writes out when it sets none of the records\' fields');
  const out = new Set<string>();
  for (const name of writes as unknown[]) {
    if (typeof name !== "string" || (names !== undefined && !names.includes(name))) {
      throw fail(`writes of ${what} names ${JSON.stringify(name)}, which is not a field of the model`, names === undefined ? "list field names" : `use one of ${names.join(", ")}`);
    }
    if (out.has(name)) throw fail(`writes of ${what} names ${name} twice`, "list each field once");
    out.add(name);
  }
  return [...out].sort();
}

// ── timeline (decisions 4 "Mail definitions") ──

/** `capabilities.timeline` with its role names made role ids of the model's module. */
function timelineOption(id: string, timeline: unknown): boolean | { readonly post?: string; readonly internal?: string } {
  if (typeof timeline === "boolean") return timeline;
  const fix = 'write timeline: true, or { post: "<role>", internal: "<role>" }';
  if (typeof timeline !== "object" || timeline === null || Array.isArray(timeline)) throw fail(`timeline of ${id} is ${JSON.stringify(timeline)}`, fix);
  const module = id.slice(0, id.indexOf(":"));
  const out: { post?: string; internal?: string } = {};
  for (const [key, role] of Object.entries(timeline)) {
    if (key !== "post" && key !== "internal") throw fail(`timeline of ${id} has the option ${JSON.stringify(key)}`, fix);
    if (typeof role !== "string") throw fail(`timeline.${key} of ${id} is not a role`, fix);
    out[key] = roleId(module, role);
  }
  return out;
}

// ── Action sends (decisions 4 "Mail definitions") ──

/** `sends` of an action, sorted: mail ids, a bare name taken as the module's own, each once. */
function sendsOf(what: string, module: string, sends: unknown, ai: unknown): string[] {
  const fix = 'list the mails it sends: sends: ["quote_sent"]';
  if (!Array.isArray(sends)) throw new DefinitionError(`sends of ${what} is not a list of mail ids`, fix, CODES.sendMail);
  if (sends.length === 0) throw new DefinitionError(`sends of ${what} is empty`, `${fix}, or leave sends out when it sends none`, CODES.sendMail);
  if (ai === "auto") throw new DefinitionError(`${what} sends mail and AI could run it without asking`, 'an action that sends mail reaches people outside the tenant: use ai "confirm" or "never"', CODES.sendMail);
  const out = new Set<string>();
  for (const entry of sends as unknown[]) {
    if (module === "" && typeof entry === "string" && !entry.includes(":")) {
      throw new DefinitionError(`sends of ${what} names the mail ${JSON.stringify(entry)}`, `name the mails of an extension's action by id: "<module>:${entry}"`, CODES.sendMail);
    }
    const id = typeof entry === "string" && !entry.includes(":") ? `${module}:${entry}` : entry;
    if (typeof id !== "string" || !/^[a-z][a-z0-9]*(?:_[a-z0-9]+)*:[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/.test(id)) {
      throw new DefinitionError(`sends of ${what} names ${JSON.stringify(entry)}, which is not a mail id`, fix, CODES.sendMail);
    }
    if (out.has(id)) throw new DefinitionError(`sends of ${what} names ${id} twice`, "list each mail once", CODES.sendMail);
    out.add(id);
  }
  return [...out].sort();
}

// ── brand (decisions 7.24 part 8) ──

/** `capabilities.brand`: three field names of the model, `logo`, `color` and `accent`, nothing else. */
function brandOption(id: string, names: readonly string[], brand: unknown): { logo: string; color: string; accent: string } {
  const fix = 'write brand: { logo: "<file field>", color: "<string field>", accent: "<string field>" }';
  if (typeof brand !== "object" || brand === null || Array.isArray(brand)) throw fail(`brand of ${id} is ${JSON.stringify(brand)}`, fix);
  const keys = Object.keys(brand).sort();
  if (JSON.stringify(keys) !== JSON.stringify(["accent", "color", "logo"])) throw fail(`brand of ${id} has the options ${keys.join(", ") || "(none)"}`, fix);
  const field = (key: "logo" | "color" | "accent"): string => {
    const name: unknown = (brand as Record<string, unknown>)[key];
    if (typeof name !== "string" || !names.includes(name)) throw fail(`brand.${key} of ${id} is ${JSON.stringify(name)}, no field of the model`, `name one of ${names.join(", ")}`);
    return name;
  };
  return { logo: field("logo"), color: field("color"), accent: field("accent") };
}


// ── currency (decisions 7.20 part 2) ──

/** `capabilities.currency`: field names of the model, `code` and `decimals`, and `symbol` when given. */
function currencyOption(id: string, names: readonly string[], currency: unknown): { code: string; decimals: string; symbol?: string } {
  const fix = 'write currency: { code: "<string field>", decimals: "<int field>", symbol: "<string field>" }, symbol optional';
  if (typeof currency !== "object" || currency === null || Array.isArray(currency)) throw fail(`currency of ${id} is ${JSON.stringify(currency)}`, fix);
  const keys = Object.keys(currency).sort();
  const known = JSON.stringify(keys) === JSON.stringify(["code", "decimals"]) || JSON.stringify(keys) === JSON.stringify(["code", "decimals", "symbol"]);
  if (!known) throw fail(`currency of ${id} has the options ${keys.join(", ") || "(none)"}`, fix);
  const field = (key: "code" | "decimals" | "symbol"): string => {
    const name: unknown = (currency as Record<string, unknown>)[key];
    if (typeof name !== "string" || !names.includes(name)) throw fail(`currency.${key} of ${id} is ${JSON.stringify(name)}, no field of the model`, `name one of ${names.join(", ")}`);
    return name;
  };
  const symbol = keys.includes("symbol") ? field("symbol") : undefined;
  return { code: field("code"), decimals: field("decimals"), ...(symbol === undefined ? {} : { symbol }) };
}

// ── Action targets (decisions 4.5) ──

/** A role of an action: `user` is this module's, except in an extension (`module` `""`), which names roles by id. */
function actionRole(what: string, module: string, role: string): string {
  if (module === "" && !role.includes(":")) throw fail(`${what} names the role ${JSON.stringify(role)}`, `name the roles of an extension's action by id: "<module>:${role}"`);
  return roleId(module, role);
}

/** `target` of an action: one target, or a non-empty list of targets each once, the default first. */
function targetsOf(what: string, target: unknown): Target[] {
  const shape = 'write one target (target: "new") or a list, the default first (target: ["current", "pane"])';
  const list: readonly unknown[] | undefined = typeof target === "string" ? [target] : Array.isArray(target) ? (target as readonly unknown[]) : undefined;
  if (list === undefined) throw new DefinitionError(`target of ${what} is neither a target nor a list of targets`, shape, CODES.targetsSet);
  if (list.length === 0) throw new DefinitionError(`target of ${what} is an empty list`, `${shape}, or leave target out for "current"`, CODES.targetsSet);
  const out: Target[] = [];
  for (const name of list) {
    if (typeof name !== "string") throw new DefinitionError(`target of ${what} holds ${JSON.stringify(name) ?? typeof name}, which is not a target name`, shape, CODES.targetsSet);
    if (!isTarget(name)) throw new DefinitionError(`target of ${what} names ${JSON.stringify(name)}, which is not a target`, `use one of ${TARGET_NAMES.join(", ")}`, CODES.targetName);
    if (out.includes(name)) throw new DefinitionError(`target of ${what} names ${name} twice`, "name each target once, the default first", CODES.targetsSet);
    out.push(name);
  }
  return out;
}

// ── What an action's function may be | #980 ──

/** Refuses an async or a generator function: the engine takes what the one call gives, and runs nothing after it. */
function plainFunction(what: string, fn: unknown, fix = "write a plain function: it has nothing to wait for, and its result is taken as it returns"): void {
  if (Object.prototype.toString.call(fn) !== "[object Function]") throw fail(`${what} is an async or a generator function`, fix);
}
