#!/usr/bin/env node
// Entry point of the zn-build command; the logic and its help text live in build.ts.

import process from "node:process";

import { main } from "./build.ts";

process.exitCode = await main(process.argv.slice(2));
