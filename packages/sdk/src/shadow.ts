// The recorder reads a recorded lambda's `today()`, `always()` and `never()` as the SDK's own without
// looking at the module's scope (`interpret.ts`), so no module file may give the three names another
// meaning (ZN-M092); nor may one name anything starting with `__zn`, which the logic bundle keeps for the
// bindings of its glue and libraries (ZN-M135), or bind a global of the logic runtime (ZN-M136). This
// check runs in the build, on the private copy the sandbox is then granted (`sandbox.ts`), before any
// module code runs: it reads every `.ts` file of the copy but tests, as Node would load it (stripped of
// types by Node's own stripper, then parsed by TypeScript's own parser as an ES module,
// `shadow-parse.ts`), so a regular expression, a string, a comment or a line break is read exactly as V8
// reads it, and there is no lexer guess left to fool. It also takes the SHA-256 of the bytes it read: the
// sandbox loads only `.ts` files of the copy that are not tests and whose bytes hash the same
// (`hooks.ts`), so what runs is what was checked; a file Node could not load as it is (`unreadable`) gets
// no hash, and the sandbox refuses it with the reason.
//
// The parser runs in a child process of its own (which starts the TypeScript compiler), under `prlimit`
// with a core limit of 0 and a memory limit, `ZN_BUILD_CHECK_MEMORY_MB`, for it and its compiler each (the
// kernel's data limit, with an address space far above what V8 and Go reserve; batches are cut to fit the
// source they read under it, `parserMemory`, and a folder that needs more on its own is refused before its
// parser starts), in a process group the
// build stops: within SHADOW_TIMEOUT_MS (`ZN_BUILD_CHECK_MS`), as soon as the child exits, and
// when the answer is in. A build that is killed stops nothing, so the parser watches its stdin, which the build keeps
// open, and stops the group itself when it closes (`shadow-request.ts`, #956). Its stderr is kept up to
// SHADOW_STDERR_BYTES for the error message, apart from its stage marks (`STAGE_MARK`), of which the last names
// where a failed parser was; its answer is capped at SHADOW_OUTPUT_BYTES (`ZN_BUILD_CHECK_ANSWER_BYTES`) per folder
// plus each folder's share of its files and source (`answerBytes`, #921). Each compiler request has its own deadline
// inside the parser
// (`ZN_BUILD_CHECK_REQUEST_MS`; the batch's syntax trees, asked as one program of its sources, get it per folder;
// both that request and the time bound get the batch's size allowance on top, `sizeMs`, from
// `ZN_BUILD_CHECK_FILE_MS` and `ZN_BUILD_CHECK_MB_MS`): a compiler that stopped or did not answer in time ends the parser with
// COMPILER_STALLED, and the batch is tried once more with a new parser and compiler (CHECK_TRIES). The
// compiler runs its Go code on at most COMPILER_THREADS threads (#464). A build of many module folders sends them all to one parser (`checkFolders`), with
// both bounds multiplied by the number of folders, since starting the compiler costs more than reading a
// folder (measured: six folders 3.7 s one by one, 0.7 s together). Only the names and sizes of every
// folder's files are listed up front; a folder's files are read when its batch is sent, so the parent holds
// one batch of sources at a time. The parser also answers the source positions of each clean file's declarations
// (`positions.ts`), checked here (`readPositions`) and handed to the build with the rest (`sources.ts`).

import { constants } from "node:buffer";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { type FileHint, type HintList, MAX_HINTS, readHint } from "./arithmetic.ts";
import { BUILD_BUG_FIX, type Code, CODES, DefinitionError } from "./errors.ts";
import { NO_POSITIONS, type Position, type SourcePositions } from "./positions.ts";
import { prlimitArgs, prlimitPath } from "./prlimit.ts";
import type { PurityCode } from "./purity.ts";
import { CHECK_ANSWER_BYTES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_FILE_MS, CHECK_MB_MS, CHECK_MEMORY_MB, CHECK_MS, CHECK_REQUEST_MS } from "./settings.ts";

/**
 * Most time the parser may take over one module folder (it is capped at 32 MB by `copy.ts`); a batch of
 * folders gets it once per folder in the batch, on each try. The default of `ZN_BUILD_CHECK_MS`
 * (`settings.ts`, 1 s to 1 h).
 */
export const SHADOW_TIMEOUT_MS = CHECK_MS.fallback;
/**
 * Most time the parser waits for one answer of the compiler (`shadow-parse.ts`); the request for a batch's
 * syntax trees gets it once per folder in the batch. The default of `ZN_BUILD_CHECK_REQUEST_MS` (100 ms to 1 h).
 */
export const SHADOW_REQUEST_MS = CHECK_REQUEST_MS.fallback;
/**
 * The time each source file of a batch adds to its time bound and to its request for the syntax trees ({@link sizeMs},
 * #920), so a folder of many small files is bounded by their count as well as by its folders. The default of
 * `ZN_BUILD_CHECK_FILE_MS` (`settings.ts`, 0 to 60 s).
 */
export const SHADOW_FILE_MS = CHECK_FILE_MS.fallback;
/**
 * The time each MB (1,048,576 bytes) of a batch's source adds to the same two bounds ({@link sizeMs}, #920). The
 * default of `ZN_BUILD_CHECK_MB_MS` (`settings.ts`, 0 to 1 h).
 */
export const SHADOW_MB_MS = CHECK_MB_MS.fallback;
/**
 * The longest wait Node's timers take, 2^31 - 1 ms (about 24.8 days): a longer one warns (TimeoutOverflowWarning) and
 * fires after 1 ms. Every deadline the check computes from its settings is cut to it ({@link timerMs}), since the
 * settings' ranges allow more (`ZN_BUILD_CHECK_FILE_MS` at 60 s for 35,800 files, `ZN_BUILD_CHECK_MB_MS` at 1 h for a
 * 1 GiB folder); a raised setting then waits about 24.8 days, never 1 ms.
 */
export const TIMER_MAX_MS = 2 ** 31 - 1;
/**
 * The start of a stage mark on the parser's stderr: `<mark><ms since it started> <what it did>`, one line
 * each. Marks are not kept with the rest of its stderr; the last one goes into the error of a parser that
 * failed or ran out of time.
 */
export const STAGE_MARK = "zn-check-stage ";
/** The parser's exit code when its compiler stopped or did not answer a request in time (EX_TEMPFAIL): the batch is tried again. */
export const COMPILER_STALLED = 75;
/** How many times a batch is read when its compiler stalls: once, then once more with a new parser and compiler. */
export const CHECK_TRIES = 2;
/**
 * Most threads the compiler runs Go code on (`GOMAXPROCS`): it reads one batch of small files, and the
 * build runs it beside its sandboxes, and tests run many builds at once (measured in decisions 4 "The
 * check's own bounds").
 */
export const COMPILER_THREADS = 2;
/** Most time the parser waits for the compiler to close once it has the answer, and the build for the parser's pipes to close once it exited. */
export const SHADOW_CLOSE_MS = 2_000;
/**
 * How much of the parser's stderr is kept for the error message: its first SHADOW_STDERR_HEAD_BYTES (what failed
 * first) and the rest from its end (V8 and Go print why they died last); what lies between is dropped and counted.
 */
export const SHADOW_STDERR_BYTES = 16 * 1024;
/** How much of the end of one piece of a long stderr line is read again with the next ({@link OUT_OF_MEMORY} words are shorter). */
const STDERR_CARRY = 64;
/** How much of the start of the parser's stderr is kept, out of SHADOW_STDERR_BYTES. */
export const SHADOW_STDERR_HEAD_BYTES = 4 * 1024;
/**
 * The base of what the parser may answer on stdout per module folder (a batch: per folder in it, and each folder's
 * answer on its own), to which each folder's share of its files and source is added ({@link answerBytes}, #921):
 * more stops it. The default of `ZN_BUILD_CHECK_ANSWER_BYTES` (`settings.ts`, 4 MiB, 0 to 1 GiB).
 */
export const SHADOW_OUTPUT_BYTES = CHECK_ANSWER_BYTES.fallback;
/**
 * What each file of a folder adds to its answer bound: its entry in the findings (a finding's texts are at most a
 * few hundred bytes) and its entries in the hints and positions, apart from what its name and source add.
 */
export const ANSWER_PER_FILE = 1024;
/**
 * What each byte of a folder's source text and of its file names adds to its answer bound (#921). Every position is
 * a key token of at least one byte and a separator; in the compact form (`positions.ts` `CompactPositions`) it takes
 * one path entry and three numbers, about 30 bytes for the densest keys of a 32 MB file (12 a source byte), and a
 * name is sent at most three times, escaped at most six times as long (18 a byte). So the bound grows with what
 * produced the answer, up to {@link ANSWER_CEILING_BYTES}, the most one answer can be read in.
 */
export const ANSWER_PER_BYTE = 32;
/**
 * The most one parser answer may be, whatever its folders' bounds: V8's longest string (`node:buffer`
 * `constants.MAX_STRING_LENGTH`, 2^29 - 24 UTF-16 units on 64-bit), since the parent decodes the answer into one
 * string before it parses it, and UTF-8 bytes decode to at most as many units. A longer answer is refused (ZN-M036)
 * with a message that names this ceiling; the 500-model module of 63,000 declared keys answers about 2 MB.
 */
export const ANSWER_CEILING_BYTES = constants.MAX_STRING_LENGTH;
/**
 * The most the answer bounds of one batch's folders may add up to ({@link folderAnswerBytes}, 256 MiB, half of
 * {@link ANSWER_CEILING_BYTES}): batches are cut to it ({@link batchesOf}), so a batch's answer is never refused for
 * the folders it was put with, and the parent's bytes and their decoded text stay well inside V8's longest string.
 * A folder whose own bound is above it goes alone.
 */
export const BATCH_ANSWER_BYTES = 256 * 1024 * 1024;
/**
 * Most source bytes one parser process reads for a batch of module folders (rule 18): a build of many
 * folders sends them in batches of at most this many bytes and `SHADOW_BATCH_FOLDERS` folders, so the
 * request the parent holds, the compiler's snapshot and the batch's time and output bounds (those of one
 * folder times its folder count) never grow with the number of folders. A folder larger than this (up to
 * the copy limit) is a batch of its own. The default of `ZN_BUILD_CHECK_BATCH_BYTES` (`settings.ts`, 1 byte
 * to 256 MB), which zn-build reads: the copy limit of one folder, 32 MB.
 */
export const SHADOW_BATCH_BYTES = CHECK_BATCH_BYTES.fallback;
/**
 * Most module folders in one parser batch (see `SHADOW_BATCH_BYTES`): at most 16 x 30 s and 16 x 4 MB per
 * parser. The default of `ZN_BUILD_CHECK_BATCH_FOLDERS` (1 to 64).
 */
export const SHADOW_BATCH_FOLDERS = CHECK_BATCH_FOLDERS.fallback;
/** Deepest syntax tree node the check reads (the file is 0, a statement 1); deeper is ZN-M092. */
export const MAX_SHADOW_DEPTH = 1_000;
/**
 * The memory a parser and its compiler need before their source, each (`prlimit --data`, `prlimit.ts`): 1 GiB.
 * Measured with Node 26.13.1 and the pinned TypeScript: a parser of a few files uses about 340 MiB of data and
 * its compiler about 45 MiB, and a parser of 250 models of 30 fields (545 KB) passes under 512 MiB (decisions 4
 * "The check's own bounds").
 */
export const PARSER_MEMORY_BYTES = 1024 * 1024 * 1024;
/**
 * The memory a parser needs per byte of the source it reads (the UTF-8 bytes of the files' text, never of the
 * request's JSON, whose escapes would count some characters six times), on top of {@link PARSER_MEMORY_BYTES}:
 * batches are cut so that what they need fits under `ZN_BUILD_CHECK_MEMORY_MB` ({@link ceilingBytes}). The parser's
 * heap is half the limit ({@link PARSER_HEAP_SHARE}), and a 32 MB batch of models needs a heap of about 1.1 GB: it
 * stops at 2 GiB of data and passes at 3 GiB, and its compiler uses 1.5 GiB; the densest source measured, 32 MB of
 * nested arrays, took 3611 MiB in the parser (81 per byte above the 1 GiB) and 2920 MiB in the compiler (decisions 4
 * "The check's own bounds"). At 128 per byte a 32 MB batch gets 5 GiB.
 */
export const PARSER_MEMORY_PER_BYTE = 128;
/**
 * The address space a parser and its compiler get on top of their memory limit, each: 16 GiB. The address space
 * is not what bounds their memory (the data limit is): V8 and Go reserve far more than they use, and a tight
 * address space stopped a parser with a 15 MB heap (#920). Measured: a parser reserves 9.4 GiB on a small
 * folder and 11 GiB on a 32 MB batch when nothing limits it. It stays as a second bound, should the kernel not
 * enforce the data limit.
 */
export const PARSER_RESERVE_BYTES = 16 * 1024 * 1024 * 1024;
/**
 * The share of the memory limit V8's heap gets in the parser (`--max-old-space-size`, #930): half, the share V8
 * takes of a data limit by itself below 4 GiB (measured: 1100 MiB gives a heap of 598 MiB), which V8 left alone caps
 * near 2 GiB (5120 and 16384 MiB both gave 2144 MiB), so a larger setting gave the parser no more heap. The other
 * half holds its code, its young space, its buffers and Node's own memory.
 */
export const PARSER_HEAP_SHARE = 0.5;
/**
 * The share of the memory limit the compiler's Go heap aims to stay under (`GOMEMLIMIT`, a soft limit, #930): its
 * collector runs harder as it nears it, well before the data limit stops it (unset, a 32 MB batch reached 5.28 GiB
 * of data under a 5120 MiB limit). The rest holds what Go maps outside its heap.
 */
export const COMPILER_MEMORY_SHARE = 0.85;
/**
 * What V8 and Go print when they run out of memory, exactly (the compiler shares the parser's stderr): V8's heap
 * ("JavaScript heap out of memory", "Fatal JavaScript out of memory", "Fatal process out of memory"), an array
 * buffer it could not allocate, and Go's runtime ("fatal error: out of memory", "fatal error: runtime: out of
 * memory", "runtime: out of memory: cannot allocate"). Anything else, a module file's text quoted in an error
 * among it, is not read as out of memory.
 */
export const OUT_OF_MEMORY = /JavaScript heap out of memory|Fatal (?:JavaScript|process) out of memory|Array buffer allocation failed|^fatal error: (?:runtime: )?out of memory|^runtime: out of memory: cannot allocate/m;
/** The fix of a parser that ran out of its memory, or of a folder that needs more than it on its own. */
export const MEMORY_FIX = "raise ZN_BUILD_CHECK_MEMORY_MB, or make the module folder's source smaller (move generated or large data out of it)";

const PARSER = fileURLToPath(new URL("./shadow-parse.ts", import.meta.url));

/** What the check found in one file: where, what, and how to fix it. */
export interface Shadow {
  readonly at: number;
  readonly line: number;
  readonly what: string;
  readonly fix: string;
  /** Node could not load the file as it is (types it does not strip, a syntax error): not a refusal by itself. */
  readonly unreadable?: true;
  /** A name starting with `__zn`, which the logic bundle keeps for itself: ZN-M135 instead of ZN-M092. */
  readonly reserved?: true;
  /** A binding of a global of the logic runtime, or an assignment of one by name: ZN-M136 instead of ZN-M092. */
  readonly global?: true;
  /** A compute that is not provably pure (`purity.ts`): its code (ZN-M051, ZN-M170 to ZN-M173) instead of ZN-M092. */
  readonly code?: PurityCode;
}

/** The codes of a compute's finding (`purity.ts` `PURITY_CODES`). */
const PURITY: readonly Code[] = [CODES.impureCompute, CODES.computeName, CODES.computeNotInline, CODES.computeUnfollowed, CODES.computeUnread];

/** The code of a finding: a compute's own code, or ZN-M135, ZN-M136, ZN-M092. */
function codeOf(shadow: Shadow): Code {
  // The parser is our own process; a code it names that is not a purity code is still read as ZN-M092.
  const purity = PURITY.find((c) => c === shadow.code);
  if (purity !== undefined) return purity;
  return shadow.reserved === true ? CODES.reservedName : shadow.global === true ? CODES.runtimeGlobal : CODES.recordedCall;
}

/**
 * `where` names the module folders of a batch (`" of a, b"`), empty for one folder alone; `fix` is a slow or
 * failed parser's unless the answer itself is wrong ({@link BUILD_BUG_FIX}).
 */
function parserFailed(why: string, stderr: string, where = "", stage?: string, fix = "retry; split very large files, or raise ZN_BUILD_CHECK_MS, ZN_BUILD_CHECK_REQUEST_MS, ZN_BUILD_CHECK_FILE_MS or ZN_BUILD_CHECK_MB_MS on a slow machine"): DefinitionError {
  const tail = stderr.trim() === "" ? "" : `:\n${stderr.trim()}`;
  return new DefinitionError(`the check of today, always and never${where} ${why}${stageOf(stage)}${tail}`, fix, CODES.evaluation);
}

/**
 * The first place in each of `sources` (file name relative to the module folder, to its text) where
 * `today`, `always` or `never` is anything the allowlist (`shadow-parse.ts`) does not admit, where a
 * name starts with `__zn` (`reserved`), or where the file does not strip or parse; `undefined` for a
 * file that is clean. One parser process reads
 * them all. `bounds` is for tests: a shorter timeout and another parser script.
 *
 * @throws {DefinitionError} ZN-M036 when the parser fails, answers more than {@link answerBytes}, or
 * does not answer within SHADOW_TIMEOUT_MS.
 */
export async function findShadowedBuilders(
  sources: ReadonlyMap<string, string>,
  bounds: { readonly timeoutMs?: number; readonly requestMs?: number; readonly fileMs?: number; readonly mbMs?: number; readonly answerBytes?: number; readonly memoryMb?: number; readonly parser?: string; readonly compiler?: string } = {},
): Promise<Map<string, Shadow | undefined>> {
  return (await readSources(sources, bounds)).found;
}

/** What the parser read of the files: the ZN-M092 finding of each and, for the clean files, their ZN-M111 hints and the source positions of their declarations. */
export interface Read {
  readonly found: Map<string, Shadow | undefined>;
  readonly hints: HintList;
  readonly positions: SourcePositions;
}

/** {@link findShadowedBuilders}, with the arithmetic hints of the same parse. */
export async function readSources(sources: ReadonlyMap<string, string>, bounds: { readonly timeoutMs?: number; readonly requestMs?: number; readonly fileMs?: number; readonly mbMs?: number; readonly answerBytes?: number; readonly answerCeiling?: number; readonly memoryMb?: number; readonly parser?: string; readonly compiler?: string } = {}): Promise<Read> {
  if (sources.size === 0) return { found: new Map(), hints: { hints: [], more: 0 }, positions: NO_POSITIONS };
  const answer = answerBytes(sources, bounds.answerBytes);
  const { parsed, stderr } = await ask({ files: [...sources] }, bounds, { folders: 1, files: sources.size, bytes: sourceBytes([sources]), answer });
  return readAnswer(parsed, sources, stderr, Math.min(answer, bounds.answerCeiling ?? ANSWER_CEILING_BYTES));
}

/** What {@link ask} may be given: the bounds of one batch and its test seams. */
interface AskBounds {
  readonly timeoutMs?: number;
  readonly requestMs?: number;
  /** The time each file adds to the time bound and to the request for the syntax trees; default `ZN_BUILD_CHECK_FILE_MS`'s. */
  readonly fileMs?: number;
  /** The time each MB of source adds to the same two; default `ZN_BUILD_CHECK_MB_MS`'s. */
  readonly mbMs?: number;
  /** The memory the parser and its compiler may use, each (MiB); default `ZN_BUILD_CHECK_MEMORY_MB`'s. */
  readonly memoryMb?: number;
  readonly parser?: string;
  /** A test seam: another program the parser starts in place of the TypeScript compiler. */
  readonly compiler?: string;
  /** A test seam: a lower ceiling than {@link ANSWER_CEILING_BYTES}, which takes 512 MiB of answer to reach. */
  readonly answerCeiling?: number;
  readonly signal?: AbortSignal;
  readonly compileCache?: string;
}

/** What a parser batch holds: its module folders, their files and their source bytes. */
interface BatchSize {
  readonly folders: number;
  readonly files: number;
  readonly bytes: number;
  /** The most it may answer: the {@link answerBytes} of its folders, summed. */
  readonly answer: number;
}

/**
 * Send `request` (`files` or `groups`) to a new parser process and return its answer as JSON, with the
 * stderr it printed. Bounded by the timeout and output cap of one folder times the batch's `folders` (the timeout
 * with its size allowance on top, {@link sizeMs} of its `files` and `bytes`), and by the memory of
 * `ZN_BUILD_CHECK_MEMORY_MB` for the parser and its compiler each, which must hold what the `bytes` of source it
 * reads need (`parserMemory`); when the compiler stalls (the parser exits with COMPILER_STALLED) the batch is
 * sent again to a new parser, up to CHECK_TRIES times in all, each try with the whole time bound.
 *
 * @throws {DefinitionError} ZN-M036 when the batch needs more memory than `ZN_BUILD_CHECK_MEMORY_MB` (before
 * any parser starts), when the parser fails (out of memory too), answers too much or something not JSON, does
 * not answer in time, or its compiler stalls on every try.
 */
async function ask(request: object, bounds: AskBounds, size: BatchSize, where = ""): Promise<{ readonly parsed: unknown; readonly stderr: string }> {
  const { bytes } = size;
  const need = parserMemory(bytes);
  const memory = (bounds.memoryMb ?? CHECK_MEMORY_MB.fallback) * 1024 * 1024;
  if (need > memory) {
    throw new DefinitionError(
      `the check of today, always and never${where} needs ${String(Math.ceil(need / 1024 / 1024))} MiB of memory for its ${String(bytes)} bytes of source, more than ZN_BUILD_CHECK_MEMORY_MB (${String(memory / 1024 / 1024)} MiB)`,
      MEMORY_FIX,
      CODES.evaluation,
    );
  }
  for (let tries = 1; ; tries += 1) {
    const outcome = await askOnce(request, bounds, size, memory, where, tries);
    if ("parsed" in outcome || !outcome.stalled || tries >= CHECK_TRIES) {
      if ("parsed" in outcome) return outcome;
      throw outcome.error;
    }
  }
}

/** One try of {@link ask}: the answer, or the error with whether the compiler stalled (worth another try). */
async function askOnce(
  request: object,
  bounds: AskBounds,
  { folders, files, bytes, answer }: BatchSize,
  memory: number,
  where: string,
  tries: number,
): Promise<{ readonly parsed: unknown; readonly stderr: string } | { readonly error: DefinitionError; readonly stalled: boolean }> {
  if (bounds.signal?.aborted === true) return { error: parserFailed("was not started: the build stopped", "", where), stalled: false };
  // The batch's size allowance, on top of its time bound and of its request for the syntax trees.
  const allowance = sizeMs(files, bytes, bounds.fileMs ?? SHADOW_FILE_MS, bounds.mbMs ?? SHADOW_MB_MS);
  const timeoutMs = batchDeadlineMs(bounds.timeoutMs ?? SHADOW_TIMEOUT_MS, folders, allowance);
  const requestMs = bounds.requestMs ?? SHADOW_REQUEST_MS;
  // Never past what one answer can be read in (V8's longest string), whatever the folders' bounds.
  const outputBytes = Math.min(answer, bounds.answerCeiling ?? ANSWER_CEILING_BYTES);
  // The compiler's threads are capped (COMPILER_THREADS): the parser hands its environment to the
  // compiler it starts, and so is its Go heap's soft limit (`GOMEMLIMIT`, COMPILER_MEMORY_SHARE of the memory
  // limit), so its collector works harder before the data limit stops it. The compile cache (`compile-cache.ts`),
  // when the build has one: the parser runs no module code, so it writes the entries of the SDK and TypeScript
  // files it loads (and flushes them before it answers).
  const env = {
    GOMAXPROCS: String(COMPILER_THREADS),
    GOMEMLIMIT: String(compilerSoftLimit(memory)),
    ...(bounds.compileCache === undefined ? {} : { NODE_COMPILE_CACHE: bounds.compileCache }),
  };
  // The request, one line written whole once the parser runs (`shadow-request.ts`).
  const body = new TextEncoder().encode(`${JSON.stringify({ ...request, requestMs, sizeMs: allowance, mbMs: bounds.mbMs ?? SHADOW_MB_MS, ...(bounds.compiler === undefined ? {} : { compiler: bounds.compiler }) })}\n`);
  // V8's heap is sized from the memory limit (PARSER_HEAP_SHARE of it), never left to V8, which caps it near 2 GiB
  // whatever the data limit (#930).
  const argv = ["--disable-warning=ExperimentalWarning", `--max-old-space-size=${String(parserHeapMb(memory))}`, bounds.parser ?? PARSER];
  const child = spawn(prlimitPath(), prlimitArgs(memory + PARSER_RESERVE_BYTES, argv, memory), { env, stdio: ["pipe", "pipe", "pipe"], detached: true });
  const stop = (): void => {
    // The whole group: the parser and the compiler it started.
    try {
      if (child.pid !== undefined) process.kill(-child.pid, "SIGKILL");
    } catch {
      // Already gone.
    }
  };
  // Kept as bytes, so the cap counts bytes (a string's length counts UTF-16 units); decoded once, at the end.
  const stdout: Uint8Array[] = [];
  let answered = 0;
  let overflow = false;
  const err = new StderrReader();
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk: Uint8Array) => {
    if (overflow) return;
    answered += chunk.length;
    if (answered > outputBytes) {
      overflow = true;
      stop();
    } else stdout.push(chunk);
  });
  child.stderr.on("data", (chunk) => err.add(chunk));
  // The build stops (the startup probe refused, say): the parser and its compiler go at once.
  bounds.signal?.addEventListener("abort", stop, { once: true });
  const again = tries < CHECK_TRIES ? "" : tries > 1 ? `, on each of ${String(tries)} tries` : "";
  try {
    return await new Promise((resolve) => {
      let settled = false;
      let drained: unknown;
      const done = (outcome: { readonly parsed: unknown; readonly stderr: string } | { readonly error: DefinitionError; readonly stalled: boolean }): void => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        clearTimeout(drained);
        resolve(outcome);
      };
      const failed = (why: string, stalled = false): void => {
        if (settled) return;
        const stderr = err.end();
        // V8's own words for its heap and its array buffers, and Go's (the compiler shares the parser's stderr):
        // a parser or compiler out of memory is not tried again, and its fix names the setting that helps. Read on
        // every line as it came, so a long dump after the words (Go prints every goroutine's stack) cannot cut them.
        if (err.outOfMemory) {
          const limit = ` (out of memory: it and its compiler may use ${String(Math.floor(memory / 1024 / 1024))} MiB each, ZN_BUILD_CHECK_MEMORY_MB)`;
          done({ error: parserFailed(`${why}${limit}`, stderr, where, err.stage, MEMORY_FIX), stalled: false });
          return;
        }
        done({ error: parserFailed(why, stderr, where, err.stage), stalled });
      };
      const timer = setTimeout(() => {
        stop();
        failed(`did not finish within ${String(timeoutMs / 1000)} s (ZN_BUILD_CHECK_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS)`);
      }, timeoutMs);
      const ended = (code: number | null, signal: string | null): void => {
        if (overflow) {
          return failed(
            outputBytes < answer
              ? `answered more than ${String(outputBytes)} bytes, the most one answer can be read in (V8's longest string)`
              : `answered more than ${String(outputBytes)} bytes (ZN_BUILD_CHECK_ANSWER_BYTES and its folders' share of their files and source)`,
          );
        }
        if (code === COMPILER_STALLED) return failed(`stopped: its TypeScript compiler stopped or did not answer in time${again}`, true);
        if (code !== 0) return failed(`failed (${signal ?? `exit code ${String(code)}`})`);
        // A parser that failed is named by its exit; one that exited cleanly without its whole request answered nothing.
        if (unsent !== undefined) return failed(`exited before it took its whole request (${unsent})`);
        try {
          done({ parsed: JSON.parse(decodeChunks(stdout)) as unknown, stderr: err.end() });
        } catch {
          failed("answered something that is not JSON");
        }
      };
      child.on("error", (error) => failed(`could not start: ${error.message}`));
      // A request the parser never took (it is gone: EPIPE) is this batch's failure, reported by `ended`, never an
      // unhandled error of the build (#766).
      let unsent: string | undefined;
      child.stdin.on("error", (error) => {
        unsent ??= error.message;
      });
      // The parser exited: its group goes now. The compiler it started holds the parser's stderr (the
      // compiler's client starts it with stderr inherited), so a compiler that outlives the parser would hold
      // 'close' back until the time bound, and a stalled batch would never get its second try. Once the
      // group is stopped, the parser's pipes drain and close at once; their rest is waited for at most
      // SHADOW_CLOSE_MS.
      child.on("exit", (code, signal) => {
        stop();
        drained = setTimeout(() => ended(code, signal), SHADOW_CLOSE_MS);
      });
      child.on("close", ended);
      // Written, never ended: stdin stays open while the build lives, and the parser stops itself and its compiler
      // when it closes, so a build that is killed leaves neither behind (#956).
      child.stdin.write(body);
    });
  } finally {
    bounds.signal?.removeEventListener("abort", stop);
    stop();
    child.stdin.destroy();
  }
}

/**
 * One folder's answer: a finding (or none) for each of `sources`, and the hints of the clean files; `where` names the
 * folder in a batch. `cap` is the most its answer could be, its bound cut to the answer ceiling, which bounds the key
 * paths its positions may build ({@link pathBudget}): never more segments than a plain-form answer within that cap
 * could have held. Not the answer's own length: the compact form is shorter than the plain one by the depth of its
 * shared paths, so a third of it would refuse a sound answer of deeply nested keys.
 */
function readAnswer(raw: unknown, sources: ReadonlyMap<string, string>, stderr: string, cap: number, where = ""): Read {
  const parsed = (typeof raw === "object" && raw !== null ? raw : {}) as { readonly found?: unknown; readonly hints?: unknown; readonly more?: unknown; readonly positions?: unknown };
  if (!Array.isArray(parsed.found)) throw parserFailed("answered without findings", stderr, where);
  const found = new Map<string, Shadow | undefined>();
  for (const entry of parsed.found as readonly (readonly [string, Shadow | null])[]) found.set(entry[0], entry[1] ?? undefined);
  for (const name of sources.keys()) if (!found.has(name)) throw parserFailed(`did not read ${name}`, stderr, where);
  return { found, hints: hintsOf(parsed.hints, parsed.more, found), positions: readPositions(parsed.positions, sources, found, stderr, where, pathBudget(cap)) };
}

/** What the check settled about the files of a module folder, for the sandbox (`hooks.ts`). */
export interface CheckedFiles {
  /** Each file read and found clean, to the SHA-256 (hex) of its exact bytes. */
  readonly hashes: ReadonlyMap<string, string>;
  /** Each file Node could not load as it is (not UTF-8, not strippable, not parsable), to why. */
  readonly unreadable: ReadonlyMap<string, { readonly reason: string; readonly fix: string }>;
}

/** {@link CheckedFiles} and the ZN-M111 hints of the clean files (`arithmetic.ts`), which change nothing, and the source positions of their declarations (`sources.ts`). */
export interface ModuleFiles extends CheckedFiles {
  readonly hints: HintList;
  readonly positions: SourcePositions;
}

/**
 * Every `.ts` file but tests of the module folder `dir` (a private copy: real files and folders only),
 * read with {@link findShadowedBuilders}; the first refused use of `today`, `always` or `never`, in file
 * order, is a ZN-M092 naming the file and line, the first name starting with `__zn` a ZN-M135, and the
 * first binding or assignment of a global of the logic runtime a ZN-M136. Returns the SHA-256 (hex) of the exact bytes of each
 * clean file, and why each file Node could not load as it is (not UTF-8, types Node does not strip, a
 * syntax error) is unreadable: the sandbox loads a file only when its bytes hash the same, and refuses an
 * unreadable one with that reason (`hooks.ts`), so nothing it loads differs from what was checked here.
 * An unreadable file the definitions never load (a logic file, which the bundle reads and reports itself,
 * or a disabled one) fails nothing. `bounds` is for tests, as in {@link readSources}.
 */
export async function checkModuleFiles(dir: string, bounds: { readonly timeoutMs?: number; readonly requestMs?: number; readonly fileMs?: number; readonly mbMs?: number; readonly answerBytes?: number; readonly memoryMb?: number; readonly parser?: string } = {}): Promise<ModuleFiles> {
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
  /** One folder's time bound; default `SHADOW_TIMEOUT_MS` (zn-build: `ZN_BUILD_CHECK_MS`). */
  readonly timeoutMs?: number;
  /** One compiler request's deadline; default `SHADOW_REQUEST_MS` (zn-build: `ZN_BUILD_CHECK_REQUEST_MS`). */
  readonly requestMs?: number;
  /** The time each file adds to a batch's time bound and syntax-tree request; default `SHADOW_FILE_MS` (zn-build: `ZN_BUILD_CHECK_FILE_MS`). */
  readonly fileMs?: number;
  /** The time each MB of source adds to the same two; default `SHADOW_MB_MS` (zn-build: `ZN_BUILD_CHECK_MB_MS`). */
  readonly mbMs?: number;
  /** The base of each folder's answer bound; default `SHADOW_OUTPUT_BYTES` (zn-build: `ZN_BUILD_CHECK_ANSWER_BYTES`). */
  readonly answerBytes?: number;
  /** The memory one parser and its compiler may use, each (MiB); default `ZN_BUILD_CHECK_MEMORY_MB`'s. */
  readonly memoryMb?: number;
  readonly parser?: string;
  /** A test seam: another program each parser starts in place of the TypeScript compiler. */
  readonly compiler?: string;
  /** Default `SHADOW_BATCH_BYTES` (zn-build: `ZN_BUILD_CHECK_BATCH_BYTES`). */
  readonly batchBytes?: number;
  /** Default `SHADOW_BATCH_FOLDERS` (zn-build: `ZN_BUILD_CHECK_BATCH_FOLDERS`). */
  readonly batchFolders?: number;
  /** Aborted when the build stops: the running parser is killed and no further batch starts. */
  readonly signal?: AbortSignal;
  /** The compile cache folder the parser writes (`compile-cache.ts`); none: it compiles the SDK every time. */
  readonly compileCache?: string;
}

/** How much a folder puts in a parser batch: its files and their source bytes. */
export interface FolderSize {
  readonly files: number;
  readonly bytes: number;
  /** The UTF-8 bytes of its file names, which its answer bound counts too ({@link folderAnswerBytes}). */
  readonly names?: number;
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
  const sizes = folders.map((sources): FolderSize => ({ files: sources.size, bytes: sourceBytes([sources]) }));
  const reads: Read[] = folders.map(() => ({ found: new Map(), hints: { hints: [], more: 0 }, positions: NO_POSITIONS }));
  await readBatches(sizes, (i) => folders[i] ?? new Map(), bounds, shown, (i, read) => {
    reads[i] = read;
  });
  return reads;
}

/**
 * The batches of {@link batchesOf} over `sizes`, each read by one parser process: a batch's sources are
 * loaded (`load`) only when it is sent and dropped once its answers are read (`done`), so the parent holds
 * one batch of sources at a time, never every folder's. A batch holds no more source than the memory limit
 * admits ({@link ceilingBytes}), so only a folder that needs more on its own is refused (ZN-M036).
 */
async function readBatches(
  sizes: readonly FolderSize[],
  load: (index: number) => ReadonlyMap<string, string>,
  bounds: FolderBounds,
  shown: readonly string[],
  done: (index: number, read: Read) => void,
): Promise<void> {
  const many = sizes.length > 1;
  const maxBytes = Math.min(bounds.batchBytes ?? SHADOW_BATCH_BYTES, ceilingBytes(bounds.memoryMb));
  for (const batch of batchesOf(sizes, maxBytes, bounds.batchFolders ?? SHADOW_BATCH_FOLDERS, bounds.answerBytes)) {
    const sources = batch.map((i) => load(i));
    const where = many ? ` of ${batch.map((i) => shown[i] ?? "").join(", ")}` : "";
    if (sources.every((files) => files.size === 0)) {
      for (const i of batch) done(i, { found: new Map(), hints: { hints: [], more: 0 }, positions: NO_POSITIONS });
      continue;
    }
    const caps = sources.map((files) => answerBytes(files, bounds.answerBytes));
    const size = { folders: batch.length, files: batch.reduce((count, i) => count + (sizes[i]?.files ?? 0), 0), bytes: sourceBytes(sources), answer: caps.reduce((all, cap) => all + cap, 0) };
    const { parsed, stderr } = await ask({ groups: sources.map((files) => [...files]) }, bounds, size, where);
    const groups = typeof parsed === "object" && parsed !== null ? (parsed as { readonly groups?: unknown }).groups : undefined;
    if (!Array.isArray(groups) || groups.length !== batch.length) throw parserFailed("answered without one result per module folder", stderr, where);
    batch.forEach((index, at) => {
      const group: unknown = (groups as readonly unknown[])[at];
      const named = many ? ` of ${shown[index] ?? ""}` : "";
      const cap = caps[at] ?? 0;
      if (utf8Length(JSON.stringify(group)) > cap) throw parserFailed(`answered more than ${String(cap)} bytes for one module folder (ZN_BUILD_CHECK_ANSWER_BYTES and its share of its files and source)`, stderr, named);
      done(index, readAnswer(group, sources[at] ?? new Map(), stderr, Math.min(cap, ANSWER_CEILING_BYTES), named));
    });
  }
}

/**
 * The indexes of the folders with files, in order, cut into batches of at most `maxFolders` folders, `maxBytes`
 * source bytes and {@link BATCH_ANSWER_BYTES} of answer bounds ({@link folderAnswerBytes} over `answerBase`); a folder
 * over `maxBytes` or over that sum alone is a batch of its own.
 */
export function batchesOf(sizes: readonly FolderSize[], maxBytes: number, maxFolders: number, answerBase: number = SHADOW_OUTPUT_BYTES): number[][] {
  const batches: number[][] = [];
  let current: number[] = [];
  let bytes = 0;
  let answer = 0;
  sizes.forEach((folder, i) => {
    const { files, bytes: size } = folder;
    if (files === 0) return;
    const bound = folderAnswerBytes(folder, answerBase);
    if (current.length > 0 && (current.length >= maxFolders || bytes + size > maxBytes || answer + bound > BATCH_ANSWER_BYTES)) {
      batches.push(current);
      current = [];
      bytes = 0;
      answer = 0;
    }
    current.push(i);
    bytes += size;
    answer += bound;
  });
  if (current.length > 0) batches.push(current);
  return batches;
}

/**
 * {@link checkModuleFiles} of many module folders (private copies), read in batches by one parser process
 * each ({@link readBatches}); the result of each folder is the one it would get alone. A ZN-M092 names its
 * folder as `shown` gives it (the original folder, not the copy) when there is more than one. Only the
 * file names and sizes of every folder are listed first; a folder's files are read when its batch is
 * sent, hashed at once, and their text dropped once the batch is answered.
 */
export async function checkFolders(dirs: readonly string[], bounds: FolderBounds = {}, shown: readonly string[] = dirs): Promise<ModuleFiles[]> {
  const listed = dirs.map((dir) => listFolder(dir));
  const results: (ModuleFiles | undefined)[] = dirs.map(() => undefined);
  const loaded = new Map<number, Loaded>();
  await readBatches(
    listed.map(({ files, bytes, names }) => ({ files: files.length, bytes, names })),
    (i) => {
      const files = loadFolder(dirs[i] ?? "", listed[i]?.files ?? []);
      loaded.set(i, files);
      return files.sources;
    },
    bounds,
    shown,
    (i, read) => {
      const files = loaded.get(i);
      loaded.delete(i);
      if (files === undefined) throw parserFailed(`gave no result for ${shown[i] ?? ""}`, "");
      const where = dirs.length > 1 ? `${shown[i] ?? ""}: ` : "";
      const { hashes, unreadable } = files;
      for (const [name, shadow] of read.found) {
        if (shadow?.unreadable === true) {
          hashes.delete(name);
          unreadable.set(name, { reason: `${name}:${shadow.line} ${shadow.what}`, fix: shadow.fix });
        } else if (shadow !== undefined) throw new DefinitionError(`${where}${name}:${shadow.line} ${shadow.what}`, shadow.fix, codeOf(shadow));
      }
      results[i] = { hashes, unreadable, hints: read.hints, positions: read.positions };
    },
  );
  // A folder without files is in no batch: nothing to hash, nothing unreadable.
  return results.map((result) => result ?? { hashes: new Map(), unreadable: new Map(), hints: { hints: [], more: 0 }, positions: NO_POSITIONS });
}

/** A folder's files as its batch reads them: the text sent to the parser and, per file, its hash or why it is not UTF-8. */
interface Loaded {
  readonly sources: Map<string, string>;
  readonly hashes: Map<string, string>;
  readonly unreadable: Map<string, { readonly reason: string; readonly fix: string }>;
}

/** Every `.ts` file but tests of `dir`, by name in walk order, with their total size in bytes; nothing is read. */
function listFolder(dir: string): { readonly files: string[]; readonly bytes: number; readonly names: number } {
  const files: string[] = [];
  let bytes = 0;
  let names = 0;
  const walk = (at: string): void => {
    for (const entry of readdirSync(join(dir, at)).sort()) {
      const name = at === "" ? entry : `${at}/${entry}`;
      const stat = lstatSync(join(dir, name));
      if (stat.isDirectory()) {
        walk(name);
      } else if (stat.isFile() && entry.endsWith(".ts") && !entry.endsWith(".test.ts")) {
        files.push(name);
        bytes += stat.size;
        names += utf8Length(name);
      }
    }
  };
  walk("");
  return { files, bytes, names };
}

/** The listed `files` of `dir`: each one's text and the SHA-256 of its exact bytes, or why it is not UTF-8. */
function loadFolder(dir: string, files: readonly string[]): Loaded {
  const sources = new Map<string, string>();
  const hashes = new Map<string, string>();
  const unreadable = new Map<string, { readonly reason: string; readonly fix: string }>();
  const utf8 = new TextDecoder("utf-8", { fatal: true });
  for (const name of files) {
    const bytes = readFileSync(join(dir, name));
    try {
      sources.set(name, utf8.decode(bytes));
      hashes.set(name, createHash("sha256").update(bytes).digest("hex"));
    } catch {
      unreadable.set(name, { reason: `${name} is not UTF-8 text, so the check of today, always and never cannot read it`, fix: "save the file as UTF-8" });
    }
  }
  return { sources, hashes, unreadable };
}

// ── Stage marks and the parser's stderr (#464) ──

/** ` (it last <did something>, <s> s after it started)` for the last stage mark, or nothing without one. */
function stageOf(stage: string | undefined): string {
  if (stage === undefined) return "";
  const space = stage.indexOf(" ");
  const ms = Number(stage.slice(0, space));
  if (space < 0 || !Number.isFinite(ms)) return ` (its last stage: ${stage})`;
  return ` (its last stage, ${(ms / 1000).toFixed(1)} s after it started: ${stage.slice(space + 1)})`;
}

/**
 * The parser's stderr, read line by line: a stage mark (`STAGE_MARK`) replaces the last one, any other
 * line is kept, its first SHADOW_STDERR_HEAD_BYTES and its last SHADOW_STDERR_BYTES less those (the rest is dropped
 * and counted). A line is held until it ends, at most SHADOW_STDERR_BYTES long; a longer one is taken as it is, so
 * nothing grows unbounded.
 */
class StderrReader {
  /** The last stage mark, without its prefix. */
  stage: string | undefined;
  /** Whether a line said out of memory ({@link OUT_OF_MEMORY}), read before anything was left out. */
  outOfMemory = false;
  #head = "";
  #tail = "";
  #dropped = 0;
  #line = "";
  /** The end of the last piece of a line too long to wait for, so words split across two pieces are still read. */
  #carry = "";

  add(chunk: string): void {
    this.#line += chunk;
    for (let at = this.#line.indexOf("\n"); at >= 0; at = this.#line.indexOf("\n")) {
      this.#take(this.#line.slice(0, at + 1));
      this.#line = this.#line.slice(at + 1);
    }
    if (this.#line.length > SHADOW_STDERR_BYTES) {
      this.#take(this.#line);
      this.#line = "";
    }
  }

  /** What was kept, with the last line even if it did not end, and how much was left out between its start and its end. */
  end(): string {
    if (this.#line !== "") this.#take(this.#line);
    this.#line = "";
    return this.#dropped === 0 ? `${this.#head}${this.#tail}` : `${this.#head}\n[${String(this.#dropped)} characters left out]\n${this.#tail}`;
  }

  #take(line: string): void {
    if (line.startsWith(STAGE_MARK)) {
      this.stage = line.slice(STAGE_MARK.length).trimEnd();
      return;
    }
    if (!this.outOfMemory && OUT_OF_MEMORY.test(this.#carry + line)) this.outOfMemory = true;
    this.#carry = line.endsWith("\n") ? "" : line.slice(-STDERR_CARRY);
    const room = SHADOW_STDERR_HEAD_BYTES - this.#head.length;
    this.#head += line.slice(0, Math.max(0, room));
    this.#tail += line.slice(Math.max(0, room));
    const over = this.#tail.length - (SHADOW_STDERR_BYTES - SHADOW_STDERR_HEAD_BYTES);
    if (over > 0) {
      this.#dropped += over;
      this.#tail = this.#tail.slice(over);
    }
  }
}

/** The chunks as one text, decoded once they are joined, so a character split across two is read whole. */
function decodeChunks(chunks: readonly Uint8Array[]): string {
  const all = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
  let at = 0;
  for (const chunk of chunks) {
    all.set(chunk, at);
    at += chunk.length;
  }
  return new TextDecoder().decode(all);
}

// ── The parser's limits ──

/** The memory a parser needs for `bytes` of source ({@link sourceBytes}): {@link PARSER_MEMORY_BYTES} and {@link PARSER_MEMORY_PER_BYTE} per byte. */
export function parserMemory(bytes: number): number {
  return PARSER_MEMORY_BYTES + PARSER_MEMORY_PER_BYTE * bytes;
}

/**
 * The most source bytes a parser may read under a memory limit of `memoryMb` MiB (default
 * `ZN_BUILD_CHECK_MEMORY_MB`'s): the inverse of {@link parserMemory}, 0 at the least limit.
 */
export function ceilingBytes(memoryMb: number = CHECK_MEMORY_MB.fallback): number {
  return Math.max(0, Math.floor((memoryMb * 1024 * 1024 - PARSER_MEMORY_BYTES) / PARSER_MEMORY_PER_BYTE));
}

/** The UTF-8 bytes of the text of every file of `folders` (file name to text): what a batch's memory need is counted in. */
export function sourceBytes(folders: readonly ReadonlyMap<string, string>[]): number {
  const encoder = new TextEncoder();
  let bytes = 0;
  for (const files of folders) for (const text of files.values()) bytes += encoder.encode(text).length;
  return bytes;
}

// ── Source positions (C1, `positions.ts`) ──

/**
 * The parser's `positions` for one folder, in their compact form (`positions.ts` `CompactPositions`, #921), checked
 * entry by entry: each path entry is `[parent, segment]`, its parent -1 or an earlier entry and its segment a string;
 * each file entry `[name, positions]` names a file it was sent and read clean, once; each position is
 * `[path, line, column]`, its path an entry of the table and its line and column positive safe integers. The parser
 * is our own process, so a malformed answer is a bug of ours and fails the build (ZN-M036, with
 * {@link BUILD_BUG_FIX}), never a silently shorter `dist/sources.json`; an answer without `positions` (an older
 * parser, a test's stand-in) has none. Positions of one path share its one array. Each file sent gets the length of
 * each of its lines, counted from the text sent with the line breaks TypeScript counts ({@link lineLengths}).
 */
export function readPositions(raw: unknown, sources: ReadonlyMap<string, string>, found: ReadonlyMap<string, Shadow | undefined>, stderr = "", where = "", budget = pathBudget(answerBytes(sources))): SourcePositions {
  const lines = new Map<string, readonly number[]>();
  for (const [name, text] of sources) lines.set(name, lineLengths(text));
  if (raw === undefined) return { lines, found: [] };
  const bad = (why: string): DefinitionError => parserFailed(`answered malformed source positions (${why})`, stderr, where, undefined, BUILD_BUG_FIX);
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) throw bad("not a table of paths and files");
  const { paths: rawPaths, files: rawFiles } = raw as { readonly paths?: unknown; readonly files?: unknown };
  if (!Array.isArray(rawPaths) || !Array.isArray(rawFiles)) throw bad("not a table of paths and files");
  const pathOf = readPaths(rawPaths as readonly unknown[], budget, bad);
  const files: (readonly [string, readonly Position[]])[] = [];
  const seen = new Set<string>();
  for (const entry of rawFiles as readonly unknown[]) {
    if (!Array.isArray(entry) || entry.length !== 2) throw bad("an entry is not [file, positions]");
    const [file, list] = entry as readonly unknown[];
    if (typeof file !== "string" || !sources.has(file)) throw bad(`${JSON.stringify(file)} is not a file it was sent`);
    if (found.get(file) !== undefined) throw bad(`${file} has a finding`);
    if (seen.has(file)) throw bad(`${file} is listed twice`);
    seen.add(file);
    if (!Array.isArray(list)) throw bad(`the positions of ${file} are not a list`);
    const positions: Position[] = [];
    for (const item of list as readonly unknown[]) {
      const position = positionOf(item, pathOf);
      if (position === undefined) throw bad(`a position of ${file} is malformed`);
      positions.push(position);
    }
    files.push([file, positions]);
  }
  return { lines, found: files };
}

/**
 * The path table of a compact answer, checked entry by entry (an earlier parent or none, a text segment, no deeper than
 * {@link MAX_SHADOW_DEPTH}, the parser's own walk, and never the same parent and segment twice), as a function from an
 * index to its whole key path, or `undefined` past the table. A path is built only when a position names it, and once:
 * its segments count against `budget` ({@link pathBudget}), so a table of long chains cannot make the parent build more
 * than the plain form of the same answer would have held (#921).
 */
function readPaths(raw: readonly unknown[], budget: number, bad: (why: string) => DefinitionError): (index: unknown) => readonly string[] | undefined {
  const parents: number[] = [];
  const segments: string[] = [];
  const depths: number[] = [];
  const children = new Map<number, Set<string>>();
  for (const entry of raw) {
    const index = parents.length;
    if (!Array.isArray(entry) || entry.length !== 2) throw bad(`path ${String(index)} is not [parent, segment]`);
    const [parent, segment] = entry as readonly unknown[];
    if (typeof parent !== "number" || !Number.isSafeInteger(parent) || parent < -1 || parent >= index || typeof segment !== "string") {
      throw bad(`path ${String(index)} has no earlier parent or no text`);
    }
    const depth = parent === -1 ? 1 : (depths[parent] ?? 0) + 1;
    if (depth > MAX_SHADOW_DEPTH) throw bad(`path ${String(index)} is deeper than ${String(MAX_SHADOW_DEPTH)}`);
    let siblings = children.get(parent);
    if (siblings === undefined) {
      siblings = new Set();
      children.set(parent, siblings);
    }
    if (siblings.has(segment)) throw bad(`path ${String(index)} repeats an earlier one`);
    siblings.add(segment);
    parents.push(parent);
    segments.push(segment);
    depths.push(depth);
  }
  const built = new Map<number, readonly string[]>();
  let left = budget;
  return (index) => {
    if (typeof index !== "number" || !Number.isSafeInteger(index) || index < 0 || index >= parents.length) return undefined;
    const known = built.get(index);
    if (known !== undefined) return known;
    const depth = depths[index] ?? 0;
    left -= depth;
    if (left < 0) throw bad(`its key paths take more than ${String(budget)} segments, past what its answer bound holds`);
    const path: string[] = [];
    path.length = depth;
    for (let at = index, k = depth - 1; at !== -1 && k >= 0; at = parents[at] ?? -1, k -= 1) path[k] = segments[at] ?? "";
    built.set(index, path);
    return path;
  };
}

/** `raw` (`[path, line, column]`) as a position, its path from `pathOf`, or `undefined` when it is not one. */
function positionOf(raw: unknown, pathOf: (index: unknown) => readonly string[] | undefined): Position | undefined {
  if (!Array.isArray(raw) || raw.length !== 3) return undefined;
  const [index, line, column] = raw as readonly unknown[];
  const positive = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n > 0;
  if (!positive(line) || !positive(column)) return undefined;
  const path = pathOf(index);
  if (path === undefined) return undefined;
  return { path, line, column };
}

/**
 * The length of each line of `text` in UTF-16 code units, without its line break. The breaks are the ones the
 * parser (TypeScript) counts lines by: CR, LF, CRLF, U+2028 and U+2029, so a lone CR or a U+2028 in a string
 * moves the build's lines exactly as it moves the parser's.
 */
function lineLengths(text: string): number[] {
  const lengths: number[] = [];
  let start = 0;
  for (const found of text.matchAll(/\r\n?|[\n\u2028\u2029]/g)) {
    lengths.push(found.index - start);
    start = found.index + found[0].length;
  }
  lengths.push(text.length - start);
  return lengths;
}

// ── The parser's heap and the compiler's soft limit (#930) ──

/** V8's old space for the parser under a memory limit of `memory` bytes, in MiB: {@link PARSER_HEAP_SHARE} of it. */
export function parserHeapMb(memory: number): number {
  return Math.floor((memory * PARSER_HEAP_SHARE) / 1024 / 1024);
}

/** The compiler's Go soft memory limit (`GOMEMLIMIT`) under a memory limit of `memory` bytes, in bytes: {@link COMPILER_MEMORY_SHARE} of it. */
export function compilerSoftLimit(memory: number): number {
  return Math.floor(memory * COMPILER_MEMORY_SHARE);
}

// ── The batch's size allowance (#920) ──

/**
 * The time a batch of `files` source files and `bytes` source bytes gets on top of its time bound and of its request
 * for the syntax trees, in milliseconds: `fileMs` per file and `mbMs` per MB (1,048,576 bytes), rounded up. Both
 * bounds grew only with the batch's folders, so a folder of many files, or of large ones, was stopped for its size
 * (#920).
 */
export function sizeMs(files: number, bytes: number, fileMs: number = SHADOW_FILE_MS, mbMs: number = SHADOW_MB_MS): number {
  return fileMs * files + Math.ceil((mbMs * bytes) / (1024 * 1024));
}

// ── The answer bound (#921) ──

/**
 * The most the parser may answer for one module folder of `sources` (file name to text): `base`
 * (`ZN_BUILD_CHECK_ANSWER_BYTES`), {@link ANSWER_PER_FILE} per file and {@link ANSWER_PER_BYTE} per UTF-8 byte of
 * its file names and texts. It was a fixed 4 MiB, which source positions filled near 45,000 declared keys (#921).
 */
export function answerBytes(sources: ReadonlyMap<string, string>, base: number = SHADOW_OUTPUT_BYTES): number {
  let bytes = 0;
  let names = 0;
  for (const [name, text] of sources) {
    names += utf8Length(name);
    bytes += utf8Length(text);
  }
  return folderAnswerBytes({ files: sources.size, bytes, names }, base);
}

/**
 * The answer bound of a folder of `files` files, `bytes` of source and `names` bytes of file names: `base`,
 * {@link ANSWER_PER_FILE} per file and {@link ANSWER_PER_BYTE} per byte of both. From a listing it is an upper bound
 * of {@link answerBytes} of what is read (a byte order mark is dropped, an unreadable file is not sent).
 */
export function folderAnswerBytes({ files, bytes, names = 0 }: FolderSize, base: number = SHADOW_OUTPUT_BYTES): number {
  return base + ANSWER_PER_FILE * files + ANSWER_PER_BYTE * (bytes + names);
}

/**
 * The most key path segments the parent builds from one folder's compact positions, under an answer cap of `cap`
 * bytes (its bound, cut to {@link ANSWER_CEILING_BYTES}): a third of it, since in the plain form each segment took at
 * least three bytes (its quotes and a comma). At the ceiling, about 179 million segments.
 */
export function pathBudget(cap: number): number {
  return Math.floor(cap / 3);
}

// ── Deadlines within Node's timers (#930) ──

/** `ms`, cut to {@link TIMER_MAX_MS}: what every deadline computed from the check's settings goes through. */
export function timerMs(ms: number): number {
  return Math.min(ms, TIMER_MAX_MS);
}

/** A batch's time bound: `ZN_BUILD_CHECK_MS` per folder and its size allowance ({@link sizeMs}), within Node's timers. */
export function batchDeadlineMs(timeoutMs: number, folders: number, allowance: number): number {
  return timerMs(timeoutMs * folders + allowance);
}

/** The parser's wait for a batch's syntax trees: `ZN_BUILD_CHECK_REQUEST_MS` per folder and the size allowance, within Node's timers. */
export function treesDeadlineMs(requestMs: number, folders: number, allowance: number): number {
  return timerMs(requestMs * folders + allowance);
}

/**
 * The parser's wait for each request about one file (its syntax tree, its syntax errors): `ZN_BUILD_CHECK_REQUEST_MS`
 * and `ZN_BUILD_CHECK_MB_MS` per MB of the file, within Node's timers, so a large file is not stopped for its size.
 */
export function fileDeadlineMs(requestMs: number, bytes: number, mbMs: number): number {
  return timerMs(requestMs + Math.ceil((mbMs * bytes) / (1024 * 1024)));
}

/** The UTF-8 bytes of `text`, counted without encoding it (a lone surrogate counts 3, as TextEncoder writes U+FFFD). */
export function utf8Length(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i += 1) {
    const unit = text.charCodeAt(i);
    if (unit < 0x80) bytes += 1;
    else if (unit < 0x800) bytes += 2;
    else if (unit >= 0xd800 && unit <= 0xdbff && (text.charCodeAt(i + 1) & 0xfc00) === 0xdc00) {
      bytes += 4;
      i += 1;
    } else bytes += 3;
  }
  return bytes;
}
