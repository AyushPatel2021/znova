// A parser that reports its own address space and core limits on stderr and fails, for shadow.test.ts: the
// build's error carries what the parser printed.
import { readFileSync } from "node:fs";
import process from "node:process";

const lines = readFileSync("/proc/self/limits", "utf8").split("\n");
for (const name of ["Max address space", "Max core file size"]) {
  process.stderr.write(`${lines.find((line) => line.startsWith(name)) ?? `no ${name} line`}\n`);
}
process.exit(3);
