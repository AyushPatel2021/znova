// The sandbox's entry (`sandbox.ts` `run`): turns on Node's compile cache for reading only, when the parent
// names its folder (`compile-cache.ts`; the folder is the first argument, granted with `--allow-fs-read` and
// never for writing), then loads `evaluate.ts`, which does everything else. Nothing here runs after module
// code starts. An empty or missing argument leaves the cache off: every SDK file is compiled as before.

import { enableCompileCache } from "node:module";
import process from "node:process";

const folder = process.argv[2];
if (folder !== undefined && folder !== "") enableCompileCache({ directory: folder, readOnly: true });
await import("./evaluate.ts");
