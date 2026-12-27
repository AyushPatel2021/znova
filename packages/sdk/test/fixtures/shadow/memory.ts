// A parser that asks for more memory than its own address space holds, for shadow.test.ts: it appends one line
// per start to the log file its first file names (like count.ts), then allocates a buffer as large as its
// address space limit, which fails, so the parser dies with V8's allocation error on stderr.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files };
const log = (request.files ?? []).find(([name]) => name === "parser-log.ts")?.[1];
if (log !== undefined) {
  const path = log.replace(/^\/\/ /, "").trim();
  writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}started\n`);
}
const line = readFileSync("/proc/self/limits", "utf8").split("\n").find((l) => l.startsWith("Max address space")) ?? "";
const limit = Number(/(\d+)\s+bytes/.exec(line)?.[1] ?? Number.NaN);
const kept = [new ArrayBuffer(limit)];
process.stdout.write(JSON.stringify({ found: [], kept: kept.length }), () => process.exit(0));
