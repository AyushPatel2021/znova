// A parser that takes memory until its data limit refuses it, for shadow.test.ts: it appends `started` to the
// log file its first file names (like count.ts), then maps array buffers of 64 MiB (never written, so they
// take no real memory, yet each counts against the data limit), writing `data <MiB>` to the log after each: the
// data the kernel counts against the limit (`VmData`), up to twice its data limit. The limit stops it first, so the parser dies with V8's allocation error on
// stderr; a parser that reaches twice its limit answers, and the test fails.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files };
const append = (path: string, line: string): void => writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}${line}`);
const path = ((request.files ?? []).find(([name]) => name === "parser-log.ts")?.[1] ?? "").replace(/^\/\/ /, "").trim();
append(path, "started\n");
const line = readFileSync("/proc/self/limits", "utf8").split("\n").find((l) => l.startsWith("Max data size")) ?? "";
const limit = Number(/^Max data size\s+(\d+)/.exec(line)?.[1] ?? Number.NaN);
const step = 64 * 1024 * 1024;
const kept: ArrayBuffer[] = [];
const data = (): string => /^VmData:\s+(\d+) kB$/m.exec(readFileSync("/proc/self/status", "utf8"))?.[1] ?? "unknown";
while (kept.length * step < 2 * limit) {
  kept.push(new ArrayBuffer(step));
  append(path, `data ${String(Math.floor(Number(data()) / 1024))}\n`);
}
process.stdout.write(JSON.stringify({ found: [], kept: kept.length }), () => process.exit(0));
