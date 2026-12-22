// Node's module compile cache for the SDK's own sources (decisions 4 "Build cache", "The compile cache"): every
// build starts a parser child and one sandbox per module, and each used to strip and compile the same SDK
// `.ts` files again, about 0.6 s of CPU per build. Node keeps the stripped text and V8's code cache of each
// file it compiles in a folder, checked against the file's contents, so a later process compiles nothing.
//
// The folder is `<build cache>/compile` (`ZN_BUILD_CACHE`, `settings.ts` `cacheFolder`), off when the build
// cache is off, made owner-only and used only when the build cache folder passes the build cache's own
// check (`stamp.ts` `untrusted`: a real folder, this user's, not writable by group or others) and the
// compile folder passes it and is open to nobody else at all (`compileFolder`). What
// it holds is code the parser child and the sandbox run, so it is trusted like `node_modules` and the
// build cache, and only processes that run no module code write it:
//
// - the parser child (`shadow-parse.ts`) writes the entries of the SDK and TypeScript files it loads; it
//   reads module files as text, never runs them;
// - a warm-up child (`sandbox-warm.ts`, started by `sandbox.ts` `warmCompileCache`), once per process and
//   folder, loads the SDK sources the sandbox loads, under the sandbox's own flags (V8 keys its cache by
//   its flags: entries written under other flags are not used) plus read and write on the folder, and
//   nothing else: no module code;
// - the sandbox (`sandbox-main.ts`) only reads it (`readOnly`, and `--allow-fs-read` on the folder alone:
//   writing needs a write grant the sandbox never has).
//
// Module files are never in the cache: the sandbox loads them from a fresh private copy and cannot write.
// The folder grows with the SDK checkouts and Node versions that use it (Node names an entry by the file's
// path and replaces it when the file changes), not with builds; deleting it only makes the next build cold.

import { lstatSync, mkdirSync, realpathSync, type Stats } from "node:fs";
import { join } from "node:path";

import { type BuildWarning, CODES } from "./errors.ts";
import { type CacheWarn, untrusted } from "./stamp.ts";

/** The compile cache's folder inside the build cache folder. */
export const COMPILE_FOLDER = "compile";

function warning(message: string): BuildWarning {
  return { code: CODES.cache, message };
}

/**
 * The compile cache folder of the build cache folder `cache`, made (owner-only) when missing, as its real
 * path; `undefined` with a warning (ZN-M123) when it cannot be made, when `cache` fails the build cache's
 * check, or when the compile folder fails it or is open to its group or others at all (Node makes its
 * subfolders group-writable under the usual umask, so only an owner-only folder keeps them private).
 * `cache` is checked before anything is made in it. Then every process compiles the SDK as before.
 */
export function compileFolder(cache: string, warn: CacheWarn): string | undefined {
  const folder = join(cache, COMPILE_FOLDER);
  const refuse = (path: string, why: string): undefined => {
    warn(warning(`the compile cache folder ${path} ${why}; it is not used and the SDK is compiled in every process`));
    return undefined;
  };
  for (const path of [cache, folder]) {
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
    if (path === folder && (stat.mode & 0o077) !== 0) return refuse(path, `is open to its group or others (mode ${(stat.mode & 0o777).toString(8)}; make it owner-only, chmod 700)`);
  }
  return realpathSync(folder);
}
