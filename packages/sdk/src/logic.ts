// Logic in definitions: actions, logic constraints and the principal declaration, given to `defineModel`
// in its third argument. The functions they name are exported by the module's logic files
// (`logic/*.ts`), which the build bundles (`bundle.ts`) and checks against every name used here.
//
//   defineModel("sales:order", { ... }, {
//     constraints: [logic("within_credit", { function: "withinCredit", depends: ["total", "customer.credit_limit"] }, "...")],
//     actions: [action({ name: "confirm", label, help, function: "confirmOrders", ai: "confirm", records: "many" })],
//   });

import { DefinitionError, requireFunction, requireModelId, requireSnake, requireText } from "./errors.ts";
import type { Path } from "./filter.ts";
import type { ActionJson, AiMode, PrincipalJson, RecordsMode } from "./manifest.ts";
import type { Constraint, Fields } from "./model.ts";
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
}

export interface Action<F extends Fields> {
  readonly json: ActionJson;
  readonly [actionKey]?: (fields: F) => F;
}

const AI_MODES: readonly AiMode[] = ["auto", "confirm", "never"];
const RECORDS_MODES: readonly RecordsMode[] = ["one", "many", "none"];

/** An operation users, and AI as the user, run on records of the model. */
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
    },
  };
}

/** Rows must pass an exported logic function, which returns the rows that break the rule. */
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
  return options.tz === undefined ? json : { ...json, tz: options.tz };
}
