// `disabled` in module.ts: module files switched off while debugging (docs/decisions.md section 5). A
// listed file is not evaluated (models), bundled (logic) or built (views, decisions 4.2 part 11.3: no
// manifest entry), but what it defined stays: its lockfile
// entries are kept unchanged, so nothing is retired or renumbered, and the planner keeps its tables and
// data. Enabled definitions may not refer to what a disabled file defined (ZN-M042). A manifest that
// lists any file is a dev build, which is never applied to a non-dev database.
//
// What a disabled model file defined is known from its name, which the build requires
// (`load.ts`): `models/<entity>.ts` holds model `<module>:<entity>`, `models/<owner>_<entity>.ts` the
// extension of `<owner>:<entity>`; the lockfile gives the stable ids and field names.

// Pure: `defineModule` uses it, so it runs wherever definitions are type-checked. The file-system check
// (`requireDisabledFiles`) lives in `load.ts`.

import { CODES, DefinitionError, isViewName } from "./errors.ts";
import type { FilterJson } from "./filter.ts";
import type { Current, Lockfile } from "./lock.ts";
import type { FieldJson, ManifestJson } from "./manifest.ts";

/** The folders a `disabled` entry may name: the folders the build loads. */
export const DISABLED_FOLDERS: readonly string[] = ["models", "logic", "views"];

const DISABLED_PATH = /^(?:models|logic)\/[a-z][a-z0-9]*(?:_[a-z0-9]+)*\.ts$/;
/** `views/<name>.vue`, the name as a view's file name (decisions 4.2 part 11.3). */
const DISABLED_VIEW = /^views\/([a-z0-9_]+)\.vue$/;
const PATH_FIX = 'name a file of this module as "models/<file>.ts", "logic/<file>.ts" or "views/<name>.vue", e.g. "models/order_line.ts"';

function isDisabledPath(entry: string): boolean {
  if (DISABLED_PATH.test(entry)) return true;
  const view = DISABLED_VIEW.exec(entry)?.[1];
  return view !== undefined && isViewName(view);
}

/** The checked entries of `disabled`, sorted. Throws ZN-M041 for a malformed or repeated entry. */
export function requireDisabled(module: string, entries: unknown): string[] {
  const bad = (why: string, fix = PATH_FIX): never => {
    throw new DefinitionError(`disabled of ${module} ${why}`, fix, CODES.disabledEntry);
  };
  if (!Array.isArray(entries)) return bad("must be a list of file paths");
  for (const entry of entries as unknown[]) {
    if (typeof entry !== "string") return bad(`holds ${JSON.stringify(entry)}, which is not a file path`);
    if (isDisabledPath(entry)) continue;
    const folder = entry.includes("/") ? entry.slice(0, entry.indexOf("/")) : undefined;
    if (folder !== undefined && !DISABLED_FOLDERS.includes(folder)) {
      bad(`names ${JSON.stringify(entry)}, but ${folder}/ is not a folder the build loads`, `switch off files in ${DISABLED_FOLDERS.map((f) => `${f}/`).join(" or ")}`);
    }
    bad(`names ${JSON.stringify(entry)}, which is not a snake_case .ts file in models/ or logic/, or a view's .vue file in views/`);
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

/** The names of the disabled `<folder>/<name>.ts` (or `views/<name>.vue`) files of one folder, without the extension. */
export function disabledNames(disabled: readonly string[], folder: string): Set<string> {
  const prefix = `${folder}/`;
  return new Set(disabled.filter((p) => p.startsWith(prefix)).map((p) => p.slice(prefix.length, p.lastIndexOf("."))));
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
 * arguments, extensions, access entries, record rules) or a field a disabled extension adds (any path
 * that reaches it: record rules, check constraints, compute and logic `depends`, `immutable_when`, action
 * `reads` and `when`, schedule `filter` and `reads`, followed through relations of this module and of
 * `dependencies`, the built manifests of its `depends`). `kept` is what the lockfile says the disabled
 * files hold. Throws ZN-M042 listing every reference.
 */
export function requireNoDisabledReferences(manifest: ManifestJson, disabled: readonly string[], kept: Current, dependencies: readonly ManifestJson[] = []): void {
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
  for (const { id, actions } of [...(manifest.models ?? []), ...(manifest.extensions ?? []).map((e) => ({ id: e.target, actions: e.actions }))]) {
    for (const action of actions ?? []) {
      for (const param of action.params ?? []) {
        if (param.type.kind === "ref" && offModels.has(param.type.target)) found.push(`argument ${param.name} of action ${id}.${action.name} refers to ${param.type.target}`);
      }
    }
  }
  for (const access of manifest.access ?? []) {
    if (offModels.has(access.model)) found.push(`the access entry of ${access.role} on ${access.model}`);
  }
  for (const rule of manifest.rules ?? []) {
    if (offModels.has(rule.model)) found.push(`record rule ${rule.name} on ${rule.model}`);
  }
  if (offFields.size > 0) {
    const relations = relationsOf([manifest, ...dependencies]);
    for (const use of pathUses(manifest)) {
      for (const path of use.paths) {
        const hit = offField(use.model, path, relations, offFields);
        if (hit !== undefined) found.push(`${use.what} uses ${hit}`);
      }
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
  if ("window" in filter) return filter.window.end === undefined ? [filter.window.start] : [filter.window.start, filter.window.end];
  return [filter[0]];
}

/** The key of an extended model in `keptByDisabled`'s `ownerIds`: owner module and model stable id. */
export function ownerKey(module: string, model: number): string {
  return `${module}#${String(model)}`;
}

// ── Paths that reach a disabled extension's field ──

/** Relation target of every relation field, by model then field, over the given manifests. */
function relationsOf(manifests: readonly ManifestJson[]): Map<string, Map<string, string>> {
  const relations = new Map<string, Map<string, string>>();
  const add = (model: string, fields: readonly FieldJson[]): void => {
    const byName = relations.get(model) ?? new Map<string, string>();
    for (const field of fields) {
      const type = field.type;
      if (type.kind === "ref" || type.kind === "ref_many" || type.kind === "children") byName.set(field.name, type.target);
    }
    relations.set(model, byName);
  };
  for (const manifest of manifests) {
    for (const model of manifest.models ?? []) add(model.id, model.fields);
    for (const ext of manifest.extensions ?? []) add(ext.target, ext.fields);
  }
  return relations;
}

/** `<model>.<field>` of the first disabled extension field `path` reaches from `model`, if any. */
function offField(model: string, path: string, relations: ReadonlyMap<string, ReadonlyMap<string, string>>, offFields: ReadonlyMap<string, ReadonlySet<string>>): string | undefined {
  let at: string | undefined = model;
  for (const step of path.split(".")) {
    if (at === undefined) return undefined;
    if (offFields.get(at)?.has(step) === true) return `${at}.${step}`;
    at = relations.get(at)?.get(step);
  }
  return undefined;
}

/** Every field path the manifest names, with the model it starts from and what names it. */
function pathUses(manifest: ManifestJson): { readonly what: string; readonly model: string; readonly paths: readonly string[] }[] {
  const uses: { what: string; model: string; paths: readonly string[] }[] = [];
  for (const rule of manifest.rules ?? []) uses.push({ what: `record rule ${rule.name}`, model: rule.model, paths: filterPaths(rule.filter) });
  const holders = [...(manifest.models ?? []).map((m) => ({ id: m.id, fields: m.fields })), ...(manifest.extensions ?? []).map((e) => ({ id: e.target, fields: e.fields }))];
  for (const { id, fields } of holders) {
    for (const field of fields) {
      if (field.compute !== undefined) uses.push({ what: `compute ${id}.${field.name}`, model: id, paths: field.compute.depends });
    }
  }
  for (const model of manifest.models ?? []) {
    const when = model.capabilities?.immutable_when;
    if (when !== undefined) uses.push({ what: `immutable_when of ${model.id}`, model: model.id, paths: filterPaths(when) });
    for (const c of model.constraints ?? []) {
      if (c.kind === "check") uses.push({ what: `check ${c.name} of ${model.id}`, model: model.id, paths: filterPaths(c.filter) });
      if (c.kind === "logic") uses.push({ what: `check ${c.name} of ${model.id}`, model: model.id, paths: c.depends });
      if (c.kind === "caller") uses.push({ what: `caller check ${c.name} of ${model.id}`, model: model.id, paths: filterPaths(c.filter) });
    }
    for (const action of model.actions ?? []) {
      const paths = [...(action.reads ?? []), ...(action.when === undefined ? [] : filterPaths(action.when))];
      uses.push({ what: `action ${action.name} of ${model.id}`, model: model.id, paths });
    }
  }
  for (const ext of manifest.extensions ?? []) {
    for (const action of ext.actions ?? []) {
      const paths = [...(action.reads ?? []), ...(action.when === undefined ? [] : filterPaths(action.when))];
      uses.push({ what: `action ${action.name} of ${ext.target}`, model: ext.target, paths });
    }
  }
  for (const schedule of manifest.schedules ?? []) {
    if (schedule.model === undefined) continue;
    const paths = [...(schedule.reads ?? []), ...(schedule.filter === undefined ? [] : filterPaths(schedule.filter))];
    uses.push({ what: `schedule ${schedule.name}`, model: schedule.model, paths });
  }
  return uses;
}
