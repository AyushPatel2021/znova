// `module.ts` of every module: `export default defineModule({ ... })`.

import { requireDisabled } from "./disabled.ts";
import { CODES, DefinitionError, requireSnake, requireText } from "./errors.ts";
import { plainCopy, sealed } from "./snapshot.ts";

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
   * Module files to switch off while debugging, e.g. `["models/order_line.ts", "logic/order.ts",
   * "views/order_board.vue"]`. They are not loaded (a view is not built into the manifest), but their tables
   * and data stay; nothing enabled may refer to what they define. A
   * module that lists any is a dev build, which is never installed on a non-dev database.
   */
  readonly disabled?: readonly string[];
  /**
   * The BCP 47 tag of the language the module's labels are written in, such as `"fr"` or `"pt-BR"`;
   * left out for `en`, the default (decisions 7.20 part 8).
   */
  readonly language?: string;
}

export interface Module extends ModuleDef {
  readonly kind: "module";
  readonly depends: readonly string[];
  /** Sorted. */
  readonly disabled: readonly string[];
}

/** The keys a module definition may have. */
const MODULE_KEYS: readonly string[] = ["name", "version", "framework", "label", "summary", "depends", "bridge", "disabled", "language"];

export function defineModule(input: ModuleDef): Module {
  // Checked and recorded from one plain copy, read without running module code (`snapshot.ts`). Functions
  // are kept in the copy (never called), so a misspelt key holding one (`dependss: () => 1`) is refused
  // below too, and a known key holding one fails its type check.
  const def = plainCopy(input, "the module definition", { functions: "keep" }) as ModuleDef;
  // A misspelt key (`dependss`) would otherwise be dropped without a word.
  for (const key of Object.keys(def)) {
    if (!MODULE_KEYS.includes(key)) {
      throw new DefinitionError(`the module definition has an unknown key ${JSON.stringify(key)}`, `use ${MODULE_KEYS.join(", ")}`, CODES.authoring);
    }
  }
  requireSnake("module name", def.name);
  // The prefixes `zn` and `pg` belong to the framework and Postgres (`zn check` refuses them too).
  if (def.name === "zn" || def.name.startsWith("zn_") || def.name === "pg" || def.name.startsWith("pg_")) {
    throw new DefinitionError(`module name ${JSON.stringify(def.name)} is reserved: zn, zn_*, pg and pg_* belong to the framework and Postgres`, "choose another name, e.g. sales_invoicing", CODES.reservedModuleName);
  }
  if (typeof def.version !== "string" || !SEMVER.test(def.version)) {
    throw new DefinitionError(`version ${JSON.stringify(def.version)} of ${def.name} is not semver`, 'write it as "<major>.<minor>.<patch>", e.g. "0.1.0"');
  }
  requireText(`framework range of ${def.name}`, def.framework);
  requireText(`label of ${def.name}`, def.label);
  requireText(`summary of ${def.name}`, def.summary);
  if (def.depends !== undefined && !Array.isArray(def.depends)) {
    throw new DefinitionError(`depends of ${def.name} must be a list of module names`);
  }
  const depends = def.depends ?? [];
  for (const dep of depends) {
    requireSnake(`dependency of ${def.name}`, dep);
  }
  if (new Set(depends).size !== depends.length || depends.includes(def.name)) {
    throw new DefinitionError(`depends of ${def.name} lists a module twice or the module itself`);
  }
  if (def.bridge !== undefined && typeof def.bridge !== "boolean") {
    throw new DefinitionError(`bridge of ${def.name} must be true or false`);
  }
  if (def.bridge === true && depends.length < 2) {
    throw new DefinitionError(`bridge ${def.name} must depend on at least two modules`, "a bridge joins modules that stay independent of each other");
  }
  // Sealed (`snapshot.ts`): model files may import module.ts, and must not change what the loader reads.
  const disabled = requireDisabled(def.name, def.disabled ?? []);
  const language = def.language === undefined ? undefined : requireLanguage(def.name, def.language);
  // The known keys only, never the rest of what was passed.
  const module: Module = {
    kind: "module",
    name: def.name,
    version: def.version,
    framework: def.framework,
    label: def.label,
    summary: def.summary,
    depends: [...depends],
    ...(def.bridge === undefined ? {} : { bridge: def.bridge }),
    disabled,
    ...(language === undefined ? {} : { language }),
  };
  return sealed(module, `module ${def.name}`);
}

// ── The source language (decisions 7.20 part 8) ──

/** Base's `LANGUAGE_TAG`, the grammar `zn check` holds a module's `language` to (`ZN-E479`). */
const LANGUAGE_TAG = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?(?:-(?:[0-9a-z]{5,8}|[0-9][0-9a-z]{3}))*$/;

/** The longest tag `base:language.code` holds. */
export const MAX_LANGUAGE_TAG = 35;

function requireLanguage(module: string, language: unknown): string {
  if (language === "en") {
    throw new DefinitionError(`language of ${module} is "en", the default`, "leave language out: en is the source language when none is given", CODES.authoring);
  }
  if (typeof language !== "string" || language.length > MAX_LANGUAGE_TAG || !LANGUAGE_TAG.test(language)) {
    throw new DefinitionError(`language of ${module} is ${JSON.stringify(language)}, not a BCP 47 language tag`, 'write the tag the labels are written in, such as "fr", "pt-BR" or "sr-Latn"', CODES.authoring);
  }
  return language;
}
