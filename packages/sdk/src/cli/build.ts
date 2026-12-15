// zn-build: compile module folders to dist/manifest.json and keep schema.lock.json current.

import { relative } from "node:path";
import process from "node:process";

import { buildMany, type BuildResult } from "../build.ts";
import { type BuildWarning, DefinitionError } from "../errors.ts";
import type { Decisions } from "../lock.ts";

export const HELP = `usage: zn-build <module-dir>... [--rename OLD=NEW]... [--retire KEY]... [--frozen] [--module-path DIR]...

Compiles <module-dir>/module.ts, models/*.ts and security.ts to <module-dir>/dist/manifest.json and
assigns stable ids in <module-dir>/schema.lock.json (commit it).

Several module folders build in one run: all are evaluated first, then written in dependency order
(each after the folders of the modules its depends lists, otherwise in the order given), so a module
never reads a stale dist/manifest.json or schema.lock.json of a dependency built in the same run. Before
anything is written, a folder given twice, two folders of one module or a cycle among them is refused
(ZN-M120), and so is a dependency that is neither among them nor built on the module path (ZN-M121).

Definitions are evaluated from a private copy of the module folder (links refused, ZN-M037) in a
sandboxed Node process that can only read that copy: any I/O fails the build (ZN-M034). Needs prlimit
(util-linux) to cap the sandbox's memory.

Bundles <module-dir>/logic/*.ts (not *.test.ts) into <module-dir>/dist/logic.js: types stripped in
place, the named imports between logic files at the top of each file blanked, the files joined in import
order (ZN-M038 for other imports, ZN-M040 when the bundle does not load). Every function a compute,
function default, logic constraint or action names must be exported (ZN-M039). The manifest records the
bundle's SHA-256, its exports and the line each source file starts on.

  --rename OLD=NEW  keep the id (and the data) of a renamed model or field (one module folder only):
                      --rename crm:lead=crm:deal       a model, or a model this module extends
                      --rename crm:lead.fee=amount     a field (use the current model id)
  --retire KEY      drop a model or field softly although a new name appeared beside it (one
                    module folder only)
  --frozen          fail instead of changing schema.lock.json (CI)
  --module-path DIR a folder holding the modules this one depends on and extends (their
                    schema.lock.json is read; every copy found must agree); relative to each
                    <module-dir>; default: the module's parent folder, then ZN_MODULE_PATH
  --help            show this text

Each definition may nest at most ZN_BUILD_DEFINITION_DEPTH objects and arrays deep (default 64, at
most 1000) and hold at most ZN_BUILD_DEFINITION_NODES values (default 100000, a shared object counted
each time it is used); more is refused (ZN-M036).

A get compute in an exported model() or extend() whose body is only add, sub, mul, div or round of
@znova/sdk/decimal on decimal or money fields of its uses (and decimal string literals) prints a warning
on stderr (ZN-M111) with the formula that would run in SQL instead, when that formula records and its
scale fits the field; at most 50 per module folder, then one line with how many more. Warnings change
neither the manifest nor the exit status.

A name that disappears alone is retired. A name that disappears while another appears in the same
model fails the build until --rename or --retire says which.
`;

export interface CliArgs {
  readonly dirs: readonly string[];
  readonly decisions: Decisions;
  readonly frozen: boolean;
  readonly modulePath: readonly string[] | undefined;
}

/** Parse arguments; `undefined` means print the help. */
export function parseArgs(argv: readonly string[]): CliArgs | undefined {
  const renames = new Map<string, string>();
  const retires = new Set<string>();
  const dirs: string[] = [];
  let frozen = false;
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
  return { dirs, decisions: { renames, retires }, frozen, modulePath: modulePath.length > 0 ? modulePath : undefined };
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

/** The CLI; `bounds` is for tests (another parser script for the check of the module files, `shadow.ts`). */
export async function main(argv: readonly string[], bounds: { readonly parser?: string } = {}): Promise<number> {
  try {
    const args = parseArgs(argv);
    if (args === undefined) {
      process.stdout.write(HELP);
      return 0;
    }
    // Each module is reported as soon as it is written, so a later failure still shows what was.
    const report = (result: BuildResult): void => {
      for (const note of result.notes) process.stdout.write(`${note}\n`);
      for (const warning of result.warnings) process.stderr.write(`zn-build: ${warningText(warning)}\n`);
      const shown = (path: string): string => relative(process.cwd(), path);
      const written = [result.manifestPath, ...(result.logicPath === undefined ? [] : [result.logicPath]), ...(result.lockChanged ? [result.lockPath] : [])];
      process.stdout.write(`wrote ${written.map(shown).join(", ")}\n`);
    };
    await buildMany({ dirs: args.dirs, decisions: args.decisions, frozen: args.frozen, ...(args.modulePath === undefined ? {} : { modulePath: args.modulePath }), ...bounds, onBuilt: report });
    return 0;
  } catch (error) {
    process.stderr.write(`zn-build: ${error instanceof Error ? error.message : String(error)}\n`);
    return 1;
  }
}

/** A warning as one line: `ZN-M111: models/item.ts:12 warning: ...`, or without the place for a note on the folder. */
export function warningText(warning: BuildWarning): string {
  const place = warning.file === undefined ? "" : `${warning.file}${warning.line === undefined ? "" : `:${warning.line}`} `;
  return `${warning.code}: ${place}warning: ${warning.message}`;
}
