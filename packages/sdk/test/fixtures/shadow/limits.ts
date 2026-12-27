// A parser that reports its own address space and core limits on stderr and fails, for shadow.test.ts: the
// build's error carries what the parser printed. When its request holds a file named `parser-log.ts`, it
// instead appends its address space (`space <bytes>`) to the log that file names after its leading `// `, one
// line per start, and finds every file clean, so a test sees every parser of a build of many batches.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import process from "node:process";

const lines = readFileSync("/proc/self/limits", "utf8").split("\n");
process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
const log = (request.groups ?? [request.files ?? []]).flat().find(([name]) => name === "parser-log.ts")?.[1];
if (log === undefined) {
  for (const name of ["Max address space", "Max core file size"]) {
    process.stderr.write(`${lines.find((line) => line.startsWith(name)) ?? `no ${name} line`}\n`);
  }
  process.exit(3);
}
const path = log.replace(/^\/\/ /, "").trim();
const space = /^Max address space\s+(\d+)/m.exec(lines.join("\n"))?.[1] ?? "unknown";
writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}space ${space}\n`);
const clean = (files: Files): unknown => ({ found: files.map(([name]) => [name, null]) });
const answer = request.groups === undefined ? clean(request.files ?? []) : { groups: request.groups.map(clean) };
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
