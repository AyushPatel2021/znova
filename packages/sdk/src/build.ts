// Builds a module folder: evaluates its definitions and bundles its logic in the sandbox
// (`sandbox.ts`, `bundle.ts`), numbers the result through `schema.lock.json`, and writes
// `dist/manifest.json`, `dist/logic.js` and the lockfile. Only this process writes. Every logic function
// the manifest names must be exported by the bundle (ZN-M039); the manifest records the bundle's
// SHA-256, so the installer can refuse a bundle that changed after the build.
//
// Fields added to another module's model are numbered per extended model, identified by its owner's
// stable id; that id is read from the owner's lockfile, found beside this module folder or on
// `ZN_MODULE_PATH`. Builds share no state, so several may run at once.

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import process from "node:process";

import type { Bundle } from "./bundle.ts";
import { keptByDisabled, ownerKey, requireNoDisabledReferences } from "./disabled.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { type Decisions, EMPTY_LOCK, type Lockfile, own, parseLock, reconcile } from "./lock.ts";
import { requireDisabledFiles, requireModelFiles } from "./load.ts";
import { LOGIC_FILE, type ManifestJson } from "./manifest.ts";
import { evaluateInSandbox } from "./sandbox.ts";
import { checkManifest, currentOf, functionReferences, type LogicResult, numberTemplate, readLogic, readTemplate } from "./template.ts";

export interface BuildOptions {
  /** The module folder (holds `module.ts`). */
  readonly dir: string;
  readonly decisions?: Decisions;
  /** Fail instead of changing `schema.lock.json` (CI). */
  readonly frozen?: boolean;
  /** Folders holding other modules; default: the module's parent folder, then `ZN_MODULE_PATH`. */
  readonly modulePath?: readonly string[];
}

export interface BuildResult {
  readonly manifest: ManifestJson;
  readonly lock: Lockfile;
  readonly notes: readonly string[];
  readonly manifestPath: string;
  readonly lockPath: string;
  readonly lockChanged: boolean;
  /** `dist/logic.js`, when the module has logic. */
  readonly logicPath: string | undefined;
}

type OwnerKey = { readonly module: string; readonly model: number };

export async function build(options: BuildOptions): Promise<BuildResult> {
  const dir = realpathSync(resolve(options.dir));
  const decisions = options.decisions ?? { renames: new Map(), retires: new Set() };
  if (options.frozen === true && (decisions.renames.size > 0 || decisions.retires.size > 0)) {
    throw new DefinitionError("--rename and --retire change the lockfile and cannot be combined with --frozen", undefined, CODES.badDecision);
  }
  const evaluated = await evaluateInSandbox(dir);
  const template = readTemplate(evaluated.template);
  const logic = sameBundle(readLogic(evaluated.logic), evaluated.bundle);
  // The parent is the trust boundary: the files must exist in the real folder, not only in the copy.
  requireDisabledFiles(dir, template.name, template.disabled);
  requireModelFiles(dir, template);
  const lockPath = join(dir, "schema.lock.json");
  const before = existsSync(lockPath) ? readFileSync(lockPath, "utf8") : undefined;
  const modulePath = options.modulePath ?? defaultModulePath(dir);
  const owners = ownerKeys(
    dir,
    template.extensions.map((e) => e.target),
    modulePath,
  );
  const previous = before === undefined ? EMPTY_LOCK : parseLock(before, lockPath);
  const current = currentOf(template, owners);
  // What disabled files defined keeps its lockfile entries unchanged: not retired, not renumbered. A
  // disabled extension is matched through its owner's stable key, so an owner rename is followed.
  const ids = template.disabled.length === 0 ? new Map<string, string>() : ownerIds(dir, previous, modulePath);
  const kept = keptByDisabled(previous, template.name, template.disabled, current, ids);
  const { lock, notes } = reconcile(previous, { models: [...current.models, ...kept.models], extensions: [...current.extensions, ...kept.extensions] }, decisions);
  const lockText = toJson(lock);
  const lockChanged = lockText !== before;
  if (lockChanged && options.frozen === true) {
    throw new DefinitionError(
      `schema.lock.json of ${template.name} is out of date${notes.length > 0 ? `: ${notes.join("; ")}` : ""}`,
      "run the build without --frozen and commit schema.lock.json",
      CODES.lockStale,
    );
  }
  const numbered = numberTemplate(template, lock, owners);
  requireNoDisabledReferences(numbered, template.disabled, kept);
  requireExports(numbered, logic);
  const manifest: ManifestJson =
    logic === undefined
      ? numbered
      : {
          ...numbered,
          logic: { file: LOGIC_FILE, sha256: sha256(logic.text), exports: [...logic.exports], files: logic.files.map((f) => ({ path: f.path, line: f.line })) },
        };
  checkManifest(manifest);
  const manifestPath = join(dir, "dist", "manifest.json");
  const logicPath = join(dir, LOGIC_FILE);
  mkdirSync(join(dir, "dist"), { recursive: true });
  writeFileSync(manifestPath, toJson(manifest));
  if (logic === undefined) rmSync(logicPath, { recursive: true, force: true });
  else writeFileSync(logicPath, logic.text);
  if (lockChanged) writeFileSync(lockPath, lockText);
  return { manifest, lock, notes, manifestPath, lockPath, lockChanged, logicPath: logic === undefined ? undefined : logicPath };
}

function defaultModulePath(dir: string): string[] {
  const extra = (process.env["ZN_MODULE_PATH"] ?? "").split(":").filter((p) => p !== "");
  return [dirname(dir), ...extra];
}

/**
 * The owner key of each extended model, from its owner module's committed lockfile. Every folder on the
 * module path is searched (relative entries are taken from the module folder, not the working directory);
 * when several hold the owner they must agree on the model's id, so a stale copy cannot shadow the real one.
 */
function ownerKeys(dir: string, targets: readonly string[], modulePath: readonly string[]): Map<string, OwnerKey> {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  const locks = new Map<string, { path: string; lock: Lockfile }[]>();
  const keys = new Map<string, OwnerKey>();
  for (const target of targets) {
    const module = target.slice(0, target.indexOf(":"));
    let found = locks.get(module);
    if (found === undefined) {
      const paths = [...new Set(folders.map((f) => join(f, module, "schema.lock.json")).filter((p) => existsSync(p)).map((p) => realpathSync(p)))];
      if (paths.length === 0) {
        throw new DefinitionError(
          `no schema.lock.json for module ${module} in ${folders.join(", ")}`,
          `build ${module} first, or name the folder that holds it with --module-path`,
          CODES.ownerUnknown,
        );
      }
      found = paths.map((path) => ({ path, lock: parseLock(readFileSync(path, "utf8"), path) }));
      locks.set(module, found);
    }
    const ids = found.map(({ path, lock }) => ({ path, id: own(lock.models, target)?.id }));
    const first = ids[0];
    if (first === undefined || first.id === undefined) {
      const known = Object.keys(found[0]?.lock.models ?? {});
      throw new DefinitionError(`${target} is not a model in ${first?.path ?? module}`, `extend one of ${known.join(", ") || "(none)"}`, CODES.ownerUnknown);
    }
    if (ids.some((entry) => entry.id !== first.id)) {
      throw new DefinitionError(
        `the module path holds disagreeing lockfiles for ${module}: ${ids.map((e) => `${e.path} gives ${target} id ${String(e.id ?? "none")}`).join("; ")}`,
        "keep one copy of each module on the module path",
        CODES.ownerUnknown,
      );
    }
    keys.set(target, { module, model: first.id });
  }
  return keys;
}

/** Two-space JSON with a final newline: stable, diff-friendly output. */
export function toJson(value: unknown): string {
  return `${JSON.stringify(value, null, 2)}\n`;
}

/**
 * The sandbox's logic report, accepted only when its text and files are exactly the bundle this process
 * built from the same copy: module code in the sandbox can shape what it reports, so the text written
 * to `dist/logic.js` always comes from the files, and only the exports come from the evaluation.
 */
function sameBundle(reported: LogicResult | undefined, own: Bundle | undefined): LogicResult | undefined {
  const same =
    reported === undefined
      ? own === undefined
      : own !== undefined && reported.text === own.text && JSON.stringify(reported.files) === JSON.stringify(own.files);
  if (!same) {
    throw new DefinitionError("the sandbox reported a logic bundle that differs from the files in logic/", "a definition changed what the build reports; remove the code that does it", CODES.evaluation);
  }
  return reported === undefined || own === undefined ? undefined : { text: own.text, files: own.files, exports: reported.exports };
}

/** SHA-256 of the bundle's UTF-8 bytes, as the manifest records it. */
export function sha256(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

/** Every logic function the manifest names must be one the bundle exports. */
function requireExports(manifest: ManifestJson, logic: LogicResult | undefined): void {
  const exported = new Set(logic?.exports ?? []);
  const missing = functionReferences(manifest).filter((r) => !exported.has(r.name));
  if (missing.length === 0) return;
  const list = missing.map((r) => `${r.name} (${r.where})`).join(", ");
  const off = (manifest.module.disabled ?? []).filter((p) => p.startsWith("logic/"));
  const reenable = off.length === 0 ? "" : `, or take their file off disabled in module.ts (now: ${off.join(", ")})`;
  throw new DefinitionError(
    logic === undefined ? `${manifest.module.name} names logic functions but has no logic/*.ts files: ${list}` : `the logic of ${manifest.module.name} does not export ${list}`,
    (logic === undefined ? "export them from files in logic/" : `export them from a file in logic/; exported now: ${logic.exports.join(", ") || "(none)"}`) + reenable,
    CODES.notExported,
  );
}

/**
 * The current id of every model the lockfile's extensions extend, keyed by `ownerKey`, read from the
 * owners' lockfiles on the module path. An owner whose lockfile is not found, or that no longer has the
 * model, is left out (the lockfile's own `target` is used then); copies that disagree are refused like
 * in `ownerKeys`.
 */
function ownerIds(dir: string, lock: Lockfile, modulePath: readonly string[]): Map<string, string> {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  const ids = new Map<string, string>();
  for (const ext of lock.extensions) {
    const paths = [...new Set(folders.map((f) => join(f, ext.module, "schema.lock.json")).filter((p) => existsSync(p)).map((p) => realpathSync(p)))];
    const names = paths.map((path) => {
      const owner = parseLock(readFileSync(path, "utf8"), path);
      return { path, id: Object.entries(owner.models).find(([, m]) => m.id === ext.model)?.[0] };
    });
    const first = names[0];
    if (first?.id === undefined) continue;
    if (names.some((n) => n.id !== first.id)) {
      throw new DefinitionError(
        `the module path holds disagreeing lockfiles for ${ext.module}: ${names.map((n) => `${n.path} names model ${String(ext.model)} ${n.id ?? "(none)"}`).join("; ")}`,
        "keep one copy of each module on the module path",
        CODES.ownerUnknown,
      );
    }
    ids.set(ownerKey(ext.module, ext.model), first.id);
  }
  return ids;
}
