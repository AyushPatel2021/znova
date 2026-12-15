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
// SHADOW_OUTPUT_BYTES. A build of many module folders sends them all to one parser (`checkFolders`), with
// both bounds multiplied by the number of folders, since starting the compiler costs more than reading a
// folder (measured: six folders 3.7 s one by one, 0.7 s together).

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { type FileHint, type HintList, MAX_HINTS, readHint } from "./arithmetic.ts";
import { COPY_LIMIT_BYTES } from "./copy.ts";
import { CODES, DefinitionError } from "./errors.ts";

/** Most time the parser may take over one module folder (it is capped at 32 MB by `copy.ts`); a batch of folders gets it once per folder in the batch. */
export const SHADOW_TIMEOUT_MS = 30_000;
/** Most time the parser waits for the compiler to close once it has the answer. */
export const SHADOW_CLOSE_MS = 2_000;
/** How much of the parser's stderr is kept for the error message; the rest is dropped. */
export const SHADOW_STDERR_BYTES = 16 * 1024;
/** Most the parser may answer on stdout per module folder (a batch: per folder in it, and each folder's answer on its own); more stops it. */
export const SHADOW_OUTPUT_BYTES = 4 * 1024 * 1024;
/**
 * Most source bytes one parser process reads for a batch of module folders (rule 18): a build of many
 * folders sends them in batches of at most this many bytes and `SHADOW_BATCH_FOLDERS` folders, so the
 * request the parent holds, the compiler's snapshot and the batch's time and output bounds (those of one
 * folder times its folder count) never grow with the number of folders. A folder larger than this (up to
 * the copy limit) is a batch of its own. Default: the copy limit of one folder, 32 MB.
 */
export const SHADOW_BATCH_BYTES = COPY_LIMIT_BYTES;
/** Most module folders in one parser batch (see `SHADOW_BATCH_BYTES`): at most 16 x 30 s and 16 x 4 MB per parser. */
export const SHADOW_BATCH_FOLDERS = 16;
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

/** `where` names the module folders of a batch (`" of a, b"`), empty for one folder alone. */
function parserFailed(why: string, stderr: string, where = ""): DefinitionError {
  const tail = stderr.trim() === "" ? "" : `:\n${stderr.trim()}`;
  return new DefinitionError(`the check of today, always and never${where} ${why}${tail}`, "retry; split very large files", CODES.evaluation);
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

/** What the parser read of the files: the ZN-M092 finding of each and, for the clean files, their ZN-M111 hints. */
export interface Read {
  readonly found: Map<string, Shadow | undefined>;
  readonly hints: HintList;
}

/** {@link findShadowedBuilders}, with the arithmetic hints of the same parse. */
export async function readSources(sources: ReadonlyMap<string, string>, bounds: { readonly timeoutMs?: number; readonly parser?: string } = {}): Promise<Read> {
  if (sources.size === 0) return { found: new Map(), hints: { hints: [], more: 0 } };
  const { parsed, stderr } = await ask({ files: [...sources] }, bounds, 1);
  return readAnswer(parsed, sources, stderr);
}

/**
 * Send `request` to a new parser process and return its answer as JSON, with the stderr it printed.
 * Bounded by the timeout and output cap of one folder times `folders`.
 *
 * @throws {DefinitionError} ZN-M036 when the parser fails, answers too much or something not JSON, or
 * does not answer in time.
 */
async function ask(request: unknown, bounds: { readonly timeoutMs?: number; readonly parser?: string; readonly signal?: AbortSignal }, folders: number, where = ""): Promise<{ readonly parsed: unknown; readonly stderr: string }> {
  if (bounds.signal?.aborted === true) throw parserFailed("was not started: the build stopped", "", where);
  const timeoutMs = (bounds.timeoutMs ?? SHADOW_TIMEOUT_MS) * folders;
  const outputBytes = SHADOW_OUTPUT_BYTES * folders;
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
    if (stdout.length > outputBytes) {
      overflow = true;
      stop();
    }
  });
  child.stderr.on("data", (chunk) => {
    if (stderr.length < SHADOW_STDERR_BYTES) stderr += chunk.slice(0, SHADOW_STDERR_BYTES - stderr.length);
  });
  // The build stops (the startup probe refused, say): the parser and its compiler go at once.
  bounds.signal?.addEventListener("abort", stop, { once: true });
  try {
    const answer = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => {
        stop();
        reject(parserFailed(`did not finish within ${timeoutMs / 1000} s`, stderr, where));
      }, timeoutMs);
      child.on("error", (error) => {
        clearTimeout(timer);
        reject(parserFailed(`could not start: ${error.message}`, stderr, where));
      });
      child.on("close", (code, signal) => {
        clearTimeout(timer);
        if (overflow) return reject(parserFailed(`answered more than ${outputBytes / 1024 / 1024} MB`, stderr, where));
        if (code !== 0) return reject(parserFailed(`failed (${signal ?? `exit code ${String(code)}`})`, stderr, where));
        resolve(stdout);
      });
      child.stdin.end(JSON.stringify(request));
    });
    try {
      return { parsed: JSON.parse(answer) as unknown, stderr };
    } catch {
      throw parserFailed("answered something that is not JSON", stderr, where);
    }
  } finally {
    bounds.signal?.removeEventListener("abort", stop);
    stop();
  }
}

/** One folder's answer: a finding (or none) for each of `sources`, and the hints of the clean files; `where` names the folder in a batch. */
function readAnswer(raw: unknown, sources: ReadonlyMap<string, string>, stderr: string, where = ""): Read {
  const parsed = (typeof raw === "object" && raw !== null ? raw : {}) as { readonly found?: unknown; readonly hints?: unknown; readonly more?: unknown };
  if (!Array.isArray(parsed.found)) throw parserFailed("answered without findings", stderr, where);
  const found = new Map<string, Shadow | undefined>();
  for (const entry of parsed.found as readonly (readonly [string, Shadow | null])[]) found.set(entry[0], entry[1] ?? undefined);
  for (const name of sources.keys()) if (!found.has(name)) throw parserFailed(`did not read ${name}`, stderr, where);
  return { found, hints: hintsOf(parsed.hints, parsed.more, found) };
}

/** What the check settled about the files of a module folder, for the sandbox (`hooks.ts`). */
export interface CheckedFiles {
  /** Each file read and found clean, to the SHA-256 (hex) of its exact bytes. */
  readonly hashes: ReadonlyMap<string, string>;
  /** Each file Node could not load as it is (not UTF-8, not strippable, not parsable), to why. */
  readonly unreadable: ReadonlyMap<string, { readonly reason: string; readonly fix: string }>;
}

/** {@link CheckedFiles} and the ZN-M111 hints of the clean files (`arithmetic.ts`), which change nothing. */
export interface ModuleFiles extends CheckedFiles {
  readonly hints: HintList;
}

/**
 * Every `.ts` file but tests of the module folder `dir` (a private copy: real files and folders only),
 * read with {@link findShadowedBuilders}; the first refused use of `today`, `always` or `never`, in file
 * order, is a ZN-M092 naming the file and line. Returns the SHA-256 (hex) of the exact bytes of each
 * clean file, and why each file Node could not load as it is (not UTF-8, types Node does not strip, a
 * syntax error) is unreadable: the sandbox loads a file only when its bytes hash the same, and refuses an
 * unreadable one with that reason (`hooks.ts`), so nothing it loads differs from what was checked here.
 * An unreadable file the definitions never load (a logic file, which the bundle reads and reports itself,
 * or a disabled one) fails nothing. `bounds` is for tests, as in {@link readSources}.
 */
export async function checkModuleFiles(dir: string, bounds: { readonly timeoutMs?: number; readonly parser?: string } = {}): Promise<ModuleFiles> {
  const [files] = await checkFolders([dir], bounds);
  if (files === undefined) throw parserFailed(`gave no result for ${dir}`, "");
  return files;
}

/**
 * The parser's `hints` and `more`, checked entry by entry: each entry `[name, hints]` names a file it read
 * clean, each hint has the shape `readHint` accepts, at most MAX_HINTS are kept (the rest count in
 * `more`). Advisory: anything malformed is skipped, never a failed build.
 */
function hintsOf(raw: unknown, rawMore: unknown, found: ReadonlyMap<string, Shadow | undefined>): HintList {
  const hints: FileHint[] = [];
  let more = typeof rawMore === "number" && Number.isSafeInteger(rawMore) && rawMore > 0 ? rawMore : 0;
  if (!Array.isArray(raw)) return { hints, more };
  for (const entry of raw as readonly unknown[]) {
    if (!Array.isArray(entry) || entry.length !== 2) continue;
    const [file, list] = entry as readonly unknown[];
    if (typeof file !== "string" || !found.has(file) || found.get(file) !== undefined || !Array.isArray(list)) continue;
    for (const item of list as readonly unknown[]) {
      const hint = readHint(item);
      if (hint === undefined) continue;
      if (hints.length < MAX_HINTS) hints.push({ ...hint, file });
      else more += 1;
    }
  }
  return { hints, more };
}

// ── Many module folders, one parser process ──

/** Test seams of {@link readFolders}: a shorter timeout, another parser script, smaller batches. */
export interface FolderBounds {
  readonly timeoutMs?: number;
  readonly parser?: string;
  /** Default `SHADOW_BATCH_BYTES`. */
  readonly batchBytes?: number;
  /** Default `SHADOW_BATCH_FOLDERS`. */
  readonly batchFolders?: number;
  /** Aborted when the build stops: the running parser is killed and no further batch starts. */
  readonly signal?: AbortSignal;
}

/**
 * {@link readSources} of many module folders' files (one map per folder, `shown` names them in errors),
 * read in batches of at most `SHADOW_BATCH_FOLDERS` folders and `SHADOW_BATCH_BYTES` source bytes, one
 * parser process per batch, so the compiler starts once per batch. Each folder's answer is read, its
 * hints capped and its size checked against the one-folder output cap as if it came alone; time is
 * pooled within a batch (one folder's time bound times the batch's folders). A folder with no files
 * gets an empty answer without a parser.
 */
export async function readFolders(folders: readonly ReadonlyMap<string, string>[], bounds: FolderBounds = {}, shown: readonly string[] = folders.map((_, i) => `folder ${String(i + 1)}`)): Promise<Read[]> {
  const reads: Read[] = folders.map(() => ({ found: new Map(), hints: { hints: [], more: 0 } }));
  for (const batch of batchesOf(folders, bounds.batchBytes ?? SHADOW_BATCH_BYTES, bounds.batchFolders ?? SHADOW_BATCH_FOLDERS)) {
    const where = folders.length > 1 ? ` of ${batch.map((i) => shown[i] ?? "").join(", ")}` : "";
    const { parsed, stderr } = await ask({ groups: batch.map((i) => [...(folders[i] ?? new Map<string, string>())]) }, bounds, batch.length, where);
    const groups = typeof parsed === "object" && parsed !== null ? (parsed as { readonly groups?: unknown }).groups : undefined;
    if (!Array.isArray(groups) || groups.length !== batch.length) throw parserFailed("answered without one result per module folder", stderr, where);
    batch.forEach((index, at) => {
      const group: unknown = (groups as readonly unknown[])[at];
      const named = folders.length > 1 ? ` of ${shown[index] ?? ""}` : "";
      if (JSON.stringify(group).length > SHADOW_OUTPUT_BYTES) throw parserFailed(`answered more than ${SHADOW_OUTPUT_BYTES / 1024 / 1024} MB for one module folder`, stderr, named);
      reads[index] = readAnswer(group, folders[index] ?? new Map(), stderr, named);
    });
  }
  return reads;
}

/**
 * The indexes of the folders with files, in order, cut into batches of at most `maxFolders` folders and
 * `maxBytes` UTF-8 source bytes; a folder over `maxBytes` alone is a batch of its own.
 */
export function batchesOf(folders: readonly ReadonlyMap<string, string>[], maxBytes: number, maxFolders: number): number[][] {
  const batches: number[][] = [];
  let current: number[] = [];
  let bytes = 0;
  const encoder = new TextEncoder();
  folders.forEach((sources, i) => {
    if (sources.size === 0) return;
    let size = 0;
    for (const text of sources.values()) size += encoder.encode(text).length;
    if (current.length > 0 && (current.length >= maxFolders || bytes + size > maxBytes)) {
      batches.push(current);
      current = [];
      bytes = 0;
    }
    current.push(i);
    bytes += size;
  });
  if (current.length > 0) batches.push(current);
  return batches;
}

/**
 * {@link checkModuleFiles} of many module folders (private copies), read in batches by one parser process
 * each ({@link readFolders}); the result of each folder is the one it would get alone. A ZN-M092 names its folder as `shown` gives it
 * (the original folder, not the copy) when there is more than one.
 */
export async function checkFolders(dirs: readonly string[], bounds: FolderBounds = {}, shown: readonly string[] = dirs): Promise<ModuleFiles[]> {
  const walked = dirs.map((dir) => walkFolder(dir));
  const reads = await readFolders(
    walked.map((w) => w.sources),
    bounds,
    shown,
  );
  return walked.map(({ bytesOf, unreadable }, i) => {
    const read = reads[i];
    if (read === undefined) throw parserFailed(`gave no result for ${shown[i] ?? ""}`, "");
    const where = dirs.length > 1 ? `${shown[i] ?? ""}: ` : "";
    const hashes = new Map<string, string>();
    for (const [name, shadow] of read.found) {
      if (shadow?.unreadable === true) unreadable.set(name, { reason: `${name}:${shadow.line} ${shadow.what}`, fix: shadow.fix });
      else if (shadow !== undefined) throw new DefinitionError(`${where}${name}:${shadow.line} ${shadow.what}`, shadow.fix, CODES.recordedCall);
      else hashes.set(name, createHash("sha256").update(bytesOf.get(name) ?? new Uint8Array()).digest("hex"));
    }
    return { hashes, unreadable, hints: read.hints };
  });
}

/** Every `.ts` file but tests of `dir`: its text, or why it is not UTF-8, and its exact bytes. */
function walkFolder(dir: string): {
  readonly sources: Map<string, string>;
  readonly bytesOf: Map<string, Uint8Array>;
  readonly unreadable: Map<string, { readonly reason: string; readonly fix: string }>;
} {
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
  return { sources, bytesOf, unreadable };
}
