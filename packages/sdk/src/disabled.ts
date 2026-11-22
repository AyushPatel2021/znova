// `disabled` in module.ts: module files switched off while debugging (docs/decisions.md section 5). A
// listed file is not evaluated (models) or bundled (logic), but what it defined stays: its lockfile
// entries are kept unchanged, so nothing is retired or renumbered, and the planner keeps its tables and
// data. Enabled definitions may not refer to what a disabled file defined (ZN-M042). A manifest that
// lists any file is a dev build, which is never applied to a non-dev database.
//
// What a disabled model file defined is known from its name, which the build requires
// (`load.ts`): `models/<entity>.ts` holds model `<module>:<entity>`, `models/<owner>_<entity>.ts` the
// extension of `<owner>:<entity>`; the lockfile gives the stable ids and field names.

// Pure: `defineModule` uses it, so it runs wherever definitions are type-checked. The file-system check
// (`requireDisabledFiles`) lives in `load.ts`.

import { CODES, DefinitionError } from "./errors.ts";
import type { FilterJson } from "./filter.ts";
import type { Current, Lockfile } from "./lock.ts";
import type { ManifestJson } from "./manifest.ts";

/** The folders a `disabled` entry may name: the folders the build loads. `views/` joins once views exist. */
export const DISABLED_FOLDERS: readonly string[] = ["models", "logic"];

const DISABLED_PATH = /^(?:models|logic)\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts$/;
const PATH_FIX = 'name a file of this module as "models/<file>.ts" or "logic/<file>.ts", e.g. "models/order_line.ts"';

/** The checked entries of `disabled`, sorted. Throws ZN-M041 for a malformed or repeated entry. */
export function requireDisabled(module: string, entries: unknown): string[] {
  const bad = (why: string, fix = PATH_FIX): never => {
    throw new DefinitionError(`disabled of ${module} ${why}`, fix, CODES.disabledEntry);
  };
  if (!Array.isArray(entries)) return bad("must be a list of file paths");
  for (const entry of entries as unknown[]) {
    if (typeof entry !== "string") return bad(`holds ${JSON.stringify(entry)}, which is not a file path`);
    if (DISABLED_PATH.test(entry)) continue;
    const folder = entry.includes("/") ? entry.slice(0, entry.indexOf("/")) : undefined;
    if (folder !== undefined && !DISABLED_FOLDERS.includes(folder)) {
      bad(`names ${JSON.stringify(entry)}, but ${folder}/ is not a folder the build loads`, `switch off files in ${DISABLED_FOLDERS.map((f) => `${f}/`).join(" or ")}`);
    }
    bad(`names ${JSON.stringify(entry)}, which is not a snake_case .ts file in ${DISABLED_FOLDERS.map((f) => `${f}/`).join(" or ")}`);
  }
  const paths = entries as string[];
  if (new Set(paths).size !== paths.length) bad("lists a file twice", "list each file once");
  return [...paths].sort();
}

/** `module.disabled` of a template the sandbox reported (unchecked data), checked and sorted; [] when absent. */
export function disabledOf(template: unknown): string[] {
  const field = (value: unknown, key: string): unknown =>
    typeof value === "object" && value !== null && !Array.isArray(value) && Object.hasOwn(value, key) ? (value as Record<string, unknown>)[key] : undefined;
  const module = field(template, "module");
  const value = field(module, "disabled");
  const name = field(module, "name");
  return value === undefined ? [] : requireDisabled(typeof name === "string" ? name : "the module", value);
}

/** The names of the disabled `<folder>/<name>.ts` files of one folder. */
export function disabledNames(disabled: readonly string[], folder: string): Set<string> {
  const prefix = `${folder}/`;
  return new Set(disabled.filter((p) => p.startsWith(prefix)).map((p) => p.slice(prefix.length, -".ts".length)));
}

/**
 * The lockfile's models and extensions whose files are disabled, as reconcile takes them: kept with all
 * their fields, so the build neither retires nor renumbers them. `current` is what the enabled files
 * define; an extension it already holds (same owner model) is not kept twice. An extension is matched to
 * its file by the owner's stable key: `ownerIds` maps `<owner module>#<model stable id>` to the model's
 * current id in the owner's lockfile, so after the owner renames the model the extension is found under
 * its renamed file and kept with the current id as its `target` (the lockfile's `target` is informative
 * only; it is still matched too).
 */
export function keptByDisabled(
  lock: Lockfile,
  module: string,
  disabled: readonly string[],
  current: Current,
  ownerIds: ReadonlyMap<string, string> = new Map(),
): Current {
  const names = disabledNames(disabled, "models");
  const byId = (fields: { readonly [name: string]: number }): string[] =>
    Object.entries(fields)
      .sort(([, a], [, b]) => a - b)
      .map(([name]) => name);
  const models = Object.entries(lock.models)
    .filter(([id]) => id.startsWith(`${module}:`) && names.has(id.slice(module.length + 1)))
    .map(([id, entry]) => ({ id, fields: byId(entry.fields) }));
  const extensions = lock.extensions
    .map((ext) => ({ ext, target: ownerIds.get(ownerKey(ext.module, ext.model)) ?? ext.target }))
    .filter(({ ext, target }) => names.has(target.replace(":", "_")) || names.has(ext.target.replace(":", "_")))
    .filter(({ ext }) => !current.extensions.some((c) => c.module === ext.module && c.model === ext.model))
    .map(({ ext, target }) => ({ module: ext.module, model: ext.model, target, fields: byId(ext.fields) }));
  return { models, extensions };
}

/**
 * Enabled definitions may not refer to what a disabled file defined: a model (reference targets, action
 * arguments, extensions, access entries, record rules) or a field a disabled extension adds (paths in
 * the record rules on its model). `kept` is what the lockfile says the disabled files hold. Throws ZN-M042 listing
 * every reference.
 */
export function requireNoDisabledReferences(manifest: ManifestJson, disabled: readonly string[], kept: Current): void {
  const module = manifest.module.name;
  const offModels = new Set([...disabledNames(disabled, "models")].map((name) => `${module}:${name}`));
  const offFields = new Map(kept.extensions.map((ext) => [ext.target, new Set(ext.fields)]));
  const found: string[] = [];
  const holders = [...(manifest.models ?? []).map((m) => ({ id: m.id, fields: m.fields })), ...(manifest.extensions ?? []).map((e) => ({ id: e.target, fields: e.fields }))];
  for (const { id, fields } of holders) {
    for (const field of fields) {
      const type = field.type;
      if ((type.kind === "ref" || type.kind === "ref_many" || type.kind === "children") && offModels.has(type.target)) {
        found.push(`${id}.${field.name} refers to ${type.target}`);
      }
    }
  }
  for (const model of manifest.models ?? []) {
    for (const action of model.actions ?? []) {
      for (const param of action.params ?? []) {
        if (param.type.kind === "ref" && offModels.has(param.type.target)) found.push(`argument ${param.name} of action ${model.id}.${action.name} refers to ${param.type.target}`);
      }
    }
  }
  for (const access of manifest.access ?? []) {
    if (offModels.has(access.model)) found.push(`the access entry of ${access.role} on ${access.model}`);
  }
  for (const rule of manifest.rules ?? []) {
    if (offModels.has(rule.model)) found.push(`record rule ${rule.name} on ${rule.model}`);
    const fields = offFields.get(rule.model);
    if (fields === undefined) continue;
    for (const path of filterPaths(rule.filter)) {
      const head = path.split(".")[0] ?? path;
      if (fields.has(head)) found.push(`record rule ${rule.name} uses ${rule.model}.${head}`);
    }
  }
  if (found.length === 0) return;
  throw new DefinitionError(
    `enabled definitions of ${module} refer to what disabled files define:\n  - ${found.join("\n  - ")}`,
    `take the file off disabled in module.ts (now: ${disabled.join(", ")}), or remove the reference while it is off`,
    CODES.disabledReference,
  );
}

/** Every field path a filter names. */
function filterPaths(filter: FilterJson): string[] {
  if ("and" in filter) return filter.and.flatMap(filterPaths);
  if ("or" in filter) return filter.or.flatMap(filterPaths);
  if ("not" in filter) return filterPaths(filter.not);
  return [filter[0]];
}

/** The key of an extended model in `keptByDisabled`'s `ownerIds`: owner module and model stable id. */
export function ownerKey(module: string, model: number): string {
  return `${module}#${String(model)}`;
}
