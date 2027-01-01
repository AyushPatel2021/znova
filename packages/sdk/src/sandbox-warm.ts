// The compile cache's warm-up child (`sandbox.ts` `warmCompileCache`, `compile-cache.ts`): run under the
// sandbox's own flags plus read and write on the cache folder (the first argument), it loads the SDK
// sources the sandbox loads before any module code (`evaluate.ts` and what it imports, and the data
// sandbox, `data-logic.ts`, which runs nothing on import) and the SDK entry points module files import, so
// Node writes their entries under the flags the sandbox looks them up by. It imports no module code.
// `evaluate.ts` itself runs on import, so it is the one file the sandbox still compiles (with
// `sandbox-main.ts`); `compile-cache.test.ts` checks that every other SDK file it loads comes
// from the cache. Then it touches its Node version folder, so pruning (`compile-cache.ts` `prune`) never removes
// one in use, even when nothing in it had to be written.

import { utimesSync } from "node:fs";
import { constants, enableCompileCache, flushCompileCache, getCompileCacheDir } from "node:module";
import process from "node:process";

const folder = process.argv[2] ?? "";
const { status } = enableCompileCache({ directory: folder });
if (status !== constants.compileCacheStatus.ENABLED && status !== constants.compileCacheStatus.ALREADY_ENABLED) process.exit(1);
// What `evaluate.ts` imports, in its order.
await import("./primordials.ts");
await import("./bundle.ts");
await import("./disabled.ts");
await import("./emit.ts");
await import("./errors.ts");
await import("./glue.ts");
await import("./load.ts");
await import("./sandbox-sign.ts");
await import("./seal.ts");
await import("./snapshot.ts");
// The data sandbox (`data-logic.ts`; its imports are among the above).
await import("./data-logic.ts");
// What module files import.
await import("./index.ts");
await import("./decimal.ts");
await import("./date.ts");
flushCompileCache();
const used = getCompileCacheDir();
if (used !== undefined) {
  try {
    utimesSync(used, Date.now() / 1000, Date.now() / 1000);
  } catch {
    // Not writable now: the folder only ages sooner, and is warmed again when pruned.
  }
}
