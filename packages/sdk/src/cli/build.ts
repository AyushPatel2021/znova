// zn-build: compile module folders to dist/manifest.json and keep schema.lock.json current.

import { relative } from "node:path";
import process from "node:process";

import { buildMany, type BuildResult } from "../build.ts";
import { compileFolder } from "../compile-cache.ts";
import { checkData } from "../data-check.ts";
import { type BuildWarning, DefinitionError } from "../errors.ts";
import type { Decisions } from "../lock.ts";
import { logicInSandbox } from "../sandbox.ts";
import { dataCheckCache } from "../stamp.ts";
import { cacheFolder, CHECK_ANSWER_BYTES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_FILE_MS, CHECK_MB_MS, CHECK_MEMORY_MB, CHECK_MS, CHECK_REQUEST_MS, COPY_BYTES, DATA_BYTES, DATA_ROWS, type Env, RESULT_BYTES, SANDBOX_HEAP_MB, SANDBOX_MS, SANDBOXES, VIEW_HEAP_MB, VIEW_MS, wholeSetting } from "../settings.ts";

export const HELP = `usage: zn-build <module-dir>... [--rename OLD=NEW]... [--retire KEY]... [--frozen] [--rebuild] [--module-path DIR]...

Compiles <module-dir>/module.ts, models/*.ts and roles.ts to <module-dir>/dist/manifest.json and
assigns stable ids in <module-dir>/schema.lock.json (commit it). models/ holds only snake_case .ts files,
directly in the folder (anything else is ZN-M038).

Tests live in <module-dir>/tests/, which mirrors the module folder: the test of models/lead.ts is
tests/models/lead.test.ts. The build never reads tests/, and a *.test.ts in any other folder it copies
is ZN-M038.

Several module folders build in one run: all are evaluated first, then written in dependency order
(each after the folders of the modules its depends lists, otherwise in the order given), so a module
never reads a stale dist/manifest.json or schema.lock.json of a dependency built in the same run. Before
anything is written, a folder given twice, two folders of one module or a cycle among them is refused
(ZN-M120), and so is a dependency that is neither among them nor built on the module path (ZN-M121).

Definitions are evaluated from a private copy of the module folder (links refused, ZN-M037) in a
sandboxed Node process that can only read that copy: any I/O fails the build (ZN-M034). Needs prlimit
(util-linux) to cap the sandbox's memory.

Bundles <module-dir>/logic/*.ts into <module-dir>/dist/logic.js: types stripped in
place, the named imports between logic files at the top of each file blanked, the files joined in import
order (ZN-M038 for other imports, ZN-M040 when the bundle does not load). Every function a compute,
function default, logic constraint or action names must be exported (ZN-M039). The manifest records the
bundle's SHA-256, its exports and the line each source file starts on.

Writes the volume generators of <module-dir>/generators/*.ts to <module-dir>/dist/generators.json, outside
the manifest and the bundle: one entry per generator(...) or extendGenerator(...) definition, sorted by
file, each file exporting exactly one, named after its model (generators/<entity>.ts for a model of the
module, generators/<owner>_<entity>.ts for a model it extends) and exporting every function its fn
recipes name. A malformed recipe is ZN-E505; a malformed definition or file, anything in generators/ but
snake_case .ts files, a generator of a model the module does not define or an
extendGenerator of one it does not extend ZN-E509. Without generators the
file is not written (and an old one is removed).

Writes where each declaration was written to <module-dir>/dist/sources.json, outside the manifest: a
manifest JSON pointer to its module file, line and column, read from the syntax tree of the check of the
module files (defineModule, defineRoles, model and extend; spec/sources.schema.json). A table the build
cannot trust is ZN-M205. Without any position the file is not written (and an old one is removed).

Writes the SDK's licence notice to <module-dir>/dist/NOTICE when the bundle holds SDK code, which its
first line then says. Any other module gets none (and an old one is removed).

  --rename OLD=NEW  keep the id (and the data) of a renamed model or field (one module folder only):
                      --rename crm:lead=crm:deal       a model, or a model this module extends
                      --rename crm:lead.fee=amount     a field (use the current model id)
  --retire KEY      drop a model or field softly although a new name appeared beside it (one
                    module folder only)
  --frozen          fail instead of changing schema.lock.json (CI)
  --rebuild         build every module, also those the build cache would reuse
  --module-path DIR a folder holding the modules this one depends on and extends (their
                    schema.lock.json is read; every copy found must agree); relative to each
                    <module-dir>; default: the module's parent folder, then ZN_MODULE_PATH
  --help            show this text

A module is reused, not built, when everything its build reads is as at its last build: its folder
(but dist/), the SDK and its schema/ copies, Node, TypeScript, the limits below, and the
dist/manifest.json and schema.lock.json of every module it depends on or extends; its dist/ and
schema.lock.json must also be byte for byte what that build wrote, and every module of the run it
reads must be reused too. It prints "unchanged" instead of
"wrote", with the notes and warnings of that build. The build cache holds one small entry per module
folder, never in the repository: ZN_BUILD_CACHE names its folder (default
$XDG_CACHE_HOME/znova/zn-build, else ~/.cache/znova/zn-build), off turns it off; a problem with it,
or a folder another user could write to, is the warning ZN-M123, and the module is built. Its
compile/ folder holds Node's compile cache of the SDK sources (a folder per checkout, removed when
the checkout is gone or after 30 days unused), so the parser and the sandboxes start without
compiling them; the sandbox only reads it, and it changes no output. A changed module is always built: every input is hashed
again on every run, the cache only names the last build.

Modules are evaluated in up to ZN_BUILD_SANDBOXES sandboxes at once (default: the processors Node may
use, at most 4; 1 to 64). The check of today, always and never reads the folders in batches of at most
ZN_BUILD_CHECK_BATCH_FOLDERS folders (default 16, 1 to 64) and ZN_BUILD_CHECK_BATCH_BYTES bytes of
source (default 33554432, 1 to 268435456), one parser process each. A parser may take
ZN_BUILD_CHECK_MS milliseconds per folder of its batch (default 30000, 1000 to 3600000) and wait
ZN_BUILD_CHECK_REQUEST_MS milliseconds for each answer of the TypeScript compiler it starts (default
10000, 100 to 3600000; the request for the batch's syntax trees gets it once per folder); a compiler
that does not answer in time is stopped and the batch tried once more. Both that time and the wait for
the syntax trees grow by ZN_BUILD_CHECK_FILE_MS milliseconds per source file (default 20, 0 to 60000)
and ZN_BUILD_CHECK_MB_MS milliseconds per MB of source (default 15000, 0 to 3600000), which also
lengthens each file's requests by as much per MB of that file. A parser may answer
ZN_BUILD_CHECK_ANSWER_BYTES bytes per folder (default 4194304, 0 to 1073741824; 0 leaves the folder's
share alone) plus 1024 per file and 32 per byte of the folder's file names and source, so the bound
grows with the folder, up to V8's longest string for one answer (about 512 MiB; batches are cut to
256 MiB of bounds, and a longer answer is ZN-M036). A parser and its compiler may use
ZN_BUILD_CHECK_MEMORY_MB MiB of memory each (default 5120, 1024 to 132096; the host needs about twice
it free): a batch needs 1 GiB and 128 bytes more per byte of its source, batches are cut to fit under
it, and a folder that needs more on its own, or a parser that runs out of it, is ZN-M036. A value out
of range is ZN-M122.

A module folder's definitions (everything but node_modules, dist, .git and the top-level data/ and
demo/ folders, which hold shipped records that install reads from the folder and are never copied,
counted or capped) may total ZN_BUILD_COPY_BYTES bytes (default 33554432, 1 to 1073741824; more is
ZN-M037; whatever it allows, the check's answer for one folder is read as one string, at most about
512 MiB, and a longer one is ZN-M036). One sandbox may run ZN_BUILD_SANDBOX_MS milliseconds (default
60000, 1000 to 3600000), hold ZN_BUILD_SANDBOX_HEAP_MB MiB of heap (default 256, 64 to 4096) and send
ZN_BUILD_RESULT_BYTES bytes of result (default 16777216, 1048576 to 268435456); a value out of range is
ZN-M122.

After the build, the shipped records of each folder (data/*.json and demo/*.json, docs/structure.md section 3)
are checked against its manifest without a database, and any finding fails the run (exit status 1, one
"zn-build: <file>: <problem>" line each): one own model per file, named after it, in the one-record-per-line
layout; known, writable fields with values of the right kind; required fields given; stable keys; $key
references that resolve to earlier records of the same file or to files that load first (references into a
module outside the run are left to install); unique and logic constraints kept; no principal or role records;
and dist/logic.js matching the SHA-256 its manifest records. Every file is read without following a link and
must be a regular file (ZN-M076) of at most 32 MiB (ZN-M095). Logic constraints run in data sandboxes with the
evaluation sandbox's flags and limits, on the bundle text that was hashed, up to ZN_BUILD_SANDBOXES at once:
a module's rows go over as many requests as they take, each of at most ZN_BUILD_DATA_ROWS rows (default 10000,
1 to 10000000) and ZN_BUILD_DATA_BYTES bytes of values (default 8388608, 1 to 268435456; one row at least).
Install checks the same again (ZN-M088). With the build cache, a check whose inputs are all as at the last check
of the same folders that found nothing (every byte it reads, the day the logic constraints are given, the SDK,
Node and the settings above) runs no logic constraint again; --rebuild runs it again.

Vue's parser reads each view file (views/*.vue) in a worker thread that may take ZN_BUILD_VIEW_MS
milliseconds per file (default 10000, 100 to 3600000) and hold ZN_BUILD_VIEW_HEAP_MB MiB of heap
(default 256, 64 to 4096); a parse not done in time is stopped and the file refused (ZN-E519). The
worker's start has its own deadline of 30 s, and a start past it is an internal error, never a refusal
of the view. A value out of range is ZN-M122.

Each definition may nest at most ZN_BUILD_DEFINITION_DEPTH objects and arrays deep (default 64, at
most 1000) and hold at most ZN_BUILD_DEFINITION_NODES values (default 100000, a shared object counted
each time it is used); more is refused (ZN-M036).

A get compute in an exported model() or extend() whose body is only add, sub, mul, div or round of
@znova/sdk/decimal on decimal or money fields of its uses (and decimal string literals) prints a warning
on stderr (ZN-M111) with the formula that would run in SQL instead, when that formula records and its
scale fits the field; at most 50 per module folder, then one line with how many more. A view that sets a
retired option prints one too (ZN-M227), naming the option that replaces it. Warnings change neither the
manifest nor the exit status.

A name that disappears alone is retired. A name that disappears while another appears in the same
model fails the build until --rename or --retire says which.
`;

export interface CliArgs {
  readonly dirs: readonly string[];
  readonly decisions: Decisions;
  readonly frozen: boolean;
  readonly rebuild: boolean;
  readonly modulePath: readonly string[] | undefined;
}

/** Parse arguments; `undefined` means print the help. */
export function parseArgs(argv: readonly string[]): CliArgs | undefined {
  const renames = new Map<string, string>();
  const retires = new Set<string>();
  const dirs: string[] = [];
  let frozen = false;
  let rebuild = false;
  const modulePath: string[] = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] ?? "";
    const value = (): string => {
      i += 1;
      const next = argv[i];
      if (next === undefined) throw new DefinitionError(`${arg} needs a value`, HELP.split("\n")[0]);
      return next;
    };
    if (arg === "--help" || arg === "-h") return undefined;
    if (arg === "--frozen") frozen = true;
    else if (arg === "--rebuild") rebuild = true;
    else if (arg === "--rename") {
      const [oldKey, newKey] = renameKeys(value());
      if (renames.has(oldKey)) throw new DefinitionError(`${oldKey} is renamed twice`);
      renames.set(oldKey, newKey);
    } else if (arg === "--retire") retires.add(value());
    else if (arg === "--module-path") modulePath.push(value());
    else if (arg.startsWith("-")) throw new DefinitionError(`unknown option ${arg}`, "run zn-build --help");
    else dirs.push(arg);
  }
  if (dirs.length === 0) throw new DefinitionError("no module folder given", HELP.split("\n")[0]);
  return { dirs, decisions: { renames, retires }, frozen, rebuild, modulePath: modulePath.length > 0 ? modulePath : undefined };
}

/** `crm:lead.fee=amount` becomes [`crm:lead.fee`, `crm:lead.amount`]. */
function renameKeys(spec: string): [string, string] {
  const [oldKey, newKey, extra] = spec.split("=");
  if (oldKey === undefined || newKey === undefined || extra !== undefined || oldKey === "" || newKey === "") {
    throw new DefinitionError(`--rename ${spec} is not OLD=NEW`, "e.g. --rename crm:lead.fee=amount");
  }
  const dot = oldKey.lastIndexOf(".");
  if (dot < 0) return [oldKey, newKey];
  const model = oldKey.slice(0, dot + 1);
  if (!newKey.includes(".")) return [oldKey, model + newKey];
  if (!newKey.startsWith(model)) {
    throw new DefinitionError(`--rename ${spec} moves a field to another model`, "fields keep their model; rename the model separately");
  }
  return [oldKey, newKey];
}

/**
 * The CLI; `bounds` is for tests: another parser script for the check of the module files (`shadow.ts`),
 * the environment the settings are read from (`settings.ts`), and the writers of its standard output and
 * error. A test captures through `out` and `err`, never by replacing `process.stdout.write`: under
 * `node --test` the test file reports to the runner over its stdout, and a replaced writer swallows those
 * reports (#756).
 */
export async function main(
  argv: readonly string[],
  bounds: { readonly parser?: string; readonly env?: Env; readonly out?: (text: string) => void; readonly err?: (text: string) => void } = {},
): Promise<number> {
  const stdout = bounds.out ?? ((text: string): void => {
    process.stdout.write(text);
  });
  const stderr = bounds.err ?? ((text: string): void => {
    process.stderr.write(text);
  });
  try {
    const args = parseArgs(argv);
    if (args === undefined) {
      stdout(HELP);
      return 0;
    }
    // Each module is reported as soon as it is written, so a later failure still shows what was.
    const report = (result: BuildResult): void => {
      for (const note of result.notes) stdout(`${note}\n`);
      for (const warning of result.warnings) stderr(`zn-build: ${warningText(warning)}\n`);
      const shown = (path: string): string => relative(process.cwd(), path);
      const written = [
        result.manifestPath,
        ...(result.logicPath === undefined ? [] : [result.logicPath]),
        ...(result.generatorsPath === undefined ? [] : [result.generatorsPath]),
        ...(result.sourcesPath === undefined ? [] : [result.sourcesPath]),
        ...(result.noticePath === undefined ? [] : [result.noticePath]),
        ...(result.lockChanged ? [result.lockPath] : []),
      ];
      stdout(`${result.reused ? "unchanged" : "wrote"} ${written.map(shown).join(", ")}\n`);
    };
    const warn = (warning: BuildWarning): void => {
      stderr(`zn-build: ${warningText(warning)}\n`);
    };
    const env = bounds.env ?? process.env;
    const cache = cacheFolder(env);
    // The data check's settings, read now so a value out of range stops the run before anything is built.
    const requestRows = wholeSetting(DATA_ROWS, undefined, env);
    const requestBytes = wholeSetting(DATA_BYTES, undefined, env);
    await buildMany({
      dirs: args.dirs,
      decisions: args.decisions,
      frozen: args.frozen,
      rebuild: args.rebuild,
      ...(args.modulePath === undefined ? {} : { modulePath: args.modulePath }),
      ...(bounds.parser === undefined ? {} : { parser: bounds.parser }),
      ...(cache === undefined ? {} : { cache }),
      compileCache: cache ?? null,
      sandboxes: wholeSetting(SANDBOXES, undefined, env),
      checkBatchBytes: wholeSetting(CHECK_BATCH_BYTES, undefined, env),
      checkBatchFolders: wholeSetting(CHECK_BATCH_FOLDERS, undefined, env),
      checkMs: wholeSetting(CHECK_MS, undefined, env),
      checkRequestMs: wholeSetting(CHECK_REQUEST_MS, undefined, env),
      checkMemoryMb: wholeSetting(CHECK_MEMORY_MB, undefined, env),
      checkFileMs: wholeSetting(CHECK_FILE_MS, undefined, env),
      checkMbMs: wholeSetting(CHECK_MB_MS, undefined, env),
      checkAnswerBytes: wholeSetting(CHECK_ANSWER_BYTES, undefined, env),
      copyBytes: wholeSetting(COPY_BYTES, undefined, env),
      sandboxMs: wholeSetting(SANDBOX_MS, undefined, env),
      sandboxHeapMb: wholeSetting(SANDBOX_HEAP_MB, undefined, env),
      resultBytes: wholeSetting(RESULT_BYTES, undefined, env),
      viewMs: wholeSetting(VIEW_MS, undefined, env),
      viewHeapMb: wholeSetting(VIEW_HEAP_MB, undefined, env),
      onBuilt: report,
      onWarning: warn,
    });
    // The shipped records of the folders just built, against their manifests (#312), the logic constraints in
    // bounded requests, each in a data sandbox reading the compile cache the build used (its warnings were given).
    const compile = cache === undefined ? undefined : compileFolder(cache, () => undefined);
    const caps = { timeoutMs: wholeSetting(SANDBOX_MS, undefined, env), heapMb: wholeSetting(SANDBOX_HEAP_MB, undefined, env), resultBytes: wholeSetting(RESULT_BYTES, undefined, env) };
    const sandboxes = wholeSetting(SANDBOXES, undefined, env);
    // A clean check of inputs all as they are now is not run again (#779): every setting of the check is in its key.
    const settings = [`${SANDBOX_MS.name} ${String(caps.timeoutMs)}`, `${SANDBOX_HEAP_MB.name} ${String(caps.heapMb)}`, `${RESULT_BYTES.name} ${String(caps.resultBytes)}`, `${DATA_ROWS.name} ${String(requestRows)}`, `${DATA_BYTES.name} ${String(requestBytes)}`, `${SANDBOXES.name} ${String(sandboxes)}`];
    const stamps = cache === undefined ? undefined : dataCheckCache(cache, args.dirs, settings, warn);
    const dataCache = stamps === undefined || !args.rebuild ? stamps : { hit: () => false, passed: stamps.passed, failed: stamps.failed };
    const findings = await checkData(args.dirs, {
      runLogic: logicInSandbox({ ...caps, compile }),
      requestRows,
      requestBytes,
      sandboxes,
      ...(dataCache === undefined ? {} : { cache: dataCache }),
    });
    for (const finding of findings) stderr(`zn-build: ${finding}\n`);
    return findings.length > 0 ? 1 : 0;
  } catch (error) {
    stderr(`zn-build: ${error instanceof Error ? error.message : String(error)}\n`);
    return 1;
  }
}

/** A warning as one line: `ZN-M111: models/item.ts:12 warning: ...`, or without the place for a note on the folder. */
export function warningText(warning: BuildWarning): string {
  const place = warning.file === undefined ? "" : `${warning.file}${warning.line === undefined ? "" : `:${warning.line}`} `;
  return `${warning.code}: ${place}warning: ${warning.message}`;
}
