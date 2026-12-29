// `security.ts`: roles, model access and record rules.
//
//   export const User = defineRole("crm:user", { label, help });
//   export default defineSecurity({
//     roles: [User],
//     access: [allow(Lead, User, { read: true, create: true })],
//     rules: [rule(Lead, { name: "own_leads", roles: [User], ops: { read: true }, filter: cond("owner", "=", ctx("user")) })],
//   });
//
// A rule's filter is checked against the fields of the model it names. Models of other modules are named
// with `modelRef("contacts:contact")`; their paths are checked by `zn check`.

import { DefinitionError, requireModelId, requireSnake, requireText } from "./errors.ts";
import { plainCopy, sealed } from "./snapshot.ts";
import type { AnyFields } from "./fields.ts";
import { declaredAst, type Filter, type LooseFields } from "./filter.ts";
import type { ModelAccessJson, RecordRuleJson, RuleOpsJson } from "./manifest.ts";

/** Anything that names a model: a `defineModel` result or `modelRef(id)`. */
export interface ModelRef<F extends AnyFields> {
  readonly id: string;
  readonly fields: F;
}

export interface Role {
  readonly kind: "role";
  /** `<module>:<role>`. */
  readonly id: string;
  readonly label: string;
  readonly help: string;
  readonly implies: readonly string[];
}

export interface Ops {
  readonly read?: boolean;
  readonly create?: boolean;
  readonly update?: boolean;
  readonly delete?: boolean;
}

export interface Access {
  readonly kind: "access";
  readonly json: ModelAccessJson;
}

export interface RuleDef<F extends AnyFields> {
  /** `snake_case`, unique within the module. */
  readonly name: string;
  /** Roles the rule grants to. Without roles the rule restricts everyone. */
  readonly roles?: readonly (Role | string)[];
  readonly ops: Ops;
  readonly filter: Filter<F>;
}

export interface Rule {
  readonly kind: "rule";
  readonly json: RecordRuleJson;
}

export interface Security {
  readonly kind: "security";
  readonly roles: readonly Role[];
  readonly access: readonly Access[];
  readonly rules: readonly Rule[];
}

const LOOSE = Object.freeze({}) as LooseFields;

/**
 * A model owned by another module, by id.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `defineRoles()` and the `access` section of `model()`.
 */
export function modelRef(id: string): ModelRef<LooseFields> {
  requireModelId("model", id);
  return { id, fields: LOOSE };
}

/**
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `defineRoles()` and the `access` section of `model()`.
 */
export function defineRole(id: string, def: { readonly label: string; readonly help: string; readonly implies?: readonly (Role | string)[] }): Role {
  requireModelId("role id", id);
  requireText(`label of role ${id}`, def.label);
  requireText(`help of role ${id}`, def.help);
  return { kind: "role", id, label: def.label, help: def.help, implies: (def.implies ?? []).map(roleId) };
}

/**
 * Grant `role` the listed operations on `model`.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `defineRoles()` and the `access` section of `model()`.
 */
export function allow(model: ModelRef<AnyFields>, role: Role | string, ops: Ops): Access {
  const flags = opsJson(ops, `access of ${roleId(role)} to ${model.id}`);
  return { kind: "access", json: { model: model.id, role: roleId(role), ...flags } };
}

/**
 * A row-level rule on `model`; the filter may name only that model's fields.
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `defineRoles()` and the `access` section of `model()`.
 */
export function rule<F extends AnyFields>(model: ModelRef<F>, def: NoInfer<RuleDef<F>>): Rule {
  requireSnake("rule name", def.name);
  const roles = (def.roles ?? []).map(roleId);
  const ops = opsJson(def.ops, `rule ${def.name}`);
  const filter = declaredAst(def.filter, `rule ${def.name}`);
  const json: RecordRuleJson =
    roles.length > 0
      ? { name: def.name, model: model.id, roles, filter, ops }
      : { name: def.name, model: model.id, filter, ops };
  return { kind: "rule", json };
}

type SecurityDef = { readonly roles?: readonly Role[]; readonly access?: readonly Access[]; readonly rules?: readonly Rule[] };

/**
 * @deprecated The lower-level form, kept for modules not moved to sections yet (decisions 4 "The SDK's public entry"): write `defineRoles()` and the `access` section of `model()`.
 */
export function defineSecurity(input: SecurityDef): Security {
  const def = plainCopy(input, "the security definition") as SecurityDef;
  const roles = def.roles ?? [];
  const rules = def.rules ?? [];
  duplicates("role", roles.map((r) => r.id));
  duplicates("rule", rules.map((r) => r.json.name));
  duplicates("access entry", (def.access ?? []).map((a) => `${a.json.model} for ${a.json.role}`));
  return sealed({ kind: "security", roles, access: def.access ?? [], rules }, "security.ts");
}

function roleId(role: Role | string): string {
  const id = typeof role === "string" ? role : role.id;
  requireModelId("role", id);
  return id;
}

function opsJson(ops: Ops, what: string): RuleOpsJson {
  const json: { -readonly [K in keyof RuleOpsJson]: RuleOpsJson[K] } = {};
  if (ops.read === true) json.read = true;
  if (ops.create === true) json.create = true;
  if (ops.update === true) json.update = true;
  if (ops.delete === true) json.delete = true;
  if (Object.keys(json).length === 0) {
    throw new DefinitionError(`${what} allows no operation`, "set at least one of read, create, update, delete");
  }
  return json;
}

function duplicates(what: string, ids: readonly string[]): void {
  const seen = new Set<string>();
  for (const id of ids) {
    if (seen.has(id)) {
      throw new DefinitionError(`${what} ${id} is declared twice`);
    }
    seen.add(id);
  }
}
