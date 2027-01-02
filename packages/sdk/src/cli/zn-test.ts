#!/usr/bin/env node
// The bundling step of `zn test` (crates/zn-cli): prints the test module of the built module in the
// folder given, as JSON `{ text, files, tests, node }` (tests.ts). Nothing of the module is evaluated here;
// the `zn` CLI runs the result in the logic engine.

import process from "node:process";

import { bundleTests } from "../tests.ts";

const [dir, ...extra] = process.argv.slice(2);
if (dir === undefined || extra.length > 0) {
  process.stderr.write("usage: zn-test <module folder>\n");
  process.exitCode = 2;
} else {
  try {
    process.stdout.write(`${JSON.stringify(bundleTests(dir))}\n`);
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  }
}
