// Builds a module folder: evaluates its definitions and bundles its logic in the sandbox
// (`sandbox.ts`, `bundle.ts`), numbers the result through `schema.lock.json`, and writes
// `dist/manifest.json`, `dist/logic.js` and the lockfile. Only this process writes. Every logic function
// the manifest names must be exported by the bundle (ZN-M039); the manifest records the bundle's
// SHA-256, so the installer can refuse a bundle that changed after the build.
//
// Fields added to another module's model are numbered per extended model, identified by its owner's
// stable id; that id is read from the owner's lockfile, found beside this module folder or on
// `ZN_MODULE_PATH`. Builds share no state, so several may run at once.
//
// A build of many folders (`buildMany`) evaluates every folder first, then writes them in dependency
// order, so a module's glue and owner ids are read from a dependency built in the same run, never from
// its stale committed `dist/manifest.json` or `schema.lock.json`. Two folders of one module or a cycle is
// ZN-M120, a dependency neither among the folders nor on the module path ZN-M121; both before anything
// is written.

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import process from "node:process";

import { arithmeticWarnings } from "./arithmetic.ts";
import { readBehaviour } from "./behaviour.ts";
import { type Bundle, GLUE_PATH } from "./bundle.ts";
import { keptByDisabled, ownerKey, requireNoDisabledReferences } from "./disabled.ts";
import { type BuildWarning, CODES, DefinitionError } from "./errors.ts";
import { type Decisions, EMPTY_LOCK, type Lockfile, own, parseLock, reconcile } from "./lock.ts";
import { requireDisabledFiles, requireModelFiles } from "./load.ts";
import { requireMailFiles } from "./mail-files.ts";
import { LOGIC_FILE, type ManifestJson } from "./manifest.ts";
import { glue, visibleFields } from "./glue.ts";
import { removeCopy } from "./copy.ts";
import { buildLimits, bundleOf, type Reported, reportsOf, type SandboxResult } from "./sandbox.ts";
import type { DefinitionLimits } from "./snapshot.ts";
import { checkManifest, currentOf, functionReferences, type LogicResult, numberTemplate, readLogic, readTemplate, type Template } from "./template.ts";

export interface BuildOptions {
  /** The module folder (holds `module.ts`). */
  readonly dir: string;
  readonly decisions?: Decisions;
  /** Fail instead of changing `schema.lock.json` (CI). */
  readonly frozen?: boolean;
  /** Folders holding other modules; default: the module's parent folder, then `ZN_MODULE_PATH`. */
  readonly modulePath?: readonly string[];
  /** Limits on each definition; default: `ZN_BUILD_DEFINITION_DEPTH` / `ZN_BUILD_DEFINITION_NODES`, then 64 and 100,000. */
  readonly definitionLimits?: Partial<DefinitionLimits>;
  /** For tests: another parser script for the check of the module files (`shadow.ts`). */
  readonly parser?: string;
}

export interface BuildResult {
  readonly manifest: ManifestJson;
  readonly lock: Lockfile;
  readonly notes: readonly string[];
  /** Advisory findings (ZN-M111): they change neither the manifest nor the exit status. */
  readonly warnings: readonly BuildWarning[];
  readonly manifestPath: string;
  readonly lockPath: string;
  readonly lockChanged: boolean;
  /** `dist/logic.js`, when the module has logic. */
  readonly logicPath: string | undefined;
}

type OwnerKey = { readonly module: string; readonly model: number };
/** The folder of each module built in the run, by module name: read before any copy on a module path. */
type Given = ReadonlyMap<string, string>;

export interface BuildManyOptions extends Omit<BuildOptions, "dir"> {
  /** The module folders; each is written after the folders of the modules it depends on. */
  readonly dirs: readonly string[];
  /** Called with each result as soon as its files are written, in the order they are written. */
  readonly onBuilt?: (result: BuildResult) => void;
}

export async function build(options: BuildOptions): Promise<BuildResult> {
  const { dir, ...rest } = options;
  const [result] = await buildMany({ ...rest, dirs: [dir] });
  // buildMany returns one result per folder; the check is for noUncheckedIndexedAccess and never fires.
  if (result === undefined) throw new DefinitionError(`the build of ${dir} wrote nothing`, undefined, CODES.evaluation);
  return result;
}

/** One evaluated folder of a build, waiting for its dependencies to be written. */
interface Pending {
  readonly dir: string;
  readonly modulePath: readonly string[];
  readonly reported: Reported;
  readonly template: Template;
}

/** Writes one evaluated folder, whose dependencies in the same run are written already. */
function finish(pending: Pending, decisions: Decisions, frozen: boolean, given: Given): BuildResult {
  const { dir, modulePath, template } = pending;
  const evaluated = bundleOf(pending.reported, (reported) => glueOf(dir, reported, modulePath, given));
  const logic = sameBundle(readLogic(evaluated.logic), evaluated.bundle);
  // The parent is the trust boundary: the files must exist in the real folder, not only in the copy.
  requireDisabledFiles(dir, template.name, template.disabled);
  requireModelFiles(dir, template);
  requireMailFiles(dir, template.name, template.json.mails ?? []);
  const lockPath = join(dir, "schema.lock.json");
  const before = existsSync(lockPath) ? readFileSync(lockPath, "utf8") : undefined;
  const owners = ownerKeys(
    dir,
    template.extensions.map((e) => e.target),
    modulePath,
    given,
  );
  const previous = before === undefined ? EMPTY_LOCK : parseLock(before, lockPath);
  const current = currentOf(template, owners);
  // What disabled files defined keeps its lockfile entries unchanged: not retired, not renumbered. A
  // disabled extension is matched through its owner's stable key, so an owner rename is followed.
  const ids = template.disabled.length === 0 ? new Map<string, string>() : ownerIds(dir, previous, modulePath, given);
  const kept = keptByDisabled(previous, template.name, template.disabled, current, ids);
  const { lock, notes } = reconcile(previous, { models: [...current.models, ...kept.models], extensions: [...current.extensions, ...kept.extensions] }, decisions);
  const lockText = toJson(lock);
  const lockChanged = lockText !== before;
  if (lockChanged && frozen) {
    throw new DefinitionError(
      `schema.lock.json of ${template.name} is out of date${notes.length > 0 ? `: ${notes.join("; ")}` : ""}`,
      "run the build without --frozen and commit schema.lock.json",
      CODES.lockStale,
    );
  }
  const numbered = numberTemplate(template, lock, owners);
  // Paths through a dependency's relations reach a disabled extension's field too: read their manifests.
  const dependencies = template.disabled.length === 0 ? [] : dependencyManifests(dir, template.depends, modulePath, given);
  requireNoDisabledReferences(numbered, template.disabled, kept, dependencies);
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
  return { manifest, lock, notes, warnings: arithmeticWarnings(manifest, evaluated.hints), manifestPath, lockPath, lockChanged, logicPath: logic === undefined ? undefined : logicPath };
}

function defaultModulePath(dir: string): string[] {
  const extra = (process.env["ZN_MODULE_PATH"] ?? "").split(":").filter((p) => p !== "");
  return [dirname(dir), ...extra];
}

/**
 * The owner key of each extended model, from its owner module's committed lockfile. Every folder on the
 * module path is searched (relative entries are taken from the module folder, not the working directory),
 * after the owner's folder when it is built in the same run (`given`);
 * when several hold the owner they must agree on the model's id, so a stale copy cannot shadow the real one.
 */
function ownerKeys(dir: string, targets: readonly string[], modulePath: readonly string[], given: Given): Map<string, OwnerKey> {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  const locks = new Map<string, { path: string; lock: Lockfile }[]>();
  const keys = new Map<string, OwnerKey>();
  for (const target of targets) {
    const module = target.slice(0, target.indexOf(":"));
    let found = locks.get(module);
    if (found === undefined) {
      const paths = copiesOf(module, "schema.lock.json", folders, given);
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
 * The generated glue of what the sandbox reported (checked here: template and behaviour are untrusted),
 * its shapes resolved against the module's own template and its dependencies' built manifests.
 */
function glueOf(dir: string, reported: SandboxResult, modulePath: readonly string[], given: Given): string {
  const behaviour = readBehaviour(reported.behaviour);
  if (behaviour.entries.length === 0) return "";
  const template = readTemplate(reported.template);
  return glue(template.json, behaviour, visibleFields(template.json, dependencyManifests(dir, template.depends, modulePath, given)));
}

/**
 * The built `dist/manifest.json` of each module in `depends`: the one this run wrote when the module is
 * built in it (`given`), else the first copy found on the module path. A copy on the module path that
 * differs from what this run wrote is refused (ZN-M120): a stale copy beside the dependent is what the
 * engine and the installer would read there.
 */
function dependencyManifests(dir: string, depends: readonly string[], modulePath: readonly string[], given: Given): ManifestJson[] {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  return depends.map((name) => {
    const [path, ...others] = copiesOf(name, join("dist", "manifest.json"), folders, given);
    if (path === undefined) {
      throw new DefinitionError(`no dist/manifest.json for module ${name} in ${folders.join(", ")}`, `build ${name} first: its fields type the paths this module's model files use`, CODES.ownerUnknown);
    }
    const text = readFileSync(path, "utf8");
    const stale = given.has(name) ? others.find((other) => readFileSync(other, "utf8") !== text) : undefined;
    if (stale !== undefined) {
      throw new DefinitionError(
        `module ${name} is built in this run at ${path}, but the module path of ${dir} also holds ${stale}, which differs from it`,
        `remove the stale copy, or build it too (zn-build <its folder> ...)`,
        CODES.buildOrder,
      );
    }
    return JSON.parse(text) as ManifestJson;
  });
}

/** The bundle text before the generated glue (the sandbox evaluated a stand-in of it). */
function beforeGlue(text: string, files: readonly { readonly path: string; readonly line: number }[]): string {
  const at = files.find((f) => f.path === GLUE_PATH)?.line;
  if (at === undefined) return text;
  let offset = 0;
  for (let line = 1; line < at; line += 1) offset = text.indexOf("\n", offset) + 1;
  return text.slice(0, offset);
}

/**
 * The sandbox's logic report, accepted only when its text and files are exactly the bundle this process
 * built from the same copy (up to the glue, whose real text only this process writes): module code in
 * the sandbox can shape what it reports, so the text written to `dist/logic.js` always comes from the
 * files and the checked behaviour, and only the exports come from the evaluation.
 */
function sameBundle(reported: LogicResult | undefined, own: Bundle | undefined): LogicResult | undefined {
  const same =
    reported === undefined
      ? own === undefined
      : own !== undefined && beforeGlue(reported.text, reported.files) === beforeGlue(own.text, own.files) && JSON.stringify(reported.files) === JSON.stringify(own.files);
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
 * in `ownerKeys`, the owner's folder first when it is built in the same run (`given`).
 */
function ownerIds(dir: string, lock: Lockfile, modulePath: readonly string[], given: Given): Map<string, string> {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  const ids = new Map<string, string>();
  for (const ext of lock.extensions) {
    const paths = copiesOf(ext.module, "schema.lock.json", folders, given);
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

// ── Many folders in one build, in dependency order ──

/**
 * Build every folder of `options.dirs`: each is evaluated in the sandbox first (an evaluation reads
 * nothing outside its folder), then they are ordered by the `depends` they reported and written one by
 * one, each after the folders of the modules it depends on (otherwise in the order given), so glue and
 * owner ids come from what this run wrote. Refused before anything is written: a folder given twice or
 * two folders of one module, a cycle among them (ZN-M120), a dependency neither among them nor on the
 * module path (ZN-M121). `--rename` and `--retire` name one module's keys, so they take one folder.
 */
export async function buildMany(options: BuildManyOptions): Promise<BuildResult[]> {
  const decisions = options.decisions ?? { renames: new Map(), retires: new Set() };
  const decided = decisions.renames.size > 0 || decisions.retires.size > 0;
  if (options.frozen === true && decided) {
    throw new DefinitionError("--rename and --retire change the lockfile and cannot be combined with --frozen", undefined, CODES.badDecision);
  }
  if (options.dirs.length > 1 && decided) {
    throw new DefinitionError(`--rename and --retire apply to one module folder; got ${String(options.dirs.length)}`, "build the module they name alone", CODES.badDecision);
  }
  const dirs = options.dirs.map((d) => realpathSync(resolve(d)));
  const twice = dirs.find((d, i) => dirs.indexOf(d) !== i);
  if (twice !== undefined) throw new DefinitionError(`the module folder ${twice} is given twice`, "give each module folder once", CODES.buildOrder);
  const limits = buildLimits(options.definitionLimits);
  const bounds = options.parser === undefined ? {} : { parser: options.parser };
  const reports = await reportsOf(dirs, limits, bounds);
  try {
    const pending = dirs.map((dir, i): Pending => {
      const reported = reports[i];
      if (reported === undefined) throw new DefinitionError(`evaluating ${dir} reported nothing`, undefined, CODES.evaluation);
      return { dir, modulePath: options.modulePath ?? defaultModulePath(dir), reported, template: readTemplate(reported.template) };
    });
    const given: Given = new Map(pending.map((p) => [p.template.name, p.dir]));
    const results: BuildResult[] = [];
    for (const next of buildOrder(pending)) {
      const result = finish(next, decisions, options.frozen === true, given);
      options.onBuilt?.(result);
      results.push(result);
    }
    return results;
  } finally {
    for (const reported of reports) removeCopy(reported.copy);
  }
}

/**
 * `pending` with every module after the modules it depends on, otherwise in the given order: a depth-first
 * walk of each module's `depends` in declared order. Refuses two folders of one module and a cycle
 * (ZN-M120, naming the cycle), and a dependency neither among them nor on the module path (ZN-M121).
 */
function buildOrder(pending: readonly Pending[]): Pending[] {
  const byName = new Map<string, Pending>();
  for (const p of pending) {
    const other = byName.get(p.template.name);
    if (other !== undefined) {
      throw new DefinitionError(`${other.dir} and ${p.dir} are both module ${p.template.name}`, "give one folder of each module", CODES.buildOrder);
    }
    byName.set(p.template.name, p);
  }
  for (const p of pending) {
    for (const name of p.template.depends) {
      if (byName.has(name) || onModulePath(p.dir, name, p.modulePath)) continue;
      const folders = [...new Set(p.modulePath.map((f) => resolve(p.dir, f)))];
      throw new DefinitionError(
        `module ${p.template.name} depends on ${name}, which is neither among the folders being built nor built on the module path (looked for ${name}/dist/manifest.json and ${name}/schema.lock.json in ${folders.join(", ")})`,
        `build ${name} in the same run (zn-build <${name}-dir> <${p.template.name}-dir>), or name the folder that holds it with --module-path`,
        CODES.dependencyMissing,
      );
    }
  }
  const order: Pending[] = [];
  const done = new Set<string>();
  // The path of the walk, in order for the message and as a set for the test.
  const walking: string[] = [];
  const onWalk = new Set<string>();
  const visit = (p: Pending): void => {
    const name = p.template.name;
    if (done.has(name)) return;
    if (onWalk.has(name)) {
      throw new DefinitionError(`the modules being built depend on each other in a cycle: ${[...walking.slice(walking.indexOf(name)), name].join(" -> ")}`, "remove one of these depends", CODES.buildOrder);
    }
    walking.push(name);
    onWalk.add(name);
    for (const dep of p.template.depends) {
      const next = byName.get(dep);
      if (next !== undefined) visit(next);
    }
    walking.pop();
    onWalk.delete(name);
    done.add(name);
    order.push(p);
  };
  for (const p of pending) visit(p);
  return order;
}

/** Whether a folder on the module path holds module `name` built: its `dist/manifest.json` or its `schema.lock.json`. */
function onModulePath(dir: string, name: string, modulePath: readonly string[]): boolean {
  return modulePath.some((f) => {
    const folder = join(resolve(dir, f), name);
    return existsSync(join(folder, "dist", "manifest.json")) || existsSync(join(folder, "schema.lock.json"));
  });
}

/**
 * The real paths of `file` (relative to a module folder) of module `name`: in its folder built in this
 * run first (`given`), then in each of `folders` (the module path), each path once.
 */
function copiesOf(name: string, file: string, folders: readonly string[], given: Given): string[] {
  const own = given.get(name);
  const candidates = [...(own === undefined ? [] : [join(own, file)]), ...folders.map((f) => join(f, name, file))];
  return [...new Set(candidates.filter((p) => existsSync(p)).map((p) => realpathSync(p)))];
}
