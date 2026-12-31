// Runs `evaluate.ts` in a child process and returns what it reported on fd 3. Definitions are module
// code; whatever they try, they can only read a private copy of their own folder and the SDK sources, and
// their output is data the build checks before using.
//
// Confinement: Node's permission model (no grant beyond reading the copy, the SDK and the `typescript`
// package whose scanner the logic bundle uses) with the flags that turn off what is not left to it
// (`sandboxFlags`), an empty environment, `prlimit --as` on the address space (V8's heap flag does not cover ArrayBuffers) and a
// core limit of 0, soft and hard (`prlimit.ts` `prlimitArgs`), a
// wall-clock timeout, and caps on everything the child prints. Its result is accepted only with a valid
// HMAC under a key made for the run (`authenticated`), since definition code can open fd 3 itself.
// Before the first run, the Node pin is enforced (`requireSandboxedNode`): a Node older than `MIN_NODE`
// is refused, and a startup probe under the same flags (`probe.ts`) must see every known way of opening
// fd 3 refused by the permission model, since older Nodes allowed it (rev40i), and the built-ins the
// flags turn off absent.

import { spawn } from "node:child_process";
import { createHmac, createSecretKey, randomBytes, timingSafeEqual } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import type { HintList } from "./arithmetic.ts";
import type { Violation } from "./logic-types.ts";
import type { SourcePositions } from "./positions.ts";
import { type Bundle, bundleLogic } from "./bundle.ts";
import { copyDefinitions, removeCopy } from "./copy.ts";
import { disabledNames, disabledOf } from "./disabled.ts";
import { type Code, CODES, DefinitionError } from "./errors.ts";
import { prlimitArgs, prlimitPath } from "./prlimit.ts";
import type { LogicAnswer, LogicCall, LogicResult, LogicRunner } from "./data-check.ts";
import type { WireCall, WireColumn } from "./data-logic.ts";
import type { SandboxError } from "./evaluate.ts";
import { type CheckedFiles, checkFolders } from "./shadow.ts";
import { DEFINITION_LIMITS, type DefinitionLimits, MAX_DEFINITION_LIMITS } from "./snapshot.ts";
import { CHECK_ANSWER_BYTES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_FILE_MS, CHECK_MB_MS, CHECK_MEMORY_MB, CHECK_MS, CHECK_REQUEST_MS, COPY_BYTES, RESULT_BYTES, SANDBOX_HEAP_MB, SANDBOX_MS, SANDBOXES, wholeSetting } from "./settings.ts";

const SDK_SRC = fileURLToPath(new URL(".", import.meta.url));
/** The sandbox's entry: the compile cache, read only, then `evaluate.ts` (`compile-cache.ts`). */
const EVALUATE = fileURLToPath(new URL("./sandbox-main.ts", import.meta.url));
/** The warm-up child's entry: the SDK sources the sandbox loads, compiled into the compile cache. */
const WARM = fileURLToPath(new URL("./sandbox-warm.ts", import.meta.url));
/** Most time the warm-up child may take (about 0.6 s cold); past it the build goes on cold. */
export const WARM_TIMEOUT_MS = 30_000;
/**
 * Address space of the sandbox at the default heap of 256 MiB. V8 needs about 1.5 GiB of reservations to
 * start; 2 GiB leaves well under 1 GiB for data. A larger heap (`ZN_BUILD_SANDBOX_HEAP_MB`) adds its excess.
 */
export const ADDRESS_SPACE_BYTES = 2 * 1024 * 1024 * 1024;
const DEFAULT_HEAP_MB = 256;

/** The address space of a sandbox with a heap of `heapMb` MiB. */
export function addressSpace(heapMb: number = DEFAULT_HEAP_MB): number {
  return ADDRESS_SPACE_BYTES + Math.max(0, heapMb - DEFAULT_HEAP_MB) * 1024 * 1024;
}
/** Caps on what the child may print; more is an error, never buffered or echoed. */
export const OUTPUT_CAP_BYTES = 4 * 1024 * 1024;
/** How much of the definitions' own output is shown in the build log. */
const ECHO_BYTES = 16 * 1024;
const PROBE = fileURLToPath(new URL("./probe.ts", import.meta.url));
/**
 * The lowest Node the build runs on, the one in the repository's `.nvmrc` (a test checks they agree).
 * Node 26.8.2's permission model let module code open the sandbox's result channel (fd 3); 26.13.1 refuses.
 */
export const MIN_NODE = "26.15.1";
/** How long the startup probe may take (it answers in about 0.1 s), and how much it may print on stdout or stderr (its report is under 200 bytes). */
export const PROBE_TIMEOUT_MS = 10_000;
export const PROBE_OUTPUT_BYTES = 4096;
/** The routes to fd 3 `probe.ts` tries; each must come back "refused". */
export const PROBE_ROUTES = ["pipe", "socket", "reopen", "tcp"] as const;
/**
 * The built-ins `sandboxFlags` turns off, the one list of them: `probe.ts` gets the names from here and must find each
 * one absent (`node:<name>`), so a Node on which a flag stops turning one off is refused. The permission model did not
 * guard `node:sqlite` before Node 26.15.1; it stays off, since an absent built-in needs no guard.
 */
export const PROBE_ABSENT = ["sqlite"] as const;

/**
 * Node flags of the sandbox: the permission model with read access to `dir`, the SDK sources and the
 * `typescript` package (`scan.ts`) only. Without a grant there are no file writes, child processes, workers,
 * addons, WASI, inspector, UDP or other network, and no report or heap snapshot written (`confinement.test.ts`,
 * "the permission model alone confines the sandbox", proves each with the in-process guards off). Two flags
 * turn off what is not left to the permission model: `--no-experimental-sqlite` removes `node:sqlite`, whose
 * file access it did not check before Node 26.15.1 (`PROBE_ABSENT`), and `--freeze-flags-after-init` fixes V8's flags once Node has
 * started, so nothing can change the engine's settings later (a call that tries ends the process by a signal,
 * and the parent discards a signalled child). The list is threat class B of `docs/sandbox-threats.md`.
 */
export function sandboxFlags(dir: string, heapMb: number = DEFAULT_HEAP_MB): string[] {
  return [
    "--permission",
    `--allow-fs-read=${dir}`,
    `--allow-fs-read=${SDK_SRC}`,
    ...typescriptFolders().map((folder) => `--allow-fs-read=${folder}/`),
    "--disallow-code-generation-from-strings",
    "--no-experimental-sqlite",
    "--freeze-flags-after-init",
    // Built-in prototypes are frozen, so a definition cannot tamper with Object.prototype and friends;
    // the parent still re-checks the result, this is an extra layer. Its startup warning is silenced so
    // it never counts against the stderr cap.
    "--frozen-intrinsics",
    "--disable-warning=ExperimentalWarning",
    `--max-old-space-size=${String(heapMb)}`,
  ];
}

/**
 * The `typescript` package as Node's resolver reaches it from the SDK sources: the `node_modules` link
 * it reads first and the real folder the link points to, both of which the permission model checks.
 */
function typescriptFolders(): string[] {
  for (let dir = dirname(SDK_SRC); ; dir = dirname(dir)) {
    const linked = join(dir, "node_modules", "typescript");
    if (existsSync(linked)) return [...new Set([linked, realpathSync(linked)])];
    if (dirname(dir) === dir) {
      throw new DefinitionError(`the typescript package was not found in a node_modules folder above ${SDK_SRC}`, "run pnpm install", CODES.evaluation);
    }
  }
}

/**
 * What the sandbox reported, unchecked: the manifest template, the behaviour, the evaluated logic bundle, if any,
 * and the generator definitions, if any (read back by `generator.ts` `readGenerators`).
 */
export interface SandboxResult {
  readonly template: unknown;
  readonly behaviour: unknown;
  readonly logic: unknown;
  readonly generators: unknown;
}

/** The sandbox's report plus the bundle this process built from the same private copy. */
export interface Evaluated extends SandboxResult {
  /** Built here from the copy's `logic/`, so the text written never comes from module code. */
  readonly bundle: Bundle | undefined;
  /** The ZN-M111 hints of the check of the module files (`arithmetic.ts`): advisory, the build confirms them against the manifest. */
  readonly hints: HintList;
}

/**
 * Evaluate the module folder `dir`: first every `.ts` file of its private copy is read for a shadowed
 * `today`, `always` or `never` (`shadow.ts`, here because the parser is a native process the sandbox may
 * not start); then the sandbox's manifest template and logic report (unchecked), and
 * the logic bundle rebuilt here from the same private copy, less the logic files the reported
 * `module.disabled` lists. Bundling is pure (file reads and Node's type
 * stripper), so the two must agree; the build writes this process's text and takes only the exports
 * from the sandbox, which evaluated it. `limits` bound each definition (`snapshot.ts`); `bounds` is for
 * tests (another parser script for the check, `shadow.ts`).
 */
export async function evaluateInSandbox(
  dir: string,
  glueOf: (reported: SandboxResult) => string = () => "",
  limits: DefinitionLimits = buildLimits(),
  bounds: { readonly parser?: string } = {},
): Promise<Evaluated> {
  const [reported] = await reportsOf([dir], limits, bounds);
  if (reported === undefined) throw new DefinitionError(`evaluating ${dir} reported nothing`, undefined, CODES.evaluation);
  try {
    return bundleOf(reported, glueOf);
  } finally {
    removeCopy(reported.copy);
  }
}

/** A result: the hex HMAC-SHA256 of the JSON, a line break, the JSON (`evaluate.ts`). */
const AUTHENTICATED = /^([0-9a-f]{64})\n/;

/**
 * The JSON text of `result` when it carries the HMAC of exactly that text under `key` (64 hex digits,
 * the 32 bytes they spell are the HMAC key, as `evaluate.ts` `keyed` decodes them), compared in
 * constant time; `undefined` for anything else (no HMAC, a wrong one, bytes before or after the JSON
 * it covers, a malformed key).
 */
export function authenticated(result: string, key: string): string | undefined {
  const head = AUTHENTICATED.exec(result);
  if (head === null || !/^[0-9a-f]{64}$/.test(key)) return undefined;
  const text = result.slice(head[0].length);
  const bytes = Uint8Array.from({ length: key.length / 2 }, (_, i) => Number.parseInt(key.slice(2 * i, 2 * i + 2), 16));
  const expected = createHmac("sha256", createSecretKey(bytes)).update(text, "utf8").digest("hex");
  const encoder = new TextEncoder();
  return timingSafeEqual(encoder.encode(head[1] ?? ""), encoder.encode(expected)) ? text : undefined;
}

function run(prlimit: string, copy: string, original: string, checked: CheckedFiles, limits: DefinitionLimits, caps: Caps, stopped?: AbortSignal): Promise<SandboxResult> {
  const shownPaths = (text: string): string => text.replaceAll(copy, original);
  return runChild<SandboxResult>(prlimit, {
    argv: [...sandboxFlags(copy, caps.heapMb), ...compileCacheFlags(caps.compile), EVALUATE, caps.compile ?? ""],
    cwd: copy,
    caps,
    what: `evaluating ${original}`,
    shownPaths,
    ...(stopped === undefined ? {} : { stopped }),
    input: (key) => JSON.stringify({ dir: copy, hashes: Object.fromEntries(checked.hashes), unreadable: Object.fromEntries(checked.unreadable), key, limits }),
    accept: (code, parsed) => {
      if (code === 0 && typeof parsed === "object" && parsed !== null && Object.hasOwn(parsed, "template")) {
        const { template, behaviour, logic, generators } = parsed as { template: unknown; behaviour?: unknown; logic?: unknown; generators?: unknown };
        return { ok: { template, behaviour, logic, generators } };
      }
      if (code === 1 && typeof parsed === "object" && parsed !== null && Object.hasOwn(parsed, "error")) {
        return { error: rebuild((parsed as { error: SandboxError }).error, shownPaths) };
      }
      return undefined;
    },
  });
}

/** One sandbox process: its Node flags, script and arguments, where it runs, its caps and what it reads and answers. */
interface ChildRun<T> {
  /** Node's flags, the script and its arguments. */
  readonly argv: readonly string[];
  readonly cwd: string;
  readonly caps: Pick<Caps, "timeoutMs" | "heapMb" | "resultBytes">;
  /** How a failure names the run: `evaluating modules/crm`. */
  readonly what: string;
  /** The child's paths as the author knows them, in its output and errors. */
  readonly shownPaths: (text: string) => string;
  readonly stopped?: AbortSignal;
  /** The request on stdin, given the run's key. */
  readonly input: (key: string) => string;
  /** The answer from the exit code and the authenticated JSON, an error to throw, or undefined for a malformed result. */
  readonly accept: (code: number | null, parsed: unknown) => { readonly ok: T } | { readonly error: DefinitionError } | undefined;
}

/**
 * Runs one sandbox process under `prlimit` and the caps of `child`, with an empty environment, and resolves
 * with what `child.accept` makes of its authenticated result: a fresh key per run, which only this process and
 * the child's result path know; caps on stdout, stderr and the result channel; a wall-clock timeout; a result
 * counted only from a child that exited by itself with an HMAC this process checks (`authenticated`).
 */
function runChild<T>(prlimit: string, child: ChildRun<T>): Promise<T> {
  const { caps, shownPaths, stopped } = child;
  // A fresh key per run: only this process and the sandbox's result path know it.
  const key = randomBytes(32).toString("hex");
  const proc = spawn(prlimit, prlimitArgs(addressSpace(caps.heapMb), child.argv), { cwd: child.cwd, env: {}, stdio: ["pipe", "pipe", "pipe", "pipe"] });
  const resultPipe = proc.stdio[3];
  let stdout = "";
  let stderr = "";
  let result = "";
  let overflow: string | undefined;
  // A request the child never took: a write to a child that is gone fails on the stream (EPIPE). It is this run's
  // failure, never an unhandled error of the build (#766): named at the close when it came first, and otherwise the
  // run fails anyway, as a child that never read its key cannot authenticate a result.
  let unsent: string | undefined;
  proc.stdin.on("error", (error) => {
    unsent ??= error.message;
  });
  const collect = (which: string, cap: number, append: (chunk: string) => number) => (chunk: string) => {
    if (overflow !== undefined) return;
    if (append(chunk) > cap) {
      overflow = `printed more than ${cap / 1024 / 1024} MB on ${which}`;
      proc.kill("SIGKILL");
    }
  };
  for (const stream of [proc.stdout, proc.stderr, resultPipe]) stream?.setEncoding("utf8");
  proc.stdout.on("data", collect("stdout", OUTPUT_CAP_BYTES, (c) => (stdout += c).length));
  proc.stderr.on("data", collect("stderr", OUTPUT_CAP_BYTES, (c) => (stderr += c).length));
  resultPipe?.on("data", collect("its result channel", caps.resultBytes, (c) => (result += c).length));
  const failed = (why: string): DefinitionError => {
    const tail = stderr.trim() === "" ? "" : `:\n${shownPaths(stderr.trim().slice(-2000))}`;
    const memory = /heap out of memory|Array buffer allocation failed/i.test(stderr) ? ` (out of memory at ZN_BUILD_SANDBOX_HEAP_MB=${caps.heapMb} MiB; raise it)` : "";
    return new DefinitionError(`${child.what} ${why}${memory}${tail}`, undefined, CODES.evaluation);
  };
  // Another folder of the build failed: this sandbox is stopped at once (its result is never read).
  const stop = (): void => {
    overflow ??= "was not needed: another module folder of the build failed";
    proc.kill("SIGKILL");
  };
  if (stopped?.aborted === true) stop();
  else stopped?.addEventListener("abort", stop, { once: true });
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      overflow ??= `ran over ${caps.timeoutMs / 1000} s (ZN_BUILD_SANDBOX_MS)`;
      proc.kill("SIGKILL");
    }, caps.timeoutMs);
    proc.on("error", (error) => {
      clearTimeout(timer);
      stopped?.removeEventListener("abort", stop);
      reject(failed(`could not start: ${error.message}`));
    });
    proc.on("close", (code, signal) => {
      clearTimeout(timer);
      stopped?.removeEventListener("abort", stop);
      const own = `${stdout}${stderr}`.trim();
      if (own !== "") {
        const shown = own.length > ECHO_BYTES ? `${own.slice(0, ECHO_BYTES)}\n... (${own.length - ECHO_BYTES} more characters not shown)` : own;
        process.stderr.write(`${shownPaths(shown)}\n`);
      }
      if (overflow !== undefined) return reject(failed(`was stopped: it ${overflow}`));
      // A result counts only from a child that exited by itself; a killed one may have written anything.
      if (signal !== null) return reject(failed(`was stopped by ${signal}`));
      if (unsent !== undefined) return reject(failed(`exited with code ${String(code)} before it took its request (${unsent})`));
      const text = authenticated(result, key);
      if (text === undefined) return reject(failed(`exited with code ${String(code)} and no authenticated result (it was missing, forged or had other bytes beside it)`));
      let parsed: unknown;
      try {
        parsed = JSON.parse(text);
      } catch {
        return reject(failed(`exited with code ${String(code)} and no readable result`));
      }
      const answer = child.accept(code, parsed);
      if (answer === undefined) return reject(failed(`exited with code ${String(code)} and a malformed result`));
      return "ok" in answer ? resolve(answer.ok) : reject(answer.error);
    });
    // A run stopped before this point (an aborted signal) is killed already: its request is never written.
    if (overflow === undefined) proc.stdin.end(child.input(key));
    else proc.stdin.destroy();
  });
}

function rebuild(error: SandboxError, shownPaths: (text: string) => string): DefinitionError {
  const known = Object.values(CODES) as string[];
  // Plain definition errors carry no code; a code the parent does not know is treated as a crash.
  const code = error.code === undefined ? undefined : typeof error.code === "string" && known.includes(error.code) ? (error.code as Code) : CODES.evaluation;
  const fix = typeof error.fix === "string" ? error.fix : undefined;
  return new DefinitionError(shownPaths(String(error.reason)), fix, code);
}

// ── The Node pin, enforced before the first sandbox runs (rev40i) ──

/** The version parts of `version` ("26.15.1", or "v26.15.1"); `undefined` unless it is three numbers. */
function versionParts(version: string): readonly [number, number, number] | undefined {
  const parts = /^v?(\d+)\.(\d+)\.(\d+)$/.exec(version);
  return parts === null ? undefined : [Number(parts[1]), Number(parts[2]), Number(parts[3])];
}

/** Refuse (ZN-M036) a Node older than `MIN_NODE`, or one whose version does not read as three numbers. */
export function requireNode(found: string = process.versions.node): void {
  const have = versionParts(found);
  const need = versionParts(MIN_NODE);
  if (have === undefined || need === undefined) {
    throw new DefinitionError(`zn-build cannot read the Node version ${JSON.stringify(found)}; it needs Node ${MIN_NODE} or later`, "run nvm use in the repository (the version in .nvmrc)", CODES.evaluation);
  }
  const older = have[0] !== need[0] ? have[0] < need[0] : have[1] !== need[1] ? have[1] < need[1] : have[2] < need[2];
  if (older) {
    throw new DefinitionError(
      `zn-build runs on Node ${found}, but needs Node ${MIN_NODE} or later: older permission models let module code forge the sandbox's result`,
      "run nvm use in the repository (the version in .nvmrc)",
      CODES.evaluation,
    );
  }
}

let pinned: Promise<void> | undefined;

/** The version gate and the startup probe, once per process; every build refuses while either fails. */
export function requireSandboxedNode(): Promise<void> {
  pinned ??= (async () => {
    requireNode();
    await probeSandbox(sandboxFlags(SDK_SRC));
  })().catch((error: unknown) => {
    // A failed check is not kept: the next build checks again (after `nvm use`, say).
    pinned = undefined;
    throw error;
  });
  return pinned;
}

/** Test seams of `probeSandbox`. */
export interface ProbeOptions {
  /** The Node named in the error; this process's by default. */
  readonly found?: string;
  /** The probe script; `probe.ts` by default. */
  readonly probe?: string;
  readonly timeoutMs?: number;
  /** The built-ins that must be absent; {@link PROBE_ABSENT} by default. */
  readonly absent?: readonly string[];
}

/**
 * Run `probe.ts` as the sandbox runs (`prlimit`, `flags`, an empty environment, a pipe on fd 3) and
 * refuse (ZN-M036) unless it reports every route to fd 3 refused by the permission model and every built-in of
 * `PROBE_ABSENT` absent, nothing reached fd 3, and it finished within `PROBE_TIMEOUT_MS`, printing at most
 * `PROBE_OUTPUT_BYTES` on stdout and on stderr.
 */
export function probeSandbox(flags: readonly string[], options: ProbeOptions = {}): Promise<void> {
  const found = options.found ?? process.versions.node;
  const timeoutMs = options.timeoutMs ?? PROBE_TIMEOUT_MS;
  const absent = options.absent ?? PROBE_ABSENT;
  const child = spawn(prlimitPath(), prlimitArgs(ADDRESS_SPACE_BYTES, [...flags, options.probe ?? PROBE, ...absent]), { cwd: SDK_SRC, env: {}, stdio: ["pipe", "pipe", "pipe", "pipe"] });
  // The probe reads no input: a probe gone before its empty stdin closes (EPIPE) is judged by its exit and report,
  // never an unhandled error of the build (#766).
  child.stdin.on("error", () => undefined);
  child.stdin.end("");
  let stdout = "";
  let stderr = "";
  let leaked = 0;
  let stopped: string | undefined;
  const stop = (why: string): void => {
    stopped ??= why;
    child.kill("SIGKILL");
  };
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk: string) => {
    if ((stdout += chunk).length > PROBE_OUTPUT_BYTES) stop(`printed more than ${PROBE_OUTPUT_BYTES} bytes`);
  });
  child.stderr.on("data", (chunk: string) => {
    if ((stderr += chunk).length > PROBE_OUTPUT_BYTES) stop(`printed more than ${PROBE_OUTPUT_BYTES} bytes`);
  });
  child.stdio[3]?.setEncoding("utf8");
  child.stdio[3]?.on("data", (chunk: string) => {
    leaked += chunk.length;
  });
  const refuse = (why: string): DefinitionError =>
    new DefinitionError(
      `the build sandbox of Node ${found} ${why}; zn-build needs Node ${MIN_NODE} or later, whose permission model refuses module code every way to its result channel`,
      "run nvm use in the repository (the version in .nvmrc)",
      CODES.evaluation,
    );
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => stop(`ran over ${timeoutMs / 1000} s`), timeoutMs);
    child.on("error", (error) => {
      clearTimeout(timer);
      reject(refuse(`could not start its startup probe: ${error.message}`));
    });
    child.on("close", (code, signal) => {
      clearTimeout(timer);
      if (stopped !== undefined) return reject(refuse(`failed its startup probe: it ${stopped}`));
      if (signal !== null || code !== 0) return reject(refuse(`failed its startup probe (exit ${String(code ?? signal)}): ${stderr.trim().slice(-500)}`));
      if (leaked > 0) return reject(refuse(`let its startup probe write ${leaked} characters to the result channel`));
      let report: unknown;
      try {
        report = JSON.parse(stdout);
      } catch {
        return reject(refuse("gave no readable startup probe report"));
      }
      const outcomes = typeof report === "object" && report !== null ? new Map(Object.entries(report)) : new Map<string, unknown>();
      const open = PROBE_ROUTES.filter((route) => outcomes.get(route) !== "refused").map((route) => `${route}: ${String(outcomes.get(route) ?? "not reported")}`);
      if (open.length > 0) return reject(refuse(`does not refuse every route of its startup probe to fd 3 (${open.join(", ")})`));
      const present = absent.filter((name) => outcomes.get(name) !== "absent").map((name) => `${name}: ${String(outcomes.get(name) ?? "not reported")}`);
      if (present.length > 0) return reject(refuse(`has a built-in its flags must turn off (${present.join(", ")})`));
      resolve();
    });
  });
}

// ── Definition limits of a build (CLAUDE.md rule 18) ──

/** The environment settings of `DefinitionLimits`. */
export const LIMIT_SETTINGS: Readonly<Record<keyof DefinitionLimits, string>> = { depth: "ZN_BUILD_DEFINITION_DEPTH", nodes: "ZN_BUILD_DEFINITION_NODES" };

/**
 * The definition limits of a build: each from `given` (zn-build's options), else its environment
 * setting, else the default (`snapshot.ts` `DEFINITION_LIMITS`); a whole number from 1 to its maximum
 * (`MAX_DEFINITION_LIMITS`: depth 1,000, nodes 2^31 - 1), or ZN-M036 naming the setting.
 */
export function buildLimits(given: Partial<DefinitionLimits> = {}, env: Readonly<Record<string, string | undefined>> = process.env): DefinitionLimits {
  const pick = (key: keyof DefinitionLimits): number => {
    const setting = LIMIT_SETTINGS[key];
    const raw: number | string | undefined = given[key] ?? env[setting];
    if (raw === undefined || raw === "") return DEFINITION_LIMITS[key];
    const value = typeof raw === "number" ? raw : /^[0-9]+$/.test(raw) ? Number(raw) : Number.NaN;
    const max = MAX_DEFINITION_LIMITS[key];
    if (!Number.isSafeInteger(value) || value < 1 || value > max) {
      throw new DefinitionError(`${setting} is ${JSON.stringify(raw)}, not a whole number from 1 to ${String(max)}`, `set a positive whole number, or unset it for the default ${String(DEFINITION_LIMITS[key])}`, CODES.evaluation);
    }
    return value;
  };
  return { depth: pick("depth"), nodes: pick("nodes") };
}

// ── The two halves of an evaluation, for a build of many folders in dependency order ──

/** Bounds of {@link reportsOf}: zn-build's settings (`settings.ts`) and test seams. */
export interface ReportBounds {
  /** Another parser script for the check of the module files (`shadow.ts`). */
  readonly parser?: string;
  /** Stands in for the Node pin (`requireSandboxedNode`). */
  readonly probe?: () => Promise<void>;
  /** Most sandboxes at once; default `ZN_BUILD_SANDBOXES` (`settings.ts`). */
  readonly sandboxes?: number;
  /** The parser batches; default `ZN_BUILD_CHECK_BATCH_BYTES` and `_FOLDERS`. */
  readonly batchBytes?: number;
  readonly batchFolders?: number;
  /** The parser's time per folder and per compiler request (ms); default `ZN_BUILD_CHECK_MS` and `_CHECK_REQUEST_MS`. */
  readonly checkMs?: number;
  readonly checkRequestMs?: number;
  /** The memory the parser and its compiler may use, each (MiB); default `ZN_BUILD_CHECK_MEMORY_MB`. */
  readonly checkMemoryMb?: number;
  /** The time each source file and each MB of source add to the parser's bounds (ms); default `ZN_BUILD_CHECK_FILE_MS` and `_CHECK_MB_MS`. */
  readonly checkFileMs?: number;
  readonly checkMbMs?: number;
  /** The base of the parser's answer per folder (bytes); default `ZN_BUILD_CHECK_ANSWER_BYTES`. */
  readonly checkAnswerBytes?: number;
  /** Bytes of definitions per module folder; default `ZN_BUILD_COPY_BYTES`. */
  readonly copyBytes?: number;
  /** One sandbox's time (ms), heap (MiB) and result bytes; default `ZN_BUILD_SANDBOX_MS`, `_SANDBOX_HEAP_MB`, `_RESULT_BYTES`. */
  readonly sandboxMs?: number;
  readonly sandboxHeapMb?: number;
  readonly resultBytes?: number;
  /** The compile cache folder (`compile-cache.ts` `compileFolder`); none: every process compiles the SDK. */
  readonly compileCache?: string;
}

/** What one sandbox run is held to. */
interface Caps {
  readonly timeoutMs: number;
  readonly heapMb: number;
  readonly resultBytes: number;
  /** The compile cache folder the sandbox reads (`compile-cache.ts`), or none. */
  readonly compile: string | undefined;
}

/**
 * What the sandbox reported for each module folder of `dirs`, before anything is bundled: the first half
 * of {@link evaluateInSandbox}, which needs nothing outside each folder, so a build of many folders can
 * evaluate them all, then order them by their reported `depends` before any glue reads a dependency's
 * manifest. One process does what is shared: the startup probe runs once (`requireSandboxedNode`, kept
 * per process) while the copies are made and checked, and one parser reads each batch of copies
 * (`shadow.ts` `checkFolders`); each folder still gets a sandbox of its own, granted only its copy, and
 * up to `ZN_BUILD_SANDBOXES` of them run at once (`inTurn`). The private copies are kept for
 * {@link bundleOf}; the caller removes them (`copy.ts` `removeCopy`) whatever happens. On a failure every
 * copy is already removed.
 */
export async function reportsOf(dirs: readonly string[], limits: DefinitionLimits = buildLimits(), bounds: ReportBounds = {}): Promise<Reported[]> {
  const sandboxes = wholeSetting(SANDBOXES, bounds.sandboxes);
  const batches = {
    batchBytes: wholeSetting(CHECK_BATCH_BYTES, bounds.batchBytes),
    batchFolders: wholeSetting(CHECK_BATCH_FOLDERS, bounds.batchFolders),
    timeoutMs: wholeSetting(CHECK_MS, bounds.checkMs),
    requestMs: wholeSetting(CHECK_REQUEST_MS, bounds.checkRequestMs),
    memoryMb: wholeSetting(CHECK_MEMORY_MB, bounds.checkMemoryMb),
    fileMs: wholeSetting(CHECK_FILE_MS, bounds.checkFileMs),
    mbMs: wholeSetting(CHECK_MB_MS, bounds.checkMbMs),
    answerBytes: wholeSetting(CHECK_ANSWER_BYTES, bounds.checkAnswerBytes),
  };
  const copyBytes = wholeSetting(COPY_BYTES, bounds.copyBytes);
  const caps: Caps = {
    timeoutMs: wholeSetting(SANDBOX_MS, bounds.sandboxMs),
    heapMb: wholeSetting(SANDBOX_HEAP_MB, bounds.sandboxHeapMb),
    resultBytes: wholeSetting(RESULT_BYTES, bounds.resultBytes),
    compile: bounds.compileCache,
  };
  const prlimit = prlimitPath();
  // Started now, so it runs while the copies are made and checked, and awaited with the check: its
  // refusal (a rejected promise) is handled by Promise.all, which also stops the parser (`stopped`).
  // `bounds.probe` is a test seam standing in for the Node pin (a refusal while the check runs).
  const pinned = (bounds.probe ?? requireSandboxedNode)();
  const stopped = new AbortController();
  const copies: string[] = [];
  try {
    for (const dir of dirs) copies.push(copyDefinitions(dir, copyBytes));
    // Every file the sandbox may load, read with TypeScript's parser before any module code runs
    // (ZN-M092); the sandbox loads only these bytes (their hashes travel with the request).
    // The compile cache is warmed beside them (it never fails); the parser child fills its own entries.
    const cache = bounds.compileCache === undefined ? {} : { compileCache: bounds.compileCache };
    const warm = bounds.compileCache === undefined ? undefined : warmCompileCache(bounds.compileCache, caps.heapMb, stopped.signal);
    const [, checked] = await Promise.all([pinned, checkFolders(copies, { ...(bounds.parser === undefined ? {} : { parser: bounds.parser }), ...batches, ...cache, signal: stopped.signal }, dirs), warm]);
    return await inTurn(dirs.length, sandboxes, async (i, signal) => {
      const dir = dirs[i] ?? "";
      const copy = copies[i];
      const files = checked[i];
      if (copy === undefined || files === undefined) throw new DefinitionError(`the check of ${dir} gave no result`, undefined, CODES.evaluation);
      return { ...(await run(prlimit, copy, dir, files, limits, caps, signal)), copy, hints: files.hints, positions: files.positions };
    });
  } catch (error) {
    // The probe or the parser may still run: the parser is killed, and a failure of the probe is kept
    // from becoming an unhandled rejection.
    stopped.abort();
    pinned.catch(() => undefined);
    for (const copy of copies) removeCopy(copy);
    throw error;
  }
}

/**
 * `task(0)` to `task(count - 1)`, started in order with at most `limit` running at once (rule 18), and
 * their results in that order. A failure lets no later task start and stops the running later ones
 * (their signal aborts), waits for the earlier ones, and then throws the failure of the first task in
 * order that failed by itself: the error a run one by one would give.
 */
export async function inTurn<T>(count: number, limit: number, task: (index: number, signal: AbortSignal) => Promise<T>): Promise<T[]> {
  const results: T[] = [];
  const stops: (AbortController | undefined)[] = [];
  const failures = new Map<number, unknown>();
  let first = count;
  let next = 0;
  const worker = async (): Promise<void> => {
    while (next < count && next < first) {
      const index = next;
      next += 1;
      const stop = new AbortController();
      stops[index] = stop;
      try {
        results[index] = await task(index, stop.signal);
      } catch (error) {
        if (stop.signal.aborted) continue;
        failures.set(index, error);
        if (index < first) {
          first = index;
          stops.forEach((other, at) => {
            if (at > index) other?.abort();
          });
        }
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, count) }, worker));
  if (first < count) throw failures.get(first);
  return results;
}

/** The sandbox's report of one folder and the private copy it evaluated, which {@link bundleOf} reads again. */
export interface Reported extends SandboxResult {
  readonly copy: string;
  readonly hints: HintList;
  /** The source positions of the declarations, read by the check of the module files (`positions.ts`); the build joins them to the manifest (`sources.ts`). */
  readonly positions: SourcePositions;
}

/** The second half of {@link evaluateInSandbox}: the logic bundle rebuilt from the copy the sandbox evaluated, with the glue of what it reported. */
export function bundleOf(reported: Reported, glueOf: (reported: SandboxResult) => string = () => ""): Evaluated {
  const { copy, hints, ...result } = reported;
  const disabled = disabledOf(result.template);
  const bundle = bundleLogic(copy, disabledNames(disabled, "logic"), { glue: glueOf(result), disabledModels: disabledNames(disabled, "models") });
  return { ...result, bundle, hints };
}

// ── The compile cache's warm-up (`compile-cache.ts`) ──

const warmed = new Map<string, Promise<void>>();

/**
 * Fill `folder` with the SDK sources the sandbox loads, compiled under the sandbox's flags (V8 keys its
 * entries by its own flags, among which the heap size is not; `heapMb` sizes the child's address space):
 * once per process and folder, in a child that runs no module code. Never fails: a warm-up
 * that cannot start, fails or runs over WARM_TIMEOUT_MS leaves the folder as it was, and the sandboxes
 * compile what is missing (and the next build tries again). `signal` stops it with the build.
 */
export function warmCompileCache(folder: string, heapMb: number, signal?: AbortSignal): Promise<void> {
  const known = warmed.get(folder);
  if (known !== undefined) return known;
  const started = new Promise<boolean>((resolve) => {
    if (signal?.aborted === true) return resolve(false);
    // The sandbox's own flags, so V8 keys the entries as the sandbox looks them up, and the folder to write.
    const argv = [...sandboxFlags(SDK_SRC, heapMb), `--allow-fs-read=${folder}/`, `--allow-fs-write=${folder}/`, WARM, folder];
    const child = spawn(prlimitPath(), prlimitArgs(addressSpace(heapMb), argv), { cwd: SDK_SRC, env: {}, stdio: ["ignore", "ignore", "ignore"] });
    const stop = (): void => {
      child.kill("SIGKILL");
    };
    const timer = setTimeout(stop, WARM_TIMEOUT_MS);
    signal?.addEventListener("abort", stop, { once: true });
    const done = (ok: boolean): void => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", stop);
      resolve(ok);
    };
    child.on("error", () => done(false));
    child.on("close", (code) => done(code === 0));
  });
  const result = started.then((ok) => {
    // A warm-up that did not finish is tried again by the next build.
    if (!ok) warmed.delete(folder);
  });
  warmed.set(folder, result);
  return result;
}

/**
 * What the sandbox is granted on the compile cache folder `folder` (`compile-cache.ts`): reading it, and
 * nothing else; never writing (`compile-cache.test.ts` proves it cannot write there or read beside it).
 * The folder is also named to the entry (`sandbox-main.ts`), which opens the cache read only.
 */
export function compileCacheFlags(folder: string | undefined): string[] {
  return folder === undefined ? [] : [`--allow-fs-read=${folder}/`];
}

// ── The data sandbox (#312) ──

/**
 * The runner of zn-build's data check (`data-check.ts`): each bounded request of a module's logic constraints runs
 * in one data sandbox process (`data-logic.ts`, through `sandbox-main.ts`) under the build sandbox's flags and
 * `caps`, on the bundle text the check read and hashed, reading the compile cache when `caps.compile` names one.
 * The result is authenticated like an evaluation's and its shape checked here (`logicAnswer`). A sandbox that
 * fails (a timeout, a crash, a cap) throws, and one whose `stopped` signal aborts is killed at once.
 */
export function logicInSandbox(caps: Pick<Caps, "timeoutMs" | "heapMb" | "resultBytes"> & { readonly compile?: string | undefined }): LogicRunner {
  return async (module, bundle, calls, params, stopped) => {
    await requireSandboxedNode();
    const prlimit = prlimitPath();
    const lengths = calls.map((call) => call.batch.length);
    return runChild<LogicAnswer>(prlimit, {
      argv: [...sandboxFlags(SDK_SRC, caps.heapMb), ...compileCacheFlags(caps.compile), EVALUATE, caps.compile ?? "", "data"],
      cwd: SDK_SRC,
      caps,
      what: `running the logic constraints of ${module}`,
      shownPaths: (text) => text,
      ...(stopped === undefined ? {} : { stopped }),
      input: (key) => JSON.stringify({ key, bundle, calls: calls.map(wireCall), params }),
      accept: (code, parsed) => {
        const answer = logicAnswer(code, parsed, lengths);
        return answer === undefined ? undefined : { ok: answer };
      },
    });
  };
}

/**
 * The data sandbox's authenticated answer to calls over batches of `lengths` rows, checked, or undefined when it is
 * malformed: exit code 1 with a text `error`, or exit code 0 with one result per call (`logicResult`). The child
 * builds the same shapes itself, so these checks only ever refuse a sandbox gone wrong.
 */
export function logicAnswer(code: number | null, parsed: unknown, lengths: readonly number[]): LogicAnswer | undefined {
  if (typeof parsed !== "object" || parsed === null) return undefined;
  if (code === 1 && Object.hasOwn(parsed, "error")) {
    const error = (parsed as { error: unknown }).error;
    return typeof error === "string" ? { error } : undefined;
  }
  if (code !== 0 || !Object.hasOwn(parsed, "results")) return undefined;
  const results = (parsed as { results: unknown }).results;
  if (!Array.isArray(results) || results.length !== lengths.length) return undefined;
  const checked: LogicResult[] = [];
  for (const [index, result] of (results as unknown[]).entries()) {
    const one = logicResult(result, lengths[index] ?? 0);
    if (one === undefined) return undefined;
    checked.push(one);
  }
  return { results: checked };
}

/** A call as the data sandbox reads it: BigInt columns as decimal strings, bit sets as numbers. */
function wireCall(call: LogicCall): WireCall {
  const cols: Record<string, WireColumn> = {};
  for (const [name, col] of Object.entries(call.batch.cols)) {
    if (col instanceof BigInt64Array) cols[name] = { int: Array.from(col, String) };
    else if (col instanceof Uint8Array) cols[name] = { bool: Array.from(col) };
    else if (Array.isArray(col)) cols[name] = { text: col as readonly (string | null)[] };
    else throw new DefinitionError(`the data check built a column ${name} of a kind the data sandbox does not take`, undefined, CODES.evaluation);
  }
  const valid: Record<string, number[]> = {};
  for (const [name, bits] of Object.entries(call.batch.valid ?? {})) valid[name] = Array.from(bits);
  return { function: call.function, length: call.batch.length, cols, valid };
}

/** One answer of the data sandbox, checked: `missing`, `threw` with a text, or violations inside the batch's `length` rows. */
export function logicResult(result: unknown, length: number): LogicResult | undefined {
  if (result === "missing") return result;
  if (typeof result !== "object" || result === null) return undefined;
  if (Object.hasOwn(result, "threw")) {
    const threw = (result as { threw: unknown }).threw;
    return typeof threw === "string" ? { threw } : undefined;
  }
  const violations = (result as { violations?: unknown }).violations;
  if (!Array.isArray(violations)) return undefined;
  const checked: Violation[] = [];
  for (const violation of violations as unknown[]) {
    if (typeof violation !== "object" || violation === null) return undefined;
    const { row, message } = violation as { row?: unknown; message?: unknown };
    if (typeof row !== "number" || !Number.isInteger(row) || row < 0 || row >= length || typeof message !== "string") return undefined;
    checked.push({ row, message });
  }
  return checked;
}
