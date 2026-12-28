// Logic in definitions: actions, logic constraints and the principal declaration, given to `defineModel`
// in its third argument. The functions they name are exported by the module's logic files
// (`logic/*.ts`), which the build bundles (`bundle.ts`) and checks against every name used here.
//
//   defineModel("sales:order", { ... }, {
//     constraints: [logic("within_credit", { function: "withinCredit", depends: ["total", "customer.credit_limit"] }, "...")],
//     actions: [action({ name: "cancel", label, help, function: "cancelOrders", ai: "confirm", records: "many",
//                         params: { reason: f.text({ help: "Why the orders are cancelled", pii: false }) } })],
//   });

import { sentence } from "./emit.ts";
import { CODES, DefinitionError, requireFunction, requireModelId, requireSnake, requireText } from "./errors.ts";
import type { FieldDef } from "./fields.ts";
import type { Path } from "./filter.ts";
import type { ActionJson, AiMode, ParamJson, PrincipalJson, PrincipalLanguageJson, RecordsMode } from "./manifest.ts";
import { type Constraint, type Fields, requireColumnName } from "./model.ts";
import type { Role } from "./security.ts";

declare const actionKey: unique symbol;

export interface ActionDef<F extends Fields> {
  /** `snake_case`, unique on the model. */
  readonly name: string;
  readonly label: string;
  /** What the action does, for users, docs and AI tools. */
  readonly help: string;
  /** Exported logic function: `(batch, params) => ({ ops, messages? })`. */
  readonly function: string;
  /** What AI may do: `auto` apply, `confirm` dry-run then ask, `never` keep away. Required. */
  readonly ai: AiMode;
  /** `one` record, `many` records, or `none` (a model-level action with an empty batch). */
  readonly records: RecordsMode;
  /** Any one of these roles may run it; without roles every role that reads the model may. */
  readonly roles?: readonly (Role | string)[];
  /** Field paths loaded into the batch besides `id`. */
  readonly reads?: readonly Path<F>[];
  /**
   * Arguments the caller gives, built with the field builders (`reason: f.text({ help, pii })`), in
   * display order. The host checks them like field values and passes them as `params.args`; `ai:
   * confirm` shows them. Not secret, readonly, indexed or computed, and no file, refMany or children.
   */
  readonly params?: { readonly [name: string]: FieldDef };
}

export interface Action<F extends Fields> {
  readonly json: ActionJson;
  readonly [actionKey]?: (fields: F) => F;
}

const AI_MODES: readonly AiMode[] = ["auto", "confirm", "never"];
const RECORDS_MODES: readonly RecordsMode[] = ["one", "many", "none"];

/**
 * An operation users, and AI as the user, run on records of the model.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write an `actions` entry of `model()`.
 */
export function action<F extends Fields>(def: NoInfer<ActionDef<F>>): Action<F> {
  requireSnake("action name", def.name);
  requireText(`label of action ${def.name}`, def.label);
  requireText(`help of action ${def.name}`, def.help);
  requireFunction(`function of action ${def.name}`, def.function);
  if (!AI_MODES.includes(def.ai)) {
    throw new DefinitionError(`action ${def.name} declares ai ${JSON.stringify(def.ai)}`, 'every action declares ai: "auto", "confirm" or "never"');
  }
  if (!RECORDS_MODES.includes(def.records)) {
    throw new DefinitionError(`action ${def.name} declares records ${JSON.stringify(def.records)}`, 'use "one", "many" or "none"');
  }
  const roles = (def.roles ?? []).map((role) => {
    const id = typeof role === "string" ? role : role.id;
    requireModelId(`role of action ${def.name}`, id);
    return id;
  });
  const reads = [...(def.reads ?? [])];
  for (const path of reads) requireText(`read of action ${def.name}`, path);
  if (def.records === "none" && reads.length > 0) {
    throw new DefinitionError(`action ${def.name} runs on no records but reads ${reads.join(", ")}`, 'remove reads, or set records to "one" or "many"');
  }
  const params = paramsJson(def.name, def.params ?? {});
  return {
    json: {
      name: def.name,
      label: def.label,
      help: def.help,
      function: def.function,
      ai: def.ai,
      records: def.records,
      ...(roles.length > 0 ? { roles } : {}),
      ...(reads.length > 0 ? { reads } : {}),
      ...(params.length > 0 ? { params } : {}),
    },
  };
}

/**
 * Rows must pass an exported logic function, which returns the rows that break the rule.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write a `checks` entry `{ test, message }` or `{ batch, message }` of `model()`.
 */
export function logic<F extends Fields>(
  name: string,
  def: NoInfer<{ readonly function: string; readonly depends: readonly Path<F>[] }>,
  message: string,
): Constraint<F> {
  requireSnake("constraint name", name);
  requireFunction(`function of constraint ${name}`, def.function);
  requireText(`message of constraint ${name}`, message);
  if (def.depends.length === 0) {
    throw new DefinitionError(`logic constraint ${name} depends on no field`, "list the field paths the rule reads; a change to one checks the row again");
  }
  for (const path of def.depends) requireText(`dependency of constraint ${name}`, path);
  return { json: { kind: "logic", name, function: def.function, depends: [...def.depends], message } };
}

/**
 * Declares the model as the one users live in: the framework reads sign-in, roles and companies from
 * these fields without importing the module. Exactly one installed module may declare it.
 */
export interface PrincipalOptions<F extends Fields> {
  /** Required `string` or `email` field with a unique constraint on it alone. */
  readonly login: keyof F & string;
  /** `bool` field; only `true` signs in. */
  readonly active: keyof F & string;
  /** `<ref_many field>.<key field>`: the role records and the role model's field holding role ids. */
  readonly roles: `${keyof F & string}.${string}`;
  /** `ref` field: the company the user works in now. */
  readonly company: keyof F & string;
  /** `ref_many` field to the model of `company`. */
  readonly companies: keyof F & string;
  /** `string` field with the user's IANA time zone (`Europe/Brussels`); without it calls use UTC. */
  readonly tz?: keyof F & string;
  /**
   * Where a user's language is read (decisions 7.20 part 8): `model`, a model of this module with one
   * row per user; `user`, its required `ref` to this model, unique on its own; `path`, at most two `ref`
   * hops then a `string` field holding a BCP 47 tag (`language.code`). `zn check` resolves it (`ZN-E478`).
   */
  readonly language?: { readonly model: string; readonly user: string; readonly path: string };
}

/** The principal entry of the manifest; checks what can be checked on the model itself. */
export function principalJson(model: string, fields: Fields, options: PrincipalOptions<Fields>): PrincipalJson {
  const kind = (what: string, name: string, kinds: readonly string[]): string | undefined => {
    const type = fields[name]?.type;
    if (type === undefined || !kinds.includes(type.kind)) {
      throw new DefinitionError(`principal ${what} of ${model} names ${JSON.stringify(name)}, which is not a ${kinds.join(" or ")} field of ${model}`);
    }
    return "target" in type ? type.target : undefined;
  };
  kind("login", options.login, ["string", "email"]);
  if (fields[options.login]?.required !== true) throw new DefinitionError(`principal login ${options.login} of ${model} must be required`);
  if (fields[options.login]?.secret === true) throw new DefinitionError(`principal login ${options.login} of ${model} cannot be secret`);
  kind("active", options.active, ["bool"]);
  const [roles, key, extra] = options.roles.split(".");
  if (roles === undefined || key === undefined || extra !== undefined) {
    throw new DefinitionError(`principal roles of ${model} is ${JSON.stringify(options.roles)}`, "write <ref_many field>.<key field of the role model>, e.g. roles.key");
  }
  kind("roles", roles, ["ref_many"]);
  requireSnake(`role key of the principal of ${model}`, key);
  const company = kind("company", options.company, ["ref"]);
  const companies = kind("companies", options.companies, ["ref_many"]);
  if (company !== companies) {
    throw new DefinitionError(`principal companies of ${model} points at ${String(companies)}, company at ${String(company)}`, "point both at the company model");
  }
  if (options.tz !== undefined) {
    kind("tz", options.tz, ["string"]);
    if (fields[options.tz]?.secret === true) throw new DefinitionError(`principal tz ${options.tz} of ${model} cannot be secret`);
  }
  const json = { model, login: options.login, active: options.active, roles: options.roles, company: options.company, companies: options.companies };
  const withTz = options.tz === undefined ? json : { ...json, tz: options.tz };
  return options.language === undefined ? withTz : { ...withTz, language: principalLanguage(model, options.language) };
}

// ── Action arguments ──

/** Kinds an argument cannot have: logic never receives a file, and a list of records is not one value. */
const NO_PARAM_KINDS: readonly string[] = ["file", "ref_many", "children"];

/** The `params` of action `action` as manifest entries, checked as far as one action allows. */
function paramsJson(action: string, params: { readonly [name: string]: FieldDef }): ParamJson[] {
  const entries = Object.entries(params);
  return entries.map(([name, def]): ParamJson => {
    const what = `argument ${name} of action ${action}`;
    requireColumnName(`argument of action ${action}`, what, name, def.type);
    if (def.secret === true) throw new DefinitionError(`${what} is secret`, "an argument is shown to the user and in AI proposals; pass secrets through a secret field instead");
    // Refs #879: every key that acts on a stored value is refused, never dropped (decisions 2.2 "Action arguments").
    const stored = (["readonly", "index", "compute", "defaultFunction", "sensitive", "lookup", "erase", "ai", "subject", "sequence"] as const).filter((key) => def[key] !== undefined);
    if (stored.length > 0) throw new DefinitionError(`${what} sets ${stored.join(", ")}`, "an argument is never stored in a record, so nothing seals, hashes, erases, numbers or masks it: keep help, label, required, pii and a literal default", CODES.authoring);
    // An argument comes from the calling user and is never stored in a record, so no tool that reads records
    // returns it (decisions 7.19 part 6); the manifest has no `untrusted` key on an argument, so any value of it
    // is refused here rather than dropped.
    if (def.untrusted !== undefined) throw new DefinitionError(`${what} sets untrusted`, "an argument comes from the calling user and is never stored in a record or returned by a record tool: remove untrusted, or flag the stored field that keeps text from outside", CODES.authoring);
    if (def.type.kind === "ref" && def.type.on_delete !== undefined) {
      throw new DefinitionError(`${what} sets onDelete`, "an argument is never stored in a record, so nothing happens when its record is deleted: remove onDelete");
    }
    if (NO_PARAM_KINDS.includes(def.type.kind)) {
      throw new DefinitionError(`${what} is a ${def.type.kind}, which an action cannot take`, "take a ref argument per record, or attach files to the record before the action");
    }
    if (def.type.kind === "money") {
      const currency = def.type.currency;
      if (!Object.hasOwn(params, currency) || params[currency]?.type.kind !== "ref") throw new DefinitionError(`${what} takes its currency from ${currency}, which is not a ref argument of the action`, "add a ref argument to the currency model and name it in currency");
    }
    return {
      name,
      label: def.label ?? sentence(name),
      help: def.help,
      type: def.type,
      ...(def.required === true ? { required: true as const } : {}),
      ...(def.pii !== undefined ? { pii: def.pii } : {}),
      ...(def.default !== undefined ? { default: def.default } : {}),
    };
  });
}

// ── A user's language (decisions 7.20 part 8) ──

const LANGUAGE_PATH = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*(?:\.[a-z][a-z0-9]*(?:_[a-z0-9]+)*){0,2}$/;

/** `principal.language`, its form checked here; the model, the reference and the path are `zn check`'s. */
function principalLanguage(model: string, language: unknown): PrincipalLanguageJson {
  const fix = 'write language: { model: "<module>:<model>", user: "<ref field to the user>", path: "language.code" }';
  if (typeof language !== "object" || language === null || Array.isArray(language)) {
    throw new DefinitionError(`principal language of ${model} is ${JSON.stringify(language)}`, fix);
  }
  const keys = Object.keys(language).sort();
  if (JSON.stringify(keys) !== JSON.stringify(["model", "path", "user"])) {
    throw new DefinitionError(`principal language of ${model} has the options ${keys.join(", ") || "(none)"}`, fix);
  }
  const { model: of, user, path } = language as Record<string, unknown>;
  requireModelId(`principal language model of ${model}`, of as string);
  requireSnake(`principal language user of ${model}`, user as string);
  if (typeof path !== "string" || !LANGUAGE_PATH.test(path)) {
    throw new DefinitionError(`principal language path of ${model} is ${JSON.stringify(path)}`, "write at most two ref fields then the string field holding the tag, such as language.code");
  }
  return { model: of as string, user: user as string, path };
}
