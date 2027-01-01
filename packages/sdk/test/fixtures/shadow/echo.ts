// A parser that answers the text of the first file it is given, for arithmetic.test.ts: a test writes the
// answer it wants the build to read (a malformed one) as that file.
import process from "node:process";

import { readRequest } from "../../../src/shadow-request.ts";

const request = JSON.parse(await readRequest()) as { readonly files: readonly (readonly [string, string])[] };
process.stdout.write(request.files[0]?.[1] ?? "", () => process.exit(0));
