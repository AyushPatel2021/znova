// Node's module compile cache for the SDK's own sources (decisions 4 "Build cache", "The compile cache"): every
// build starts a parser child and one sandbox per module, and each used to strip and compile the same SDK
// `.ts` files again, about 0.6 s of CPU per build. Node keeps the stripped text and V8's code cache of each
// file it compiles in a folder, checked against the file's contents, so a later process compiles nothing.
//
// The folder is `<build cache>/compile/<SHA-256 of the SDK's src/ path>`, one per SDK checkout, in the build
// cache folder the build is given (`BuildOptions.cache`, the CLI's `ZN_BUILD_CACHE`; none when there is none
// or it is off). It is made owner-only and used only when the build cache folder passes the build cache's own
// check (`stamp.ts` `untrusted`: a real folder, this user's, not writable by group or others), `compile/`
// passes it and is open to nobody else at all, and the checkout's folder passes it (`compileFolder`). What
// it holds is code the parser child and the sandbox run, so it is trusted like `node_modules` and the
// build cache, and only processes that run no module code write it:
//
// - the parser child (`shadow-parse.ts`) writes the entries of the SDK and TypeScript files it loads; it
//   reads module files as text, never runs them;
// - a warm-up child (`sandbox-warm.ts`, started by `sandbox.ts` `warmCompileCache`), once per process and
//   folder, loads the SDK sources the sandbox loads, under the sandbox's own flags (V8 keys its cache by
//   its flags: entries written under other flags are not used) plus read and write on the folder, and
//   nothing else: no module code;
// - the sandbox (`sandbox-main.ts`) only reads it (`readOnly`, and `--allow-fs-read` on its checkout's folder
//   alone: writing needs a write grant the sandbox never has, and other checkouts' folders stay unreadable).
//
// Module files are never in the cache: the sandbox loads them from a fresh private copy and cannot write.
// Node writes each entry to a temporary file and renames it into place, and checks an entry's size and
// CRC-32 (and the source's) before it uses it, so a torn or corrupted entry is a miss, never wrong code
// (`compile-cache.test.ts` proves the build's output stays the same).
//
// Growth (rule 18): Node names an entry by the file's path and replaces it when the file changes, so a
// checkout's folder grows with the Node versions that used it, not with builds. Every build that uses the
// cache touches its checkout's folder (the parser and the warm-up touch the Node version folder they use),
// marks it with the checkout it serves (`checkout`), and removes the folders of checkouts that are gone or
// untouched for over COMPILE_KEEP_DAYS, the Node version folders in its own folder untouched for as long,
// and temporary entries a stopped writer left (`prune`). The build
// cache folder carries a `CACHEDIR.TAG`, so backups skip it. Deleting any of it only makes the next build
// cold.

import { closeSync, constants, existsSync, fstatSync, lstatSync, mkdirSync, openSync, readdirSync, readSync, realpathSync, rmSync, type Stats, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { type BuildWarning, CODES } from "./errors.ts";
import { type CacheWarn, sha256Hex, tag, untrusted } from "./stamp.ts";

/** The compile cache's folder inside the build cache folder. */
export const COMPILE_FOLDER = "compile";
/**
 * Days a checkout's compile folder, or a Node version's folder in it, may stay untouched before a build
 * that uses the cache removes it (a folder of a checkout that is gone goes at once).
 */
export const COMPILE_KEEP_DAYS = 30;
/** COMPILE_KEEP_DAYS in milliseconds. */
export const KEEP_MS = COMPILE_KEEP_DAYS * 24 * 60 * 60 * 1000;
/** The file in a checkout's folder naming the SDK `src/` folder it serves. */
export const CHECKOUT_FILE = "checkout";
/** At most this much of a `checkout` file is read: a path, never more. */
const CHECKOUT_BYTES = 4096;
/** A checkout's folder: the SHA-256 of its SDK `src/` path. */
const CHECKOUT_NAME = /^[0-9a-f]{64}$/;
/**
 * The temporary file Node writes an entry to before renaming it: the entry's name and the six letters
 * Node 26's mkstemp template (`<entry>.XXXXXX`) gets (`compile-cache.test.ts` checks it against real Node).
 */
export const LEFTOVER = /^[0-9a-f]{8}\.[A-Za-z0-9]{6}$/;
/** A temporary entry older than this is left over from a process stopped while writing it. */
export const LEFTOVER_MS = 60 * 60 * 1000;
/** This SDK's `src/` folder. */
const SDK_SRC = fileURLToPath(new URL(".", import.meta.url));

function warning(message: string): BuildWarning {
  return { code: CODES.cache, message };
}

/**
 * The compile cache folder of this SDK checkout (`sdk`, its `src/` folder) in the build cache folder `cache`,
 * made (owner-only) when missing, as its real path; `undefined` with a warning (ZN-M123) when it cannot be
 * made or resolved, when `cache` fails the build cache's check, or when `compile/` fails it or is open to
 * its group or others at all (Node makes its subfolders group-writable under the usual umask, so only an
 * owner-only folder keeps them private), or the checkout's folder fails it. `cache` is checked before
 * anything is made in it. Then every process compiles the SDK as before. Prunes at `now` (`prune`).
 */
export function compileFolder(cache: string, warn: CacheWarn, now: number = Date.now(), sdk: string = SDK_SRC): string | undefined {
  const compile = join(cache, COMPILE_FOLDER);
  const folder = join(compile, sha256Hex(sdk));
  const refuse = (path: string, why: string): undefined => {
    warn(warning(`the compile cache folder ${path} ${why}; it is not used and the SDK is compiled in every process`));
    return undefined;
  };
  for (const path of [cache, compile, folder]) {
    try {
      mkdirSync(path, { recursive: path === cache, mode: 0o700 });
    } catch (error) {
      if ((error as { readonly code?: unknown }).code !== "EEXIST") return refuse(path, `could not be made (${(error as Error).message})`);
    }
    let stat: Stats;
    try {
      stat = lstatSync(path);
    } catch (error) {
      return refuse(path, `could not be read (${(error as Error).message})`);
    }
    const why = untrusted(stat, "folder");
    if (why !== undefined) return refuse(path, why);
    if (path === compile && (stat.mode & 0o077) !== 0) return refuse(path, `is open to its group or others (mode ${(stat.mode & 0o777).toString(8)}; make it owner-only, chmod 700)`);
  }
  let real: string;
  try {
    real = realpathSync(folder);
  } catch (error) {
    return refuse(folder, `could not be resolved (${(error as Error).message})`);
  }
  try {
    // Backups skip the whole build cache folder. A tag that cannot be written changes nothing else.
    tag(cache);
  } catch {
    // Not writable now: the next build tries again.
  }
  // Pruning first: removing a folder from this checkout's folder would change its time again.
  prune(compile, folder, now);
  mark(folder, sdk, now);
  return real;
}

/** Mark `folder` as the compile folder of the checkout `sdk`, used at `now`; a failure only ages it sooner. */
function mark(folder: string, sdk: string, now: number): void {
  try {
    writeFileSync(join(folder, CHECKOUT_FILE), sdk, { mode: 0o600, flag: "wx" });
  } catch {
    // There already, or not writable now: pruning then goes by age alone.
  }
  try {
    utimesSync(folder, now / 1000, now / 1000);
  } catch {
    // Not writable now: the next build touches it.
  }
}

/**
 * Remove, in the compile folder `compile`: every other checkout's folder whose checkout is gone (its
 * `checkout` file names an SDK folder that hashes to the folder's name and no longer exists) or that is
 * untouched for over COMPILE_KEEP_DAYS; in this checkout's folder `own`, every Node version folder untouched
 * as long, and every temporary entry older than LEFTOVER_MS. Names of any other shape are kept. A folder
 * that cannot be read or removed now is left for the next build.
 */
export function prune(compile: string, own: string, now: number): void {
  for (const name of list(compile)) {
    const path = join(compile, name);
    if (path === own) {
      pruneOwn(own, now);
      continue;
    }
    if (!CHECKOUT_NAME.test(name)) continue;
    try {
      const stat = lstatSync(path);
      if (!stat.isDirectory()) continue;
      const sdk = checkoutOf(path);
      const gone = sdk !== undefined && sha256Hex(sdk) === name && !existsSync(sdk);
      if (gone || now - stat.mtimeMs > KEEP_MS) rmSync(path, { recursive: true, force: true });
    } catch {
      // Gone meanwhile, or not removable now: the next build tries again.
    }
  }
}

/** The Node version folders and leftover temporary entries of this checkout's folder `own` (`prune`). */
function pruneOwn(own: string, now: number): void {
  for (const name of list(own)) {
    const path = join(own, name);
    try {
      const stat = lstatSync(path);
      if (!stat.isDirectory()) continue;
      if (now - stat.mtimeMs > KEEP_MS) {
        rmSync(path, { recursive: true, force: true });
        continue;
      }
      for (const entry of readdirSync(path)) {
        if (!LEFTOVER.test(entry)) continue;
        const leftover = join(path, entry);
        if (now - lstatSync(leftover).mtimeMs > LEFTOVER_MS) rmSync(leftover, { force: true });
      }
    } catch {
      // Gone meanwhile, or not removable now: the next build tries again.
    }
  }
}

/** The names in `folder`, none when it cannot be listed. */
function list(folder: string): string[] {
  try {
    return readdirSync(folder);
  } catch {
    return [];
  }
}

/** The SDK folder the `checkout` file of `folder` names, or `undefined`: read as a regular file only, at most CHECKOUT_BYTES. */
function checkoutOf(folder: string): string | undefined {
  let fd: number;
  try {
    fd = openSync(join(folder, CHECKOUT_FILE), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch {
    return undefined;
  }
  try {
    if (!fstatSync(fd).isFile()) return undefined;
    const buffer = new Uint8Array(CHECKOUT_BYTES);
    const length = readSync(fd, buffer, 0, CHECKOUT_BYTES, 0);
    return new TextDecoder().decode(buffer.subarray(0, length));
  } finally {
    closeSync(fd);
  }
}
