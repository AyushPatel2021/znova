#!/usr/bin/env node
// zn-types <folder>...: writes <folder>/.gen/models.d.ts, the typed model registry of a folder of
// modules, from their committed dist/manifest.json files (registry.ts). `pnpm typecheck` runs it first.

import process from "node:process";

import { DefinitionError } from "../errors.ts";
import { writeRegistry } from "../registry.ts";

const HELP = `usage: zn-types <folder>...

Writes <folder>/.gen/models.d.ts from <folder>/*/dist/manifest.json: the types model files use to name
other models by id. Run it after building the modules of a folder.`;

function main(args: readonly string[]): number {
  if (args.length === 0 || args.includes("--help")) {
    process.stdout.write(`${HELP}\n`);
    return args.length === 0 ? 2 : 0;
  }
  try {
    for (const folder of args) writeRegistry(folder);
    return 0;
  } catch (error) {
    process.stderr.write(`${error instanceof DefinitionError ? error.message : String(error)}\n`);
    return 1;
  }
}

process.exitCode = main(process.argv.slice(2));
