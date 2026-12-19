// Checks the shipped records of every module under a folder (`<module>/data/*.json` and
// `<module>/demo/*.json`, format in docs/structure.md section 3 and decisions 5 "Shipped data") against
// the module's compiled manifest, without a database: one own model per file, named after it, written in
// the canonical one-record-per-line layout; known, writable fields with values of the right kind;
// required fields given; stable keys; `$key` references that resolve to earlier records of the same
// file or to files that load first; unique constraints kept; no principal or role records; and every
// logic constraint passing on the records. It also checks that each committed logic bundle matches
// the SHA-256 its manifest records. `modules/data.test.ts` runs it over modules/ and over bad fixtures.
// The install executor's loader (crates/zn-install, a follow-up) applies the same format.

import { createHash } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, openSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import type { Batch, ManifestJson, TextColumn, TypedColumn, Violation } from "@znova/sdk";

type ModelJson = NonNullable<ManifestJson["models"]>[number];
type FieldJson = ModelJson["fields"][number];

interface KeyRef {
  readonly $key: string;
}
export interface DataRecord {
  readonly key: string;
  readonly values: Readonly<Record<string, unknown>>;
}
interface DataFile {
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

/** Every finding for the modules under `root`, as `<file>: <problem>` lines; empty when all is well. */
export async function checkData(root: string): Promise<string[]> {
  const errors: string[] = [];
  const manifests = new Map<string, ManifestJson>();
  const bundles = new Map<string, string>();
  for (const name of readdirSync(root).sort()) {
    const moduleFile = lstatOrUndefined(join(root, name, "module.ts"));
    if (moduleFile === undefined) continue;
    if (!moduleFile.isFile()) {
      errors.push(`modules/${name}/module.ts: ${REFUSED}`);
      continue;
    }
    // O_NOFOLLOW guards only the last part of a path: dist/ itself must be a folder, not a link to one.
    const dist = lstatOrUndefined(join(root, name, "dist"));
    if (dist !== undefined && !dist.isDirectory()) {
      errors.push(`modules/${name}/dist: ZN-M076: must be a folder, not a symbolic link or anything else`);
      continue;
    }
    const path = join(root, name, "dist", "manifest.json");
    const built = readRegular(path);
    if (built === undefined) {
      errors.push(`modules/${name}: not built (run pnpm build:modules)`);
      continue;
    }
    if (built === null) {
      errors.push(`modules/${name}/dist/manifest.json: ${REFUSED}`);
      continue;
    }
    const manifest = JSON.parse(built) as ManifestJson;
    manifests.set(name, manifest);
    const logic = manifest.logic;
    if (logic !== undefined) {
      const text = readRegular(join(root, name, logic.file));
      if (typeof text !== "string") {
        errors.push(`modules/${name}/${logic.file}: ${text === null ? REFUSED : "is missing (rebuild)"}`);
        continue;
      }
      if (createHash("sha256").update(text, "utf8").digest("hex") !== logic.sha256) errors.push(`modules/${name}/${logic.file}: does not match the manifest's sha256 (rebuild)`);
      // Only the text read and hashed here ever runs: a link or a later swap of the file is never imported.
      else bundles.set(name, `data:text/javascript,${encodeURIComponent(text)}`);
    }
  }
  const files = [...manifests.keys()].flatMap((module) => KINDS.flatMap((kind) => readFiles(root, module, kind, manifests, errors)));
  for (const file of files) checkReferences(file, files, manifests, errors);
  // data/ and demo/ files of one model fill one table: keys and unique values hold across both.
  for (const id of new Set(files.map((f) => f.model.id))) checkUnique(files.filter((f) => f.model.id === id), errors);
  for (const module of manifests.keys()) {
    const data = files.filter((f) => f.module === module && f.kind === "data");
    checkOrder(data, [], errors);
    checkOrder(files.filter((f) => f.module === module && f.kind === "demo"), data, errors);
  }
  for (const file of files) await checkLogic(bundles, file, files, manifests, errors);
  return errors;
}

function readFiles(root: string, module: string, kind: string, manifests: Map<string, ManifestJson>, errors: string[]): DataFile[] {
  const dir = join(root, module, kind);
  // Like zn-install's reader: the folder itself is not followed (a link is refused, a missing one skipped).
  let folder;
  try {
    folder = lstatSync(dir);
  } catch (error) {
    if ((error as { code?: string }).code === "ENOENT") return [];
    throw error;
  }
  if (folder.isSymbolicLink()) {
    errors.push(`modules/${module}/${kind}: ZN-M076: a data folder must be a regular folder, not a symbolic link`);
    return [];
  }
  if (!folder.isDirectory()) return [];
  const manifest = manifests.get(module);
  const refused = refusedModels(manifests);
  const found: DataFile[] = [];
  for (const name of readdirSync(dir).sort()) {
    const where = `modules/${module}/${kind}/${name}`;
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
    if (typeof text !== "string") {
      errors.push(`${where}: ZN-M076: a data file must be a regular file, not a symbolic link or anything else`);
      continue;
    }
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

/** Data may reference data; demo may reference data and demo. */
function targetFile(ref: Ref, from: DataFile, files: readonly DataFile[]): DataFile | undefined {
  const kinds = from.kind === "demo" ? ["demo", "data"] : ["data"];
  return files.find((f) => f.module === ref.module && f.model.id === ref.target && kinds.includes(f.kind) && f.records.some((r) => r.key === ref.key));
}

function checkReferences(file: DataFile, files: readonly DataFile[], manifests: Map<string, ManifestJson>, errors: string[]): void {
  const earlier = new Set<string>();
  for (const record of file.records) {
    for (const ref of references(file, record)) {
      if (!manifests.has(ref.module)) continue;
      const target = targetFile(ref, file, files);
      if (target === undefined) errors.push(`${file.where} ${record.key}: ${ref.module}.${ref.key} is no ${ref.target} record in modules/${ref.module}/${file.kind === "demo" ? "data or demo" : "data"}`);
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
function checkOrder(own: readonly DataFile[], before: readonly DataFile[], errors: string[]): void {
  const loaded = new Set<DataFile>();
  // A reference is ready once the file holding its key has loaded (or its key is in none of `own`).
  const holds = (o: DataFile, ref: Ref): boolean => o.model.id === ref.target && o.records.some((r) => r.key === ref.key);
  const ready = (ref: Ref): boolean => before.some((o) => holds(o, ref)) || own.some((o) => loaded.has(o) && holds(o, ref)) || !own.some((o) => holds(o, ref));
  while (loaded.size < own.length) {
    const next = own.find((f) => !loaded.has(f) && f.records.every((r) => references(f, r).every((ref) => ref.module !== f.module || ref.target === f.model.id || ready(ref))));
    if (next === undefined) {
      errors.push(`modules/${own[0]?.module ?? ""}: the data files ${own.filter((f) => !loaded.has(f)).map((f) => f.where).join(", ")} reference each other in a cycle`);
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

async function checkLogic(bundles: Map<string, string>, file: DataFile, files: readonly DataFile[], manifests: Map<string, ManifestJson>, errors: string[]): Promise<void> {
  const constraints = (file.model.constraints ?? []).filter((c) => c.kind === "logic");
  const logic = manifests.get(file.module)?.logic;
  // A file with a value finding is not run: its values may not fit their columns.
  const bundle = bundles.get(file.module);
  // A bundle that is missing, refused or stale was reported above and is not run.
  if (constraints.length === 0 || logic === undefined || bundle === undefined || !file.clean) return;
  let exports: Record<string, ((batch: Batch, params: object) => Violation[]) | undefined>;
  try {
    // Encoded once when read; the module cache keys on the URL, so each bundle is evaluated once.
    exports = (await import(bundle)) as typeof exports;
  } catch (error) {
    // Reported once: the module's other files are not run against a bundle that does not load.
    bundles.delete(file.module);
    errors.push(`modules/${file.module}/${logic.file}: cannot be loaded (${error instanceof Error ? error.message : String(error)})`);
    return;
  }
  // What the install gives logic for a framework write (crates/zn-install/src/shipped/load.rs `params`).
  const now = Date.now();
  const params = { now, today: Math.floor(now / 86_400_000), tz: "UTC", user: null, company: null, companies: [] };
  // Every shipped record gets a stand-in id: its position among the shipped records of its model, from 1.
  const idOf = (value: unknown, target: string): bigint => {
    const [, module = "", key = ""] = KEY_REF.exec((value as KeyRef).$key) ?? [];
    const keys = files.filter((f) => f.module === module && f.model.id === target).flatMap((f) => f.records.map((r) => r.key));
    return BigInt(keys.indexOf(key) + 1);
  };
  for (const constraint of constraints) {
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
      errors.push(`${file.where}: constraint ${constraint.name} depends on ${unsupported.join(", ")}, which modules/data_check.ts cannot build a batch for yet; extend column()`);
      continue;
    }
    const fn = exports[constraint.function];
    if (fn === undefined) {
      errors.push(`modules/${file.module}: ${constraint.function} is not exported by ${logic.file}`);
      continue;
    }
    for (const violation of fn({ length: file.records.length, cols, valid }, params)) {
      errors.push(`${file.where} ${file.records[violation.row]?.key ?? `row ${violation.row}`}: breaks ${constraint.name}: ${violation.message}`);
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

/** The file's text; undefined when it is missing, null when it is a link or not a regular file. Opened with
 * O_NOFOLLOW and checked with fstat on the descriptor, as stamp.ts reads its files. */
function readRegular(path: string): string | null | undefined {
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
    return fstatSync(fd).isFile() ? readFileSync(fd, "utf8") : null;
  } finally {
    closeSync(fd);
  }
}
