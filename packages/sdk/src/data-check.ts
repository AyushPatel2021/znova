// The data check of zn-build (decisions 5 "Shipped data", #312): the shipped records of each module folder of
// a build (`<module>/data/*.json` and `<module>/demo/*.json`, format in docs/structure.md section 3) checked
// against the module's compiled manifest, without a database: one own model per file, named after it, written in
// the canonical one-record-per-line layout; known, writable fields with values of the right kind; required
// fields given; stable keys; `$key` references that resolve to earlier records of the same file or to files that
// load first; unique constraints kept; no principal or role records; and every logic constraint passing on the
// records. It also checks that each committed logic bundle matches the SHA-256 its manifest records.
// `zn_install::shipped` runs the same checks again at install (ZN-M088).
//
// Everything here only reads files. Module code never runs in this process: the logic constraints run in data
// sandboxes (`data-logic.ts`), on the bundle text read and hashed here, never on a file read again, a module's
// rows over as many bounded requests as they take (`requestsOf`, rule 18), up to ZN_BUILD_SANDBOXES at once.

import { createHash } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, openSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import process from "node:process";

import type { Batch, TextColumn, TypedColumn, Violation } from "./logic-types.ts";
import { LOGIC_FILE, type ManifestJson } from "./manifest.ts";
import { inTurn } from "./sandbox.ts";
import { DATA_BYTES, DATA_ROWS, SANDBOXES, wholeSetting } from "./settings.ts";

type ModelJson = NonNullable<ManifestJson["models"]>[number];
type FieldJson = ModelJson["fields"][number];

interface KeyRef {
  readonly $key: string;
}
export interface DataRecord {
  readonly key: string;
  readonly values: Readonly<Record<string, unknown>>;
}
export interface DataFile {
  readonly module: string;
  /** `data` or `demo`. */
  readonly kind: string;
  readonly where: string;
  readonly model: ModelJson;
  readonly records: readonly DataRecord[];
  /** No value finding: logic constraints may run on the records. */
  readonly clean: boolean;
}
interface Ref {
  readonly target: string;
  readonly module: string;
  readonly key: string;
}

const KINDS = ["data", "demo"];
const SNAKE = /^[a-z][a-z0-9_]*$/;
const KEY_REF = /^([a-z][a-z0-9_]*)\.([a-z][a-z0-9_]*)$/;
const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.([0-9]+))?$/;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const ISO_DATETIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:\d{2})$/;
const SYSTEM = ["tenant_id", "id", "version", "created_at", "updated_at", "created_by", "updated_by"];
const TEXT_KINDS = ["string", "text", "rich_text", "email", "phone", "url", "decimal", "money", "enum"];

/** The one layout a data file is written in: one record per line, so a change is a one-line diff. */
export function renderDataFile(model: string, records: readonly DataRecord[]): string {
  const lines = records.map(inline);
  return `{\n  "format": 1,\n  "model": ${JSON.stringify(model)},\n  "records": [\n${lines.map((l) => `    ${l}`).join(",\n")}\n  ]\n}\n`;
}

/** A JSON value on one line with a space after every `,` and `:` between items. */
function inline(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(inline).join(", ")}]`;
  if (typeof value === "object" && value !== null) {
    return `{${Object.entries(value).map(([k, v]) => `${JSON.stringify(k)}: ${inline(v)}`).join(", ")}}`;
  }
  return JSON.stringify(value);
}

/**
 * How the check runs one bounded request of a module's logic constraints: in the data sandbox (`data-logic.ts`),
 * or a stand-in in tests. A module's calls are split over as many requests as its rows take (`checkData`).
 */
export type LogicRunner = (module: string, bundle: string, calls: readonly LogicCall[], params: LogicParams, stopped?: AbortSignal) => Promise<LogicAnswer>;

/** One logic constraint of one data file: the exported function to call and the batch of the file's records. */
export interface LogicCall {
  readonly function: string;
  readonly batch: Batch;
}

/** What the install gives logic for a framework write (crates/zn-install/src/shipped/load.rs `params`). */
export interface LogicParams {
  readonly now: number;
  readonly today: number;
  readonly tz: string;
  readonly user: null;
  readonly company: null;
  readonly companies: readonly never[];
  readonly companiesCount: 0;
  readonly companiesNext: null;
}

/**
 * The bundle did not load (`error`), or for each call its violations, `missing` when the bundle does not export the
 * function, or `threw` when the call threw or returned something other than a list.
 */
export type LogicAnswer = { readonly error: string } | { readonly results: readonly LogicResult[] };

/** One call's answer. */
export type LogicResult = readonly Violation[] | "missing" | { readonly threw: string };

/** What the check of a build needs besides the folders. */
export interface DataCheckOptions {
  /** Runs the logic constraints of one module. */
  readonly runLogic: LogicRunner;
  /** Findings name each folder relative to this one (default: the working directory). */
  readonly base?: string;
  /** Most rows one request holds, over all its calls; default `ZN_BUILD_DATA_ROWS`. */
  readonly requestRows?: number;
  /** Most bytes of column values (as JSON) one request holds, one row at least; default `ZN_BUILD_DATA_BYTES`. */
  readonly requestBytes?: number;
  /** Most requests running at once; default `ZN_BUILD_SANDBOXES`. */
  readonly sandboxes?: number;
  /** The last clean checks (`stamp.ts` `dataCheckCache`): a check of inputs that passed before runs no logic. */
  readonly cache?: DataCheckCache;
  /** The time the logic constraints are given, milliseconds since the epoch; default now. A test seam. */
  readonly now?: number;
}

/**
 * The clean checks of earlier builds, by the digest of their inputs (`checkData`): every byte the check read (each
 * folder's path, manifest, bundle and data files with their names) and the day the logic constraints were given.
 */
export interface DataCheckCache {
  /** Whether a check of exactly these inputs found nothing before. */
  readonly hit: (inputs: string) => boolean;
  /** Records that the check of these inputs found nothing. */
  readonly passed: (inputs: string) => void;
  /**
   * Forgets the last clean check of these folders: a check found something, so no later build may skip on an earlier
   * clean one (a `--rebuild` that fails, or a constraint on the time that now fails on unchanged inputs).
   */
  readonly failed: () => void;
}

/**
 * Every finding for the module folders `dirs` (the folders of one build), as `<file>: <problem>` lines, each
 * path relative to `options.base`; empty when all is well. A folder without `module.ts` is not a module and is
 * skipped; references into a module that is not among `dirs` are not followed (install checks them again).
 */
export async function checkData(dirs: readonly string[], options: DataCheckOptions): Promise<string[]> {
  const base = options.base ?? process.cwd();
  const errors: string[] = [];
  const manifests = new Map<string, ManifestJson>();
  const bundles = new Map<string, string>();
  const shown = new Map<string, string>();
  const dirOf = new Map<string, string>();
  const folders = dirs.map((dir) => resolve(dir)).sort((a, b) => (basename(a) < basename(b) ? -1 : basename(a) > basename(b) ? 1 : 0));
  // The digest of every input of the check, fed with each part as it is read (#779): the day the logic constraints
  // are given, then each folder's path, manifest and bundle, then the data files.
  const now = options.now ?? Date.now();
  const inputs = createHash("sha256");
  const feed = (...parts: readonly string[]): void => {
    for (const part of parts) inputs.update(`${String(part.length)}\0${part}\0`, "utf8");
  };
  feed("day", String(dayOf(now)));
  for (const folderPath of folders) {
    const name = basename(folderPath);
    const at = relative(base, folderPath);
    feed("folder", folderPath);
    // Every path below is checked from the module folder down: the folder itself must be a real folder, never a link.
    const folder = lstatOrUndefined(folderPath);
    if (folder?.isSymbolicLink() === true) {
      errors.push(`${at}: ZN-M076: a symbolic link under modules/ is refused: a module must be a real folder`);
      continue;
    }
    if (folder?.isDirectory() !== true) continue;
    const moduleFile = lstatOrUndefined(join(folderPath, "module.ts"));
    if (moduleFile === undefined) continue;
    if (!moduleFile.isFile()) {
      errors.push(`${at}/module.ts: ${REFUSED}`);
      continue;
    }
    // O_NOFOLLOW guards only the last part of a path: dist/ itself must be a folder, not a link to one.
    const dist = lstatOrUndefined(join(folderPath, "dist"));
    if (dist !== undefined && !dist.isDirectory()) {
      errors.push(`${at}/dist: ZN-M076: must be a folder, not a symbolic link or anything else`);
      continue;
    }
    const path = join(folderPath, "dist", "manifest.json");
    const built = readRegular(path);
    if (built === undefined) {
      errors.push(`${at}: not built (run pnpm build:modules)`);
      continue;
    }
    if (built === null) {
      errors.push(`${at}/dist/manifest.json: ${REFUSED}`);
      continue;
    }
    if (built === TOO_BIG) {
      errors.push(`${at}/dist/manifest.json: ${TOO_BIG_MESSAGE}`);
      continue;
    }
    let manifest: ManifestJson;
    try {
      const parsed: unknown = JSON.parse(built);
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) throw new Error("not an object");
      manifest = parsed as ManifestJson;
    } catch (error) {
      errors.push(`${at}/dist/manifest.json: ZN-M076: not a JSON manifest (${String(error)})`);
      continue;
    }
    feed("manifest", built);
    manifests.set(name, manifest);
    shown.set(name, at);
    dirOf.set(name, folderPath);
    const logic = manifest.logic;
    if (logic !== undefined) {
      // The bundle is the one file the build writes, the SDK's LOGIC_FILE, as zn check and the manifest validator
      // require: dist/ itself is checked above to be a folder, and O_NOFOLLOW guards the name, so no component of
      // the path can be a link (review 2026-12-21).
      if (logic.file !== LOGIC_FILE) {
        errors.push(`${at}/dist/manifest.json: ZN-M076: logic.file ${JSON.stringify(logic.file)} is not ${LOGIC_FILE}, the one bundle file the build writes`);
        continue;
      }
      const text = readRegular(join(folderPath, logic.file));
      if (text === TOO_BIG) {
        errors.push(`${at}/${logic.file}: ${TOO_BIG_MESSAGE}`);
        continue;
      }
      if (typeof text !== "string") {
        errors.push(`${at}/${logic.file}: ${text === null ? REFUSED : "is missing (rebuild)"}`);
        continue;
      }
      feed("bundle", text);
      if (createHash("sha256").update(text, "utf8").digest("hex") !== logic.sha256) errors.push(`${at}/${logic.file}: does not match the manifest's sha256 (rebuild)`);
      // Only the text read and hashed here ever runs: a link or a later swap of the file is never read again.
      else bundles.set(name, text);
    }
  }
  const files = [...manifests.keys()].flatMap((module) => KINDS.flatMap((kind) => readFiles(dirOf.get(module) ?? module, shown, module, kind, manifests, errors, feed)));
  checkLoaded(files, manifests, shown, errors);
  // Inputs whose check found nothing before find nothing again: the logic constraints, the costly part (the startup
  // probe and the data sandboxes), are not run again (#779). Only a check with no finding is ever recorded.
  const digest = inputs.digest("hex");
  if (errors.length === 0 && options.cache?.hit(digest) === true) return errors;
  // Any finding: the check goes on to the logic, and its end forgets the last clean check (below).
  // Every shipped record gets a stand-in id: its position among the shipped records of its model, the first holder of a key winning.
  const positions = indexKeys(files);
  await checkLogic(options, [...manifests.keys()].map((module) => planLogic(bundles, module, files.filter((f) => f.module === module), positions, manifests, shown)), errors, now);
  if (errors.length === 0) options.cache?.passed(digest);
  else options.cache?.failed();
  return errors;
}

/**
 * Every check over the loaded files that needs no logic: references, unique keys and values, load order.
 * Linear in the records: each key is read into one index per model, never searched for by scanning.
 */
export function checkLoaded(files: readonly DataFile[], manifests: Map<string, ManifestJson>, shown: ReadonlyMap<string, string>, errors: string[]): void {
  const index = indexKeys(files);
  for (const file of files) checkReferences(file, index, manifests, shown, errors);
  // data/ and demo/ files of one model fill one table: keys and unique values hold across both.
  for (const id of new Set(files.map((f) => f.model.id))) checkUnique(files.filter((f) => f.model.id === id), errors);
  for (const module of manifests.keys()) {
    const data = files.filter((f) => f.module === module && f.kind === "data");
    checkOrder(data, [], shown, errors);
    checkOrder(files.filter((f) => f.module === module && f.kind === "demo"), data, shown, errors);
  }
}

function readFiles(moduleDir: string, shown: ReadonlyMap<string, string>, module: string, kind: string, manifests: Map<string, ManifestJson>, errors: string[], feed: (...parts: readonly string[]) => void): DataFile[] {
  const dir = join(moduleDir, kind);
  const at = shown.get(module) ?? module;
  // Like zn-install's reader: the folder itself is not followed (a link is refused, a missing one skipped).
  let folder;
  try {
    folder = lstatSync(dir);
  } catch (error) {
    if ((error as { code?: string }).code === "ENOENT") return [];
    throw error;
  }
  if (folder.isSymbolicLink()) {
    errors.push(`${at}/${kind}: ZN-M076: a data folder must be a regular folder, not a symbolic link`);
    return [];
  }
  if (!folder.isDirectory()) return [];
  const manifest = manifests.get(module);
  const refused = refusedModels(manifests);
  const found: DataFile[] = [];
  for (const name of readdirSync(dir).sort()) {
    const where = `${at}/${kind}/${name}`;
    const entity = name.endsWith(".json") ? name.slice(0, -".json".length) : "";
    if (!SNAKE.test(entity)) {
      errors.push(`${where}: data files are <entity>.json`);
      continue;
    }
    // Like zn-install's shipped-data reader: nothing is followed, a link or any non-regular file is refused.
    if (!lstatSync(join(dir, name)).isFile()) {
      errors.push(`${where}: ZN-M076: a data file must be a regular file, not a symbolic link or anything else`);
      continue;
    }
    // Opened without following a link and checked on the descriptor, so a swap after the lstat above is refused too.
    const text = readRegular(join(dir, name));
    if (text === TOO_BIG) {
      errors.push(`${where}: ${TOO_BIG_MESSAGE}`);
      continue;
    }
    if (typeof text !== "string") {
      errors.push(`${where}: ZN-M076: a data file must be a regular file, not a symbolic link or anything else`);
      continue;
    }
    feed("file", kind, name, text);
    let body: { format?: unknown; model?: unknown; records?: unknown };
    try {
      body = JSON.parse(text) as typeof body;
    } catch (error) {
      errors.push(`${where}: not JSON (${String(error)})`);
      continue;
    }
    const keys = Object.keys(body).sort().join(",");
    if (keys !== "format,model,records" || body.format !== 1 || !Array.isArray(body.records)) {
      errors.push(`${where}: a data file is { "format": 1, "model": "<module>:<entity>", "records": [...] }`);
      continue;
    }
    const id = `${module}:${entity}`;
    if (body.model !== id) {
      errors.push(`${where}: holds ${String(body.model)}; a module ships records of its own models only, ${id} in ${entity}.json`);
      continue;
    }
    const model = manifest?.models?.find((m) => m.id === id);
    if (model === undefined) {
      errors.push(`${where}: ${module} has no model ${id}`);
      continue;
    }
    if (refused.includes(id)) {
      errors.push(`${where}: ${id} is the principal or its role model: users come from tenant bootstrap and role records from the install step`);
      continue;
    }
    const records = body.records as DataRecord[];
    if (!records.every((r) => typeof r === "object" && r !== null && Object.keys(r).sort().join(",") === "key,values" && typeof r.key === "string")) {
      errors.push(`${where}: every record is { "key": "<snake_case>", "values": {...} }`);
      continue;
    }
    if (text !== renderDataFile(id, records)) errors.push(`${where}: not in the canonical layout (one record per line, as renderDataFile writes it)`);
    const before = errors.length;
    const seen = new Set<string>();
    for (const record of records) {
      if (!SNAKE.test(record.key)) errors.push(`${where}: key ${JSON.stringify(record.key)} is not snake_case`);
      if (seen.has(record.key)) errors.push(`${where}: key ${record.key} appears twice`);
      seen.add(record.key);
      checkValues(`${where} ${record.key}`, model, record.values, [module, ...(manifest?.module.depends ?? [])], errors);
    }
    found.push({ module, kind, where, model, records, clean: errors.length === before });
  }
  return found;
}

/** The principal model and its role model, wherever a module declares them. */
function refusedModels(manifests: Map<string, ManifestJson>): string[] {
  return [...manifests.values()].flatMap((manifest) => {
    const principal = manifest.principal;
    if (principal === undefined) return [];
    const roles = manifest.models?.find((m) => m.id === principal.model)?.fields.find((f) => f.name === principal.roles.split(".")[0])?.type;
    return roles?.kind === "ref_many" ? [principal.model, roles.target] : [principal.model];
  });
}

function checkValues(where: string, model: ModelJson, values: Readonly<Record<string, unknown>>, visible: readonly string[], errors: string[]): void {
  for (const [name, value] of Object.entries(values)) {
    const field = model.fields.find((f) => f.name === name);
    if (SYSTEM.includes(name)) errors.push(`${where}: ${name} is a system column`);
    else if (field === undefined) errors.push(`${where}: ${model.id} has no field ${name}`);
    else if (field.compute !== undefined || field.secret === true) errors.push(`${where}: ${name} is computed or secret`);
    else if (value === null) {
      if (field.required === true) errors.push(`${where}: required ${name} is null`);
    } else {
      const problem = valueProblem(field, value, visible);
      if (problem !== undefined) errors.push(`${where}: ${name}: ${problem}`);
    }
  }
  for (const field of model.fields) {
    const omitted = !Object.hasOwn(values, field.name);
    if (field.required === true && omitted && field.default === undefined && field.default_function === undefined) errors.push(`${where}: required ${field.name} is missing`);
  }
}

function isKeyRef(value: unknown): value is KeyRef {
  return typeof value === "object" && value !== null && !Array.isArray(value) && Object.keys(value).length === 1 && typeof (value as KeyRef).$key === "string";
}

function valueProblem(field: FieldJson, value: unknown, visible: readonly string[]): string | undefined {
  const type = field.type;
  const keyRef = (item: unknown): string | undefined => {
    if (!isKeyRef(item)) return 'a reference is {"$key": "<module>.<key>"}';
    const module = KEY_REF.exec(item.$key)?.[1];
    return module !== undefined && visible.includes(module) ? undefined : `${item.$key} names neither this module nor one in its depends`;
  };
  switch (type.kind) {
    case "bool":
      return typeof value === "boolean" ? undefined : "true or false";
    case "int":
      return Number.isSafeInteger(value) ? undefined : "a whole number";
    case "decimal":
    case "money": {
      const match = typeof value === "string" ? DECIMAL.exec(value) : null;
      if (match === null) return "a decimal string";
      if (type.kind === "money") return undefined;
      const digits = (value as string).replace(/^-/, "").split(".")[0]?.length ?? 0;
      return (match[1]?.length ?? 0) <= type.scale && digits <= type.precision - type.scale ? undefined : `${String(value)} does not fit decimal(${type.precision}, ${type.scale})`;
    }
    case "date":
      return typeof value === "string" && ISO_DATE.test(value) ? undefined : "an ISO date";
    case "datetime":
      return typeof value === "string" && ISO_DATETIME.test(value) ? undefined : "an ISO date-time with an offset";
    case "enum":
      return type.values.some((v) => v.key === value) ? undefined : `one of ${type.values.map((v) => v.key).join(", ")}`;
    case "json":
      return undefined;
    case "ref":
      return keyRef(value);
    case "ref_many":
      return Array.isArray(value) ? value.map(keyRef).find((p) => p !== undefined) : "a list of references";
    case "children":
    case "file":
      return `${type.kind} fields are not written by data files`;
    default:
      if (typeof value !== "string") return "a string";
      // oxlint-disable-next-line typescript/no-misused-spread -- counts code points as the database does
      return type.kind === "string" && type.max !== undefined && [...value].length > type.max ? `longer than ${type.max} characters` : undefined;
  }
}

function references(file: DataFile, record: DataRecord): Ref[] {
  return Object.entries(record.values).flatMap(([name, value]) => {
    const type = file.model.fields.find((f) => f.name === name)?.type;
    if (type?.kind !== "ref" && type?.kind !== "ref_many") return [];
    const items: unknown[] = Array.isArray(value) ? value : value === null ? [] : [value];
    return items.filter(isKeyRef).map((item) => {
      const [, module = "", key = ""] = KEY_REF.exec(item.$key) ?? [];
      return { target: type.target, module, key };
    });
  });
}

/** Where one key is shipped: the file, and the record's position among the shipped records of its model, from 1. */
interface Held {
  readonly file: DataFile;
  readonly position: number;
}
/** Per `module` and model id, each shipped key with every place it is held, in file order. */
type KeyIndex = Map<string, Map<string, Held[]>>;

function indexKeys(files: readonly DataFile[]): KeyIndex {
  const index: KeyIndex = new Map();
  const counts = new Map<string, number>();
  for (const file of files) {
    const group = `${file.module}\0${file.model.id}`;
    let keys = index.get(group);
    if (keys === undefined) index.set(group, (keys = new Map()));
    let position = counts.get(group) ?? 0;
    for (const record of file.records) {
      position += 1;
      const held = keys.get(record.key);
      if (held === undefined) keys.set(record.key, [{ file, position }]);
      else held.push({ file, position });
    }
    counts.set(group, position);
  }
  return index;
}

/** Data may reference data; demo may reference data and demo. */
function targetFile(ref: Ref, from: DataFile, index: KeyIndex): DataFile | undefined {
  const kinds = from.kind === "demo" ? ["demo", "data"] : ["data"];
  return index.get(`${ref.module}\0${ref.target}`)?.get(ref.key)?.find((h) => kinds.includes(h.file.kind))?.file;
}

function checkReferences(file: DataFile, index: KeyIndex, manifests: Map<string, ManifestJson>, shown: ReadonlyMap<string, string>, errors: string[]): void {
  const earlier = new Set<string>();
  for (const record of file.records) {
    for (const ref of references(file, record)) {
      if (!manifests.has(ref.module)) continue;
      const target = targetFile(ref, file, index);
      if (target === undefined) errors.push(`${file.where} ${record.key}: ${ref.module}.${ref.key} is no ${ref.target} record in ${shown.get(ref.module) ?? ref.module}/${file.kind === "demo" ? "data or demo" : "data"}`);
      else if (target === file && !earlier.has(ref.key)) errors.push(`${file.where} ${record.key}: ${ref.key} comes later in the same file`);
    }
    earlier.add(record.key);
  }
}

function withDefaults(model: ModelJson, record: DataRecord, name: string): unknown {
  return Object.hasOwn(record.values, name) ? record.values[name] : (model.fields.find((f) => f.name === name)?.default ?? null);
}

/** Keys and unique constraints across every file of one model (a key repeated in one file is reported there). */
function checkUnique(group: readonly DataFile[], errors: string[]): void {
  const keys = new Map<string, DataFile>();
  for (const file of group) {
    for (const record of file.records) {
      const other = keys.get(record.key);
      if (other !== undefined && other !== file) errors.push(`${file.where}: key ${record.key} is also in ${other.where}`);
      keys.set(record.key, file);
    }
  }
  const model = group[0]?.model;
  for (const constraint of model?.constraints ?? []) {
    if (constraint.kind !== "unique" || model === undefined) continue;
    const seen = new Set<string>();
    for (const file of group) {
      for (const record of file.records) {
        const tuple = constraint.fields.map((name) => withDefaults(model, record, name));
        if (tuple.some((v) => v == null)) continue;
        const text = JSON.stringify(tuple);
        if (seen.has(text)) errors.push(`${file.where} ${record.key}: breaks ${constraint.name} (${constraint.message})`);
        seen.add(text);
      }
    }
  }
}

/**
 * Files of one module and kind load after the files they reference; a cycle cannot load. `before` are
 * files already loaded (the module's data/ files, for its demo/ files).
 */
function checkOrder(own: readonly DataFile[], before: readonly DataFile[], shown: ReadonlyMap<string, string>, errors: string[]): void {
  const loaded = new Set<DataFile>();
  // Which files hold each `<model>\0<key>`, built once: a reference is looked up, never scanned for.
  const holders = (files: readonly DataFile[]): Map<string, DataFile[]> => {
    const map = new Map<string, DataFile[]>();
    for (const f of files) {
      for (const r of f.records) {
        const at = `${f.model.id}\0${r.key}`;
        const list = map.get(at);
        if (list === undefined) map.set(at, [f]);
        else if (!list.includes(f)) list.push(f);
      }
    }
    return map;
  };
  const inBefore = holders(before);
  const inOwn = holders(own);
  // A reference is ready once the file holding its key has loaded (or its key is in none of `own`).
  const ready = (ref: Ref): boolean => {
    const at = `${ref.target}\0${ref.key}`;
    const own_ = inOwn.get(at);
    return inBefore.has(at) || own_ === undefined || own_.some((o) => loaded.has(o));
  };
  // The references that decide the order, read once per file.
  const needs = new Map<DataFile, Ref[]>(own.map((f) => [f, f.records.flatMap((r) => references(f, r)).filter((ref) => ref.module === f.module && ref.target !== f.model.id)]));
  while (loaded.size < own.length) {
    const next = own.find((f) => !loaded.has(f) && (needs.get(f) ?? []).every(ready));
    if (next === undefined) {
      errors.push(`${shown.get(own[0]?.module ?? "") ?? ""}: the data files ${own.filter((f) => !loaded.has(f)).map((f) => f.where).join(", ")} reference each other in a cycle`);
      return;
    }
    loaded.add(next);
  }
}

/** A batch column for a field shipped data can hold: text, int, bool, and a ref read as its id. */
function column(field: FieldJson, values: readonly unknown[], idOf: (value: unknown, target: string) => bigint): { col: TextColumn | TypedColumn; valid: Uint8Array } | undefined {
  const valid = new Uint8Array(Math.ceil(values.length / 8));
  values.forEach((v, i) => {
    if (v != null) valid[i >> 3] = (valid[i >> 3] ?? 0) | (1 << (i & 7));
  });
  if (TEXT_KINDS.includes(field.type.kind)) return { col: values.map((v) => (v == null ? null : String(v))), valid };
  if (field.type.kind === "int") return { col: new BigInt64Array(values.map((v) => BigInt((v as number | null) ?? 0))), valid };
  if (field.type.kind === "bool") return { col: new Uint8Array(values.map((v) => (v === true ? 1 : 0))), valid };
  const type = field.type;
  if (type.kind === "ref") return { col: new BigInt64Array(values.map((v) => (v == null ? 0n : idOf(v, type.target)))), valid };
  return undefined;
}

/** What one module's logic constraints need: its findings and calls in file and constraint order, and its bundle. */
interface LogicPlan {
  readonly module: string;
  readonly at: string;
  readonly file: string;
  readonly bundle: string;
  /** A finding of the planning, or the call whose answer gives the findings. */
  readonly steps: readonly ({ readonly finding: string } | { readonly call: number; readonly file: DataFile; readonly constraint: string })[];
  readonly calls: readonly LogicCall[];
}

/**
 * The calls of `module`'s logic constraints over its data files, on the bundle text read and hashed above, or
 * undefined when there is nothing to run. A file with a value finding is not run (its values may not fit their
 * columns), and a bundle that is missing, refused or stale was reported above and is not run.
 */
function planLogic(bundles: Map<string, string>, module: string, files: readonly DataFile[], positions: KeyIndex, manifests: Map<string, ManifestJson>, shown: ReadonlyMap<string, string>): LogicPlan | undefined {
  const logic = manifests.get(module)?.logic;
  const bundle = bundles.get(module);
  if (logic === undefined || bundle === undefined) return undefined;
  // Every shipped record gets a stand-in id: its position among the shipped records of its model, from 1.
  const idOf = (value: unknown, target: string): bigint => {
    const [, owner = "", key = ""] = KEY_REF.exec((value as KeyRef).$key) ?? [];
    return BigInt(positions.get(`${owner}\0${target}`)?.get(key)?.[0]?.position ?? 0);
  };
  const steps: LogicPlan["steps"][number][] = [];
  const calls: LogicCall[] = [];
  for (const file of files) {
    if (!file.clean) continue;
    for (const constraint of (file.model.constraints ?? []).filter((c) => c.kind === "logic")) {
      const cols: Record<string, TextColumn | TypedColumn> = {};
      const valid: Record<string, Uint8Array> = {};
      const unsupported = constraint.depends.filter((path) => {
        const field = path.includes(".") ? undefined : file.model.fields.find((f) => f.name === path);
        const built = field === undefined ? undefined : column(field, file.records.map((r) => withDefaults(file.model, r, path)), idOf);
        if (built === undefined) return true;
        cols[path] = built.col;
        valid[path] = built.valid;
        return false;
      });
      if (unsupported.length > 0) {
        steps.push({ finding: `${file.where}: constraint ${constraint.name} depends on ${unsupported.join(", ")}, which the data check cannot build a batch for yet; extend column() in packages/sdk/src/data-check.ts` });
        continue;
      }
      steps.push({ call: calls.length, file, constraint: constraint.name });
      calls.push({ function: constraint.function, batch: { length: file.records.length, cols, valid } });
    }
  }
  // The bundle is loaded whenever a clean file has a logic constraint, so one that does not load is always named.
  if (steps.length === 0) return undefined;
  return { module, at: shown.get(module) ?? module, file: logic.file, bundle, steps, calls };
}

/** Rows `start` to `end` of call `call` of a plan, as one request carries them. */
export interface Slice {
  readonly call: number;
  readonly start: number;
  readonly end: number;
}

/**
 * Every plan's calls split into bounded requests (rule 18: shipped data is never capped, so a module's rows go over
 * as many requests as they take): at most `rows` rows and `bytes` bytes of column values (as JSON) each, one row at
 * least, a call cut between rows where a limit falls. A call over no rows still goes (it names a missing export),
 * and a plan with no calls gets one empty request (it names a bundle that does not load). Logic constraints judge
 * each row on its own (the write path hands them only the rows a write changed, decisions 4 "Logic constraints"),
 * so a batch cut in two gives the same violations.
 */
export function requestsOf(calls: readonly LogicCall[], rows: number, bytes: number): Slice[][] {
  const requests: Slice[][] = [];
  let current: Slice[] = [];
  let used = { rows: 0, bytes: 0 };
  const flush = (): void => {
    requests.push(current);
    current = [];
    used = { rows: 0, bytes: 0 };
  };
  calls.forEach((call, index) => {
    const { length } = call.batch;
    if (length === 0) current.push({ call: index, start: 0, end: 0 });
    let start = 0;
    while (start < length) {
      let end = start;
      let taken = 0;
      while (end < length) {
        const size = rowBytes(call.batch, end);
        const empty = used.rows === 0 && end === start;
        if (!empty && (used.rows + end - start + 1 > rows || used.bytes + taken + size > bytes)) break;
        taken += size;
        end += 1;
      }
      if (end > start) {
        current.push({ call: index, start, end });
        used = { rows: used.rows + end - start, bytes: used.bytes + taken };
      }
      if (end < length) flush();
      start = end;
    }
  });
  if (current.length > 0 || requests.length === 0) flush();
  return requests;
}

/** The bytes row `row` of `batch` takes on the wire (`sandbox.ts` `wireCall`): each value as JSON and its separator. */
function rowBytes(batch: Batch, row: number): number {
  let size = 0;
  for (const col of Object.values(batch.cols)) {
    if (Array.isArray(col)) size += JSON.stringify((col as TextColumn)[row] ?? null).length + 1;
    else if (col instanceof BigInt64Array) size += String(col[row] ?? 0n).length + 3;
    else size += 2;
  }
  // The row's bit in each validity map, as a share of the number its byte becomes.
  return size + Object.keys(batch.valid).length;
}

/** Rows `start` to `end` of `batch`, validity bits moved to the slice's own rows. */
function sliceBatch(batch: Batch, start: number, end: number): Batch {
  if (start === 0 && end === batch.length) return batch;
  const cols: Record<string, TextColumn | TypedColumn> = {};
  for (const [name, col] of Object.entries(batch.cols)) {
    if (Array.isArray(col) || ArrayBuffer.isView(col)) cols[name] = (col as TextColumn | TypedColumn).slice(start, end);
    else throw new Error(`the data check cannot cut the nested column ${name}`);
  }
  const valid: Record<string, Uint8Array> = {};
  for (const [name, bits] of Object.entries(batch.valid)) {
    const cut = new Uint8Array(Math.ceil((end - start) / 8));
    for (let row = start; row < end; row += 1) {
      if ((((bits[row >> 3] ?? 0) >> (row & 7)) & 1) === 1) cut[(row - start) >> 3] = (cut[(row - start) >> 3] ?? 0) | (1 << ((row - start) & 7));
    }
    valid[name] = cut;
  }
  return { length: end - start, cols, valid };
}

/**
 * Runs every plan's requests, up to `sandboxes` at once, and adds the findings, each module's in file and
 * constraint order. A bundle that does not load is reported once, in place of its module's constraint findings;
 * a call cut over several requests reports its violations in row order, its rows counted from the whole batch.
 */
async function checkLogic(options: DataCheckOptions, plans: readonly (LogicPlan | undefined)[], errors: string[], now: number): Promise<void> {
  const rows = wholeSetting(DATA_ROWS, options.requestRows);
  const bytes = wholeSetting(DATA_BYTES, options.requestBytes);
  const sandboxes = wholeSetting(SANDBOXES, options.sandboxes);
  const work = plans.flatMap((plan) => (plan === undefined ? [] : requestsOf(plan.calls, rows, bytes).map((slices) => ({ plan, slices }))));
  const params: LogicParams = { now, today: dayOf(now), tz: "UTC", user: null, company: null, companies: [], companiesCount: 0, companiesNext: null };
  // A failed request stops the running ones (their signal aborts) and starts no more (`inTurn`).
  const answers = await inTurn(work.length, sandboxes, async (i, stopped) => {
    const item = work[i];
    if (item === undefined) throw new Error(`the data check has no request ${i}`);
    const calls = item.slices.flatMap((slice): LogicCall[] => {
      const call = item.plan.calls[slice.call];
      return call === undefined ? [] : [{ function: call.function, batch: sliceBatch(call.batch, slice.start, slice.end) }];
    });
    return options.runLogic(item.plan.module, item.plan.bundle, calls, params, stopped);
  });
  for (const plan of plans) {
    if (plan === undefined) continue;
    // Each call's answers from every request that carried a slice of it, in row order.
    const parts = plan.calls.map((): { start: number; result: LogicResult }[] => []);
    let error: string | undefined;
    work.forEach((item, i) => {
      if (item.plan !== plan) return;
      const answer = answers[i];
      if (answer === undefined) return;
      if ("error" in answer) {
        error ??= answer.error;
        return;
      }
      item.slices.forEach((slice, k) => {
        const result = answer.results[k];
        if (result !== undefined) parts[slice.call]?.push({ start: slice.start, result });
      });
    });
    if (error !== undefined) {
      errors.push(`${plan.at}/${plan.file}: cannot be loaded (${error})`);
      continue;
    }
    for (const step of plan.steps) {
      if ("finding" in step) {
        errors.push(step.finding);
        continue;
      }
      const answered = parts[step.call] ?? [];
      const fn = plan.calls[step.call]?.function ?? "";
      if (answered.some((p) => p.result === "missing")) {
        errors.push(`${plan.at}: ${fn} is not exported by ${plan.file}`);
        continue;
      }
      const threw = answered.find((p) => typeof p.result === "object" && "threw" in p.result);
      if (threw !== undefined && typeof threw.result === "object" && "threw" in threw.result) {
        errors.push(`${step.file.where}: constraint ${step.constraint} threw (${threw.result.threw})`);
        continue;
      }
      for (const { start, result } of answered) {
        for (const violation of Array.isArray(result) ? (result as readonly Violation[]) : []) {
          const row = start + violation.row;
          errors.push(`${step.file.where} ${step.file.records[row]?.key ?? `row ${row}`}: breaks ${step.constraint}: ${violation.message}`);
        }
      }
    }
  }
}

// ── Files read without following a link ──

const REFUSED = "ZN-M076: must be a regular file, not a symbolic link or anything else";

/** `lstat`, or undefined when nothing is there. */
function lstatOrUndefined(path: string): ReturnType<typeof lstatSync> | undefined {
  try {
    return lstatSync(path);
  } catch (error) {
    const code = (error as { code?: string }).code;
    if (code === "ENOENT" || code === "ENOTDIR") return undefined;
    throw error;
  }
}

/**
 * The most bytes of any one file the checker reads (manifest, logic bundle, data file): 32 MiB, the default of
 * `ZN_BUILD_COPY_BYTES` and `ZN_LOGIC_INPUT_BYTES`, so what the build accepts the checker reads. Rule 18.
 */
export const MAX_FILE_BYTES = 33_554_432;
const TOO_BIG = Symbol("too big");
const TOO_BIG_MESSAGE = `ZN-M095: the file is larger than ${MAX_FILE_BYTES} bytes, the most the checker reads of one file`;

/** The file's text; undefined when it is missing, null when it is a link or not a regular file, TOO_BIG when it
 * is larger than MAX_FILE_BYTES, judged on the descriptor before a byte is read. A file growing during the read is not bounded: the checker reads repository files in CI only, so that is accepted.
 * Opened with O_NOFOLLOW and checked with fstat on the descriptor, as stamp.ts reads its files. */
function readRegular(path: string): string | null | undefined | typeof TOO_BIG {
  let fd: number;
  try {
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (error) {
    const code = (error as { code?: string }).code;
    if (code === "ENOENT" || code === "ENOTDIR") return undefined;
    if (code === "ELOOP") return null;
    throw error;
  }
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile()) return null;
    return stat.size > MAX_FILE_BYTES ? TOO_BIG : readFileSync(fd, "utf8");
  } finally {
    closeSync(fd);
  }
}

/** The day number of `now` (milliseconds since the epoch), in UTC, as the logic constraints are given it. */
function dayOf(now: number): number {
  return Math.floor(now / 86_400_000);
}
