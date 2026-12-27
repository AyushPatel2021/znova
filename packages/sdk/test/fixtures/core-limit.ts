// Run by `sandbox.test.ts` as a sandbox child runs (`prlimit` with `prlimitArgs`, the sandbox's flags, an empty
// environment), with read access to `/proc/self/limits` only: prints the child's own core file size limit.

import { readFileSync } from "node:fs";
import process from "node:process";

const line = readFileSync("/proc/self/limits", "utf8").split("\n").find((at) => at.startsWith("Max core file size"));
process.stdout.write(`${line ?? "no core file size line"}\n`);
