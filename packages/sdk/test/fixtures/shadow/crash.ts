// A parser that dies at once, for shadow.test.ts: the build answers as soon as it exits.
import process from "node:process";

process.stderr.write("parser crashed\n");
process.exit(3);
