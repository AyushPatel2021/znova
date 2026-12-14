// The recorder reads a recorded lambda's `today()`, `always()` and `never()` as the SDK's own without
// looking at the module's scope (`interpret.ts`), so no module file may give the three names another
// meaning (ZN-M092). This check runs in the build, on the private copy the sandbox is then granted
// (`sandbox.ts`), before any module code runs: it reads every `.ts` file of the copy but tests, as Node
// would load it (stripped of types by Node's own stripper, then parsed by TypeScript's own parser as an
// ES module, `shadow-parse.ts`), so a regular expression, a string, a comment or a line break is read
// exactly as V8 reads it, and there is no lexer guess left to fool. It also takes the SHA-256 of the
// bytes it read: the sandbox loads only `.ts` files of the copy that are not tests and whose bytes hash
// the same (`hooks.ts`), so what runs is what was checked; a file Node could not load as it is
// (`unreadable`) gets no hash, and the sandbox refuses it with the reason.
//
// The parser runs in a child process of its own (which starts the TypeScript compiler), in a process
// group the build stops: within SHADOW_TIMEOUT_MS, as soon as the child exits, and when the answer is in.
// Its stderr is kept up to SHADOW_STDERR_BYTES for the error message; its answer is capped at
// SHADOW_OUTPUT_BYTES.

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import type { ArithmeticHint } from "./arithmetic.ts";
import { CODES, DefinitionError } from "./errors.ts";

/** Most time the parser may take over one module folder (it is capped at 32 MB by `copy.ts`). */
export const SHADOW_TIMEOUT_MS = 30_000;
/** Most time the parser waits for the compiler to close once it has the answer. */
export const SHADOW_CLOSE_MS = 2_000;
/** How much of the parser's stderr is kept for the error message; the rest is dropped. */
export const SHADOW_STDERR_BYTES = 16 * 1024;
/** Most the parser may answer on stdout; more stops it. */
export const SHADOW_OUTPUT_BYTES = 4 * 1024 * 1024;
/** Deepest syntax tree node the check reads (the file is 0, a statement 1); deeper is ZN-M092. */
export const MAX_SHADOW_DEPTH = 1_000;

const PARSER = fileURLToPath(new URL("./shadow-parse.ts", import.meta.url));

/** What the check found in one file: where, what, and how to fix it. */
export interface Shadow {
  readonly at: number;
  readonly line: number;
  readonly what: string;
  readonly fix: string;
  /** Node could not load the file as it is (types it does not strip, a syntax error): not a refusal by itself. */
  readonly unreadable?: true;
}

function parserFailed(why: string, stderr: string): DefinitionError {
  const tail = stderr.trim() === "" ? "" : `:\n${stderr.trim()}`;
  return new DefinitionError(`the check of today, always and never ${why}${tail}`, "retry; split very large files", CODES.evaluation);
}

/**
 * The first place in each of `sources` (file name relative to the module folder, to its text) where
 * `today`, `always` or `never` is anything the allowlist (`shadow-parse.ts`) does not admit, or where
 * the file does not strip or parse; `undefined` for a file that is clean. One parser process reads
 * them all. `bounds` is for tests: a shorter timeout and another parser script.
 *
 * @throws {DefinitionError} ZN-M036 when the parser fails, answers more than SHADOW_OUTPUT_BYTES, or
 * does not answer within SHADOW_TIMEOUT_MS.
 */
export async function findShadowedBuilders(
  sources: ReadonlyMap<string, string>,
  bounds: { readonly timeoutMs?: number; readonly parser?: string } = {},
): Promise<Map<string, Shadow | undefined>> {
  return (await readSources(sources, bounds)).found;
}

/** What the parser read of the files: the ZN-M092 finding of each and, for a clean file, its ZN-M111 hints. */
export interface Read {
  readonly found: Map<string, Shadow | undefined>;
  readonly hints: Map<string, readonly ArithmeticHint[]>;
}

/** {@link findShadowedBuilders}, with the arithmetic hints of the same parse. */
export async function readSources(sources: ReadonlyMap<string, string>, bounds: { readonly timeoutMs?: number; readonly parser?: string } = {}): Promise<Read> {
  const found = new Map<string, Shadow | undefined>();
  const hints = new Map<string, readonly ArithmeticHint[]>();
  if (sources.size === 0) return { found, hints };
  const timeoutMs = bounds.timeoutMs ?? SHADOW_TIMEOUT_MS;
  const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", bounds.parser ?? PARSER], { env: {}, stdio: ["pipe", "pipe", "pipe"], detached: true });
  const stop = (): void => {
    // The whole group: the parser and the compiler it started.
    try {
      if (child.pid !== undefined) process.kill(-child.pid, "SIGKILL");
    } catch {
      // Already gone.
    }
  };
  let stdout = "";
  let stderr = "";
  let overflow = false;
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    stdout += chunk;
    if (stdout.length > SHADOW_OUTPUT_BYTES) {
      overflow = true;
      stop();
    }
  });
  child.stderr.on("data", (chunk) => {
    if (stderr.length < SHADOW_STDERR_BYTES) stderr += chunk.slice(0, SHADOW_STDERR_BYTES - stderr.length);
  });
  try {
    const answer = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => {
        stop();
        reject(parserFailed(`did not finish within ${timeoutMs / 1000} s`, stderr));
      }, timeoutMs);
      child.on("error", (error) => {
        clearTimeout(timer);
        reject(parserFailed(`could not start: ${error.message}`, stderr));
      });
      child.on("close", (code, signal) => {
        clearTimeout(timer);
        if (overflow) return reject(parserFailed(`answered more than ${SHADOW_OUTPUT_BYTES / 1024 / 1024} MB`, stderr));
        if (code !== 0) return reject(parserFailed(`failed (${signal ?? `exit code ${String(code)}`})`, stderr));
        resolve(stdout);
      });
      child.stdin.end(JSON.stringify({ files: [...sources] }));
    });
    let parsed: { readonly found?: unknown; readonly hints?: unknown };
    try {
      parsed = JSON.parse(answer) as { readonly found?: unknown; readonly hints?: unknown };
    } catch {
      throw parserFailed("answered something that is not JSON", stderr);
    }
    if (!Array.isArray(parsed.found)) throw parserFailed("answered without findings", stderr);
    for (const entry of parsed.found as readonly (readonly [string, Shadow | null])[]) found.set(entry[0], entry[1] ?? undefined);
    for (const name of sources.keys()) if (!found.has(name)) throw parserFailed(`did not read ${name}`, stderr);
    // Advisory: a malformed or absent list is no hint, never a failed build.
    if (Array.isArray(parsed.hints)) {
      for (const entry of parsed.hints as readonly (readonly [string, readonly ArithmeticHint[]])[]) if (sources.has(entry[0]) && Array.isArray(entry[1])) hints.set(entry[0], entry[1]);
    }
    return { found, hints };
  } finally {
    stop();
  }
}

/** What the check settled about the files of a module folder, for the sandbox (`hooks.ts`). */
export interface CheckedFiles {
  /** Each file read and found clean, to the SHA-256 (hex) of its exact bytes. */
  readonly hashes: ReadonlyMap<string, string>;
  /** Each file Node could not load as it is (not UTF-8, not strippable, not parsable), to why. */
  readonly unreadable: ReadonlyMap<string, { readonly reason: string; readonly fix: string }>;
  /** The ZN-M111 hints of the clean files, as ready messages (`arithmetic.ts`); they change nothing. */
  readonly warnings: readonly string[];
}

/**
 * Every `.ts` file but tests of the module folder `dir` (a private copy: real files and folders only),
 * read with {@link findShadowedBuilders}; the first refused use of `today`, `always` or `never`, in file
 * order, is a ZN-M092 naming the file and line. Returns the SHA-256 (hex) of the exact bytes of each
 * clean file, and why each file Node could not load as it is (not UTF-8, types Node does not strip, a
 * syntax error) is unreadable: the sandbox loads a file only when its bytes hash the same, and refuses an
 * unreadable one with that reason (`hooks.ts`), so nothing it loads differs from what was checked here.
 * An unreadable file the definitions never load (a logic file, which the bundle reads and reports itself,
 * or a disabled one) fails nothing.
 */
export async function checkModuleFiles(dir: string): Promise<CheckedFiles> {
  const sources = new Map<string, string>();
  const bytesOf = new Map<string, Uint8Array>();
  const unreadable = new Map<string, { readonly reason: string; readonly fix: string }>();
  const utf8 = new TextDecoder("utf-8", { fatal: true });
  const walk = (at: string): void => {
    for (const entry of readdirSync(join(dir, at)).sort()) {
      const name = at === "" ? entry : `${at}/${entry}`;
      const stat = lstatSync(join(dir, name));
      if (stat.isDirectory()) {
        walk(name);
      } else if (stat.isFile() && entry.endsWith(".ts") && !entry.endsWith(".test.ts")) {
        const bytes = readFileSync(join(dir, name));
        try {
          sources.set(name, utf8.decode(bytes));
          bytesOf.set(name, bytes);
        } catch {
          unreadable.set(name, { reason: `${name} is not UTF-8 text, so the check of today, always and never cannot read it`, fix: "save the file as UTF-8" });
        }
      }
    }
  };
  walk("");
  const hashes = new Map<string, string>();
  const read = await readSources(sources);
  const warnings: string[] = [];
  for (const [name, shadow] of read.found) {
    if (shadow?.unreadable === true) unreadable.set(name, { reason: `${name}:${shadow.line} ${shadow.what}`, fix: shadow.fix });
    else if (shadow !== undefined) throw new DefinitionError(`${name}:${shadow.line} ${shadow.what}`, shadow.fix, CODES.recordedCall);
    else {
      hashes.set(name, createHash("sha256").update(bytesOf.get(name) ?? new Uint8Array()).digest("hex"));
      for (const hint of read.hints.get(name) ?? []) warnings.push(arithmeticWarning(name, hint));
    }
  }
  return { hashes, unreadable, warnings };
}


/** The ZN-M111 warning for one hint, in plain words. */
export function arithmeticWarning(file: string, hint: ArithmeticHint): string {
  return `${CODES.arithmeticGet}: ${file}:${hint.line} warning: ${hint.field} is only arithmetic on its uses; write it as a formula so it runs in SQL, not in the sandbox: ${hint.field}: { formula: ${hint.formula} } (a formula gives an empty value when an operand is empty or a divisor is zero)`;
}
