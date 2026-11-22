// `module.ts` of every module: `export default defineModule({ ... })`.

import { requireDisabled } from "./disabled.ts";
import { DefinitionError, requireSnake, requireText } from "./errors.ts";

const SEMVER = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;

export interface ModuleDef {
  /** `snake_case`, unique across the catalogue; the prefix of every model id the module owns. */
  readonly name: string;
  /** Semver of the module. */
  readonly version: string;
  /** Semver range of compatible framework versions, e.g. `^0.1`. */
  readonly framework: string;
  readonly label: string;
  readonly summary: string;
  /** Modules whose models and public surface this module uses. */
  readonly depends?: readonly string[];
  /** Installs automatically once every dependency is installed. */
  readonly bridge?: boolean;
  /**
   * Module files to switch off while debugging, e.g. `["models/order_line.ts", "logic/order.ts"]`. They
   * are not loaded, but their tables and data stay; nothing enabled may refer to what they define. A
   * module that lists any is a dev build, which is never installed on a non-dev database.
   */
  readonly disabled?: readonly string[];
}

export interface Module extends ModuleDef {
  readonly kind: "module";
  readonly depends: readonly string[];
  /** Sorted. */
  readonly disabled: readonly string[];
}

export function defineModule(def: ModuleDef): Module {
  requireSnake("module name", def.name);
  if (!SEMVER.test(def.version)) {
    throw new DefinitionError(`version ${JSON.stringify(def.version)} of ${def.name} is not semver`, 'write it as "<major>.<minor>.<patch>", e.g. "0.1.0"');
  }
  requireText(`framework range of ${def.name}`, def.framework);
  requireText(`label of ${def.name}`, def.label);
  requireText(`summary of ${def.name}`, def.summary);
  const depends = def.depends ?? [];
  for (const dep of depends) {
    requireSnake(`dependency of ${def.name}`, dep);
  }
  if (new Set(depends).size !== depends.length || depends.includes(def.name)) {
    throw new DefinitionError(`depends of ${def.name} lists a module twice or the module itself`);
  }
  if (def.bridge === true && depends.length < 2) {
    throw new DefinitionError(`bridge ${def.name} must depend on at least two modules`, "a bridge joins modules that stay independent of each other");
  }
  // Frozen: model files may import module.ts, and must not change what the loader already read.
  const disabled = Object.freeze(requireDisabled(def.name, def.disabled ?? []));
  return Object.freeze({ ...def, kind: "module", depends: Object.freeze([...depends]), disabled });
}
