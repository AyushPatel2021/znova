// A parser that finds every file clean, like quiet.ts, for shadow.test.ts: the check reads a batch's
// folders only when it sends the batch. A file named `touch.ts` whose text is `// touch <path>` makes this
// parser overwrite <path> with `// touched` before it answers; every text it was sent is appended to the
// log file named by a file `parser-log.ts` (`// <path>`), one JSON line per start.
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
  writeFileSync(path, `${existsSync(path) ? readFileSync(path, "utf8") : ""}${JSON.stringify(groups.map((files) => files.map(([, text]) => text)))}\n`);
}
for (const [name, text] of groups.flat()) {
  if (name === "touch.ts" && text.startsWith("// touch ")) writeFileSync(text.slice("// touch ".length).trim(), "// touched\n");
}
const clean = (files: Files): unknown => ({ found: files.map(([name]) => [name, null]) });
const answer = request.groups === undefined ? clean(request.files ?? []) : { groups: request.groups.map(clean) };
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
