// The environment settings of zn-build that bound its own work (rule 18): how many sandboxes run at
// once (`sandbox.ts`), how large a batch of the parser check is (`shadow.ts`) and where the build cache
// lives (`stamp.ts`). Each has a documented default and a range; a value outside it is ZN-M122 naming the
// setting, before anything is copied or started. The limits on each definition (`ZN_BUILD_DEFINITION_*`,
// `sandbox.ts` `buildLimits`) keep their own code, ZN-M036.

import { availableParallelism, homedir } from "node:os";
import { isAbsolute, join } from "node:path";
import process from "node:process";

import { COPY_LIMIT_BYTES } from "./copy.ts";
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
export const CHECK_BATCH_BYTES: WholeSetting = { name: "ZN_BUILD_CHECK_BATCH_BYTES", fallback: COPY_LIMIT_BYTES, min: 1, max: 256 * 1024 * 1024 };
/** Most module folders in one parser batch; default 16, at most 64 (its bounds are one folder's times this). */
export const CHECK_BATCH_FOLDERS: WholeSetting = { name: "ZN_BUILD_CHECK_BATCH_FOLDERS", fallback: 16, min: 1, max: 64 };
/** The build cache folder (`stamp.ts`), or `off`. */
export const CACHE_SETTING = "ZN_BUILD_CACHE";

/**
 * The value of `setting`: `given` (an option of zn-build or a test), else its environment variable, else
 * its default; a whole number from its `min` to its `max`, or ZN-M122 naming the variable.
 */
export function wholeSetting(setting: WholeSetting, given: number | undefined = undefined, env: Env = process.env): number {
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
