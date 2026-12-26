// The sandbox's entry (`sandbox.ts` `run` and `logicInSandbox`): turns on Node's compile cache for reading only,
// when the parent names its folder (`compile-cache.ts`; the folder is the first argument, granted with
// `--allow-fs-read` and never for writing), then loads the run: `evaluate.ts`, which does everything else, or,
// when the second argument is `data`, the data sandbox (`data-logic.ts` `main`). Nothing here runs after module
// code starts. An empty or missing first argument leaves the cache off: every SDK file is compiled as before.

import { enableCompileCache } from "node:module";
import process from "node:process";

const folder = process.argv[2];
if (folder !== undefined && folder !== "") enableCompileCache({ directory: folder, readOnly: true });
if (process.argv[3] === "data") await (await import("./data-logic.ts")).main();
else await import("./evaluate.ts");
