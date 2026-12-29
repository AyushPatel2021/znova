// The source positions of a module's declarations, joined to its manifest: `dist/sources.json` (C1, decisions 4
// "Source positions"). The check of the module files reads where each declaration was written (`positions.ts`,
// in the parser's child process); this file maps each key path to the JSON pointer of the manifest node it
// declares, with one section table, and writes the exact text of the side file. The file sits beside the
// manifest and is never part of it: the manifest is the install's identity, and a line moved in a file the
// bundle does not hold must never make a new release.
//
// Format 1:
//
//   {
//     "format": 1,
//     "files": ["models/order.ts", "module.ts", "roles.ts"],
//     "at": {
//       "/models/0": [0, 5, 22],
//       "/models/0/fields/0": [0, 8, 5]
//     }
//   }
//
// `files` are the module-relative paths used, sorted by code unit, each matching `SOURCE_FILE`; `at` maps a
// manifest JSON pointer to `[index into files, line, column]`, line and column 1-based, the column in UTF-16 code
// units. Entries are in manifest document order, one per line, so a rebuild is byte-identical and a diff shows
// one line per moved declaration. A reader looks a pointer up by its longest prefix that has an entry.
//
// Which definer may declare what: `defineModule` in `module.ts`, `defineRoles` in `roles.ts`, `model` and
// `extend` in `models/`. A position in another file declares nothing the manifest holds and is left out. A
// position in a file the parser did not read, past that file's end or past its line's end, is a bug of ours: the
// build is refused with ZN-M205, never given a silently shorter table.

import { BUILD_BUG_FIX, CODES, DefinitionError } from "./errors.ts";
import { SchemaSet } from "./json-schema.ts";
import type { ManifestJson } from "./manifest.ts";
import type { Position, SourcePositions } from "./positions.ts";
import { SCHEMAS } from "./template.ts";

/** The side file, relative to the module folder. */
export const SOURCES_FILE = "dist/sources.json";
/** The format of {@link SOURCES_FILE}; a reader ignores another. */
export const SOURCES_FORMAT = 1;
/** A module-relative path `dist/sources.json` may name: the anatomy of a module folder (`ZN-M038`). */
export const SOURCE_FILE = /^(module\.ts|roles\.ts|(models|lib)\/[a-z][a-z0-9_]*(\.server)?\.ts)$/;

/**
 * Each manifest section whose named nodes get positions, to the definitions that declare them. A named node is
 * `/module`, `/principal`, and every element of a list that is an object with an `id`, a `name` or a `target`,
 * or a model access entry (`model` and `role`).
 */
export const SECTIONS: ReadonlyMap<string, string> = new Map([
  ["module", "defineModule in module.ts"],
  ["models", "model() in models/*.ts: the model, its fields, checks (constraints), actions and their params"],
  ["extensions", "extend() in models/*.ts: the extension and its fields"],
  ["roles", "defineRoles in roles.ts"],
  ["access", "access.can of a model() or extend()"],
  ["rules", "access.rules of a model() or extend()"],
  ["principal", "principal of a model()"],
]);

/** Each manifest section without positions, with the reason. A section in neither table fails the coverage test. */
export const NO_SOURCE: ReadonlyMap<string, string> = new Map([
  ["format", "the manifest's own format number, declared by nobody"],
  ["schedules", "declared by defineSchedule in schedules.ts, which the first set of definers does not read"],
  ["mails", "declared in mail/<name>/<name>.ts beside their template, outside the files a source position may name"],
  ["mailboxes", "declared in mailboxes.ts, outside the files a source position may name"],
  ["reports", "declared in reports/<name>/<name>.ts beside their layout, outside the files a source position may name"],
  ["views", "view nodes carry their own line inline in the manifest (decisions 4.4)"],
  ["view_patches", "patch ops carry their own line inline in the manifest (decisions 4.4)"],
  ["partials", "HTML template files, not TypeScript"],
  ["logic", "the bundle maps its own lines to its files (logic.files)"],
]);

/** The finished table: the files used and, in manifest document order, each pointer to `[file index, line, column]`. */
export interface SourceTable {
  readonly files: readonly string[];
  readonly at: readonly (readonly [string, number, number, number])[];
}

/** The files each definer may declare in (`Position.path[0]`). */
const DEFINER_FILES: ReadonlyMap<string, RegExp> = new Map([
  ["module", /^module\.ts$/],
  ["roles", /^roles\.ts$/],
  ["model", /^models\//],
  ["extend", /^models\//],
]);

/**
 * The source table of `manifest` from the positions the check read: each position mapped to the pointer of the
 * node it declares (positions that declare no node are left out; of two for one node, the first in file order,
 * then source order, is kept), in manifest document order.
 *
 * @throws {DefinitionError} ZN-M205 when a position names a file the parser did not read, a line past that
 * file's end or a column past that line's end.
 */
export function sourcesOf(manifest: ManifestJson, positions: SourcePositions): SourceTable {
  const placed = new Map<string, readonly [string, Position]>();
  const files = [...positions.found].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  for (const [file, list] of files) {
    const lines = positions.lines.get(file);
    if (lines === undefined) throw misplaced(`names ${file}, which the check of the module files did not read`);
    for (const position of list) {
      const width = lines[position.line - 1];
      if (width === undefined) throw misplaced(`puts ${position.path.join(".")} at line ${String(position.line)} of ${file}, which has ${String(lines.length)} lines`);
      if (position.column > width) throw misplaced(`puts ${position.path.join(".")} at column ${String(position.column)} of line ${String(position.line)} of ${file}, which is ${String(width)} UTF-16 code units long`);
      const kind = position.path[0] ?? "";
      if (!SOURCE_FILE.test(file) || DEFINER_FILES.get(kind)?.test(file) !== true) continue;
      const pointer = pointerOf(manifest, position.path);
      if (pointer !== undefined && !placed.has(pointer)) placed.set(pointer, [file, position]);
    }
  }
  const used = [...new Set([...placed.values()].map(([file]) => file))].sort();
  const index = new Map(used.map((file, i) => [file, i]));
  const at: [string, number, number, number][] = [];
  for (const pointer of documentOrder(manifest)) {
    const entry = placed.get(pointer);
    if (entry !== undefined) at.push([pointer, index.get(entry[0]) ?? 0, entry[1].line, entry[1].column]);
  }
  return { files: used, at };
}

/** The exact text of {@link SOURCES_FILE} for `table`: one entry per line, two-space indent, a final newline. */
export function sourcesJson(table: SourceTable): string {
  const files = `[${table.files.map((file) => JSON.stringify(file)).join(", ")}]`;
  const entries = table.at.map(([pointer, file, line, column]) => `    ${JSON.stringify(pointer)}: [${String(file)}, ${String(line)}, ${String(column)}]`);
  const at = entries.length === 0 ? "{}" : `{\n${entries.join(",\n")}\n  }`;
  return `{\n  "format": ${String(SOURCES_FORMAT)},\n  "files": ${files},\n  "at": ${at}\n}\n`;
}

/**
 * Refuses `text` unless it matches `spec/sources.schema.json` (the SDK's copy).
 *
 * @throws {DefinitionError} ZN-M205: the build wrote a table its own schema refuses.
 */
export function checkSources(text: string): void {
  const errors = schemas.validate("sources.schema.json", JSON.parse(text) as unknown);
  if (errors.length > 0) throw misplaced(`does not match @znova/sdk/sources.schema.json:\n  - ${errors.slice(0, 20).join("\n  - ")}`);
}

const schemas = new SchemaSet(SCHEMAS);

function misplaced(what: string): DefinitionError {
  return new DefinitionError(`the source table the build would write to ${SOURCES_FILE} ${what}`, BUILD_BUG_FIX, CODES.sourcePosition);
}

// ── Key paths to manifest pointers ──

/** A node of the manifest and its JSON pointer. */
interface At {
  readonly pointer: string;
  readonly node: unknown;
}

/** The pointer of the manifest node the key path `path` declares, or `undefined` when it declares none. */
function pointerOf(manifest: ManifestJson, path: readonly string[]): string | undefined {
  const root = manifest as unknown as Readonly<Record<string, unknown>>;
  const module = manifest.module.name;
  const [kind, id, ...rest] = path;
  switch (kind) {
    case "module":
      return descend({ pointer: "/module", node: root["module"] }, path.slice(1))?.pointer;
    case "roles":
      if (id === undefined) return undefined;
      return descend(element(root, "roles", (role) => role["id"] === roleId(module, id)), rest)?.pointer;
    case "model":
      return sections(root, module, element(root, "models", (model) => model["id"] === id), id ?? "", rest, true)?.pointer;
    case "extend":
      return sections(root, module, element(root, "extensions", (ext) => ext["target"] === id), id ?? "", rest, false)?.pointer;
    default:
      return undefined;
  }
}

/** A key path inside the sections of `model()` (`owned`) or `extend()`, from the node `owner` of the model `id`. */
function sections(root: Readonly<Record<string, unknown>>, module: string, owner: At | undefined, id: string, rest: readonly string[], owned: boolean): At | undefined {
  if (owner === undefined) return undefined;
  const [section, name, ...more] = rest;
  if (section === undefined) return owner;
  switch (section) {
    case "checks":
      // A model's checks are its constraints; an extension's `name: false` switches one off (`disable`).
      if (!owned) return name === undefined ? child(owner, "disable") : more.length > 0 ? undefined : child(child(owner, "disable"), name);
      return descend(child(owner, "constraints"), rest.slice(1));
    case "computes":
      return name === undefined ? undefined : descend(child(child(child(owner, "fields"), name), "compute"), more);
    case "defaults":
      return name === undefined || more.length > 0 ? undefined : child(child(child(owner, "fields"), name), "default_function");
    case "access":
      return accessAt(root, module, owner, id, name, more, owned);
    case "principal": {
      const principal = root["principal"];
      if (!owned || !isRecord(principal) || principal["model"] !== id) return undefined;
      return descend({ pointer: "/principal", node: principal }, rest.slice(1));
    }
    case "suggest":
      return undefined;
    default:
      return descend(owner, rest);
  }
}

/** A key path inside `access` of the model `id`: `can.<role>` is its access entry, `rules.<name>` its rule, `follow` the model's own key. */
function accessAt(root: Readonly<Record<string, unknown>>, module: string, owner: At, id: string, sub: string | undefined, rest: readonly string[], owned: boolean): At | undefined {
  const [name, ...more] = rest;
  switch (sub) {
    case "can":
      if (name === undefined) return undefined;
      return descend(
        element(root, "access", (entry) => entry["model"] === id && entry["role"] === roleId(module, name)),
        more,
      );
    case "rules":
      if (name === undefined) return undefined;
      return descend(
        element(root, "rules", (rule) => rule["model"] === id && rule["name"] === name),
        more,
      );
    case "follow":
      return owned && rest.length === 0 ? child(owner, "follow") : undefined;
    default:
      return undefined;
  }
}

/** A role named in a definition (`user`, or another module's `contacts:user`) as its id. */
function roleId(module: string, role: string): string {
  return role.includes(":") ? role : `${module}:${role}`;
}

/** The first element of the top-level list `key` that `test` accepts. */
function element(root: Readonly<Record<string, unknown>>, key: string, test: (item: Readonly<Record<string, unknown>>) => boolean): At | undefined {
  const list = root[key];
  if (!Array.isArray(list)) return undefined;
  const i = (list as readonly unknown[]).findIndex((item) => isRecord(item) && test(item));
  return i < 0 ? undefined : { pointer: `/${escape(key)}/${String(i)}`, node: list[i] as unknown };
}

/** `at` followed through each key of `keys` ({@link child}), or `undefined` when one is missing. */
function descend(at: At | undefined, keys: readonly string[]): At | undefined {
  let current = at;
  for (const key of keys) current = child(current, key);
  return current;
}

/**
 * The child `key` of `at`: an own key of an object, or, in a list, the element that is the string `key` or an
 * object whose `name`, `id` or `target` is `key`.
 */
function child(at: At | undefined, key: string): At | undefined {
  if (at === undefined) return undefined;
  const { node } = at;
  if (Array.isArray(node)) {
    const i = (node as readonly unknown[]).findIndex((item) => item === key || (isRecord(item) && (item["name"] === key || item["id"] === key || item["target"] === key)));
    return i < 0 ? undefined : { pointer: `${at.pointer}/${String(i)}`, node: node[i] as unknown };
  }
  if (isRecord(node) && Object.hasOwn(node, key)) return { pointer: `${at.pointer}/${escape(key)}`, node: node[key] };
  return undefined;
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** A JSON pointer segment (RFC 6901): `~` as `~0`, `/` as `~1`. */
function escape(key: string): string {
  return key.replaceAll("~", "~0").replaceAll("/", "~1");
}

/** Every pointer of the sections of {@link SECTIONS} in `manifest`, in document order. */
function documentOrder(manifest: ManifestJson): string[] {
  const pointers: string[] = [];
  const walk = (node: unknown, pointer: string): void => {
    pointers.push(pointer);
    if (Array.isArray(node)) (node as readonly unknown[]).forEach((item, i) => walk(item, `${pointer}/${String(i)}`));
    else if (isRecord(node)) for (const [key, value] of Object.entries(node)) walk(value, `${pointer}/${escape(key)}`);
  };
  for (const [key, value] of Object.entries(manifest)) if (SECTIONS.has(key)) walk(value, `/${escape(key)}`);
  return pointers;
}

/**
 * Every named node of `manifest`'s sections of {@link SECTIONS}, by pointer (see there): what the coverage test
 * requires an entry for.
 */
export function namedPointers(manifest: ManifestJson): string[] {
  const named: string[] = [];
  const walk = (node: unknown, pointer: string, inList: boolean): void => {
    if (Array.isArray(node)) {
      (node as readonly unknown[]).forEach((item, i) => walk(item, `${pointer}/${String(i)}`, true));
      return;
    }
    if (!isRecord(node)) return;
    if (inList && (typeof node["id"] === "string" || typeof node["name"] === "string" || typeof node["target"] === "string" || (typeof node["model"] === "string" && typeof node["role"] === "string"))) named.push(pointer);
    for (const [key, value] of Object.entries(node)) walk(value, `${pointer}/${escape(key)}`, false);
  };
  for (const [key, value] of Object.entries(manifest)) {
    if (!SECTIONS.has(key)) continue;
    if (isRecord(value)) named.push(`/${escape(key)}`);
    walk(value, `/${escape(key)}`, false);
  }
  return named;
}
