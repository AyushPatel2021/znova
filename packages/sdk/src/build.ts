// Builds a module folder: evaluates its definitions and bundles its logic in the sandbox
// (`sandbox.ts`, `bundle.ts`), numbers the result through `schema.lock.json`, and writes
// `dist/manifest.json`, `dist/logic.js`, `dist/generators.json` (its volume generators, outside the manifest and
// the bundle, decisions 7.26 part 5), `dist/sources.json` (where each declaration was written, outside the manifest,
// `sources.ts`), `dist/NOTICE` (the licence notice of the SDK code in the bundle, `notice.ts`) and the lockfile. Only
// this process writes. Every logic function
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
import { existsSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join, resolve, sep } from "node:path";
import process from "node:process";

import { arithmeticWarnings } from "./arithmetic.ts";
import { readBehaviour } from "./behaviour.ts";
import { type Bundle, GLUE_PATH } from "./bundle.ts";
import { compileFolder } from "./compile-cache.ts";
import { keptByDisabled, ownerKey, requireNoDisabledReferences } from "./disabled.ts";
import { type BuildWarning, CODES, DefinitionError } from "./errors.ts";
import { type Decisions, EMPTY_LOCK, type Lockfile, own, parseLock, reconcile } from "./lock.ts";
import { requireDisabledFiles, requireGeneratorFiles, requireModelFiles } from "./load.ts";
import { GENERATORS_FILE, readGenerators } from "./generator.ts";
import { requireMailFiles } from "./mail-files.ts";
import { requireReportFiles, withTemplateFiles } from "./template-files.ts";
import { withViews } from "./view-files.ts";
import { closeViewParser, type ViewParseCaps } from "./view-parse.ts";
import { LOGIC_FILE, type ManifestJson } from "./manifest.ts";
import { currencyOf, glue, mayReadCurrency, visibleFields, withCurrencyDepends, uniqueFields } from "./glue.ts";
import { removeCopy } from "./copy.ts";
import { holdsSdkCode, NOTICE_FILE, noticeText } from "./notice.ts";
import { checkOutputs, type Output, writeOutputs } from "./outputs.ts";
import { checkSources, SOURCES_FILE, sourcesJson, sourcesOf } from "./sources.ts";
import { buildLimits, bundleOf, type ReportBounds, type Reported, reportsOf, type SandboxResult } from "./sandbox.ts";
import { CHECK_ANSWER_BYTES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_FILE_MS, CHECK_MB_MS, CHECK_MEMORY_MB, CHECK_MS, CHECK_REQUEST_MS, COPY_BYTES, RESULT_BYTES, SANDBOX_HEAP_MB, SANDBOX_MS, SANDBOXES, VIEW_HEAP_MB, VIEW_MS, wholeSetting } from "./settings.ts";
import type { DefinitionLimits } from "./snapshot.ts";
import { cacheUsable, ownHash, pruneStamps, readStamp, removeStamp, type Stamp, STAMP_FORMAT, sha256Hex, toolsHash, treeHash, writeStamp } from "./stamp.ts";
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
  /**
   * The build cache folder (`stamp.ts`): a module whose inputs are all as at its last build there, and
   * whose files are what that build wrote, is not built again. Default: none, every module is built
   * (zn-build passes `ZN_BUILD_CACHE`, `settings.ts`).
   */
  readonly cache?: string;
  /** Build every module even when the cache holds its inputs; the cache is still written. */
  readonly rebuild?: boolean;
  /** Most sandboxes at once; default `ZN_BUILD_SANDBOXES`. */
  readonly sandboxes?: number;
  /** The parser batches; default `ZN_BUILD_CHECK_BATCH_BYTES` and `ZN_BUILD_CHECK_BATCH_FOLDERS`. */
  readonly checkBatchBytes?: number;
  readonly checkBatchFolders?: number;
  /** The parser's time per folder and per compiler request (ms); default `ZN_BUILD_CHECK_MS` and `ZN_BUILD_CHECK_REQUEST_MS`. */
  readonly checkMs?: number;
  readonly checkRequestMs?: number;
  /** The memory the parser and its compiler may use, each (MiB); default `ZN_BUILD_CHECK_MEMORY_MB`. */
  readonly checkMemoryMb?: number;
  /** The time each source file and each MB of source add to the parser's bounds (ms); default `ZN_BUILD_CHECK_FILE_MS` and `ZN_BUILD_CHECK_MB_MS`. */
  readonly checkFileMs?: number;
  readonly checkMbMs?: number;
  /** The base of the parser's answer per folder (bytes); default `ZN_BUILD_CHECK_ANSWER_BYTES`. */
  readonly checkAnswerBytes?: number;
  /** Bytes of definitions one module folder may hold; default `ZN_BUILD_COPY_BYTES` (`data/` and `demo/` do not count). */
  readonly copyBytes?: number;
  /** One sandbox's time (ms), heap (MiB) and result (bytes); default `ZN_BUILD_SANDBOX_MS`, `_SANDBOX_HEAP_MB`, `_RESULT_BYTES`. */
  readonly sandboxMs?: number;
  readonly sandboxHeapMb?: number;
  readonly resultBytes?: number;
  /** The parse of each view file: its time (ms) and its worker's heap (MiB); default `ZN_BUILD_VIEW_MS` and `ZN_BUILD_VIEW_HEAP_MB`. */
  readonly viewMs?: number;
  readonly viewHeapMb?: number;
  /** Called with each problem of the cache (ZN-M123, a warning): the build goes on and builds the module. */
  readonly onWarning?: (warning: BuildWarning) => void;
  /**
   * The build cache folder whose `compile/` folder holds Node's compile cache of the SDK sources
   * (`compile-cache.ts`; it changes no output, only how fast the parser and the sandboxes start); `null`:
   * none. Default: `cache`, when the build cache's check passes it (decisions 4 "The compile cache"); none
   * without one, like the build cache. The same folder as `cache` is checked once, with one warning.
   */
  readonly compileCache?: string | null;
}

export interface BuildResult {
  readonly manifest: ManifestJson;
  readonly lock: Lockfile;
  readonly notes: readonly string[];
  /** Advisory findings (ZN-M111, ZN-M227): they change neither the manifest nor the exit status. */
  readonly warnings: readonly BuildWarning[];
  readonly manifestPath: string;
  readonly lockPath: string;
  readonly lockChanged: boolean;
  /** `dist/logic.js`, when the module has logic. */
  readonly logicPath: string | undefined;
  /** `dist/generators.json`, when the module has volume generators (`generators/*.ts`). */
  readonly generatorsPath: string | undefined;
  /**
   * The module was not built: its inputs were those of its last build and its files are what that build
   * wrote (`stamp.ts`); `notes` and `warnings` are that build's.
   */
  readonly reused: boolean;
  /** `dist/sources.json`, when a declaration of the manifest has a source position (`sources.ts`). */
  readonly sourcesPath: string | undefined;
  /** `dist/NOTICE`, when the bundle holds SDK code (`notice.ts`). */
  readonly noticePath: string | undefined;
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

/** What {@link finish} wrote, for the build cache: the texts of the files and whether it read its dependencies' manifests. */
interface Finished {
  readonly result: BuildResult;
  readonly manifestText: string;
  readonly logicText: string | undefined;
  readonly generatorsText: string | undefined;
  readonly sourcesText: string | undefined;
  readonly notice: string | undefined;
  readonly lockText: string;
  /** Whether `dependencyManifests` ran, whose check of copies on the module path a reused module repeats. */
  readonly readManifests: boolean;
}

/** Writes one evaluated folder, whose dependencies in the same run are written already. */
function finish(pending: Pending, decisions: Decisions, frozen: boolean, given: Given, views: ViewParseCaps): Finished {
  const { dir, modulePath, template } = pending;
  let readManifests = false;
  const manifestsOf: typeof dependencyManifests = (...args) => {
    readManifests = true;
    return dependencyManifests(...args);
  };
  const evaluated = bundleOf(pending.reported, (reported) => glueOf(dir, reported, modulePath, given, manifestsOf));
  const logic = sameBundle(readLogic(evaluated.logic), evaluated.bundle);
  // The parent is the trust boundary: the files must exist in the real folder, not only in the copy.
  requireDisabledFiles(dir, template.name, template.disabled);
  requireModelFiles(dir, template);
  requireMailFiles(dir, template.name, template.json.mails ?? []);
  requireReportFiles(dir, template.name, template.json.reports ?? []);
  // Read back from what the sandbox reported, which module code shapes: checked again, and every file of the real
  // folder's generators/ must be among them.
  const generators = readGenerators(pending.reported.generators, template.name, new Set(template.models.map((m) => m.id)), new Set(template.extensions.map((e) => e.target)));
  requireGeneratorFiles(dir, generators);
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
  // The template files' texts and the views come from the real folder, never from the sandbox.
  const viewWarnings: BuildWarning[] = [];
  const viewed = withViews(dir, withTemplateFiles(dir, numberTemplate(template, lock, owners)), views, viewWarnings);
  // The dependencies' manifests, read once and only when needed: a formula that cuts to the currency or sums rows may
  // depend on currencies too, found through them, and paths through a dependency's relations reach a disabled
  // extension's field.
  const currencies = mayReadCurrency(viewed);
  const dependencies = currencies || template.disabled.length > 0 ? manifestsOf(dir, template.depends, modulePath, given) : [];
  const numbered = currencies ? withCurrencyDepends(viewed, dependencies) : viewed;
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
  // Where each declaration was written, joined to the finished manifest and checked against its own schema.
  const table = sourcesOf(manifest, pending.reported.positions);
  const sourcesText = table.at.length === 0 ? undefined : sourcesJson(table);
  if (sourcesText !== undefined) checkSources(sourcesText);
  const manifestPath = join(dir, "dist", "manifest.json");
  const logicPath = join(dir, LOGIC_FILE);
  const generatorsPath = join(dir, GENERATORS_FILE);
  const manifestText = toJson(manifest);
  const generatorsText = generators.length === 0 ? undefined : toJson(generators);
  const notice = logic !== undefined && holdsSdkCode(logic.files) ? noticeText() : undefined;
  // Each output whole, into real folders only: what is written, then the manifest, then what is gone (outputs.ts).
  writeOutputs(dir, [
    generatorsText === undefined ? { path: GENERATORS_FILE, kind: "keep" } : { path: GENERATORS_FILE, kind: "write", text: generatorsText },
    notice === undefined ? { path: NOTICE_FILE, kind: "keep" } : { path: NOTICE_FILE, kind: "write", text: notice },
    logic === undefined ? { path: LOGIC_FILE, kind: "keep" } : { path: LOGIC_FILE, kind: "write", text: logic.text },
    sourcesText === undefined ? { path: SOURCES_FILE, kind: "keep" } : { path: SOURCES_FILE, kind: "write", text: sourcesText },
    lockChanged ? { path: LOCK_FILE, kind: "write", text: lockText } : { path: LOCK_FILE, kind: "keep" },
    { path: MANIFEST_FILE, kind: "write", text: manifestText },
    ...(generatorsText === undefined ? [{ path: GENERATORS_FILE, kind: "remove" } as const] : []),
    ...(logic === undefined ? [{ path: LOGIC_FILE, kind: "remove" } as const] : []),
    ...(sourcesText === undefined ? [{ path: SOURCES_FILE, kind: "remove" } as const] : []),
    ...(notice === undefined ? [{ path: NOTICE_FILE, kind: "remove" } as const] : []),
  ]);
  const result: BuildResult = {
    manifest,
    lock,
    notes,
    warnings: [...arithmeticWarnings(manifest, evaluated.hints), ...viewWarnings],
    manifestPath,
    lockPath,
    lockChanged,
    logicPath: logic === undefined ? undefined : logicPath,
    generatorsPath: generatorsText === undefined ? undefined : generatorsPath,
    reused: false,
    sourcesPath: sourcesText === undefined ? undefined : join(dir, SOURCES_FILE),
    noticePath: notice === undefined ? undefined : join(dir, NOTICE_FILE),
  };
  return { result, manifestText, logicText: logic?.text, generatorsText, sourcesText, notice, lockText, readManifests };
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
function glueOf(dir: string, reported: SandboxResult, modulePath: readonly string[], given: Given, manifests: typeof dependencyManifests): string {
  const behaviour = readBehaviour(reported.behaviour);
  if (behaviour.entries.length === 0) return "";
  const template = readTemplate(reported.template);
  const depends = manifests(dir, template.depends, modulePath, given);
  return glue(template.json, behaviour, visibleFields(template.json, depends), currencyOf([...depends, template.json]), uniqueFields([...depends, template.json]));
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
 *
 * With a cache (`options.cache`, `stamp.ts`), a folder is reused instead of evaluated when its inputs are
 * those of its last build (its folder, the tools, and the manifests and lockfiles of the modules it reads)
 * and its files are what that build wrote, and every module of the run it reads is reused too; a module
 * built in the run makes every module that reads it built as well. Reused modules are ordered by their
 * last build's depends and reported like built ones (`BuildResult.reused`).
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
  // Every folder's outputs are where zn-build may write them (ZN-E525), before any is evaluated, reused or written;
  // each write checks again (outputs.ts).
  for (const dir of dirs) checkOutputs(dir, OUTPUT_PATHS);
  const limits = buildLimits(options.definitionLimits);
  let bounds: ReportBounds = {
    ...(options.parser === undefined ? {} : { parser: options.parser }),
    sandboxes: wholeSetting(SANDBOXES, options.sandboxes),
    batchBytes: wholeSetting(CHECK_BATCH_BYTES, options.checkBatchBytes),
    batchFolders: wholeSetting(CHECK_BATCH_FOLDERS, options.checkBatchFolders),
    checkMs: wholeSetting(CHECK_MS, options.checkMs),
    checkRequestMs: wholeSetting(CHECK_REQUEST_MS, options.checkRequestMs),
    checkMemoryMb: wholeSetting(CHECK_MEMORY_MB, options.checkMemoryMb),
    checkFileMs: wholeSetting(CHECK_FILE_MS, options.checkFileMs),
    checkMbMs: wholeSetting(CHECK_MB_MS, options.checkMbMs),
    checkAnswerBytes: wholeSetting(CHECK_ANSWER_BYTES, options.checkAnswerBytes),
    copyBytes: wholeSetting(COPY_BYTES, options.copyBytes),
    sandboxMs: wholeSetting(SANDBOX_MS, options.sandboxMs),
    sandboxHeapMb: wholeSetting(SANDBOX_HEAP_MB, options.sandboxHeapMb),
    resultBytes: wholeSetting(RESULT_BYTES, options.resultBytes),
  };
  // Read with the others, so a setting out of range is refused before anything is copied or started.
  const views: ViewParseCaps = { ms: wholeSetting(VIEW_MS, options.viewMs), heapMb: wholeSetting(VIEW_HEAP_MB, options.viewHeapMb) };
  // One warning per build: a cache that cannot be used fails the same way for every module.
  let warned = false;
  const warn = (warning: BuildWarning): void => {
    if (!warned) options.onWarning?.(warning);
    warned = true;
  };
  // A cache folder another user could write to is not used (ZN-M123, `stamp.ts` `cacheUsable`).
  const cache = options.cache !== undefined && cacheUsable(options.cache, warn) ? options.cache : undefined;
  // Node's compile cache of the SDK sources (`compile-cache.ts`): a folder the build cache's check trusts, or
  // none. Its problems have their own warning, so they never hide one of the build cache's; the build cache
  // folder itself, when that is the root, is not checked twice.
  let compileWarned = false;
  const compileWarn = (warning: BuildWarning): void => {
    if (!compileWarned) options.onWarning?.(warning);
    compileWarned = true;
  };
  const compileRoot = options.compileCache === undefined || options.compileCache === options.cache ? cache : (options.compileCache ?? undefined);
  const compile = compileRoot === undefined ? undefined : compileFolder(compileRoot, compileWarn);
  if (compile !== undefined) bounds = { ...bounds, compileCache: compile };
  // --rename and --retire decide what a build alone cannot: such a build is never reused, nor recorded.
  const tools = cache === undefined || decided ? undefined : toolsHash(limits, options.parser);
  const modulePathOf = (dir: string): readonly string[] => options.modulePath ?? defaultModulePath(dir);
  const stamps = dirs.map((dir) => (cache === undefined || tools === undefined ? undefined : readStamp(cache, dir, warn)));
  const candidates = dirs.map((dir, i) => (tools === undefined || options.rebuild === true ? undefined : candidateOf(dir, stamps[i], tools, bounds.copyBytes)));
  // Which folders can be reused, guessed from the names their stamps give (a folder whose sources
  // changed most likely keeps its module's name), so that, as a rule, one evaluation covers every
  // folder that needs one; confirmed below with the names the evaluations report.
  const hinted: Given = new Map(stamps.flatMap((stamp, i) => (stamp === undefined ? [] : [[stamp.name, dirs[i] ?? ""] as const])));
  let reused = reusable(dirs, candidates, hinted, modulePathOf);
  const reports = new Map<number, Reported>();
  const templates = new Map<number, Template>();
  const evaluate = async (indexes: readonly number[]): Promise<void> => {
    if (indexes.length === 0) return;
    const got = await reportsOf(
      indexes.map((i) => dirs[i] ?? ""),
      limits,
      bounds,
    );
    got.forEach((reported, k) => reports.set(indexes[k] ?? -1, reported));
    for (const [k, reported] of got.entries()) templates.set(indexes[k] ?? -1, readTemplate(reported.template));
  };
  try {
    await evaluate(dirs.flatMap((_, i) => (reused.has(i) ? [] : [i])));
    const given: Given = new Map(dirs.map((dir, i) => [templates.get(i)?.name ?? candidates[i]?.stamp.name ?? "", dir]));
    // The guess, checked with the real names: a folder no longer reusable is evaluated now.
    const confirmed = reusable(
      dirs,
      candidates.map((c, i) => (reused.has(i) ? c : undefined)),
      given,
      modulePathOf,
    );
    await evaluate([...reused].filter((i) => !confirmed.has(i)));
    reused = confirmed;
    const nodes = dirs.map((dir, i): Node => {
      const candidate = candidates[i];
      const modulePath = modulePathOf(dir);
      if (reused.has(i) && candidate !== undefined) return { kind: "reused", dir, modulePath, name: candidate.stamp.name, depends: candidate.stamp.depends, candidate };
      const reported = reports.get(i);
      const template = templates.get(i);
      if (reported === undefined || template === undefined) throw new DefinitionError(`evaluating ${dir} reported nothing`, undefined, CODES.evaluation);
      const tree = tools === undefined ? undefined : treeHash(reported.copy, bounds.copyBytes);
      return { kind: "built", dir, modulePath, name: template.name, depends: template.depends, reported, template, own: tools === undefined || tree === undefined ? undefined : ownHash(tools, tree) };
    });
    const results: BuildResult[] = [];
    for (const next of buildOrder(nodes)) {
      const result = next.kind === "reused" ? reuse(next, given) : finishAndStamp(next, { decisions, frozen: options.frozen === true, given, cache, decided, warn, views });
      options.onBuilt?.(result);
      results.push(result);
    }
    if (cache !== undefined) pruneStamps(cache, warn);
    return results;
  } finally {
    for (const reported of reports.values()) removeCopy(reported.copy);
    // The view parser's worker, if a view started one, ends with the build: an in-process caller keeps no thread.
    // A failed close never hides the build's own error.
    await closeViewParser().catch(() => false);
  }
}

/**
 * `pending` with every module after the modules it depends on, otherwise in the given order: a depth-first
 * walk of each module's `depends` in declared order. Refuses two folders of one module and a cycle
 * (ZN-M120, naming the cycle), and a dependency neither among them nor on the module path (ZN-M121).
 */
function buildOrder<T extends Ordered>(pending: readonly T[]): T[] {
  const byName = new Map<string, T>();
  for (const p of pending) {
    const other = byName.get(p.name);
    if (other !== undefined) {
      throw new DefinitionError(`${other.dir} and ${p.dir} are both module ${p.name}`, "give one folder of each module", CODES.buildOrder);
    }
    byName.set(p.name, p);
  }
  for (const p of pending) {
    for (const name of p.depends) {
      if (byName.has(name) || onModulePath(p.dir, name, p.modulePath)) continue;
      const folders = [...new Set(p.modulePath.map((f) => resolve(p.dir, f)))];
      throw new DefinitionError(
        `module ${p.name} depends on ${name}, which is neither among the folders being built nor built on the module path (looked for ${name}/dist/manifest.json and ${name}/schema.lock.json in ${folders.join(", ")})`,
        `build ${name} in the same run (zn-build <${name}-dir> <${p.name}-dir>), or name the folder that holds it with --module-path`,
        CODES.dependencyMissing,
      );
    }
  }
  const order: T[] = [];
  const done = new Set<string>();
  // The path of the walk, in order for the message and as a set for the test.
  const walking: string[] = [];
  const onWalk = new Set<string>();
  const visit = (p: T): void => {
    const name = p.name;
    if (done.has(name)) return;
    if (onWalk.has(name)) {
      throw new DefinitionError(`the modules being built depend on each other in a cycle: ${[...walking.slice(walking.indexOf(name)), name].join(" -> ")}`, "remove one of these depends", CODES.buildOrder);
    }
    walking.push(name);
    onWalk.add(name);
    for (const dep of p.depends) {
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

// ── The build cache: reuse a module whose inputs are those of its last build (`stamp.ts`) ──

/** What `buildOrder` needs of a folder. */
interface Ordered {
  readonly dir: string;
  readonly modulePath: readonly string[];
  readonly name: string;
  readonly depends: readonly string[];
}

/** A folder of the run whose stamp names its inputs as they are now, and whose files are what that build wrote. */
interface Candidate {
  readonly stamp: Stamp;
  readonly manifestText: string;
  readonly lockText: string;
}

/** A folder evaluated in this run, with the hash of the tools and its private copy (`ownHash`) when a cache is used. */
type Built = Pending & Ordered & { readonly kind: "built"; readonly own: string | undefined };
type Reused = Ordered & { readonly kind: "reused"; readonly candidate: Candidate };
type Node = Built | Reused;

/**
 * `dir` as a {@link Candidate}: its stamp's tools and folder hash are those of now, and `dist/manifest.json`,
 * `dist/logic.js`, `dist/generators.json`, `dist/sources.json` and `dist/NOTICE` (or their absence) and `schema.lock.json` hash as
 * that build wrote them;
 * else `undefined`.
 */
function candidateOf(dir: string, stamp: Stamp | undefined, tools: string, copyBytes: number | undefined): Candidate | undefined {
  if (stamp === undefined) return undefined;
  const tree = treeHash(dir, copyBytes);
  if (tree === undefined || ownHash(tools, tree) !== stamp.own) return undefined;
  try {
    const manifest = readFileSync(join(dir, "dist", "manifest.json"));
    const lock = readFileSync(join(dir, "schema.lock.json"));
    const same = (file: string, hash: string | null): boolean => (hash === null ? !existsSync(join(dir, file)) : sha256Hex(readFileSync(join(dir, file))) === hash);
    const files = same(LOGIC_FILE, stamp.outputs.logic) && same(GENERATORS_FILE, stamp.outputs.generators) && same(SOURCES_FILE, stamp.outputs.sources) && same(NOTICE_FILE, stamp.outputs.notice);
    if (!files || sha256Hex(manifest) !== stamp.outputs.manifest || sha256Hex(lock) !== stamp.outputs.lock) return undefined;
    const utf8 = new TextDecoder("utf-8", { fatal: true });
    return { stamp, manifestText: utf8.decode(manifest), lockText: utf8.decode(lock) };
  } catch {
    return undefined;
  }
}

/**
 * The indexes of `candidates` that are reused: the dependency files each reads hash as at its last build
 * (`depsHash`, with `given` naming the folders of the run), none of them lies in a folder that is built,
 * and no module it reads is built in the run; a module dropped makes every one that reads it dropped too.
 */
function reusable(dirs: readonly string[], candidates: readonly (Candidate | undefined)[], given: Given, modulePathOf: (dir: string) => readonly string[]): Set<number> {
  const kept = new Set<number>();
  const paths = new Map<number, readonly string[]>();
  candidates.forEach((candidate, i) => {
    const dir = dirs[i];
    if (candidate === undefined || dir === undefined) return;
    const deps = depsHash(dir, candidate.stamp.reads, modulePathOf(dir), given);
    if (deps?.hash !== candidate.stamp.deps) return;
    kept.add(i);
    paths.set(i, deps.paths);
  });
  for (let changed = true; changed; ) {
    changed = false;
    const built = new Set(dirs.filter((_, i) => !kept.has(i)));
    const names = new Set([...given].filter(([, dir]) => built.has(dir)).map(([name]) => name));
    for (const i of kept) {
      const reads = candidates[i]?.stamp.reads ?? [];
      const inBuilt = (paths.get(i) ?? []).some((path) => [...built].some((dir) => path.startsWith(`${dir}${sep}`)));
      if (inBuilt || reads.some((name) => names.has(name))) {
        kept.delete(i);
        changed = true;
      }
    }
  }
  return kept;
}

/**
 * SHA-256 of the dependency files a build of `dir` reads: for each module of `reads` in name order,
 * every copy of its `dist/manifest.json` and `schema.lock.json` the build finds (`copiesOf`: its folder
 * in the run first, then the module path), in that order, by how many copies there are and their bytes'
 * SHA-256 (their real paths are returned beside the hash, to drop a reuse whose copy lies in a folder
 * built in the run); `undefined` when one cannot be read.
 */
function depsHash(dir: string, reads: readonly string[], modulePath: readonly string[], given: Given): { readonly hash: string; readonly paths: readonly string[] } | undefined {
  const folders = [...new Set(modulePath.map((p) => resolve(dir, p)))];
  const parts: string[] = [];
  const paths: string[] = [];
  try {
    for (const name of [...new Set(reads)].sort()) {
      for (const file of [join("dist", "manifest.json"), "schema.lock.json"]) {
        const copies = copiesOf(name, file, folders, given);
        parts.push(`${name}\0${file}\0${String(copies.length)}`);
        for (const copy of copies) {
          paths.push(copy);
          parts.push(sha256Hex(readFileSync(copy)));
        }
      }
    }
  } catch {
    return undefined;
  }
  return { hash: sha256Hex(parts.join("\n")), paths };
}

/** Every module whose files a build of `template` reads: its depends, the owners of the models it extends, the owners its lockfile's extensions name. */
function readsOf(template: Template, lock: Lockfile): string[] {
  const names = new Set<string>(template.depends);
  for (const ext of template.extensions) names.add(ext.target.slice(0, ext.target.indexOf(":")));
  for (const ext of lock.extensions) names.add(ext.module);
  return [...names].sort();
}

/** What {@link finishAndStamp} needs besides the folder. */
interface Run {
  readonly decisions: Decisions;
  readonly frozen: boolean;
  readonly given: Given;
  readonly cache: string | undefined;
  readonly decided: boolean;
  readonly warn: (warning: BuildWarning) => void;
  readonly views: ViewParseCaps;
}

/**
 * {@link finish}, then its stamp: written when the build changed no lockfile and took no decision, so a
 * stamp only ever names a build that a second build of the same inputs repeats exactly; removed
 * otherwise. The dependency files are hashed before the build reads them, so a change while it runs
 * leaves a stamp that misses.
 */
function finishAndStamp(node: Built, run: Run): BuildResult {
  const { cache, warn } = run;
  let before: { readonly reads: readonly string[]; readonly deps: string } | undefined;
  if (cache !== undefined && !run.decided && node.own !== undefined) {
    const lockPath = join(node.dir, "schema.lock.json");
    try {
      const reads = readsOf(node.template, existsSync(lockPath) ? parseLock(readFileSync(lockPath, "utf8"), lockPath) : EMPTY_LOCK);
      const deps = depsHash(node.dir, reads, node.modulePath, run.given);
      if (deps !== undefined) before = { reads, deps: deps.hash };
    } catch {
      // A lockfile that does not read: the build refuses it with the reason.
    }
  }
  const finished = finish(node, run.decisions, run.frozen, run.given, run.views);
  if (cache === undefined) return finished.result;
  const { result } = finished;
  if (before === undefined || node.own === undefined || result.lockChanged) {
    removeStamp(cache, node.dir, warn);
    return result;
  }
  const stamp: Stamp = {
    format: STAMP_FORMAT,
    dir: node.dir,
    own: node.own,
    deps: before.deps,
    name: node.name,
    depends: [...node.depends],
    reads: [...before.reads],
    readManifests: finished.readManifests,
    outputs: {
      manifest: sha256Hex(finished.manifestText),
      logic: finished.logicText === undefined ? null : sha256Hex(finished.logicText),
      generators: finished.generatorsText === undefined ? null : sha256Hex(finished.generatorsText),
      lock: sha256Hex(finished.lockText),
      sources: finished.sourcesText === undefined ? null : sha256Hex(finished.sourcesText),
      notice: finished.notice === undefined ? null : sha256Hex(finished.notice),
    },
    notes: [...result.notes],
    warnings: [...result.warnings],
  };
  writeStamp(cache, stamp, warn);
  return result;
}

/**
 * The result of a reused module, from the files its last build wrote and what it reported. The one check
 * that depends on which folders are built together runs again: a dependency built in this run must
 * equal its copies on the module path (ZN-M120), when the last build read the dependencies' manifests.
 */
function reuse(node: Reused, given: Given): BuildResult {
  const { dir, modulePath, candidate } = node;
  const { stamp } = candidate;
  if (stamp.readManifests) dependencyManifests(dir, stamp.depends, modulePath, given);
  const lockPath = join(dir, "schema.lock.json");
  return {
    manifest: JSON.parse(candidate.manifestText) as ManifestJson,
    lock: parseLock(candidate.lockText, lockPath),
    notes: stamp.notes,
    warnings: stamp.warnings,
    manifestPath: join(dir, "dist", "manifest.json"),
    lockPath,
    lockChanged: false,
    logicPath: stamp.outputs.logic === null ? undefined : join(dir, LOGIC_FILE),
    generatorsPath: stamp.outputs.generators === null ? undefined : join(dir, GENERATORS_FILE),
    reused: true,
    sourcesPath: stamp.outputs.sources === null ? undefined : join(dir, SOURCES_FILE),
    noticePath: stamp.outputs.notice === null ? undefined : join(dir, NOTICE_FILE),
  };
}

// ── The output paths (outputs.ts) ──

const MANIFEST_FILE = "dist/manifest.json";
const LOCK_FILE = "schema.lock.json";
/** Every output of a build, only checked. */
const OUTPUT_PATHS: readonly Output[] = [GENERATORS_FILE, LOGIC_FILE, LOCK_FILE, MANIFEST_FILE, SOURCES_FILE, NOTICE_FILE].map((path) => ({ path, kind: "keep" }));
