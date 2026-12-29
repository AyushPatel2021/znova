// Shared test helpers: repository paths and scratch module folders that are always removed.

import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import process from "node:process";

import { build as sdkBuild, type BuildManyOptions, buildMany as sdkBuildMany, type BuildOptions, type BuildResult } from "../src/build.ts";
import { sentence } from "../src/emit.ts";

export const REPO = resolve(import.meta.dirname, "../../..");
export const SPEC = join(REPO, "spec");
export const EXAMPLES = ["base", "contacts", "sales", "invoicing", "sales_invoicing"] as const;

export function readJson(path: string): unknown {
  return JSON.parse(readFileSync(path, "utf8"));
}

/** Run `fn` with a fresh scratch folder, removed afterwards whatever happens. */
export async function withScratch<T>(fn: (dir: string) => Promise<T>): Promise<T> {
  const dir = mkdtempSync(join(tmpdir(), "zn-sdk-test-"));
  try {
    return await fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Copy a spec example into `dir` and return the copy's folder. */
export function copyExample(name: string, dir: string): string {
  const to = join(dir, name);
  cpSync(join(SPEC, "examples", name), to, { recursive: true });
  return to;
}

/** Write `files` (path relative to `root` to content) and return `root`. */
export function writeModule(root: string, files: Readonly<Record<string, string>>): string {
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), content);
  }
  return root;
}

export const MODULE_TS = (name: string, depends: readonly string[] = []): string =>
  `import { defineModule } from "@znova/sdk";\nexport default defineModule(${JSON.stringify({
    name,
    version: "0.1.0",
    framework: "^0.1",
    label: name,
    summary: `${name} test module`,
    depends,
  })});\n`;

/** A model file with the given string fields. */
export const MODEL_TS = (id: string, fields: readonly string[]): string =>
  `import { f, model } from "@znova/sdk";\nexport const M = model(${JSON.stringify(id)}, { label: "M", help: "Test model", fields: { ${fields
    .map((name) => `${name}: f.string(${JSON.stringify(sentence(name))}).help("x").pii(false)`)
    .join(", ")} } });\n`;

// ── A shared compile cache for the tests (decisions 4 "The compile cache") ──

let compileCache: string | undefined;

/**
 * One scratch build cache folder per test process for Node's compile cache of the SDK sources
 * (`compile-cache.ts`), removed when the process exits: builds without a cache of their own share it, so
 * each test file compiles the SDK once, and no test writes to the user's cache folder. Tests of the cache's
 * ownership and tampering pass their own folder.
 */
export function testCompileCache(): string {
  if (compileCache === undefined) {
    const dir = mkdtempSync(join(tmpdir(), "zn-sdk-compile-"));
    process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
    compileCache = dir;
  }
  return compileCache;
}

/** `options` with the shared compile cache when they name no cache and no compile cache. */
function withCompileCache<T extends Omit<BuildOptions, "dir">>(options: T): T {
  return options.cache === undefined && options.compileCache === undefined ? { ...options, compileCache: testCompileCache() } : options;
}

/** The SDK's `build`, with the shared compile cache (`testCompileCache`). */
export function build(options: BuildOptions): Promise<BuildResult> {
  return sdkBuild(withCompileCache(options));
}

/** The SDK's `buildMany`, with the shared compile cache (`testCompileCache`). */
export function buildMany(options: BuildManyOptions): Promise<BuildResult[]> {
  return sdkBuildMany(withCompileCache(options));
}
