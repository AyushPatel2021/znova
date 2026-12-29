// The shapes roles and model references share. Roles are declared with `defineRoles()` (`roles.ts`), model
// access and record rules in the `access` section of `model()` / `extend()` (`define.ts`).

import type { AnyFields } from "./fields.ts";

/** Anything that names a model: a `model()` result. */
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
