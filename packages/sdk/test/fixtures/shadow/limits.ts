// A parser that reports its own limits on stderr and fails, for shadow.test.ts: the build's error carries what
// the parser printed (its address space, data and core limits, and V8's heap limit, in a line of the same form,
// `Max heap <bytes> <bytes> bytes`). When its request holds a file named
// `parser-log.ts`, it instead appends its data limit (`data <bytes>`) to the log that file names after its
// leading `// `, one line per start, and finds every file clean, so a test sees every parser of a build of many
// batches.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import process from "node:process";
import { getHeapStatistics } from "node:v8";

const lines = readFileSync("/proc/self/limits", "utf8").split("\n");
process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
const log = (request.groups ?? [request.files ?? []]).flat().find(([name]) => name === "parser-log.ts")?.[1];
if (log === undefined) {
  for (const name of ["Max address space", "Max data size", "Max core file size"]) {
    process.stderr.write(`${lines.find((line) => line.startsWith(name)) ?? `no ${name} line`}\n`);
  }
  const heap = getHeapStatistics().heap_size_limit;
  process.stderr.write(`Max heap ${String(heap)} ${String(heap)} bytes\n`);
  process.exit(3);
}
const path = log.replace(/^\/\/ /, "").trim();
const data = /^Max data size\s+(\d+)/m.exec(lines.join("\n"))?.[1] ?? "unknown";
writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}data ${data}\n`);
const clean = (files: Files): unknown => ({ found: files.map(([name]) => [name, null]) });
const answer = request.groups === undefined ? clean(request.files ?? []) : { groups: request.groups.map(clean) };
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
