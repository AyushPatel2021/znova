// Evaluates a module folder's definitions. Runs only inside the sandbox process (`evaluate.ts`), which
// Node's permission model already confines; the guards here are a second layer that turns any attempt at
// I/O into a clear ZN-M034 error instead of a raw access-denied failure.

import { existsSync, readdirSync } from "node:fs";
import { registerHooks } from "node:module";
import { basename, join, resolve } from "node:path";
import process from "node:process";
import { pathToFileURL } from "node:url";

import type { ModuleParts } from "./emit.ts";
import { CODES, DefinitionError } from "./errors.ts";
import type { Extension, Model } from "./model.ts";
import type { Module } from "./module.ts";
import type { Security } from "./security.ts";

const SDK_URL = new URL("./index.ts", import.meta.url).href;
const PURE_FIX = "module definitions are pure data: declare fields, filters and rules, and do the work in logic files";

let loading = false;

export function impure(what: string): DefinitionError {
  return new DefinitionError(`${what} is not allowed while module definitions are evaluated`, PURE_FIX, CODES.impure);
}

/**
 * Replace every global that reaches outside the process, or schedules work for later, with one that
 * throws ZN-M034. The replacements are non-writable and non-configurable, so definition code cannot put
 * the originals back, and they are never undone: the sandbox process exits after one evaluation.
 */
export function sealGlobals(): void {
  const deny = (what: string) =>
    // A plain function, so `new WebSocket(...)` reaches the throw too.
    function denied(): never {
      throw impure(what);
    };
  const lock = (target: object, name: string, what: string, asGetter = false): void => {
    const value = deny(what);
    Object.defineProperty(target, name, asGetter ? { get: value, configurable: false } : { value, writable: false, configurable: false });
  };
  for (const name of ["fetch", "WebSocket", "EventSource", "setTimeout", "setInterval", "setImmediate"]) {
    lock(globalThis, name, name);
  }
  for (const name of ["getBuiltinModule", "binding", "_linkedBinding", "dlopen", "loadEnvFile", "chdir", "kill", "abort"]) {
    lock(process, name, `process.${name}`);
  }
  lock(process, "report", "process.report", true);
}

/** Make `process.exit`, `process.reallyExit` and the listener API impossible for definitions to replace. */
export function freezeExit(): void {
  for (const name of ["exit", "reallyExit"]) {
    Object.defineProperty(process, name, { value: Reflect.get(process, name), writable: false, configurable: false });
  }
}

/** Evaluate `module.ts`, every `models/*.ts` and `security.ts` of `dir`. One evaluation at a time. */
export async function loadModule(dir: string): Promise<ModuleParts> {
  if (loading) {
    throw new DefinitionError("loadModule is already evaluating a module in this process", "evaluate one module per sandbox process", CODES.evaluation);
  }
  loading = true;
  const root = resolve(dir);
  // Never removed: definition code may still run (promise callbacks) after loading returns, and the
  // process evaluates nothing else.
  guardImports(root);
  try {
    const modulePath = join(root, "module.ts");
    if (!existsSync(modulePath)) {
      throw new DefinitionError(`${root} has no module.ts`, "create module.ts with `export default defineModule({ ... })`");
    }
    const module = expectKind<Module>(await importDefault(modulePath), "module", "module.ts", "export default defineModule({ ... })");
    const models: Model[] = [];
    const extensions: Extension[] = [];
    const modelsDir = join(root, "models");
    const files = existsSync(modelsDir) ? readdirSync(modelsDir).filter((f) => f.endsWith(".ts") && !f.endsWith(".test.ts")).sort() : [];
    for (const file of files) {
      const definition = await importDefinition(join(modelsDir, file));
      if (definition.kind === "model") {
        expectFile(file, definition.id.slice(definition.id.indexOf(":") + 1), definition.id);
        models.push(definition);
      } else {
        expectFile(file, definition.target.replace(":", "_"), `the extension of ${definition.target}`);
        extensions.push(definition);
      }
    }
    const securityPath = join(root, "security.ts");
    const security = existsSync(securityPath)
      ? expectKind<Security>(await importDefault(securityPath), "security", "security.ts", "export default defineSecurity({ ... })")
      : undefined;
    return { module, models, extensions, security };
  } finally {
    loading = false;
  }
}

async function importModule(path: string): Promise<Record<string, unknown>> {
  return (await import(pathToFileURL(path).href)) as Record<string, unknown>;
}

async function importDefault(path: string): Promise<unknown> {
  return (await importModule(path))["default"];
}

/** A file in `models/` exports exactly one `defineModel` or `extendModel` result. */
async function importDefinition(path: string): Promise<Model | Extension> {
  const exported = Object.values(await importModule(path)).filter(
    (value): value is Model | Extension => isKind(value, "model") || isKind(value, "extension"),
  );
  // The same definition exported under two names is still one definition.
  const found = [...new Set(exported)];
  if (found.length !== 1 || found[0] === undefined) {
    throw new DefinitionError(`models/${basename(path)} exports ${found.length} model definitions`, "export exactly one defineModel or extendModel result per file");
  }
  return found[0];
}

function expectFile(file: string, entity: string, what: string): void {
  if (file !== `${entity}.ts`) {
    throw new DefinitionError(`${what} is defined in models/${file}`, `move it to models/${entity}.ts`);
  }
}

function expectKind<T>(value: unknown, kind: string, file: string, fix: string): T {
  if (!isKind(value, kind)) {
    throw new DefinitionError(`${file} has no default export of a ${kind} definition`, fix);
  }
  return value as T;
}

function isKind(value: unknown, kind: string): boolean {
  return typeof value === "object" && value !== null && (value as { kind?: unknown }).kind === kind;
}

/** Files inside `root` may import only `@znova/sdk` and other files inside `root`. */
function guardImports(root: string): void {
  const rootUrl = pathToFileURL(root).href + "/";
  registerHooks({
    resolve(specifier, context, nextResolve) {
      const parent = context.parentURL;
      if (parent === undefined || !parent.startsWith(rootUrl)) {
        return nextResolve(specifier, context);
      }
      if (specifier === "@znova/sdk") {
        return { url: SDK_URL, shortCircuit: true };
      }
      // Decide on the target itself, before resolving: an import that leaves the folder is refused
      // whether or not the file exists.
      const target = specifier.startsWith(".") ? new URL(specifier, parent).href : undefined;
      if (target === undefined || !target.startsWith(rootUrl)) {
        throw impure(`${parent.slice(rootUrl.length)} importing ${JSON.stringify(specifier)}`);
      }
      const resolved = nextResolve(specifier, context);
      if (!resolved.url.startsWith(rootUrl)) {
        throw impure(`${parent.slice(rootUrl.length)} importing ${JSON.stringify(specifier)}`);
      }
      return resolved;
    },
  });
}
