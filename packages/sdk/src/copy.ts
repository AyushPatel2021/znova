// Copies a module folder into a fresh private folder before its definitions are evaluated. Node's
// `--allow-fs-read` follows symbolic links, so the sandbox is granted the copy, never the original:
// a link in the module folder could otherwise read any file the user can.
//
// Only directories and regular files with a single link are copied. Files are opened with O_NOFOLLOW and
// checked on the open descriptor, so a file swapped for a link between listing and reading is refused.
//
// Tests live in `tests/`, which mirrors the module folder (decisions 4 "Module authoring"): it is never copied, and
// a `*.test.ts` in any other folder the build copies is refused (ZN-M038), so no folder's own rules name tests.

import { closeSync, constants, fstatSync, lstatSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { CODES, DefinitionError } from "./errors.ts";
import { isTemporary } from "./outputs.ts";
import { COPY_BYTES, wholeSetting } from "./settings.ts";

/** Folders that are never definitions: dependencies and build output. */
export const SKIPPED = new Set(["node_modules", "dist", ".git"]);
/**
 * Folders at the top of a module folder that are shipped records, not definitions: install reads them from
 * the module folder itself (`zn-install` shipped data), the sandbox never loads them, so they are neither
 * copied nor counted (data is never capped, rule 18).
 */
export const SHIPPED_DATA = new Set(["data", "demo"]);
/**
 * The folder at the top of a module folder that holds its tests: the test of `<path>.ts` is `tests/<path>.test.ts`.
 * No definition may load one, so a changed test rebuilds nothing.
 */
export const TESTS = "tests";
/** What a test file's name ends in. */
export const TEST_SUFFIX = ".test.ts";

/**
 * Whether `name`, found at `at` ("" is the top of the module folder), is left out of the copy and its hash: a
 * temporary lockfile a stopped build left at the top (`outputs.ts`) is not a definition either.
 */
export function leftOut(name: string, at: string): boolean {
  return SKIPPED.has(name) || (at === "" && (SHIPPED_DATA.has(name) || name === TESTS || isTemporary(name)));
}

/**
 * Copy `dir` into a new temporary folder and return it; the caller removes it with `removeCopy`. At most
 * `limit` bytes (default `ZN_BUILD_COPY_BYTES`).
 */
export function copyDefinitions(dir: string, limit: number = wholeSetting(COPY_BYTES)): string {
  const copy = mkdtempSync(join(tmpdir(), "zn-build-"));
  try {
    copyTree(dir, copy, "", { bytes: 0, limit });
    return copy;
  } catch (error) {
    removeCopy(copy);
    throw error;
  }
}

export function removeCopy(copy: string): void {
  rmSync(copy, { recursive: true, force: true });
}

function unsafe(path: string, why: string): DefinitionError {
  return new DefinitionError(`${path} ${why}`, "keep only real files and folders inside the module folder", CODES.unsafeTree);
}

/** The refusal of the test file `path` (in the module folder) outside `tests/`. */
export function misplacedTest(path: string): DefinitionError {
  return new DefinitionError(`${path} is a test outside ${TESTS}/`, `move it to ${TESTS}/${path}`, CODES.logicForm);
}

function copyTree(from: string, to: string, at: string, budget: { bytes: number; limit: number }): void {
  for (const name of readdirSync(from).sort()) {
    if (leftOut(name, at)) continue;
    const source = join(from, name);
    const shown = at === "" ? name : `${at}/${name}`;
    const stat = lstatSync(source);
    if (stat.isSymbolicLink()) throw unsafe(shown, "is a symbolic link");
    if (stat.isDirectory()) {
      mkdirSync(join(to, name), { recursive: true });
      copyTree(source, join(to, name), shown, budget);
    } else if (stat.isFile()) {
      if (name.endsWith(TEST_SUFFIX)) throw misplacedTest(shown);
      writeFileSync(join(to, name), readRegular(source, shown, budget));
    } else {
      throw unsafe(shown, "is not a regular file or folder");
    }
  }
}

function readRegular(path: string, shown: string, budget: { bytes: number; limit: number }): Uint8Array {
  let fd: number;
  try {
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  } catch {
    throw unsafe(shown, "could not be opened without following a link");
  }
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile()) throw unsafe(shown, "is not a regular file");
    if (stat.nlink > 1) throw unsafe(shown, `has ${stat.nlink} hard links`);
    budget.bytes += stat.size;
    if (budget.bytes > budget.limit) throw unsafe(shown, `takes the module folder over ${budget.limit} bytes (raise ZN_BUILD_COPY_BYTES)`);
    return readFileSync(fd);
  } finally {
    closeSync(fd);
  }
}
