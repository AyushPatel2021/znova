// The environment settings of zn-build that bound its own work (rule 18): how many sandboxes run at
// once (`sandbox.ts`), how large a batch of the parser check is and how long it and each of its compiler
// requests may take (`shadow.ts`), the time and heap of the parse of each view file (`view-parse.ts`)
// and where the build cache lives (`stamp.ts`). Each has a documented
// default and a range; a value outside it is ZN-M122 naming the setting, before anything is copied or
// started. The limits on each definition (`ZN_BUILD_DEFINITION_*`,
// `sandbox.ts` `buildLimits`) keep their own code, ZN-M036.

import { availableParallelism, homedir } from "node:os";
import { isAbsolute, join } from "node:path";
import process from "node:process";

import { CODES, DefinitionError } from "./errors.ts";

export type Env = Readonly<Record<string, string | undefined>>;

/** A whole-number setting: its variable, default and range. */
export interface WholeSetting {
  readonly name: string;
  readonly fallback: number;
  readonly min: number;
  readonly max: number;
}

/**
 * Most sandboxes evaluating module folders at once; default: the processors Node may use, at most 4 (on
 * two processors more than two gained nothing, decisions 4, and each sandbox holds a process in memory).
 */
export const SANDBOXES: WholeSetting = { name: "ZN_BUILD_SANDBOXES", fallback: Math.min(availableParallelism(), 4), min: 1, max: 64 };
/**
 * Most source bytes one parser batch reads (`shadow.ts`); default the copy limit of one folder, 32 MB, at
 * most 256 MB (the request is one JSON string, and V8 strings stop near 512 M characters).
 */
export const CHECK_BATCH_BYTES: WholeSetting = { name: "ZN_BUILD_CHECK_BATCH_BYTES", fallback: 32 * 1024 * 1024, min: 1, max: 256 * 1024 * 1024 };
/** Most module folders in one parser batch; default 16, at most 64 (its bounds are one folder's times this). */
export const CHECK_BATCH_FOLDERS: WholeSetting = { name: "ZN_BUILD_CHECK_BATCH_FOLDERS", fallback: 16, min: 1, max: 64 };
/**
 * How long the parser may take over one module folder, in milliseconds (`shadow.ts`; a batch gets it once
 * per folder in it, and each try of a batch gets it whole); default 30 s, 1 s to 1 h.
 */
export const CHECK_MS: WholeSetting = { name: "ZN_BUILD_CHECK_MS", fallback: 30_000, min: 1000, max: 3_600_000 };
/**
 * How long the parser waits for the TypeScript compiler to answer one request, in milliseconds
 * (`shadow-parse.ts`; the request for the batch's syntax trees gets it once per folder in the batch); a
 * compiler that does not answer in time is stopped and the batch tried once more with a new one. Default
 * 10 s, 100 ms to 1 h.
 */
export const CHECK_REQUEST_MS: WholeSetting = { name: "ZN_BUILD_CHECK_REQUEST_MS", fallback: 10_000, min: 100, max: 3_600_000 };
/**
 * How much time each source file adds to the parser's bounds, in milliseconds (`shadow.ts` `sizeMs`, #920): to its
 * time bound (`ZN_BUILD_CHECK_MS` per folder) and to its deadline for the batch's syntax trees
 * (`ZN_BUILD_CHECK_REQUEST_MS` per folder), so a folder of many files is never stopped for their count. Default
 * 20 ms, about seven times what a one-line file took on a machine at load 9 (decisions 4 "The check's own bounds");
 * 0 to 60 s.
 */
export const CHECK_FILE_MS: WholeSetting = { name: "ZN_BUILD_CHECK_FILE_MS", fallback: 20, min: 0, max: 60_000 };
/**
 * How much time each MB (1,048,576 bytes) of source adds to the same two bounds, the batch's time and its wait for the
 * syntax trees (`shadow.ts` `sizeMs`, #920), and each MB of one file to each request about that file (its syntax
 * tree, its syntax errors; `shadow.ts` `fileDeadlineMs`, #930), in milliseconds, so a folder of large files is never
 * stopped for their size. Default 15 s, about three times what
 * a MB of the densest source took on a machine at load 9; 0 to 1 h.
 */
export const CHECK_MB_MS: WholeSetting = { name: "ZN_BUILD_CHECK_MB_MS", fallback: 15_000, min: 0, max: 3_600_000 };
/**
 * The base of what the parser may answer per module folder, in bytes (`shadow.ts` `answerBytes`, #921): each folder
 * also gets 1 KiB per file and 32 bytes per byte of its file names and source, so its findings, hints and source
 * positions are never refused for the folder's size; this part only bounds a parser gone wrong. Default 4 MiB, 0 to
 * 1 GiB; whatever it says, one answer is at most V8's longest string, about 512 MiB (`shadow.ts` `ANSWER_CEILING_BYTES`).
 */
export const CHECK_ANSWER_BYTES: WholeSetting = { name: "ZN_BUILD_CHECK_ANSWER_BYTES", fallback: 4 * 1024 * 1024, min: 0, max: 1024 * 1024 * 1024 };
/**
 * Most memory each of the parser's two processes (the parser and the TypeScript compiler it starts) may use, in
 * MiB (`shadow.ts`: the kernel's data limit, `prlimit --data`, which counts the writable memory a process maps,
 * never the address space it only reserves): batches are cut to fit under it (`shadow.ts` `parserMemory`: 1 GiB
 * and 128 bytes per byte of the batch's source), and a folder that needs more on its own is refused (ZN-M036)
 * before its parser starts; a parser that runs out of it is ZN-M036 naming this setting.
 * Default 5120, what a batch of 32 MB of source needs (the default copy limit of one folder and batch size),
 * so the defaults never refuse what they let through; 1024 (the parser with no source) to 132096 (a folder at
 * the copy limit's most, 1 GiB).
 */
export const CHECK_MEMORY_MB: WholeSetting = { name: "ZN_BUILD_CHECK_MEMORY_MB", fallback: 5120, min: 1024, max: 132_096 };
/**
 * Most bytes of one module folder's definitions the private copy takes (`copy.ts`); `data/` and `demo/`
 * at the top of the folder (shipped records, read by install from the folder itself) are not copied and
 * not counted. Default 32 MB, at most 1 GiB (the copy and the parser read the files into memory). A folder near the
 * most may still be refused by the check (ZN-M036): its parser's answer is read as one string, at most about 512 MiB
 * (`shadow.ts` `ANSWER_CEILING_BYTES`), whatever this setting.
 */
export const COPY_BYTES: WholeSetting = { name: "ZN_BUILD_COPY_BYTES", fallback: 32 * 1024 * 1024, min: 1, max: 1024 * 1024 * 1024 };
/** How long one sandbox may evaluate a module folder, in milliseconds (`sandbox.ts`); default 60 s, 1 s to 1 h. */
export const SANDBOX_MS: WholeSetting = { name: "ZN_BUILD_SANDBOX_MS", fallback: 60_000, min: 1000, max: 3_600_000 };
/**
 * V8's old-space size of one sandbox in MiB (`--max-old-space-size`); default 256, 64 to 4096. The
 * sandbox's address space grows with it (`sandbox.ts` `addressSpace`).
 */
export const SANDBOX_HEAP_MB: WholeSetting = { name: "ZN_BUILD_SANDBOX_HEAP_MB", fallback: 256, min: 64, max: 4096 };
/** Most bytes a sandbox may send as its result (`sandbox.ts`); default 16 MB, 1 MB to 256 MB (one JSON string). */
export const RESULT_BYTES: WholeSetting = { name: "ZN_BUILD_RESULT_BYTES", fallback: 16 * 1024 * 1024, min: 1024 * 1024, max: 256 * 1024 * 1024 };
/**
 * Most shipped rows one request of the data check's logic constraints holds (`data-check.ts`; a module's rows go
 * over as many requests, each in a data sandbox of its own, as they take); default 10000, 1 to 10000000. Each
 * violation of a request travels in its result, so this also bounds the result (ZN_BUILD_RESULT_BYTES).
 */
export const DATA_ROWS: WholeSetting = { name: "ZN_BUILD_DATA_ROWS", fallback: 10_000, min: 1, max: 10_000_000 };
/**
 * Most bytes of column values (as JSON) one request of the data check's logic constraints holds, one row at least
 * whatever its size (`data-check.ts`); default 8 MB, 1 to 256 MB (the request is one JSON string, parsed inside
 * the sandbox's heap, ZN_BUILD_SANDBOX_HEAP_MB).
 */
export const DATA_BYTES: WholeSetting = { name: "ZN_BUILD_DATA_BYTES", fallback: 8 * 1024 * 1024, min: 1, max: 256 * 1024 * 1024 };
/**
 * How long Vue's parser may take over one view file, in milliseconds (`view-parse.ts`; its worker's start has
 * its own deadline, `VIEW_START_MS`, so this times the parse alone); a parse not done in time is stopped and
 * the file refused (ZN-E519). Default 10 s, 100 ms to 1 h.
 */
export const VIEW_MS: WholeSetting = { name: "ZN_BUILD_VIEW_MS", fallback: 10_000, min: 100, max: 3_600_000 };
/** V8's old-space size, in MiB, of the worker thread that parses the view files (`view-parse.ts`); default 256, 64 to 4096. */
export const VIEW_HEAP_MB: WholeSetting = { name: "ZN_BUILD_VIEW_HEAP_MB", fallback: 256, min: 64, max: 4096 };
/** The build cache folder (`stamp.ts`), or `off`. */
export const CACHE_SETTING = "ZN_BUILD_CACHE";

/**
 * The value of `setting`: `given` (an option of zn-build or a test), else its environment variable, else
 * its default; a whole number from its `min` to its `max`, or ZN-M122 naming the variable.
 */
export function wholeSetting(setting: WholeSetting, given?: number, env: Env = process.env): number {
  const raw: number | string | undefined = given ?? env[setting.name];
  if (raw === undefined || raw === "") return setting.fallback;
  const value = typeof raw === "number" ? raw : /^[0-9]+$/.test(raw) ? Number(raw) : Number.NaN;
  if (!Number.isSafeInteger(value) || value < setting.min || value > setting.max) {
    throw new DefinitionError(
      `${setting.name} is ${JSON.stringify(raw)}, not a whole number from ${String(setting.min)} to ${String(setting.max)}`,
      `set a whole number in range, or unset it for the default ${String(setting.fallback)}`,
      CODES.setting,
    );
  }
  return value;
}

/**
 * The build cache folder of `ZN_BUILD_CACHE`: unset or empty, `$XDG_CACHE_HOME/znova/zn-build` (else
 * `~/.cache/znova/zn-build`, `undefined` without a home); `off`, `undefined` (no cache: every module is
 * built); otherwise an absolute path, or ZN-M122.
 */
export function cacheFolder(env: Env = process.env, home: () => string = homedir): string | undefined {
  const raw = env[CACHE_SETTING];
  if (raw === "off") return undefined;
  if (raw !== undefined && raw !== "") {
    if (!isAbsolute(raw)) {
      throw new DefinitionError(`${CACHE_SETTING} is ${JSON.stringify(raw)}, neither "off" nor an absolute path`, "name the cache folder by its absolute path, set it to off, or unset it for the default", CODES.setting);
    }
    return raw;
  }
  const xdg = env["XDG_CACHE_HOME"];
  if (xdg !== undefined && isAbsolute(xdg)) return join(xdg, "znova", "zn-build");
  let dir: string;
  try {
    dir = home();
  } catch {
    return undefined;
  }
  return dir === "" ? undefined : join(dir, ".cache", "znova", "zn-build");
}
