// `roles.ts`: the module's roles, once (decisions 4 "Module authoring"); who may do what on each model
// lives in that model's `access` section.
//
//   export default defineRoles({
//     user:    { label: "Sales user", help: "Creates and follows their own orders", implies: ["contacts:user"] },
//     manager: { label: "Sales manager", help: "Sees and approves every order", implies: ["user"] },
//   });
//
// Keys are the role names within the module (`user` is `sales:user`); `implies` names roles of this
// module by key and other modules' roles by id.

import { BLANK, CODES, DefinitionError, requireModelId, requireSnake, requireText } from "./errors.ts";
import { DEFINITIONS } from "./shapes.ts";
import { plainCopy, sealed } from "./snapshot.ts";
import type { Role } from "./security.ts";

export interface RoleDef {
  readonly label: string;
  /** What the role lets its users do. */
  readonly help: string;
  readonly implies?: readonly string[];
}

export interface Roles {
  readonly kind: "roles";
  readonly defs: { readonly [name: string]: RoleDef };
}

export function defineRoles(input: { readonly [name: string]: RoleDef }): Roles {
  const defs = plainCopy(input, "the roles", DEFINITIONS.defineRoles) as { readonly [name: string]: RoleDef };
  for (const [name, def] of Object.entries(defs)) {
    requireSnake("role name", name);
    requireText(`label of role ${name}`, def.label);
    if (typeof def.help !== "string" || BLANK.test(def.help)) {
      throw new DefinitionError(`role ${name} has no help`, "say what the role lets its users do", CODES.help);
    }
    for (const implied of def.implies ?? []) {
      if (!implied.includes(":") && !Object.hasOwn(defs, implied)) {
        throw new DefinitionError(`role ${name} implies ${JSON.stringify(implied)}, which is not a role of this file`, `use one of ${Object.keys(defs).join(", ")}, or another module's role by id`, CODES.authoring);
      }
    }
  }
  return sealed({ kind: "roles", defs }, "roles.ts");
}

/** The roles of `module` as the manifest holds them. */
export function rolesOf(module: string, roles: Roles): Role[] {
  return Object.entries(roles.defs).map(([name, def]): Role => {
    const id = `${module}:${name}`;
    requireModelId("role id", id);
    const implies = (def.implies ?? []).map((r) => (r.includes(":") ? r : `${module}:${r}`));
    for (const r of implies) requireModelId(`role implied by ${id}`, r);
    return { kind: "role", id, label: def.label, help: def.help, implies };
  });
}
