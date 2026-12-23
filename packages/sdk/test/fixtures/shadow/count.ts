// A parser that finds every file clean, like quiet.ts, and appends one line per start to the log file a
// module file names, for build-many.test.ts: a build of many folders starts the parser once. The log path is
// the text of the first file named `parser-log.ts` after its leading `// `.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
const groups = request.groups ?? [request.files ?? []];
const log = groups.flat().find(([name]) => name === "parser-log.ts")?.[1];
if (log !== undefined) {
  const path = log.replace(/^\/\/ /, "").trim();
  writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}started\n`);
}
const clean = (files: Files): unknown => ({ found: files.map(([name]) => [name, null]) });
const answer = request.groups === undefined ? clean(request.files ?? []) : { groups: request.groups.map(clean) };
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
