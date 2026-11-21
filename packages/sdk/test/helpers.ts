// Shared test helpers: repository paths and scratch module folders that are always removed.

import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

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
  `import { defineModel, f } from "@znova/sdk";\nexport const M = defineModel(${JSON.stringify(id)}, { label: "M", help: "Test model", fields: { ${fields
    .map((name) => `${name}: f.string({ help: "x", pii: false })`)
    .join(", ")} } });\n`;
