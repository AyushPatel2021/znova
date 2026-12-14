// A parser that finds every file clean and gives no hint, for arithmetic.test.ts: the same module built
// with and without the ZN-M111 hints.
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { readonly files: readonly (readonly [string, string])[] };
process.stdout.write(JSON.stringify({ found: request.files.map(([name]) => [name, null]) }), () => process.exit(0));
