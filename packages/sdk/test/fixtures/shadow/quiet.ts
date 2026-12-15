// A parser that finds every file clean and gives no hint, for arithmetic.test.ts: the same module built
// with and without the ZN-M111 hints. Answers a request of one folder (`files`) or of many (`groups`).
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
type Files = readonly (readonly [string, string])[];
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
const clean = (files: Files): unknown => ({ found: files.map(([name]) => [name, null]) });
const answer = request.groups === undefined ? clean(request.files ?? []) : { groups: request.groups.map(clean) };
process.stdout.write(JSON.stringify(answer), () => process.exit(0));
