// The build cache of zn-build: one stamp per module folder, naming the inputs of its last build and the
// hashes of the files that build wrote, so a module whose inputs are all unchanged is not evaluated again
// (decisions 4 "Build cache"). A stamp is only ever a name for the last build: every input is hashed fresh
// on every run and compared with it, and the files on disk must hash as the stamp says, so a stale, copied
// or hand-edited stamp never lets a changed module, or changed output, pass as built.
//
// The inputs of a module's build: its folder exactly as `copy.ts` copies it (every file and folder, its
// lockfile included), the tools (`toolsHash`: this stamp format, Node's version, every file of the SDK
// package, the `typescript` package's manifest, the limits on each definition, the parser), and the
// built manifests and lockfiles of the modules it reads (`build.ts` `depsHash`).
//
// Stamps live outside the module folder and outside the repository, in the cache folder
// (`ZN_BUILD_CACHE`, `settings.ts`; by default `~/.cache/znova/zn-build`), named by the SHA-256 of the
// module folder's real path: a checkout or a pull request cannot bring one, and CI, which starts with no
// cache, always builds and proves every byte. A stamp whose module folder is gone is removed by the next
// build that uses the cache, so the folder holds at most one small file per module folder on the machine.

import { createHash, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { COPY_LIMIT_BYTES, SKIPPED } from "./copy.ts";
import { type BuildWarning, type Code, CODES } from "./errors.ts";
import type { DefinitionLimits } from "./snapshot.ts";

/** Bumped whenever what a stamp covers changes, so every older stamp misses. */
export const STAMP_FORMAT = 1;
/** The SDK package: its `src/` and `package.json`. */
const SDK_ROOT = fileURLToPath(new URL("..", import.meta.url));
/** A temporary stamp file older than this is left over from a build that was stopped while writing it. */
const LEFTOVER_MS = 60 * 60 * 1000;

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
  /** SHA-256 of `dist/manifest.json`, `dist/logic.js` (null: none) and `schema.lock.json` as written. */
  readonly outputs: { readonly manifest: string; readonly logic: string | null; readonly lock: string };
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
 * order (but `node_modules`, `dist` and `.git`), each file by its name and the SHA-256 of its bytes; so a
 * private copy and the folder it was copied from hash the same. `undefined` for a folder the copy refuses
 * (a link, a hard-linked or special file, over `COPY_LIMIT_BYTES`): such a folder is built, and refused there.
 */
export function treeHash(dir: string): string | undefined {
  const hash = createHash("sha256");
  let bytes = 0;
  const walk = (from: string, at: string): boolean => {
    for (const name of readdirSync(from).sort()) {
      if (SKIPPED.has(name)) continue;
      const path = join(from, name);
      const shown = at === "" ? name : `${at}/${name}`;
      const stat = lstatSync(path);
      if (stat.isDirectory()) {
        hash.update(`d\0${shown}\0`, "utf8");
        if (!walk(path, shown)) return false;
      } else if (stat.isFile() && stat.nlink === 1) {
        bytes += stat.size;
        if (bytes > COPY_LIMIT_BYTES) return false;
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

/** SHA-256 of every file of the SDK package (`src/`, `package.json`), once per process. */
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
    sdkTree = hash.digest("hex");
  }
  return sdkTree;
}

/**
 * SHA-256 of everything a build runs with besides the module folder and its dependencies: the stamp
 * format, Node's version, the SDK's files, the manifest of the `typescript` package the SDK resolves (its
 * scanner bundles logic, its parser checks the files), the limits on each definition and the parser.
 */
export function toolsHash(limits: DefinitionLimits, parser: string | undefined): string {
  let typescript = "";
  for (let dir = SDK_ROOT; ; dir = dirname(dir)) {
    const manifest = join(dir, "node_modules", "typescript", "package.json");
    if (existsSync(manifest)) {
      typescript = sha256Hex(readFileSync(manifest));
      break;
    }
    if (dirname(dir) === dir) break;
  }
  const parts = [`format ${String(STAMP_FORMAT)}`, `node ${process.version}`, `sdk ${sdkHash()}`, `typescript ${typescript}`, `depth ${String(limits.depth)}`, `nodes ${String(limits.nodes)}`, `parser ${parser ?? ""}`];
  return sha256Hex(parts.join("\n"));
}

/** SHA-256 of the tools and a folder's tree (`treeHash`). */
export function ownHash(tools: string, tree: string): string {
  return sha256Hex(`${tools}\n${tree}`);
}

/** The stamp file of module folder `dir` in `cache`. */
function stampPath(cache: string, dir: string): string {
  return join(cache, `${sha256Hex(dir)}.json`);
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
  const path = stampPath(cache, dir);
  let text: string;
  try {
    text = readFileSync(path, "utf8");
  } catch (error) {
    if ((error as { readonly code?: unknown }).code !== "ENOENT") warn(cacheWarning(`the build cache entry ${path} could not be read (${(error as Error).message}); the module is built`));
    return undefined;
  }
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
    hex(outputs["lock"]) &&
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
    outputs: { manifest: outputs["manifest"] as string, logic: outputs["logic"] as string | null, lock: outputs["lock"] as string },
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
  const path = stampPath(cache, stamp.dir);
  const temporary = `${path}.${String(process.pid)}.${randomBytes(4).toString("hex")}.tmp`;
  try {
    mkdirSync(cache, { recursive: true, mode: 0o700 });
    writeFileSync(temporary, `${JSON.stringify(stamp)}\n`, { mode: 0o600 });
    renameSync(temporary, path);
  } catch (error) {
    try {
      rmSync(temporary, { force: true });
    } catch {
      // The folder itself is not usable (the warning says why).
    }
    warn(cacheWarning(`the build cache entry ${path} could not be written (${(error as Error).message}); the module is built again next time`));
  }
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
 * temporary file left over by a stopped build, so the cache holds one entry per module folder on the
 * machine at most.
 */
export function pruneStamps(cache: string, warn: CacheWarn, now: number = Date.now()): void {
  let names: string[];
  try {
    names = readdirSync(cache);
  } catch (error) {
    if ((error as { readonly code?: unknown }).code !== "ENOENT") warn(cacheWarning(`the build cache ${cache} could not be listed (${(error as Error).message})`));
    return;
  }
  for (const name of names) {
    const path = join(cache, name);
    try {
      if (name.endsWith(".tmp")) {
        if (now - statSync(path).mtimeMs > LEFTOVER_MS) rmSync(path, { force: true });
        continue;
      }
      if (!/^[0-9a-f]{64}\.json$/.test(name)) continue;
      const raw = JSON.parse(readFileSync(path, "utf8")) as unknown;
      const dir = typeof raw === "object" && raw !== null ? (raw as { readonly dir?: unknown }).dir : undefined;
      const gone = typeof dir !== "string" || stampPath(cache, dir) !== path || stampOf(raw, dir) === undefined || !existsSync(dir);
      if (gone) rmSync(path, { force: true });
    } catch {
      // Not readable as a stamp (or gone meanwhile): removed, and a failure to remove it is left for later.
      try {
        rmSync(path, { force: true });
      } catch {
        // The next build tries again.
      }
    }
  }
}
