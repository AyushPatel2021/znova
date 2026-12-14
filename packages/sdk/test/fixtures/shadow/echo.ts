// A parser that answers the text of the first file it is given, for arithmetic.test.ts: a test writes the
// answer it wants the build to read (a malformed one) as that file.
import process from "node:process";

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { readonly files: readonly (readonly [string, string])[] };
process.stdout.write(request.files[0]?.[1] ?? "", () => process.exit(0));
