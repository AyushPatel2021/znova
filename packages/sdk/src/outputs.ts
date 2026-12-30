// Writes generated files into a folder: zn-build's `dist/manifest.json`, `dist/logic.js`, `dist/generators.json`,
// `dist/sources.json`, `dist/NOTICE` and `schema.lock.json` in a module folder, and zn-types' `.gen/models.d.ts` in a folder of modules. Each lands whole:
// written to a new temporary file beside it (created exclusively and never through a link, mode 0o644), flushed to
// disk, then renamed over the file before it; a removed output is unlinked. zn-build writes the bundle and the
// lockfile, then the manifest, then removes what is gone: a build stopped half way can leave the old manifest beside
// a new bundle, which install refuses (ZN-M073, the bundle's SHA-256), never a manifest naming a file not on disk.
//
// Only a real folder is written into and only a regular file is replaced or removed (ZN-E525): the folder and the
// folders of its outputs (`dist/`, `.gen/`) must be folders, not symbolic links or anything else, and every output
// path that exists must be a regular file. All of it is looked at before the first write, so a refusal writes
// nothing. A rename replaces the name only, so a file hard-linked there from elsewhere keeps its content.
//
// A temporary file a stopped build left behind never collides with a later one (process id and a random suffix)
// and is removed by the next build once it is older than `LEFTOVER_MS`.

import { randomBytes } from "node:crypto";
import { closeSync, constants, fsyncSync, lstatSync, mkdirSync, openSync, readdirSync, renameSync, type Stats, unlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import process from "node:process";

import { CODES, DefinitionError } from "./errors.ts";

/** One output, by its path relative to the module folder: written with `text`, removed, or only checked. */
export type Output =
  | { readonly path: string; readonly kind: "write"; readonly text: string }
  | { readonly path: string; readonly kind: "remove" }
  | { readonly path: string; readonly kind: "keep" };

/** How old a temporary file of a stopped build is before the next build removes it. */
export const LEFTOVER_MS = 60 * 60 * 1000;
/** A temporary output: `.<name>.<pid>.<8 hex>.tmp`. */
const TEMPORARY = /^\.(manifest\.json|logic\.js|generators\.json|schema\.lock\.json|models\.d\.ts|sources\.json|NOTICE)\.\d+\.[0-9a-f]{8}\.tmp$/;

/** Whether `name` is a temporary output of a build: never a definition, so neither copied nor hashed (`copy.ts`). */
export function isTemporary(name: string): boolean {
  return TEMPORARY.test(name);
}

function refused(shown: string, why: string): DefinitionError {
  return new DefinitionError(`${shown} ${why}`, "zn-build and zn-types write only into real folders, over regular files: remove it and build again", CODES.outputUnsafe);
}

function lstatOrUndefined(path: string): Stats | undefined {
  return lstatSync(path, { throwIfNoEntry: false });
}

function kindOf(stat: Stats): string {
  if (stat.isSymbolicLink()) return "is a symbolic link";
  if (stat.isDirectory()) return "is a folder";
  return "is not a regular file or folder";
}

/** Refuses `path` unless it is a folder; with `absent`, a path that does not exist passes. */
function requireFolder(path: string, shown: string, absent: boolean): void {
  const stat = lstatOrUndefined(path);
  if (stat === undefined) {
    if (absent) return;
    throw refused(shown, "does not exist");
  }
  if (!stat.isDirectory()) throw refused(shown, stat.isSymbolicLink() ? "is a symbolic link" : "is not a folder");
}

/** Refuses `path` unless it is a regular file or does not exist. */
function requireRegular(path: string, shown: string): void {
  const stat = lstatOrUndefined(path);
  if (stat !== undefined && !stat.isFile()) throw refused(shown, kindOf(stat));
}

/** The folders (relative to the module folder, "" the folder itself) that hold `outputs`. */
function foldersOf(outputs: readonly Output[]): string[] {
  return [...new Set(outputs.map((o) => (dirname(o.path) === "." ? "" : dirname(o.path))))];
}

/** Throws ZN-E525 unless `dir` and the folders and existing files of `outputs` are what zn-build may write. */
export function checkOutputs(dir: string, outputs: readonly Output[]): void {
  requireFolder(dir, `the folder ${dir}`, false);
  for (const folder of foldersOf(outputs)) if (folder !== "") requireFolder(join(dir, folder), `${folder}/ of ${dir}`, true);
  for (const output of outputs) requireRegular(join(dir, output.path), `${output.path} of ${dir}`);
}

/**
 * Writes and removes `outputs` in their order, each whole, after checking all of them (`checkOutputs`); a missing
 * output folder is made. The folders written to are flushed at the end, so the renames are on disk too.
 */
export function writeOutputs(dir: string, outputs: readonly Output[]): void {
  checkOutputs(dir, outputs);
  const folders = foldersOf(outputs);
  for (const folder of folders) {
    if (folder === "") continue;
    const path = join(dir, folder);
    try {
      mkdirSync(path);
    } catch (error) {
      if ((error as { readonly code?: unknown }).code !== "EEXIST") throw error;
    }
    // Looked at again: made now, or replaced since the check.
    requireFolder(path, `${folder}/ of ${dir}`, false);
  }
  for (const folder of folders) removeLeftovers(join(dir, folder));
  for (const output of outputs) {
    const path = join(dir, output.path);
    if (output.kind === "write") writeWhole(path, output.text);
    else if (output.kind === "remove") removeRegular(path, `${output.path} of ${dir}`);
  }
  for (const folder of folders) syncFolder(join(dir, folder));
}

/** Writes `text` to a new temporary file beside `path`, flushes it, and renames it over `path`. */
function writeWhole(path: string, text: string): void {
  const temporary = join(dirname(path), `.${basename(path)}.${String(process.pid)}.${randomBytes(4).toString("hex")}.tmp`);
  // O_EXCL: a new file, never one planted at that name; O_NOFOLLOW: never through a link at that name.
  const fd = openSync(temporary, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o644);
  try {
    try {
      writeFileSync(fd, text);
      fsyncSync(fd);
    } finally {
      closeSync(fd);
    }
    renameSync(temporary, path);
  } catch (error) {
    try {
      unlinkSync(temporary);
    } catch {
      // Already renamed or never there: nothing of this build is left behind.
    }
    throw error;
  }
}

/** Removes `path` when it is a regular file; nothing there is fine, anything else is refused. */
function removeRegular(path: string, shown: string): void {
  const stat = lstatOrUndefined(path);
  if (stat === undefined) return;
  if (!stat.isFile()) throw refused(shown, kindOf(stat));
  unlinkSync(path);
}

/** Removes the temporary outputs older than `LEFTOVER_MS` that a stopped build left in `folder`. */
function removeLeftovers(folder: string, now: number = Date.now()): void {
  for (const name of readdirSync(folder)) {
    if (!TEMPORARY.test(name)) continue;
    const path = join(folder, name);
    try {
      const stat = lstatSync(path);
      if (stat.isFile() && now - stat.mtimeMs > LEFTOVER_MS) unlinkSync(path);
    } catch {
      // Gone meanwhile: another build removed it.
    }
  }
}

/** Flushes `folder`'s entries to disk; a platform that cannot flush a folder is left as it is. */
function syncFolder(folder: string): void {
  const fd = openSync(folder, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW);
  try {
    fsyncSync(fd);
  } catch (error) {
    if ((error as { readonly code?: unknown }).code !== "EINVAL") throw error;
  } finally {
    closeSync(fd);
  }
}
