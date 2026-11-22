// Runs `evaluate.ts` in a child process and returns what it reported on fd 3. Definitions are module
// code; whatever they try, they can only read a private copy of their own folder and the SDK sources, and
// their output is data the build checks before using.
//
// Confinement: Node's permission model (no grant beyond reading the copy, the SDK and the `typescript`
// package whose scanner the logic bundle uses), an empty
// environment, `prlimit --as` on the address space (V8's heap flag does not cover ArrayBuffers), a
// wall-clock timeout, and caps on everything the child prints.

import { spawn } from "node:child_process";
import { existsSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { type Bundle, bundleLogic } from "./bundle.ts";
import { copyDefinitions, removeCopy } from "./copy.ts";
import { disabledNames, disabledOf } from "./disabled.ts";
import { type Code, CODES, DefinitionError } from "./errors.ts";
import type { SandboxError } from "./evaluate.ts";

const SDK_SRC = fileURLToPath(new URL(".", import.meta.url));
const EVALUATE = fileURLToPath(new URL("./evaluate.ts", import.meta.url));
const TIMEOUT_MS = 60_000;
/** Address space of the sandbox. V8 needs about 1.5 GiB of reservations to start; 2 GiB leaves well under 1 GiB for data. */
export const ADDRESS_SPACE_BYTES = 2 * 1024 * 1024 * 1024;
/** Caps on what the child may print; more is an error, never buffered or echoed. */
export const OUTPUT_CAP_BYTES = 4 * 1024 * 1024;
export const RESULT_CAP_BYTES = 16 * 1024 * 1024;
/** How much of the definitions' own output is shown in the build log. */
const ECHO_BYTES = 16 * 1024;
const PRLIMIT_PATHS = ["/usr/bin/prlimit", "/bin/prlimit"];

/**
 * Node flags of the sandbox: the permission model with read access to `dir`, the SDK sources and the
 * `typescript` package (`scan.ts`) only. Without a grant there are no file writes, child processes,
 * workers, addons, WASI, inspector or network.
 */
export function sandboxFlags(dir: string): string[] {
  return [
    "--permission",
    `--allow-fs-read=${dir}`,
    `--allow-fs-read=${SDK_SRC}`,
    ...typescriptFolders().map((folder) => `--allow-fs-read=${folder}/`),
    "--disallow-code-generation-from-strings",
    // Built-in prototypes are frozen, so a definition cannot tamper with Object.prototype and friends;
    // the parent still re-checks the result, this is an extra layer. Its startup warning is silenced so
    // it never counts against the stderr cap.
    "--frozen-intrinsics",
    "--disable-warning=ExperimentalWarning",
    "--max-old-space-size=256",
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

/** `prlimit` from util-linux, which caps the child's address space; the build refuses to run without it. */
export function prlimitPath(): string {
  const found = PRLIMIT_PATHS.find((path) => existsSync(path));
  if (found === undefined) {
    throw new DefinitionError(
      `prlimit was not found (looked in ${PRLIMIT_PATHS.join(", ")}); the build needs it to cap the memory of the sandbox`,
      "install util-linux (Linux); other systems are not supported by zn-build yet",
      CODES.evaluation,
    );
  }
  return found;
}

/** What the sandbox reported, unchecked: the manifest template and the evaluated logic bundle, if any. */
export interface SandboxResult {
  readonly template: unknown;
  readonly logic: unknown;
}

/** The sandbox's report plus the bundle this process built from the same private copy. */
export interface Evaluated extends SandboxResult {
  /** Built here from the copy's `logic/`, so the text written never comes from module code. */
  readonly bundle: Bundle | undefined;
}

/**
 * Evaluate the module folder `dir`: the sandbox's manifest template and logic report (unchecked), and
 * the logic bundle rebuilt here from the same private copy, less the logic files the reported
 * `module.disabled` lists. Bundling is pure (file reads and Node's type
 * stripper), so the two must agree; the build writes this process's text and takes only the exports
 * from the sandbox, which evaluated it.
 */
export async function evaluateInSandbox(dir: string): Promise<Evaluated> {
  const prlimit = prlimitPath();
  const copy = copyDefinitions(dir);
  try {
    const reported = await run(prlimit, copy, dir);
    return { ...reported, bundle: bundleLogic(copy, disabledNames(disabledOf(reported.template), "logic")) };
  } finally {
    removeCopy(copy);
  }
}

function run(prlimit: string, copy: string, original: string): Promise<SandboxResult> {
  const args = [`--as=${ADDRESS_SPACE_BYTES}`, "--", process.execPath, ...sandboxFlags(copy), EVALUATE];
  const child = spawn(prlimit, args, { cwd: copy, env: {}, stdio: ["pipe", "pipe", "pipe", "pipe"] });
  const resultPipe = child.stdio[3];
  let stdout = "";
  let stderr = "";
  let result = "";
  let overflow: string | undefined;
  const collect = (which: string, cap: number, append: (chunk: string) => number) => (chunk: string) => {
    if (overflow !== undefined) return;
    if (append(chunk) > cap) {
      overflow = `printed more than ${cap / 1024 / 1024} MB on ${which}`;
      child.kill("SIGKILL");
    }
  };
  for (const stream of [child.stdout, child.stderr, resultPipe]) stream?.setEncoding("utf8");
  child.stdout.on("data", collect("stdout", OUTPUT_CAP_BYTES, (c) => (stdout += c).length));
  child.stderr.on("data", collect("stderr", OUTPUT_CAP_BYTES, (c) => (stderr += c).length));
  resultPipe?.on("data", collect("its result channel", RESULT_CAP_BYTES, (c) => (result += c).length));
  const shownPaths = (text: string): string => text.replaceAll(copy, original);
  const failed = (why: string): DefinitionError => {
    const tail = stderr.trim() === "" ? "" : `:\n${shownPaths(stderr.trim().slice(-2000))}`;
    return new DefinitionError(`evaluating ${original} ${why}${tail}`, undefined, CODES.evaluation);
  };
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      overflow ??= `ran over ${TIMEOUT_MS / 1000} s`;
      child.kill("SIGKILL");
    }, TIMEOUT_MS);
    child.on("error", (error) => {
      clearTimeout(timer);
      reject(failed(`could not start: ${error.message}`));
    });
    child.on("close", (code, signal) => {
      clearTimeout(timer);
      const own = `${stdout}${stderr}`.trim();
      if (own !== "") {
        const shown = own.length > ECHO_BYTES ? `${own.slice(0, ECHO_BYTES)}\n... (${own.length - ECHO_BYTES} more characters not shown)` : own;
        process.stderr.write(`${shownPaths(shown)}\n`);
      }
      if (overflow !== undefined) return reject(failed(`was stopped: it ${overflow}`));
      // A result counts only from a child that exited by itself; a killed one may have written anything.
      if (signal !== null) return reject(failed(`was stopped by ${signal}`));
      let parsed: unknown;
      try {
        parsed = JSON.parse(result);
      } catch {
        return reject(failed(`exited with code ${String(code)} and no readable result`));
      }
      if (code === 0 && typeof parsed === "object" && parsed !== null && Object.hasOwn(parsed, "template")) {
        const { template, logic } = parsed as { template: unknown; logic?: unknown };
        return resolve({ template, logic });
      }
      if (code === 1 && typeof parsed === "object" && parsed !== null && Object.hasOwn(parsed, "error")) {
        return reject(rebuild((parsed as { error: SandboxError }).error, shownPaths));
      }
      return reject(failed(`exited with code ${String(code)} and a malformed result`));
    });
    child.stdin.end(JSON.stringify({ dir: copy }));
  });
}

function rebuild(error: SandboxError, shownPaths: (text: string) => string): DefinitionError {
  const known = Object.values(CODES) as string[];
  // Plain definition errors carry no code; a code the parent does not know is treated as a crash.
  const code = error.code === undefined ? undefined : typeof error.code === "string" && known.includes(error.code) ? (error.code as Code) : CODES.evaluation;
  const fix = typeof error.fix === "string" ? error.fix : undefined;
  return new DefinitionError(shownPaths(String(error.reason)), fix, code);
}
