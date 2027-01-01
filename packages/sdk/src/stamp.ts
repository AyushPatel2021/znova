// The build cache of zn-build: one stamp per module folder, naming the inputs of its last build and the
// hashes of the files that build wrote, so a module whose inputs are all unchanged is not evaluated again
// (decisions 4 "Build cache"). A stamp is only ever a name for the last build: every input is hashed fresh
// on every run and compared with it, and the files on disk must hash as the stamp says, so a stale, copied
// or hand-edited stamp never lets a changed module, or changed output, pass as built.
//
// The inputs of a module's build: its folder exactly as `copy.ts` copies it (every file and folder, its
// lockfile included), the tools (`toolsHash`: this stamp format, Node's version, every file of the SDK
// package, the JSON schemas the finished manifest is checked against (the SDK's `schema/`), the `typescript`
// package's manifest and installed path, the view parser's packages (`viewParserClosure`), the limits on
// each definition, the parser), and the built
// manifests and lockfiles of the modules it reads (`build.ts` `depsHash`).
//
// Stamps live outside the module folder and outside the repository, in the cache folder
// (`ZN_BUILD_CACHE`, `settings.ts`; by default `~/.cache/znova/zn-build`), in a folder per stamp format
// (`v4/`, so checkouts on different SDK versions never remove each other's stamps), named by the
// SHA-256 of the module folder's real path: a checkout or a pull request cannot bring one, and CI, which
// starts with no cache and sets it off, always builds and proves every byte. A cache folder another user
// could write to is not used (`cacheUsable`). A stamp whose module folder is gone is removed by the next
// build that uses the cache, only inside a stamp folder this code writes stamps to (it carries a
// `CACHEDIR.TAG`, written with a stamp whenever it is missing), so it holds at most one small file per
// module folder on the machine, besides one per set of folders a data check stamped (below), and nothing else is
// ever removed.
//
// The data check (`data-check.ts`) has a stamp of its own per set of folders a build checks (`dataCheckCache`): the
// key of its last clean check, over the same tools and every byte the check read, so a build whose inputs are all
// as at that check runs no logic constraint again (no startup probe, no data sandbox; #779). Only a check that
// found nothing is stamped, a check that finds anything removes the stamp, and a stamp no clean check wrote for 30
// days is pruned.

import { createHash, randomBytes } from "node:crypto";
import { closeSync, constants, existsSync, fstatSync, lstatSync, mkdirSync, openSync, readdirSync, readFileSync, readSync, realpathSync, renameSync, rmSync, type Stats, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { leftOut } from "./copy.ts";
import type { DataCheckCache } from "./data-check.ts";
import { COPY_BYTES, wholeSetting } from "./settings.ts";
import { type BuildWarning, type Code, CODES } from "./errors.ts";
import type { DefinitionLimits } from "./snapshot.ts";
import { SCHEMAS } from "./template.ts";
import { sdkNotice } from "./notice.ts";

/** Bumped whenever what a stamp covers changes, so every older stamp misses. */
export const STAMP_FORMAT = 4;
/** The SDK package: its `src/`, `package.json` and `NOTICE`. */
const SDK_ROOT = fileURLToPath(new URL("..", import.meta.url));
/** A temporary stamp file older than this is left over from a build that was stopped while writing it. */
const LEFTOVER_MS = 60 * 60 * 1000;
/** The temporary file `writeStamp` writes before renaming it: stamp name, process id, random suffix. */
const TEMPORARY = /^(?:data-)?[0-9a-f]{64}\.json\.\d+\.[0-9a-f]{8}\.tmp$/;
/** The marker of a folder this code made (https://bford.info/cachedir/): only such a folder is pruned. */
const TAG_NAME = "CACHEDIR.TAG";
const TAG_SIGNATURE = "Signature: 8a477f597d28d172789f06886806bc55";
const TAG = `${TAG_SIGNATURE}\n# This folder holds the build cache of zn-build (znova); it is rebuilt when removed.\n`;
/** How much of a stamp pruning reads to find its module folder: the start of the file, which names it. */
const PRUNE_READ_BYTES = 64 * 1024;

/** The last build of a module folder: what it read and the hashes of what it wrote. */
export interface Stamp {
  readonly format: typeof STAMP_FORMAT;
  /** The module folder's real path. */
  readonly dir: string;
  /** SHA-256 of the tools and the folder (`ownHash`). */
  readonly own: string;
  /** SHA-256 of the dependency files the build read (`build.ts` `depsHash`). */
  readonly deps: string;
  /** The module's name and depends, and every module whose files it read (depends, extended owners). */
  readonly name: string;
  readonly depends: readonly string[];
  readonly reads: readonly string[];
  /** Whether the build read its dependencies' manifests, whose check of copies on the module path a reuse repeats. */
  readonly readManifests: boolean;
  /** SHA-256 of `dist/manifest.json`, `dist/logic.js`, `dist/generators.json`, `dist/sources.json` and `dist/NOTICE` (null: none) and `schema.lock.json` as written. */
  readonly outputs: { readonly manifest: string; readonly logic: string | null; readonly generators: string | null; readonly lock: string; readonly sources: string | null; readonly notice: string | null };
  /** What the build reported, replayed when the module is skipped. */
  readonly notes: readonly string[];
  readonly warnings: readonly BuildWarning[];
}

export function sha256Hex(data: Uint8Array | string): string {
  const hash = createHash("sha256");
  return (typeof data === "string" ? hash.update(data, "utf8") : hash.update(data)).digest("hex");
}

/**
 * SHA-256 of the module folder `dir` as `copy.ts` copies it: every folder and regular file in sorted walk
 * order (but `node_modules`, `dist`, `.git` and the top-level `data/`, `demo/` and `tests/`), each file by its
 * name and the SHA-256 of its bytes; so a private copy and the folder it was copied from hash the same. `undefined` for a folder the copy refuses
 * (a link, a hard-linked or special file, over `limit`, default `ZN_BUILD_COPY_BYTES`): such a folder is built, and refused there.
 */
export function treeHash(dir: string, limit: number = wholeSetting(COPY_BYTES)): string | undefined {
  const hash = createHash("sha256");
  let bytes = 0;
  const walk = (from: string, at: string): boolean => {
    for (const name of readdirSync(from).sort()) {
      if (leftOut(name, at)) continue;
      const path = join(from, name);
      const shown = at === "" ? name : `${at}/${name}`;
      const stat = lstatSync(path);
      if (stat.isDirectory()) {
        hash.update(`d\0${shown}\0`, "utf8");
        if (!walk(path, shown)) return false;
      } else if (stat.isFile() && stat.nlink === 1) {
        bytes += stat.size;
        if (bytes > limit) return false;
        hash.update(`f\0${shown}\0${sha256Hex(readFileSync(path))}\0`, "utf8");
      } else {
        return false;
      }
    }
    return true;
  };
  try {
    return walk(dir, "") ? hash.digest("hex") : undefined;
  } catch {
    return undefined;
  }
}

let sdkTree: string | undefined;

/** SHA-256 of every file of the SDK package a build reads (`src/`, `package.json`, `NOTICE`), once per process. */
function sdkHash(): string {
  if (sdkTree === undefined) {
    const hash = createHash("sha256");
    const walk = (from: string, at: string): void => {
      for (const name of readdirSync(from).sort()) {
        const path = join(from, name);
        const shown = `${at}/${name}`;
        const stat = statSync(path);
        if (stat.isDirectory()) walk(path, shown);
        else if (stat.isFile()) hash.update(`f\0${shown}\0${sha256Hex(readFileSync(path))}\0`, "utf8");
      }
    };
    walk(join(SDK_ROOT, "src"), "src");
    hash.update(`f\0package.json\0${sha256Hex(readFileSync(join(SDK_ROOT, "package.json")))}\0`, "utf8");
    hash.update(`f\0NOTICE\0${sha256Hex(sdkNotice())}\0`, "utf8");
    sdkTree = hash.digest("hex");
  }
  return sdkTree;
}

/**
 * SHA-256 of everything a build runs with besides the module folder and its dependencies: the stamp
 * format, Node's version, the SDK's files, the manifest and real path of the `typescript` package the SDK
 * resolves (its scanner bundles logic, its parser checks the files; `typescript` is that package's folder,
 * a parameter for tests), the same of every package of the view parser's closure (`views` is the folder of
 * `@vue/compiler-dom`, a parameter for tests: a new version of any of them, `entities` included, which
 * decodes a view's attribute values, builds every module again), the limits on each definition and the
 * parser.
 */
export function toolsHash(limits: DefinitionLimits, parser: string | undefined, spec: string = SCHEMAS, typescript: string | undefined = typescriptFolder(), views: string | undefined = packageFolder(SDK_ROOT, "@vue/compiler-dom")): string {
  // The real path too: pnpm's store path names the version and the hash of any patch applied.
  const ts = typescript === undefined ? "" : `${sha256Hex(readFileSync(join(typescript, "package.json")))} ${realpathSync(typescript)}`;
  const vue = views === undefined ? [] : viewParserClosure(views);
  const parts = [`format ${String(STAMP_FORMAT)}`, `node ${process.version}`, `sdk ${sdkHash()}`, `spec ${specHash(spec)}`, `typescript ${ts}`, `views ${vue.join(";")}`, `depth ${String(limits.depth)}`, `nodes ${String(limits.nodes)}`, `parser ${parser ?? ""}`];
  return sha256Hex(parts.join("\n"));
}

/**
 * SHA-256 of every JSON schema of `spec` (`*.schema.json` of the SDK's `schema/` folder by default, the files `template.ts` `checkManifest` and
 * their `$ref`s load), each by its name and the SHA-256 of its bytes in name order: a stricter schema
 * builds every module again, so a manifest it refuses is never passed as unchanged.
 */
function specHash(spec: string): string {
  let names: string[];
  try {
    names = readdirSync(spec);
  } catch (error) {
    throw new Error(
      `the JSON schemas the build checks every manifest against are missing: ${spec} could not be read (${(error as Error).message}); the SDK package ships them in its schema/ folder: install it again`,
    );
  }
  const hash = createHash("sha256");
  for (const name of names.filter((n) => n.endsWith(".schema.json")).sort()) {
    hash.update(`f\0${name}\0${sha256Hex(readFileSync(join(spec, name)))}\0`, "utf8");
  }
  return hash.digest("hex");
}

/** SHA-256 of the tools and a folder's tree (`treeHash`). */
export function ownHash(tools: string, tree: string): string {
  return sha256Hex(`${tools}\n${tree}`);
}

/** The folder of this format's stamps in the cache folder `cache`. */
export function stampFolder(cache: string): string {
  return join(cache, `v${String(STAMP_FORMAT)}`);
}

/** The stamp file of module folder `dir` in the cache folder `cache`. */
function stampPath(cache: string, dir: string): string {
  return join(stampFolder(cache), `${sha256Hex(dir)}.json`);
}

/** Reports a cache problem: the build goes on and builds the modules (ZN-M123). */
export type CacheWarn = (warning: BuildWarning) => void;

function cacheWarning(message: string): BuildWarning {
  return { code: CODES.cache, message };
}

/**
 * The stamp of `dir` in `cache`, checked field by field; `undefined` when there is none or it does not
 * read as one (a broken stamp is a miss, never trusted in part).
 */
export function readStamp(cache: string, dir: string, warn: CacheWarn): Stamp | undefined {
  const text = readEntry(stampPath(cache, dir), warn, "the module is built");
  if (text === undefined) return undefined;
  try {
    return stampOf(JSON.parse(text) as unknown, dir);
  } catch {
    return undefined;
  }
}

const HEX = /^[0-9a-f]{64}$/;

function isStrings(value: unknown): value is readonly string[] {
  return Array.isArray(value) && value.every((v) => typeof v === "string");
}

/** `raw` as a stamp of `dir`, or `undefined` when any field is missing or malformed. */
function stampOf(raw: unknown, dir: string): Stamp | undefined {
  if (typeof raw !== "object" || raw === null) return undefined;
  const s = raw as Record<string, unknown>;
  const outputs = (typeof s["outputs"] === "object" && s["outputs"] !== null ? s["outputs"] : {}) as Record<string, unknown>;
  const hex = (v: unknown): v is string => typeof v === "string" && HEX.test(v);
  const codes = new Set<string>(Object.values(CODES));
  const warnings = s["warnings"];
  const warningsOk =
    Array.isArray(warnings) &&
    warnings.every((w: unknown) => {
      if (typeof w !== "object" || w === null) return false;
      const o = w as Record<string, unknown>;
      return typeof o["code"] === "string" && codes.has(o["code"]) && typeof o["message"] === "string" && (o["file"] === undefined || typeof o["file"] === "string") && (o["line"] === undefined || Number.isSafeInteger(o["line"]));
    });
  const ok =
    s["format"] === STAMP_FORMAT &&
    s["dir"] === dir &&
    hex(s["own"]) &&
    hex(s["deps"]) &&
    typeof s["name"] === "string" &&
    isStrings(s["depends"]) &&
    isStrings(s["reads"]) &&
    typeof s["readManifests"] === "boolean" &&
    hex(outputs["manifest"]) &&
    (outputs["logic"] === null || hex(outputs["logic"])) &&
    (outputs["generators"] === null || hex(outputs["generators"])) &&
    hex(outputs["lock"]) &&
    (outputs["sources"] === null || hex(outputs["sources"])) &&
    (outputs["notice"] === null || hex(outputs["notice"])) &&
    isStrings(s["notes"]) &&
    warningsOk;
  if (!ok) return undefined;
  const list = warnings as readonly Record<string, unknown>[];
  return {
    format: STAMP_FORMAT,
    dir,
    own: s["own"] as string,
    deps: s["deps"] as string,
    name: s["name"] as string,
    depends: [...(s["depends"] as readonly string[])],
    reads: [...(s["reads"] as readonly string[])],
    readManifests: s["readManifests"] as boolean,
    outputs: { manifest: outputs["manifest"] as string, logic: outputs["logic"] as string | null, generators: outputs["generators"] as string | null, lock: outputs["lock"] as string, sources: outputs["sources"] as string | null, notice: outputs["notice"] as string | null },
    notes: [...(s["notes"] as readonly string[])],
    warnings: list.map((w) => ({
      code: w["code"] as Code,
      message: w["message"] as string,
      ...(w["file"] === undefined ? {} : { file: w["file"] as string }),
      ...(w["line"] === undefined ? {} : { line: w["line"] as number }),
    })),
  };
}

/** Write `stamp` for its folder, replacing the one before at once (a temporary file renamed over it). */
export function writeStamp(cache: string, stamp: Stamp, warn: CacheWarn): void {
  writeEntry(cache, stampPath(cache, stamp.dir), `${JSON.stringify(stamp)}\n`, warn, "the module is built again next time");
}

/** Remove the stamp of `dir`: its last build is no longer one a later build may reuse. */
export function removeStamp(cache: string, dir: string, warn: CacheWarn): void {
  const path = stampPath(cache, dir);
  try {
    rmSync(path, { force: true });
  } catch (error) {
    warn(cacheWarning(`the build cache entry ${path} could not be removed (${(error as Error).message})`));
  }
}

/**
 * Remove every stamp of `cache` whose module folder is gone or that does not read as a stamp, and every
 * temporary file `writeStamp` left over in a stopped build, so the cache holds one entry per module
 * folder on the machine at most, and every data check stamp no clean check wrote for `DATA_STAMP_MS`. Only the stamp folder of this format is pruned, and only when this code
 * has written a stamp there (it carries a `CACHEDIR.TAG`, `tag`); a file of any other name is kept. A
 * stamp is read only as far as the start that names its folder (`PRUNE_READ_BYTES`), so pruning costs the
 * same for any stamp size.
 */
export function pruneStamps(cache: string, warn: CacheWarn, now: number = Date.now()): void {
  const folder = stampFolder(cache);
  let names: string[];
  try {
    const why = tagProblem(folder);
    if (why !== undefined) {
      // No tag at all: a folder this code never wrote a stamp to, left alone without a word.
      if (why !== "missing") warn(cacheWarning(`the build cache tag ${join(folder, TAG_NAME)} ${why}; the stamps there are not pruned`));
      return;
    }
    names = readdirSync(folder);
  } catch (error) {
    if ((error as { readonly code?: unknown }).code !== "ENOENT") warn(cacheWarning(`the build cache ${folder} could not be listed (${(error as Error).message})`));
    return;
  }
  for (const name of names) {
    const path = join(folder, name);
    try {
      if (TEMPORARY.test(name)) {
        if (now - lstatSync(path).mtimeMs > LEFTOVER_MS) rmSync(path, { force: true });
        continue;
      }
      // A data check's stamp (`dataCheckCache`) names a set of folders: it goes once no clean check has written it
      // for DATA_STAMP_MS, so the cache never grows with the sets a machine ever built.
      if (DATA_STAMP.test(name)) {
        if (now - lstatSync(path).mtimeMs > DATA_STAMP_MS) rmSync(path, { force: true });
        continue;
      }
      if (!/^[0-9a-f]{64}\.json$/.test(name)) continue;
      const dir = stampDir(path);
      if (dir === undefined || stampPath(cache, dir) !== path || !existsSync(dir)) rmSync(path, { force: true });
    } catch {
      // Gone meanwhile, or not removable now: the next build tries again.
    }
  }
}

/**
 * The module folder a stamp file names, from the start of the file (`writeStamp` writes `format` and
 * then `dir` first); `undefined` when it does not start like a stamp of this format or is not a regular
 * file. A link throws (`ELOOP`), so pruning keeps it.
 */
function stampDir(path: string): string | undefined {
  const buffer = new Uint8Array(PRUNE_READ_BYTES);
  // Never through a link, never waiting on a FIFO; anything but a regular file is no stamp.
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  let length: number;
  try {
    if (!fstatSync(fd).isFile()) return undefined;
    length = readSync(fd, buffer, 0, PRUNE_READ_BYTES, 0);
  } finally {
    closeSync(fd);
  }
  const start = new RegExp(`^\\{"format":${String(STAMP_FORMAT)},"dir":("(?:[^"\\\\]|\\\\.)*")`).exec(new TextDecoder().decode(buffer.subarray(0, length)));
  if (start?.[1] === undefined) return undefined;
  try {
    const dir = JSON.parse(start[1]) as unknown;
    return typeof dir === "string" ? dir : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Why a cache folder or stamp file with status `stat` (from `lstat`) is not trusted, or `undefined`: it
 * must be a real folder or regular file (not a link), owned by this user, and not writable by its group
 * or others, so no other user can plant a stamp that names a build that never happened.
 */
export function untrusted(stat: Stats, kind: "folder" | "file"): string | undefined {
  if (kind === "folder" ? !stat.isDirectory() : !stat.isFile()) return `is not a ${kind === "folder" ? "folder (a link is not followed)" : "regular file"}`;
  const uid = process.getuid?.();
  if (uid !== undefined && stat.uid !== uid) return `is owned by user ${String(stat.uid)}, not by this user (${String(uid)})`;
  if ((stat.mode & 0o022) !== 0) return `is writable by its group or others (mode ${(stat.mode & 0o777).toString(8)})`;
  return undefined;
}

/**
 * Whether the cache folder `cache` may be used: the folder and its stamp folder, where they exist, are
 * trusted (`untrusted`). Otherwise warns (ZN-M123) and the build uses no cache: it reads, writes and
 * prunes nothing there and builds every module.
 */
export function cacheUsable(cache: string, warn: CacheWarn): boolean {
  for (const folder of [cache, stampFolder(cache)]) {
    let stat: Stats;
    try {
      stat = lstatSync(folder);
    } catch (error) {
      if ((error as { readonly code?: unknown }).code === "ENOENT") return true;
      warn(cacheWarning(`the build cache folder ${folder} could not be read (${(error as Error).message}); every module is built`));
      return false;
    }
    const why = untrusted(stat, "folder");
    if (why !== undefined) {
      warn(cacheWarning(`the build cache folder ${folder} ${why}; it is not used and every module is built`));
      return false;
    }
  }
  return true;
}

/**
 * Write the `CACHEDIR.TAG` of the stamp folder `folder` when it is missing, whoever made the folder: a
 * build stopped between making the folder and tagging it must not leave stamps that are never pruned.
 * Never over a file that is there, and never through a link (`wx`: created only if nothing has the name).
 * Returns why the entry already there is not a tag (`tagProblem`), or `undefined`.
 */
export function tag(folder: string): string | undefined {
  try {
    writeFileSync(join(folder, TAG_NAME), TAG, { mode: 0o600, flag: "wx" });
    return undefined;
  } catch (error) {
    if ((error as { readonly code?: unknown }).code !== "EEXIST") throw error;
  }
  const why = tagProblem(folder);
  return why === "missing" ? "vanished while it was written" : why;
}

/**
 * Why the `CACHEDIR.TAG` of `folder` is not a tag of this code, `"missing"` when there is none, or
 * `undefined` when it is one: a regular file (opened without following a link or waiting on a FIFO)
 * that starts with the signature. Only the signature's bytes are read, whatever the file's size.
 */
function tagProblem(folder: string): string | undefined {
  let fd: number;
  try {
    fd = openSync(join(folder, TAG_NAME), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (error) {
    const code = (error as { readonly code?: unknown }).code;
    if (code === "ENOENT") return "missing";
    if (code === "ELOOP") return "is a link, which is not followed";
    return `could not be read (${(error as Error).message})`;
  }
  try {
    if (!fstatSync(fd).isFile()) return "is not a regular file";
    const want = new TextEncoder().encode(TAG_SIGNATURE);
    const buffer = new Uint8Array(want.length);
    const length = readSync(fd, buffer, 0, want.length, 0);
    for (let i = 0; i < want.length; i += 1) if (i >= length || buffer[i] !== want[i]) return "does not start with the cache folder signature";
    return undefined;
  } finally {
    closeSync(fd);
  }
}

/** The `typescript` package folder the SDK resolves (the first `node_modules/typescript` up from the SDK), or `undefined`. */
function typescriptFolder(): string | undefined {
  for (let dir = SDK_ROOT; ; dir = dirname(dir)) {
    const folder = join(dir, "node_modules", "typescript");
    if (existsSync(join(folder, "package.json"))) return folder;
    if (dirname(dir) === dir) return undefined;
  }
}

// ── The view parser's closure (decisions 4.2 part 11.1) ──

/** The folder of package `name` as Node resolves it from the folder `from` (the first `node_modules/<name>` up), or `undefined`. */
function packageFolder(from: string, name: string): string | undefined {
  for (let dir = from; ; dir = dirname(dir)) {
    const folder = join(dir, "node_modules", name);
    if (existsSync(join(folder, "package.json"))) return folder;
    if (dirname(dir) === dir) return undefined;
  }
}

/**
 * Every package of the closure of the package folder `start` (it and each package its `dependencies` and
 * installed `optionalDependencies` name, followed from each package's real folder, as Node resolves them),
 * one entry each, `<name> <SHA-256 of package.json> <real path>`, sorted; a dependency that resolves
 * nowhere is an entry `<name> missing`, so the parser failing to load is never hidden behind an old stamp.
 */
export function viewParserClosure(start: string): string[] {
  const entries = new Set<string>();
  const seen = new Set<string>();
  const queue = [realpathSync(start)];
  for (let folder = queue.shift(); folder !== undefined; folder = queue.shift()) {
    if (seen.has(folder)) continue;
    seen.add(folder);
    const bytes = readFileSync(join(folder, "package.json"));
    const manifest = JSON.parse(new TextDecoder().decode(bytes)) as { name?: unknown; dependencies?: Record<string, unknown>; optionalDependencies?: Record<string, unknown> };
    entries.add(`${String(manifest.name)} ${sha256Hex(bytes)} ${folder}`);
    const optional = Object.keys(manifest.optionalDependencies ?? {});
    for (const name of [...Object.keys(manifest.dependencies ?? {}), ...optional]) {
      const found = packageFolder(folder, name);
      if (found !== undefined) queue.push(realpathSync(found));
      else if (!optional.includes(name)) entries.add(`${name} missing`);
    }
  }
  return [...entries].sort();
}

// ── The data check's last clean check of a set of folders (#779) ──

/** How long a data check stamp lives after the last clean check that wrote it, before pruning removes it. */
export const DATA_STAMP_MS = 30 * 24 * 60 * 60 * 1000;
/** The name of a data check stamp: `data-<SHA-256 of the set of folders>.json`. */
const DATA_STAMP = /^data-[0-9a-f]{64}\.json$/;

/**
 * The data check's cache (`data-check.ts` `DataCheckCache`) for the folders `dirs` of one build in the cache folder
 * `cache`, or `undefined` when the cache is not usable (`cacheUsable`, whose warning the build gave already). One
 * stamp per set of folders (each folder's absolute path, `resolve`d, not its real path) holds the key of its last
 * clean check, removed by any check that finds something: the stamp format, Node's version, the SDK's files,
 * the data check's `settings` (each a `NAME value` line) and the digest of every input the check read, so any change
 * to one of them runs the check again. A broken, foreign or unreadable stamp is a miss.
 */
export function dataCheckCache(cache: string, dirs: readonly string[], settings: readonly string[], warn: CacheWarn): DataCheckCache | undefined {
  if (!cacheUsable(cache, () => undefined)) return undefined;
  const set = dirs.map((dir) => resolve(dir)).sort();
  const path = join(stampFolder(cache), `data-${sha256Hex(set.join("\0"))}.json`);
  const keyOf = (inputs: string): string => sha256Hex([`format ${String(STAMP_FORMAT)}`, `node ${process.version}`, `sdk ${sdkHash()}`, ...settings, `inputs ${inputs}`].join("\n"));
  return {
    hit: (inputs) => {
      const text = readEntry(path, warn, "the data check runs");
      if (text === undefined) return false;
      try {
        const stamp = JSON.parse(text) as { readonly format?: unknown; readonly key?: unknown };
        return stamp.format === STAMP_FORMAT && stamp.key === keyOf(inputs);
      } catch {
        return false;
      }
    },
    passed: (inputs) => {
      writeEntry(cache, path, `${JSON.stringify({ format: STAMP_FORMAT, key: keyOf(inputs) })}\n`, warn, "the data check runs again next time");
    },
    failed: () => {
      try {
        rmSync(path, { force: true });
      } catch (error) {
        warn(cacheWarning(`the build cache entry ${path} could not be removed (${(error as Error).message}); remove it by hand, or the next build may skip a check that now finds something`));
      }
    },
  };
}

/**
 * The text of the cache entry `path`, or `undefined` when there is none or it is not trusted (`untrusted`: a link,
 * another user's or a writable file), with a warning ending in `then` (what the build does instead) for all but a
 * missing one. Opened without following a link and without waiting on a FIFO; the checks then read the file opened.
 */
function readEntry(path: string, warn: CacheWarn, then: string): string | undefined {
  try {
    const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    try {
      const why = untrusted(fstatSync(fd), "file");
      if (why !== undefined) {
        warn(cacheWarning(`the build cache entry ${path} ${why}; ${then}`));
        return undefined;
      }
      return readFileSync(fd, "utf8");
    } finally {
      closeSync(fd);
    }
  } catch (error) {
    const code = (error as { readonly code?: unknown }).code;
    if (code === "ELOOP") warn(cacheWarning(`the build cache entry ${path} is a link, which is not followed; ${then}`));
    else if (code !== "ENOENT") warn(cacheWarning(`the build cache entry ${path} could not be read (${(error as Error).message}); ${then}`));
    return undefined;
  }
}

/**
 * Writes `text` as the cache entry `path` in the stamp folder of `cache`, replacing the one before at once (a
 * temporary file renamed over it), never into a folder this user does not alone control; a problem is a warning
 * ending in `again` (what the next build does instead).
 */
function writeEntry(cache: string, path: string, text: string, warn: CacheWarn, again: string): void {
  const temporary = `${path}.${String(process.pid)}.${randomBytes(4).toString("hex")}.tmp`;
  try {
    const folder = stampFolder(cache);
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    // Looked at again now that both folders exist: either may have been made, or replaced by a link, since
    // `cacheUsable` looked; no stamp is written into a folder this user does not alone control.
    for (const at of [cache, folder]) {
      const why = untrusted(lstatSync(at), "folder");
      if (why !== undefined) {
        warn(cacheWarning(`the build cache folder ${at} ${why}; no stamp is written there and ${again}`));
        return;
      }
    }
    const tagged = tag(folder);
    if (tagged !== undefined) warn(cacheWarning(`the build cache tag ${join(folder, TAG_NAME)} ${tagged}; the stamp is written, but the stamps there are not pruned`));
    // `wx`: a new file, never one planted at that name (nor through a link).
    writeFileSync(temporary, text, { mode: 0o600, flag: "wx" });
    renameSync(temporary, path);
  } catch (error) {
    try {
      rmSync(temporary, { force: true });
    } catch {
      // The folder itself is not usable (the warning says why).
    }
    warn(cacheWarning(`the build cache entry ${path} could not be written (${(error as Error).message}); ${again}`));
  }
}
