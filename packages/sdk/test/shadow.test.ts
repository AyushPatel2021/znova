// today, always and never mean the SDK's own (ZN-M092): every .ts file is read with TypeScript's own
// parser, so no regular expression, string, comment or line break can hide a binding from the check.

import assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { chmodSync, existsSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import * as module from "node:module";
import * as path from "node:path";
import { join } from "node:path";
import process from "node:process";
import { test } from "node:test";
import * as url from "node:url";

import { DefinitionError } from "../src/errors.ts";
import { CHECK_ANSWER_BYTES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_FILE_MS, CHECK_MB_MS, CHECK_MEMORY_MB, CHECK_MS, CHECK_REQUEST_MS, COPY_BYTES, wholeSetting } from "../src/settings.ts";
import { batchesOf, ceilingBytes, CHECK_TRIES, checkFolders, checkModuleFiles, findShadowedBuilders, MAX_SHADOW_DEPTH, MEMORY_FIX, OUT_OF_MEMORY, PARSER_HEAP_SHARE, PARSER_MEMORY_BYTES, PARSER_MEMORY_PER_BYTE, PARSER_RESERVE_BYTES, parserHeapMb, parserMemory, readFolders, readSources, SHADOW_BATCH_BYTES, SHADOW_BATCH_FOLDERS, SHADOW_OUTPUT_BYTES, SHADOW_FILE_MS, SHADOW_MB_MS, SHADOW_STDERR_BYTES, SHADOW_STDERR_HEAD_BYTES, sizeMs, sourceBytes, batchDeadlineMs, compilerSoftLimit, fileDeadlineMs, TIMER_MAX_MS, timerMs, treesDeadlineMs, utf8Length, ANSWER_PER_BYTE, ANSWER_PER_FILE, answerBytes, ANSWER_CEILING_BYTES, BATCH_ANSWER_BYTES, folderAnswerBytes } from "../src/shadow.ts";
import { build, MODULE_TS, REPO, withScratch, writeModule } from "./helpers.ts";

const SDK = 'import { always, f, model, never, today } from "@znova/sdk";\n';

/** Each source's finding, read in one parser run. */
async function check(sources: readonly string[]): Promise<(string | undefined)[]> {
  const found = await findShadowedBuilders(new Map(sources.map((text, i) => [`f${i}.ts`, text])));
  return sources.map((_, i) => found.get(`f${i}.ts`)?.what);
}

test("a module file may import today, always and never from the SDK, call them, read ctx.today and use the type never", async () => {
  const clean = [
    `${SDK}export const m = model({ access: { rules: { all: { where: () => always() } } } });`,
    `${SDK}const rule = (o: any) => o.ordered_on.lt(today().minus(30, "days")).or(never());`,
    `${SDK}const get = (ctx: any) => ctx.today; const later = (ctx: any) => ctx?.today; const maybe = () => today?.();`,
    'import { f } from "@znova/sdk";\nconst x = "today always never"; // today()\n/* never() */\n',
    `${SDK}const t = \`\${today()}\`;`,
    `${SDK}export type Nothing = never;\nconst fail = (): never => { throw new Error("x"); };\ninterface I { today: string; always(): void }\ntype T = { never: typeof today };\nlet v = 1 as unknown as never;`,
    // Read as JavaScript reads them; the old token scan had to refuse these as ambiguous.
    `${SDK}const x = function () {} / 2;`,
    `${SDK}class A {} /'/;`,
    `${SDK}const of = 4; const h = of / 2;`,
    `${SDK}const half = ({ a: 1 }).a / 2 + ({} as any) / 3; const r = (o: any) => o.d.lt(today());`,
    `${SDK}let x = 1;\nconst y = x++ / 2 / 3;\nif (y) /re/.test("s");`,
  ];
  assert.deepEqual(await check(clean), clean.map(() => undefined));
});

test("any other meaning of today, always or never in a module file is refused", async () => {
  const cases: readonly (readonly [string, string, RegExp])[] = [
    ["a module const", 'import { f } from "@znova/sdk";\nconst always = () => never();', /binds or uses always/],
    ["a module let", `${SDK.replace("today, ", "")}let today = () => "posted";`, /binds or uses today/],
    ["a function declaration", 'import { f } from "@znova/sdk";\nfunction today() { return "posted"; }', /declares a function or method named today/],
    ["an enclosing-scope const", `${SDK}export const m = (() => { const today = () => 1; return (o: any) => o.d.lt(today()); })();`, /binds or uses today/],
    ["a parameter", `${SDK}const make = (today: any) => (o: any) => o.d.lt(today());`, /binds or uses today/],
    ["a destructured parameter", `${SDK}const make = ({ always }: any) => () => always();`, /binds or uses always/],
    ["a destructured const", `${SDK}const { never: always } = helpers;`, /binds or uses never/],
    ["import { never as always }", 'import { never as always } from "@znova/sdk";\nconst r = () => always();', /binds or uses never/],
    ["import { always as a }", 'import { always as a } from "@znova/sdk";\n', /binds or uses always/],
    ["an import from another file", 'import { today } from "./lib/dates.ts";\nconst r = (o: any) => o.d.lt(today());', /binds or uses today/],
    ["a default import", 'import today from "./lib/dates.ts";\n', /binds or uses today/],
    ["a namespace import", 'import * as always from "./lib/x.ts";\n', /binds or uses always/],
    // Node strips type-only imports, so they bind nothing, and a call of the name then reaches a global.
    ["a type-only specifier", 'import { type today } from "@znova/sdk";\ntoday();\n', /calls today\(\) without importing it/],
    ["a type-only import", 'import type { always } from "@znova/sdk";\nalways();\n', /calls always\(\) without importing it/],
    ["a missing import", 'import { f } from "@znova/sdk";\nconst r = () => always();', /calls always\(\) without importing it/],
    ["a missing import plus globalThis.always", 'import { f } from "@znova/sdk";\n(globalThis as any).always = () => 1;\nconst r = () => always();', /assigns the property \.always/],
    ["a compound property assignment", `${SDK}ctx.today ??= 1;`, /assigns the property \.today/],
    ["an increment", `${SDK}ctx.today++;`, /assigns the property \.today/],
    ["a destructuring assignment", `${SDK}[ctx.today] = [1];`, /assigns the property \.today/],
    ["a for-of target", `${SDK}for (ctx.never of [1]) {}`, /assigns the property \.never/],
    ["an object method", `${SDK}const o = { today() { return 1; } };`, /declares a method named today/],
    ["a class method", `${SDK}class A { x() {} today() { return 1; } }`, /declares a method named today/],
    ["a getter", `${SDK}const o = { get today() { return 1; } };`, /declares a function or method named today/],
    ["a generator", `${SDK}function* always() {}`, /declares a function or method named always/],
    ["an escaped binding", `${SDK}const tod\\u0061y = 1;`, /binds or uses today/],
    ["an export alias", `${SDK}export { never as always };`, /binds or uses never/],
    ["passed as a value", `${SDK}const r = { where: always };`, /binds or uses always/],
    ["an object key", `${SDK}const r = { today: 1 };`, /binds or uses today/],
    ["a constructor call", `${SDK}new today();`, /binds or uses today/],
    ["a parenthesised call", `${SDK}(today)();`, /binds or uses today/],
  ];
  const found = await check(cases.map(([, source]) => source));
  cases.forEach(([name, , message], i) => assert.match(found[i] ?? "accepted", message, name));
});

test("a / is read as the language reads it: every token-scan blind spot of rev40g and rev40h finds the binding", async () => {
  const cases: readonly (readonly [string, string])[] = [
    // rev40g: a / after ) or }.
    ["if head", `${SDK}{ if (1) /'/; const always = () => "LOCAL"; //'\n}`],
    ["regex and division after )", `${SDK}if (b) /'/; x = (a) / 2 + '/'; const always = 1; //'`],
    ["for-of head", `${SDK}for (const x of [1]) /'/; const never = 1; //'`],
    ["while head", `${SDK}while (x) /'/; const today = 1; //'`],
    ["keyword as property", `${SDK}x = a.return / 2 + '/'; const always = 1; //'`],
    ["after a block", `${SDK}try {} finally {} /'/; const always = 1; //'`],
    // rev40h: prefix ++ and --.
    ["prefix ++", `${SDK}++/'/.lastIndex; const always = 1; //'`],
    ["prefix --", `${SDK}--/'/.lastIndex; const never = 1; //'`],
    // rev40h: a line break ends the statement before a / that starts a line.
    ["let then a line", `${SDK}let x\n/'/.test(""); const always = 1; //'`],
    ["break then a line", `${SDK}a: { break a\n/'/.test(""); const today = 1; //'\n}`],
    ["continue then a line", `${SDK}for (;;) { continue\n/'/.test(""); const never = 1; //'\n}`],
    ["debugger then a line", `${SDK}debugger\n/'/.test(""); const always = 1; //'`],
    // rev40h: export default, a { in a for head, return then a line.
    ["export default", `${SDK}export default /'/; const never = 1; //'`],
    ["function in a for head", `${SDK}for (const g of [function () {}]) /'/.test(""); const always = 1; //'`],
    ["object in a for head", `${SDK}for (let o: any = { a: 1 }; o; o = null) /'/.test(""); const today = 1; //'`],
    ["return then a block", `${SDK}function g() { return\n{}\n/'/.test(""); const today = 1; //'\n}`],
    ["yield then a block", `${SDK}function* g() { yield\n{}\n/'/.test(""); const always = 1; //'\n}`],
  ];
  const found = await check(cases.map(([, source]) => source));
  cases.forEach(([name], i) => assert.match(found[i] ?? "accepted", /binds or uses (always|never|today)/, name));
});

test("a file Node cannot strip or the parser cannot read is refused, never skipped", async () => {
  const found = await check([`${SDK}let = {`, `${SDK}const x = /'/;\n'unclosed`, `${SDK}enum E { A }`, `${SDK}const x = 1;\nconst y = <T,>(v: T) => v;\ndeclare const z: number;`]);
  assert.match(found[0] ?? "accepted", /cannot be stripped|does not parse/);
  assert.match(found[1] ?? "accepted", /cannot be stripped|does not parse/);
  assert.match(found[2] ?? "accepted", /cannot be stripped of its types as Node loads it/);
  assert.equal(found[3], undefined, "erasable TypeScript strips and parses");
});

test("the check reads the JavaScript Node runs: code inside extends (...) or an instantiation f<T> is read (rev40i)", async () => {
  const cases: readonly (readonly [string, string])[] = [
    ["class extends", `${SDK}class A extends (() => { const always = 1; void always; return Object; })() {}\nexport { A };`],
    ["class extends with type arguments", `${SDK}class B<T> extends (function () { const never = 1; void never; return Array; })()<number> {}\nexport { B };`],
    ["instantiation expression", `${SDK}const g = (function () { const today = 1; void today; return <T,>(v: T) => v; })<string>;\nexport { g };`],
    ["implements stays a type", `${SDK}interface Today { today(): void }\nclass C implements Today { x() {} }\nexport { C };`],
  ];
  const found = await check(cases.map(([, source]) => source));
  assert.match(found[0] ?? "accepted", /binds or uses always/, "class extends");
  assert.match(found[1] ?? "accepted", /binds or uses never/, "class extends with type arguments");
  assert.match(found[2] ?? "accepted", /binds or uses today/, "instantiation expression");
  assert.equal(found[3], undefined, "an interface is erased");
});

test("a file with no import or export is read as the ES module Node loads it as: await /re/ is a regular expression (rev40i)", async () => {
  const found = await check(["await /'/; const always = 1; //'\n", "const t = await Promise.resolve(1);\nconst never = t / 2; //'\n"]);
  assert.match(found[0] ?? "accepted", /binds or uses always/);
  assert.match(found[1] ?? "accepted", /binds or uses never/);
});

test("the syntax tree is read to MAX_SHADOW_DEPTH levels; one more is refused before the walk goes on", async () => {
  // `{{...{x;}...}}`: the outer block is depth 1, each block one more, `x;` below the last, `x` at blocks + 2.
  // Blocks, not parentheses: Node's type stripper spends a few stack frames per block but many per
  // parenthesis, so a thousand parentheses can overflow its stack (a refusal of its own, "cannot be
  // stripped") before the walk this test is about ever runs, depending on how far its code has been compiled.
  const nested = (blocks: number): string => `${"{".repeat(blocks)}x;${"}".repeat(blocks)}\nexport {};\n`;
  const [atLimit, above] = await check([nested(MAX_SHADOW_DEPTH - 2), nested(MAX_SHADOW_DEPTH - 1)]);
  assert.equal(atLimit, undefined);
  assert.match(above ?? "accepted", new RegExp(`nests deeper than ${MAX_SHADOW_DEPTH} levels`));
});

test("every .ts file of the folder is read, nested or not, and the finding names its file and line", async () => {
  await withScratch(async (dir) => {
    // Tests are never loaded by the definitions (hooks.ts refuses them), so they are not read.
    const clean = writeModule(join(dir, "clean"), {
      "module.ts": `${SDK}export {};\n`,
      "models/a.ts": `${SDK}export const r = () => today();\n`,
      "models/a.test.ts": "this is not even code",
      "notes.md": "const always = 1;\n",
    });
    // The SHA-256 of the exact bytes of every file read, for the sandbox's load hook.
    const { hashes, unreadable } = await checkModuleFiles(clean);
    assert.equal(unreadable.size, 0);
    assert.deepEqual([...hashes.keys()], ["models/a.ts", "module.ts"]);
    assert.equal(hashes.get("module.ts"), createHash("sha256").update(`${SDK}export {};\n`, "utf8").digest("hex"));
    const latin = writeModule(join(dir, "latin"), { "module.ts": `${SDK}export {};\n` });
    writeFileSync(join(latin, "models.ts"), new Uint8Array([0x63, 0x6f, 0x6e, 0x73, 0x74, 0x20, 0xe9, 0x3d, 0x31, 0x3b]));
    // Files Node cannot load as they are get no hash and a reason, which the sandbox answers with.
    writeFileSync(join(latin, "enum.ts"), `${SDK}export enum E { A }\n`);
    const odd = await checkModuleFiles(latin);
    assert.deepEqual([...odd.hashes.keys()], ["module.ts"]);
    assert.match(odd.unreadable.get("models.ts")?.reason ?? "", /^models\.ts is not UTF-8 text/);
    assert.match(odd.unreadable.get("enum.ts")?.reason ?? "", /^enum\.ts:1 cannot be stripped of its types/);
    // A file nothing imports is still read: the sandbox may load any .ts file of the folder.
    const nested = writeModule(join(dir, "nested"), { "module.ts": `${SDK}export {};\n`, "lib/deep/unused.ts": `${SDK}\nexport const always = 1;\n` });
    await assert.rejects(() => checkModuleFiles(nested), /ZN-M092: lib\/deep\/unused\.ts:3 binds or uses always/);
  });
});

// The hang fixture prints its grandchild's pid when node has started, which can be late on a busy machine; the bound must
// leave room for that (it counts from the spawn), so it is seconds. No test bounds how long a run took (CI load would
// trip it): the message names the path that ended the run, and any other time limit is set far above every run. A kill
// is signalled, not instant, so a wait for a process to be gone polls, and gives up only long after any real kill.
const HANG_BOUND_MS = 15_000;
const GONE_MS = 60_000;
const FAR_MS = 300_000;

test("the parser is bounded: stopped with what it started at the timeout, answered for as soon as it dies, stderr capped", async () => {
  const fixture = (name: string): string => new URL(`./fixtures/shadow/${name}.ts`, import.meta.url).pathname;
  const one = new Map([["a.ts", "export {};\n"]]);
  // The time bound and the batch's size allowance on top (#920): 500 ms for its one file and 1 ms per byte of its 11.
  const hung = await findShadowedBuilders(one, { timeoutMs: HANG_BOUND_MS, fileMs: 500, mbMs: 1024 * 1024, parser: fixture("hang") }).then(
    () => "answered",
    (e: unknown) => (e instanceof Error ? e.message : String(e)),
  );
  const bound = (HANG_BOUND_MS + 500 + 11) / 1000;
  assert.match(hung, new RegExp(`ZN-M036: the check of today, always and never did not finish within ${String(bound)} s \\(ZN_BUILD_CHECK_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS\\) \\(its last stage, 1\\.5 s after it started: read the request\\):\n`));
  assert.ok(hung.length < SHADOW_STDERR_BYTES + 500, `stderr kept to its cap: ${hung.length}`);
  // Its start and its end are kept, and what lies between is counted: 1 MiB of "e" after the pid line, of which the
  // kept end holds the last SHADOW_STDERR_BYTES - SHADOW_STDERR_HEAD_BYTES.
  const pidLine = /\):\n(\d+\n)/.exec(hung)?.[1] ?? "";
  const dropped = pidLine.length + 1024 * 1024 - SHADOW_STDERR_BYTES;
  assert.ok(hung.includes(`\n[${String(dropped)} characters left out]\n${"e".repeat(SHADOW_STDERR_BYTES - SHADOW_STDERR_HEAD_BYTES)}`), hung.slice(-200));
  assert.ok(hung.endsWith("e"), "the end of stderr is kept");
  // The whole group is gone: the grandchild the parser started (its pid is the first stderr line).
  const pid = Number(/\):\n(\d+)\n/.exec(hung)?.[1]);
  assert.ok(pid > 0, "the parser printed its grandchild's pid before the bound");
  // The kill is signalled, not instant: poll for the process to be gone, up to a deadline.
  const deadline = Date.now() + GONE_MS;
  let gone = false;
  while (!gone && Date.now() < deadline) {
    try {
      process.kill(pid, "SIGCONT");
      await new Promise<void>((done) => setTimeout(() => done(), 25));
    } catch (e) {
      assert.match(String(e), /ESRCH/);
      gone = true;
    }
  }
  assert.ok(gone, "the grandchild is gone");
  // At the timeout it would say "did not finish within" instead.
  await assert.rejects(() => findShadowedBuilders(one, { timeoutMs: FAR_MS, parser: fixture("crash") }), /ZN-M036: the check of today, always and never failed \(exit code 3\):\nparser crashed/);
});

test("one parser reads many folders and each gets what it gets alone, with the same file names apart", async () => {
  const bound = `${SDK}const always = 1;\nvoid always;\n`;
  const clean = `${SDK}export const m = model({ access: { rules: { all: { where: () => always() } } } });\n`;
  const folders = [new Map([["models/a.ts", bound], ["models/b.ts", clean]]), new Map<string, string>(), new Map([["models/a.ts", clean]])];
  const together = await readFolders(folders);
  assert.equal(together.length, 3);
  for (const [i, sources] of folders.entries()) {
    const alone = await readSources(sources);
    assert.deepEqual(together[i]?.found, alone.found, `folder ${String(i)}`);
    assert.deepEqual(together[i]?.hints, alone.hints, `folder ${String(i)}`);
    assert.deepEqual(together[i]?.positions, alone.positions, `folder ${String(i)}`);
  }
  assert.match(together[0]?.found.get("models/a.ts")?.what ?? "", /binds or uses always/);
  assert.equal(together[2]?.found.get("models/a.ts"), undefined);
  // No files at all: no parser.
  assert.deepEqual(await readFolders([new Map(), new Map()], { parser: "/nonexistent/parser.ts" }), [
    { found: new Map(), hints: { hints: [], more: 0 }, positions: { lines: new Map(), found: [] } },
    { found: new Map(), hints: { hints: [], more: 0 }, positions: { lines: new Map(), found: [] } },
  ]);
});

test("a ZN-M092 found by the check of many folders names the folder; one folder alone is named as before", async () => {
  await withScratch(async (dir) => {
    const one = writeModule(join(dir, "one"), { "models/a.ts": `${SDK}export const x = 1;\n` });
    const two = writeModule(join(dir, "two"), { "models/a.ts": `${SDK}const always = 1;\nvoid always;\n` });
    await assert.rejects(() => checkFolders([one, two], {}, ["first", "second"]), /ZN-M092: second: models\/a\.ts:2 binds or uses always/);
    await assert.rejects(() => checkModuleFiles(two), /ZN-M092: models\/a\.ts:2 binds or uses always/);
    // Clean folders checked together get what each gets alone.
    const three = writeModule(join(dir, "three"), { "models/a.ts": `${SDK}export const y = always();\n`, "models/b.ts": "enum E { A }\n" });
    const together = await checkFolders([one, three]);
    assert.deepEqual(together, [await checkModuleFiles(one), await checkModuleFiles(three)]);
  });
});

test("one parser per batch of at most SHADOW_BATCH_FOLDERS folders and SHADOW_BATCH_BYTES source bytes (rule 18)", async () => {
  assert.equal(SHADOW_BATCH_BYTES, 32 * 1024 * 1024);
  assert.equal(SHADOW_BATCH_FOLDERS, 16);
  await withScratch(async (dir) => {
    const log = join(dir, "parser.log");
    const parser = new URL("./fixtures/shadow/count.ts", import.meta.url).pathname;
    const text = `// ${log}\n`;
    const size = new TextEncoder().encode(text).length;
    const folders = (n: number): Map<string, string>[] => Array.from({ length: n }, () => new Map([["parser-log.ts", text]]));
    const starts = async (n: number, batch: { readonly batchBytes?: number; readonly batchFolders?: number }): Promise<number> => {
      writeFileSync(log, "");
      const reads = await readFolders(folders(n), { parser, ...batch });
      assert.equal(reads.length, n);
      for (const read of reads) assert.deepEqual([...read.found.keys()], ["parser-log.ts"]);
      return readFileSync(log, "utf8").split("\n").filter((line) => line !== "").length;
    };
    // The folder limit: at it one batch, one over it two.
    assert.equal(await starts(3, { batchFolders: 3 }), 1);
    assert.equal(await starts(3, { batchFolders: 2 }), 2);
    assert.equal(await starts(SHADOW_BATCH_FOLDERS, {}), 1);
    assert.equal(await starts(SHADOW_BATCH_FOLDERS + 1, {}), 2);
    // The byte limit: at it one batch, one byte under it two; a folder over it is a batch of its own.
    assert.equal(await starts(3, { batchBytes: 3 * size }), 1);
    assert.equal(await starts(3, { batchBytes: 3 * size - 1 }), 2);
    assert.equal(await starts(3, { batchBytes: 1 }), 3);
    // Folders without files take no place in a batch.
    assert.deepEqual(
      batchesOf(
        [
          { files: 1, bytes: 1 },
          { files: 0, bytes: 0 },
          { files: 1, bytes: 1 },
        ],
        2,
        16,
      ),
      [[0, 2]],
    );
    // A folder whose files are empty still takes its place in a batch.
    assert.deepEqual(
      batchesOf(
        [
          { files: 1, bytes: 0 },
          { files: 1, bytes: 5 },
        ],
        4,
        16,
      ),
      [[0], [1]],
    );
  });
});

test("the check reads a batch's folders only when it sends that batch, so the parent holds one batch of sources at a time", async () => {
  await withScratch(async (dir) => {
    const log = join(dir, "parser.log");
    const parser = new URL("./fixtures/shadow/touch.ts", import.meta.url).pathname;
    const later = join(dir, "two", "b.ts");
    const one = writeModule(join(dir, "one"), { "touch.ts": `// touch ${later}\n`, "parser-log.ts": `// ${log}\n` });
    const two = writeModule(join(dir, "two"), { "b.ts": "// original\n", "parser-log.ts": `// ${log}\n` });
    // The parser of the first batch changes a file of the second: read up front, the second batch would
    // still hold the old text.
    const [, second] = await checkFolders([one, two], { parser, batchFolders: 1 });
    const batches = readFileSync(log, "utf8")
      .split("\n")
      .filter((line) => line !== "")
      .map((line) => JSON.parse(line) as string[][]);
    assert.equal(batches.length, 2);
    assert.deepEqual(batches[1], [["// touched\n", `// ${log}\n`]]);
    assert.equal(second?.hashes.get("b.ts"), createHash("sha256").update("// touched\n", "utf8").digest("hex"), "the hash is of the bytes sent");
  });
});

test("a parser failure on a batch names its folders", async () => {
  const crash = new URL("./fixtures/shadow/crash.ts", import.meta.url).pathname;
  const one = new Map([["a.ts", "export {};\n"]]);
  await assert.rejects(() => readFolders([one, one], { parser: crash }, ["first", "second"]), /ZN-M036: the check of today, always and never of first, second failed \(exit code 3\)/);
  await assert.rejects(() => readFolders([one], { parser: crash }, ["first"]), /ZN-M036: the check of today, always and never failed \(exit code 3\)/);
});

test("the answer caps count bytes, not UTF-16 units: a non-ASCII answer one byte over is refused, one at the cap is read", async () => {
  // The fixture pads its answer (or each folder's part of it) to the bytes each folder's one file names. A folder's
  // cap is the base, 1 KiB for its file and 32 bytes per byte of its name and text (#921): every seven-digit text
  // gives the same cap, so the cap itself can be the text.
  const sized = new URL("./fixtures/shadow/sized.ts", import.meta.url).pathname;
  const of = (bytes: number): Map<string, string> => new Map([["a.ts", String(bytes)]]);
  const cap = answerBytes(of(1_000_000));
  assert.equal(cap, SHADOW_OUTPUT_BYTES + ANSWER_PER_FILE + ANSWER_PER_BYTE * ("a.ts".length + 7));
  assert.equal(answerBytes(of(cap)), cap);
  const tooMuch = new RegExp(`ZN-M036: the check of today, always and never answered more than ${String(cap)} bytes \\(ZN_BUILD_CHECK_ANSWER_BYTES and its folders' share of their files and source\\)`);
  assert.equal((await readSources(of(cap), { parser: sized })).found.size, 1);
  await assert.rejects(() => readSources(of(cap + 1), { parser: sized }), tooMuch);
  // Two folders: the whole answer is under the sum of their caps, so only one folder's own cap can refuse it.
  const [atCap] = await readFolders([of(cap), of(100)], { parser: sized });
  assert.equal(atCap?.found.size, 1);
  await assert.rejects(
    () => readFolders([of(cap + 1), of(100)], { parser: sized }, ["first", "second"]),
    new RegExp(`ZN-M036: the check of today, always and never of first answered more than ${String(cap)} bytes for one module folder \\(ZN_BUILD_CHECK_ANSWER_BYTES and its share of its files and source\\)`),
  );
});

test("an aborted check stops its parser at once and starts no other", async () => {
  const hang = new URL("./fixtures/shadow/hang.ts", import.meta.url).pathname;
  const one = new Map([["a.ts", "export {};\n"]]);
  const stopped = new AbortController();
  const outcome = readFolders([one, one], { parser: hang, timeoutMs: 60_000, signal: stopped.signal }, ["first", "second"]);
  setTimeout(() => stopped.abort(), 500);
  // Killed by the abort (SIGKILL), long before its 120 s bound would say "did not finish".
  await assert.rejects(() => outcome, /ZN-M036: the check of today, always and never of first, second failed \(SIGKILL\)/);
  await assert.rejects(() => readFolders([one], { signal: stopped.signal }), /the check of today, always and never was not started: the build stopped/);
});

test("a module file names nothing starting with __zn, which the logic bundle keeps for its own bindings (ZN-M135)", async () => {
  const cases: readonly (readonly [string, string, string])[] = [
    ["a const of the glue's name", "const __znS = [];\n", "__znS"],
    ["a read of the glue's data", "export function peek() { return __znS[0]; }\n", "__znS"],
    ["a write into the glue's data", "export function poke() { __znS[0].k = \"string\"; }\n", "__znS"],
    ["a library holder", "export function swap() { return __znRecords.formula; }\n", "__znRecords"],
    ["the decimal holder", "export const d = () => __znDecimal;\n", "__znDecimal"],
    ["a function declaration", "function __znRuntime() {}\n", "__znRuntime"],
    ["a parameter", "export const f = (__znH: unknown) => __znH;\n", "__znH"],
    ["a destructured binding", "const { __znS: s } = globalThis as any;\n", "__znS"],
    ["an import", 'import { __znFile0 } from "../lib/x.ts";\n', "__znFile0"],
    ["a property name", "export const o = { __znCase: 1 };\n", "__znCase"],
    ["a property read", "export const g = (x: any) => x.__znLoad;\n", "__znLoad"],
    ["a class method", "export class A { __znX() {} }\n", "__znX"],
    ["the prefix alone", "let __zn = 1;\n", "__zn"],
    ["an escaped name", "const \\u005f\\u005fznS = 1;\n", "__znS"],
    ["an escape inside the name", "export const r = () => __\\u007anS;\n", "__znS"],
    ["deep in a model's section", `${SDK}export const m = model({ computes: { t: { get: (o: any) => { const x = () => __znS; return x; } } } });\n`, "__znS"],
  ];
  const found = await findShadowedBuilders(new Map(cases.map(([, source], i) => [`f${i}.ts`, source])));
  cases.forEach(([name, , ident], i) => {
    const shadow = found.get(`f${i}.ts`);
    assert.equal(shadow?.reserved, true, name);
    assert.equal(shadow?.what, `names ${ident}: names starting with __zn belong to the logic bundle the build writes`, name);
  });
  // Text, comments, types (Node strips them) and names that only contain the prefix are fine.
  const clean = [
    'const s = "__znS"; // __znS\n/* __znRecords */\n',
    "type __znT = string;\ninterface I { __znS: string }\nexport const v = 1 as unknown as __znT;\n",
    "const _znS = 1;\nconst zn__S = 2;\nconst a__znS = 3;\nconst __Zn = 4;\nconst o = { \"__znS\": 1 };\nconst k = o[\"__znS\"];\nclass B { #__znS = 1; }\n",
  ];
  assert.deepEqual(await check(clean), clean.map(() => undefined));
  await withScratch(async (dir) => {
    const glued = writeModule(join(dir, "glued"), { "module.ts": `${SDK}export {};\n`, "lib/peek.ts": "// Reads the glue's data.\nexport const peek = (): unknown => __znS;\n" });
    await assert.rejects(() => checkModuleFiles(glued), (error: unknown) => {
      assert.ok(error instanceof DefinitionError);
      assert.equal(error.code, "ZN-M135");
      assert.match(error.message, /^ZN-M135: lib\/peek\.ts:2 names __znS: names starting with __zn belong to the logic bundle the build writes/);
      return true;
    });
    // The first finding in source order wins, whichever check it belongs to.
    const both = writeModule(join(dir, "both"), { "models/a.ts": "const always = 1;\nconst __znS = always;\n" });
    await assert.rejects(() => checkModuleFiles(both), /ZN-M092: models\/a\.ts:1 binds or uses always/);
    await assert.rejects(() => checkFolders([both, glued], {}, ["first", "second"]), /ZN-M092: first: models\/a\.ts:1/);
  });
});

test("a module file binds no global of the logic runtime, nor assigns one by name, at any depth (ZN-M136); uses and properties are fine", async () => {
  const cases: readonly (readonly [string, string, string])[] = [
    ["a hoisted function", "export function WeakMap(): unknown {\n  return 1;\n}\n", "binds WeakMap"],
    ["a const", "const Object = 1;\n", "binds Object"],
    ["a var in a block", "if (true) {\n  var BigInt = 1;\n}\n", "binds BigInt"],
    ["a for head", "for (var Map = 0; Map < 1; Map += 1) {}\n", "binds Map"],
    ["a class", "class Error {}\n", "binds Error"],
    ["a class expression", "export const k = class Set {};\n", "binds Set"],
    ["a parameter", "export const f = (JSON: unknown): unknown => JSON;\n", "binds JSON"],
    ["a destructured name", "const { a: Math } = { a: 1 };\n", "binds Math"],
    ["a shorthand destructuring", "const { Reflect } = { Reflect: 1 };\n", "binds Reflect"],
    ["an import", 'import { Symbol } from "../lib/x.ts";\n', "binds Symbol"],
    ["a default import", 'import Proxy from "../lib/x.ts";\n', "binds Proxy"],
    ["a namespace import", 'import * as Number from "../lib/x.ts";\n', "binds Number"],
    ["a catch binding", "try {\n  void 0;\n} catch (TypeError) {\n  void TypeError;\n}\n", "binds TypeError"],
    ["a function expression's name", "export const g = function parseInt(): number {\n  return 1;\n};\n", "binds parseInt"],
    ["an assignment", "Array = (() => []) as never;\n", "assigns Array"],
    ["a destructuring assignment", "({ a: String } = { a: 1 } as never);\n", "assigns String"],
    ["an escaped name", "const \\u0057eakMap = 1;\n", "binds WeakMap"],
    ["the host object", "const host = 1;\n", "binds host"],
  ];
  const found = await findShadowedBuilders(new Map(cases.map(([, source], i) => [`f${i}.ts`, source])));
  cases.forEach(([name, , what], i) => {
    const shadow = found.get(`f${i}.ts`);
    assert.equal(shadow?.global, true, name);
    assert.equal(shadow?.what, `${what}, a global of the logic runtime`, name);
  });
  const clean = [
    "export const m = new Map<string, number>();\nexport const k = Object.keys({});\nexport const e = new Error(\"x\");\n",
    "export const o = { Map: 1, Error: 2 };\nexport const r = (ctx: any) => ctx.Map + ctx.Object;\nexport const { Map: m2 } = { Map: 1 };\n",
    "export class A {\n  Map(): number {\n    return 1;\n  }\n}\nexport const b = { Object() {} };\n",
    "WeakMap.prototype.toString;\nexport { m as Map } from \"../lib/x.ts\";\n",
    "type Map = string;\ninterface Error2 { Object: string }\nexport const t = 1 as unknown as Map;\n",
    "export const s = { Math };\nexport const date = 1;\nconst performance = 2;\nvoid performance;\n",
  ];
  assert.deepEqual(await check(clean), clean.map(() => undefined));
  // The list is the engine's: every name zn_runtime::GLOBALS has, and only those (crates/zn-runtime/tests/conformance).
  const listed = JSON.parse(readFileSync(new URL("../src/runtime-globals.json", import.meta.url).pathname, "utf8")) as string[];
  assert.deepEqual(listed, [...listed].sort(), "sorted, like GLOBALS");
  await withScratch(async (dir) => {
    const hoisted = writeModule(join(dir, "hoisted"), { "lib/hoist.ts": "// Hoisted above the libraries.\nexport function WeakMap(): unknown {\n  return 1;\n}\n" });
    await assert.rejects(() => checkModuleFiles(hoisted), (error: unknown) => {
      assert.ok(error instanceof DefinitionError);
      assert.equal(error.code, "ZN-M136");
      assert.match(error.message, /^ZN-M136: lib\/hoist\.ts:2 binds WeakMap, a global of the logic runtime/);
      return true;
    });
  });
});

// ── The compiler's deadline and the second try (#464) ──

/** A shell script at `path` standing in for the TypeScript compiler (`compiler` seam of `shadow.ts`). */
function standIn(path: string, body: string): string {
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
  return path;
}

test("a compiler that never answers is given up at ZN_BUILD_CHECK_REQUEST_MS, twice, and the error names the request and the stage", async () => {
  await withScratch(async (dir) => {
    // Alive, never answering and deaf to the end of its input, so it outlives the parser that gave it up,
    // holding the parser's stderr (inherited): only the deadline ends the wait, and the parser's exit
    // (not the close of its pipes, which this compiler holds) ends the try. A try that waited for the pipes
    // would last as long as the compiler sleeps, past the time bound, and the error would say so.
    const pids = join(dir, "pids");
    const silent = standIn(join(dir, "silent"), `echo $$ >> '${pids}'\nexec sleep 600`);
    // Each try gives the stand-in the request deadline to start and write its pid, so it is seconds. The request for
    // the syntax trees gets the batch's size allowance on top (#920): 500 ms for its one file, 1 ms per byte of its 11.
    const outcome = await readSources(new Map([["a.ts", "export {};\n"]]), { compiler: silent, requestMs: 3000, fileMs: 500, mbMs: 1024 * 1024, timeoutMs: FAR_MS }).then(
      () => "answered",
      (e: unknown) => (e instanceof Error ? e.message : String(e)),
    );
    assert.equal(CHECK_TRIES, 2);
    await assertGone(readFileSync(pids, "utf8"), 2);
    assert.match(outcome, /^ZN-M036: the check of today, always and never stopped: its TypeScript compiler stopped or did not answer in time, on each of 2 tries/);
    assert.match(outcome, /\(its last stage, [0-9.]+ s after it started: started the compiler and asked it for the syntax trees of 1 file\)/);
    assert.match(outcome, /the TypeScript compiler did not answer the request for the syntax trees within 3\.511 s \(ZN_BUILD_CHECK_REQUEST_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS\)/);
    assert.ok(!outcome.includes("did not finish within"), outcome);
  });
});

test("a compiler that dies before it answers costs one more try with a new compiler, and the check answers as if nothing happened", async () => {
  await withScratch(async (dir) => {
    // The first start exits at once, as a compiler killed for its memory would; the compiler's client never
    // answers a pending request when that happens, so the deadline ends the wait. The second start is the
    // real compiler.
    const typescript = realpathSync(join(REPO, "node_modules/typescript"));
    // The compiler's own lookup of its platform binary, handed the Node modules it reads with.
    const getExePath = ((await import(join(typescript, "lib/getExePath.js"))) as { default: (modules: { fs: typeof fs; module: typeof module; path: typeof path; url: typeof url }) => string }).default;
    const exe = getExePath({ fs, module, path, url });
    const mark = join(dir, "first-try");
    const once = standIn(join(dir, "once"), `if [ -e '${mark}' ]; then exec '${exe}' "$@"; fi\n: > '${mark}'\nexit 1`);
    const sources = new Map([["models/a.ts", `${SDK}const always = 1;\nvoid always;\n`], ["models/b.ts", "export {};\n"]]);
    const retried = await readSources(sources, { compiler: once, requestMs: 10_000, timeoutMs: 120_000 });
    assert.ok(existsSync(mark), "the first try started the stand-in");
    assert.deepEqual(retried, await readSources(sources));
    assert.match(retried.found.get("models/a.ts")?.what ?? "", /binds or uses always/);
  });
});

test("a compiler that drops the connection mid-request is given up at once, not at the deadline, and tried once more", async () => {
  await withScratch(async (dir) => {
    // It waits for the first request (the client's `initialize`), closes its input, then answers it: the
    // client's next request (the syntax trees) cannot be written, which its client reports as a lost
    // connection. The deadlines are far off, and the error says which of the two ends it was.
    const pids = join(dir, "pids");
    const body = JSON.stringify({ jsonrpc: "2.0", id: 0, result: { useCaseSensitiveFileNames: true, currentDirectory: "/" } });
    const answer = `Content-Length: ${String(new TextEncoder().encode(body).length)}\\r\\n\\r\\n${body}`;
    const drops = standIn(join(dir, "drops"), `echo $$ >> '${pids}'\nhead -c 1 > /dev/null\nexec 0<&-\nprintf '%b' '${answer}'\nexec sleep 600`);
    const outcome = await readSources(new Map([["a.ts", "export {};\n"]]), { compiler: drops, requestMs: FAR_MS, timeoutMs: FAR_MS }).then(
      () => "answered",
      (e: unknown) => (e instanceof Error ? e.message : String(e)),
    );
    assert.match(outcome, /^ZN-M036: the check of today, always and never stopped: its TypeScript compiler stopped or did not answer in time, on each of 2 tries/);
    assert.match(outcome, /the TypeScript compiler stopped during the request for the syntax trees \(/);
    await assertGone(readFileSync(pids, "utf8"), 2);
  });
});

test("a lost connection the compiler's client throws where nothing awaits it is a stall; any other stray rejection fails the parser", async () => {
  await withScratch(async (dir) => {
    const pids = join(dir, "pids");
    const silent = standIn(join(dir, "silent"), `echo $$ >> '${pids}'\nexec sleep 600`);
    const parse = new URL("../src/shadow-parse.ts", import.meta.url).href;
    // The real parser, which meets `rejection` unawaited right after it set its handler.
    const strayIn = (name: string, rejection: string): string => {
      const path = join(dir, `${name}.mjs`);
      writeFileSync(
        path,
        [
          'import { appendFileSync } from "node:fs";',
          'import process from "node:process";',
          `appendFileSync(${JSON.stringify(join(dir, `${name}.starts`))}, "x");`,
          "const on = process.on;",
          "process.on = function (event, listener) {",
          "  const result = on.call(this, event, listener);",
          '  if (event === "unhandledRejection") {',
          "    process.on = on;",
          `    setImmediate(() => void Promise.reject(${rejection}));`,
          "  }",
          "  return result;",
          "};",
          `await import(${JSON.stringify(parse)});`,
          "",
        ].join("\n"),
      );
      return path;
    };
    const run = (parser: string): Promise<string> =>
      readSources(new Map([["a.ts", "export {};\n"]]), { compiler: silent, parser, requestMs: 60_000, timeoutMs: 120_000 }).then(
        () => "answered",
        (e: unknown) => (e instanceof Error ? e.message : String(e)),
      );
    // The client's ConnectionError Closed: the compiler is gone, so the batch is tried once more.
    const closed = strayIn("closed", '(() => { class ConnectionError extends Error { code = 1; } return new ConnectionError("Connection is closed."); })()');
    const gone = await run(closed);
    assert.match(gone, /^ZN-M036: the check of today, always and never stopped: its TypeScript compiler stopped or did not answer in time, on each of 2 tries/);
    assert.match(gone, /the TypeScript compiler stopped \(Connection is closed\.\)/);
    assert.equal(readFileSync(join(dir, "closed.starts"), "utf8"), "xx", "tried twice");
    // A failed write (MessageWriteError) is the same.
    const write = strayIn("write", 'Object.assign(new Error("Message could not be sent"), { code: -32099 })');
    assert.match(await run(write), /on each of 2 tries[^]*the TypeScript compiler stopped \(Message could not be sent\)/);
    // Anything else ends the parser as Node would, with its stack, and is not tried again.
    const other = strayIn("other", 'new Error("a stray failure")');
    const failed = await run(other);
    assert.match(failed, /^ZN-M036: the check of today, always and never failed \(exit code 1\)/);
    assert.match(failed, /Error: a stray failure\n\s+at /);
    assert.equal(readFileSync(join(dir, "other.starts"), "utf8"), "x", "tried once");
    // No compiler was started before the parser gave up, or each one started is gone.
    await assertGone(existsSync(pids) ? readFileSync(pids, "utf8") : "", 0);
  });
});

/**
 * Every pid in `listed` (one a line; at least `least` of them) names no process any more: the build stops
 * the whole group of each parser, the compiler it started included. A kill is signalled, not instant, so
 * this polls up to a deadline.
 */
async function assertGone(listed: string, least: number): Promise<void> {
  const pids = listed.split("\n").filter((line) => line !== "").map(Number);
  assert.ok(pids.length >= least, `at least ${String(least)} compilers started: ${listed}`);
  const deadline = Date.now() + GONE_MS;
  for (const pid of pids) {
    assert.ok(pid > 0, `a pid: ${String(pid)}`);
    for (;;) {
      try {
        process.kill(pid, "SIGCONT");
      } catch (e) {
        assert.match(String(e), /ESRCH/);
        break;
      }
      assert.ok(Date.now() < deadline, `the compiler ${String(pid)} is gone`);
      await new Promise<void>((done) => setTimeout(() => done(), 25));
    }
  }
}

test("a parser gone before it reads its request fails as that batch, never as a stray write error (#766)", async () => {
  // A request far past the pipe's buffer, so most of it is still being written when the parser exits unread.
  const crash = new URL("./fixtures/shadow/crash.ts", import.meta.url).pathname;
  const big = new Map([["a.ts", `export {};\n//${"x".repeat(1024 * 1024)}\n`]]);
  const stray: unknown[] = [];
  const keep = (error: unknown): void => {
    stray.push(error);
  };
  process.on("uncaughtException", keep);
  try {
    await assert.rejects(() => findShadowedBuilders(big, { timeoutMs: FAR_MS, parser: crash }), /ZN-M036: the check of today, always and never failed \(exit code 3\):\nparser crashed/);
    // A write error comes on a later turn than the parser's exit: give one every chance to land before looking.
    await new Promise<void>((done) => {
      setTimeout(() => done(), 200);
    });
  } finally {
    process.removeListener("uncaughtException", keep);
  }
  assert.deepEqual(stray, [], "no error escaped the run");
});

// ── The parser's limits ──

const MIB = 1024 * 1024;

/** Each `Max <name>` limit line of `text` (`/proc/self/limits`) as its soft value, when soft and hard agree. */
function limitOf(text: string, name: string): number | undefined {
  const found = new RegExp(`^Max ${name}\\s+(\\d+)\\s+(\\d+)\\s+bytes\\s*$`, "m").exec(text);
  return found !== null && found[1] === found[2] ? Number(found[1]) : undefined;
}

/**
 * Whether `lines` (`data <MiB>` after each buffer of 64 MiB a fixture took) show it stopped by a data limit of
 * `limitMb`: at least one buffer taken, never over the limit, and the last within a buffer and 8 MiB of slack (what
 * the process allocates between buffers) of it, so the next buffer was refused for the limit.
 */
function stoppedAt(lines: readonly string[], limitMb: number): boolean {
  const data = lines.filter((line) => line.startsWith("data ")).map((line) => Number(line.slice("data ".length)));
  const last = data.at(-1);
  return last !== undefined && data.every((mb) => mb <= limitMb) && last > limitMb - 64 - 8;
}

/** The parser's error as text, or "the parser did not fail". */
async function failure(sources: ReadonlyMap<string, string>, bounds: Parameters<typeof findShadowedBuilders>[1]): Promise<string> {
  return findShadowedBuilders(sources, bounds).then(
    () => "the parser did not fail",
    (e: unknown) => String(e),
  );
}

test("the parser runs under its memory limit, an address space far above it and a core limit of 0, and every spawn of shadow.ts is prlimit with prlimitArgs", async () => {
  assert.equal(PARSER_MEMORY_BYTES, 1024 * MIB);
  assert.equal(PARSER_MEMORY_PER_BYTE, 128);
  assert.equal(PARSER_RESERVE_BYTES, 16 * 1024 * MIB);
  assert.equal(parserMemory(0), PARSER_MEMORY_BYTES);
  assert.equal(parserMemory(1000), PARSER_MEMORY_BYTES + 1000 * PARSER_MEMORY_PER_BYTE);
  // The limits as the parser itself reads them: by default and with the setting given, the memory limit is the
  // setting, whatever the source, and the address space is that and the reserve. V8's heap follows the setting
  // (#930): its old space is PARSER_HEAP_SHARE of it, and its young space adds at most 128 MiB (measured: 96 MiB).
  // Left to V8, 5120 and 16384 both gave 2144 MiB, so the two large settings fail without the flag.
  assert.equal(PARSER_HEAP_SHARE, 0.5);
  assert.equal(parserHeapMb(5120 * MIB), 2560);
  assert.equal(parserHeapMb(1025 * MIB), 512);
  const limits = new URL("./fixtures/shadow/limits.ts", import.meta.url).pathname;
  const small = new Map([["a.ts", "export {};\n"]]);
  for (const [memoryMb, sources] of [
    [undefined, small],
    [1100, small],
    [1100, new Map([["a.ts", `export {};\n${"x".repeat(512 * 1024)}`]])],
    [16_384, small],
  ] as const) {
    const error = await failure(sources, { timeoutMs: FAR_MS, parser: limits, ...(memoryMb === undefined ? {} : { memoryMb }) });
    const memory = (memoryMb ?? CHECK_MEMORY_MB.fallback) * MIB;
    assert.equal(limitOf(error, "core file size"), 0, error);
    assert.equal(limitOf(error, "data size"), memory, error);
    assert.equal(limitOf(error, "address space"), memory + PARSER_RESERVE_BYTES, error);
    const heap = limitOf(error, "heap") ?? 0;
    const old = parserHeapMb(memory) * MIB;
    assert.ok(heap >= old && heap <= old + 128 * MIB, `a heap of ${String(heap / MIB)} MiB under ${String(memory / MIB)} MiB: ${error}`);
  }
  // The one spawn of shadow.ts starts prlimit with prlimitArgs as its whole argument list. Every other use of
  // `spawn` (a call, a copy of it under another name) or of another child process function fails here.
  const source = readFileSync(join(REPO, "packages/sdk/src/shadow.ts"), "utf8");
  const imports = source.match(/^import .*"node:child_process";$/gm) ?? [];
  assert.deepEqual(imports, ['import { spawn } from "node:child_process";'], "shadow.ts imports spawn alone");
  assert.equal((source.match(/child_process/g) ?? []).length, 1, "shadow.ts names child_process once, in its import");
  // Comment lines name spawn in prose; the code is every other line.
  const code = source.split("\n").filter((line) => !/^\s*(\/\/|\/\*|\*)/.test(line)).join("\n");
  const uses = [...code.matchAll(/\bspawn\b/g)].map((at) => code.slice(at.index, at.index + 40));
  const prlimitSpawns = uses.filter((use) => use.startsWith("spawn(prlimitPath(), prlimitArgs("));
  assert.equal(prlimitSpawns.length, 1, uses.join("\n"));
  assert.equal(uses.length, prlimitSpawns.length + 1, `a spawn that is not prlimit with prlimitArgs:\n${uses.join("\n")}`);
  assert.equal((source.match(/--as=|--core=|--data=/g) ?? []).length, 0, "a limit outside prlimitArgs");
});

test("a parser that runs out of its memory is stopped at the limit and fails once, coded, with the fix naming ZN_BUILD_CHECK_MEMORY_MB", async () => {
  await withScratch(async (dir) => {
    const log = join(dir, "parser.log");
    writeFileSync(log, "");
    const memory = new URL("./fixtures/shadow/memory.ts", import.meta.url).pathname;
    const sources = new Map([["parser-log.ts", `// ${log}\n`]]);
    const error = await findShadowedBuilders(sources, { timeoutMs: FAR_MS, parser: memory, memoryMb: 1100 }).then(
      () => undefined,
      (e: unknown) => e,
    );
    assert.ok(error instanceof DefinitionError, String(error));
    assert.equal(error.code, "ZN-M036");
    // The parser's own exit, never the time bound: it failed at once with V8's allocation error.
    assert.match(error.message, /^ZN-M036: the check of today, always and never failed \(exit code 1\) \(out of memory: it and its compiler may use 1100 MiB each, ZN_BUILD_CHECK_MEMORY_MB\)/);
    assert.match(error.message, /Array buffer allocation failed/);
    assert.equal(error.fix, MEMORY_FIX);
    // The limit stopped it: the data the kernel counted never went over 1100 MiB, and the buffer it was refused
    // would have taken it over (64 MiB, and a few more for what the parser allocates between buffers).
    const lines = readFileSync(log, "utf8").split("\n").filter((line) => line !== "");
    assert.ok(stoppedAt(lines, 1100), lines.join("\n"));
    // A parser that failed is never tried again: only a stalled compiler is (CHECK_TRIES).
    assert.equal(lines.filter((line) => line === "started").length, 1, lines.join("\n"));
  });
});

test("the compiler runs under the parser's memory limit: one that runs out of it fails the check once, never tried again, naming ZN_BUILD_CHECK_MEMORY_MB", async () => {
  await withScratch(async (dir) => {
    // In place of the compiler: it writes its limits, then maps array buffers of 64 MiB (never written) until
    // its data limit refuses one, writing how far it got after each, and dies with V8's error on the parser's
    // stderr (the compiler inherits it), as a compiler out of memory would (Go says "out of memory").
    const seen = join(dir, "seen");
    const greedy = join(dir, "greedy.mjs");
    writeFileSync(
      greedy,
      `import { appendFileSync, readFileSync } from "node:fs";\nconst kept = [];\nfor (;;) { kept.push(new ArrayBuffer(64 * 1024 * 1024)); const kb = /^VmData:\\s+(\\d+) kB$/m.exec(readFileSync("/proc/self/status", "utf8"))[1]; appendFileSync(${JSON.stringify(seen)}, \`data \${Math.floor(kb / 1024)}\\n\`); }\n`,
    );
    const compiler = standIn(join(dir, "compiler"), `cat /proc/self/limits >> '${seen}'\necho "GOMEMLIMIT=$GOMEMLIMIT" >> '${seen}'\nexec '${process.execPath}' '${greedy}'`);
    // The compiler's client never answers once its compiler died, so the request deadline ends the wait: seconds, with
    // room for a busy machine to start the stand-in and fill its limit first.
    const outcome = await readSources(new Map([["a.ts", "export {};\n"]]), { compiler, memoryMb: 1100, requestMs: HANG_BOUND_MS, timeoutMs: FAR_MS }).then(
      () => undefined,
      (e: unknown) => e,
    );
    assert.ok(outcome instanceof DefinitionError, String(outcome));
    assert.equal(outcome.code, "ZN-M036");
    assert.match(outcome.message, /^ZN-M036: the check of today, always and never stopped: its TypeScript compiler stopped or did not answer in time \(out of memory: it and its compiler may use 1100 MiB each, ZN_BUILD_CHECK_MEMORY_MB\)/);
    assert.match(outcome.message, /Array buffer allocation failed/);
    assert.equal(outcome.fix, MEMORY_FIX);
    const text = readFileSync(seen, "utf8");
    // One start only: out of memory is not a stall worth another try.
    assert.equal((text.match(/^Max data size/gm) ?? []).length, 1, text);
    assert.equal(limitOf(text, "data size"), 1100 * MIB, text);
    assert.equal(limitOf(text, "address space"), 1100 * MIB + PARSER_RESERVE_BYTES, text);
    // Its Go heap's soft limit, in bytes: 85 % of the data limit.
    assert.equal(/^GOMEMLIMIT=(\d+)$/m.exec(text)?.[1], String(Math.floor(1100 * MIB * 0.85)), text);
    assert.equal(compilerSoftLimit(1100 * MIB), 980_418_560);
    assert.ok(stoppedAt(text.split("\n"), 1100), text);
  });
});

// ── The parser's memory limit (ZN_BUILD_CHECK_MEMORY_MB) ──

test("the memory limit's default admits what the default bounds let through, and its range is the parser's own", () => {
  // The default is what a batch at the default batch bound, and a folder at the default copy limit, needs.
  assert.equal(CHECK_MEMORY_MB.fallback * MIB, parserMemory(CHECK_BATCH_BYTES.fallback));
  assert.equal(CHECK_MEMORY_MB.fallback * MIB, parserMemory(COPY_BYTES.fallback));
  // The least is a parser with no source; the most, a folder at the copy limit's most (it goes alone in its batch).
  assert.equal(CHECK_MEMORY_MB.min * MIB, parserMemory(0));
  assert.equal(CHECK_MEMORY_MB.max * MIB, parserMemory(COPY_BYTES.max));
  // The setting at its bounds and one past them.
  assert.equal(wholeSetting(CHECK_MEMORY_MB, undefined, {}), 5120);
  assert.equal(wholeSetting(CHECK_MEMORY_MB, undefined, { ZN_BUILD_CHECK_MEMORY_MB: "1024" }), 1024);
  assert.equal(wholeSetting(CHECK_MEMORY_MB, undefined, { ZN_BUILD_CHECK_MEMORY_MB: "132096" }), 132_096);
  for (const out of ["1023", "132097"]) {
    assert.throws(() => wholeSetting(CHECK_MEMORY_MB, undefined, { ZN_BUILD_CHECK_MEMORY_MB: out }), new RegExp(`ZN-M122: ZN_BUILD_CHECK_MEMORY_MB is "${out}"`));
  }
  // The most source a parser may read under a limit: the inverse of parserMemory.
  assert.equal(ceilingBytes(), CHECK_BATCH_BYTES.fallback);
  assert.equal(ceilingBytes(1024), 0);
  assert.equal(ceilingBytes(1025), 8192);
  // Source bytes are the UTF-8 bytes of the texts of every folder, never of the names.
  assert.equal(sourceBytes([new Map([["a-long-file-name.ts", "ab\u00e9"]]), new Map([["b.ts", "\u{1f600}"]])]), 4 + 4);
});

test("a folder at the memory limit runs under exactly it, and one byte of source over is refused before its parser starts (ZN-M036), counted in source bytes", async () => {
  const limits = new URL("./fixtures/shadow/limits.ts", import.meta.url).pathname;
  // 1024 MiB and 128 bytes per byte of source: 8192 bytes need exactly 1025 MiB.
  const memoryMb = 1025;
  // At the limit in one-byte, two-byte and JSON-escaped characters (each escaped six times in the request):
  // source bytes count, never characters or the request's bytes.
  for (const sources of [
    new Map([["a.ts", `//${"x".repeat(8190)}`]]),
    new Map([["a.ts", `//${"\u00e9".repeat(4095)}`]]),
    new Map([["a.ts", `//${"\u0001".repeat(8190)}`]]),
  ]) {
    assert.equal(sourceBytes([sources]), 8192);
    const ran = await failure(sources, { timeoutMs: FAR_MS, parser: limits, memoryMb });
    assert.equal(limitOf(ran, "data size"), memoryMb * MIB, ran);
  }
  // One byte more: refused with the setting named, and the parser (which prints its limits) never ran.
  const over = await findShadowedBuilders(new Map([["a.ts", `//${"x".repeat(8191)}`]]), { timeoutMs: FAR_MS, parser: limits, memoryMb }).then(
    () => undefined,
    (e: unknown) => e,
  );
  assert.ok(over instanceof DefinitionError, String(over));
  assert.equal(over.code, "ZN-M036");
  assert.equal(over.reason, "the check of today, always and never needs 1026 MiB of memory for its 8193 bytes of source, more than ZN_BUILD_CHECK_MEMORY_MB (1025 MiB)");
  assert.equal(over.fix, MEMORY_FIX);
});

test("folders are batched to fit under the memory limit: two that fit only apart go to two parsers, each under it", async () => {
  await withScratch(async (dir) => {
    const limits = new URL("./fixtures/shadow/limits.ts", import.meta.url).pathname;
    const memoryMb = 1025;
    const log = join(dir, "parser.log");
    writeFileSync(log, "");
    // A folder of `bytes` bytes of source, its parser-log.ts (which makes the parser log its data limit) included.
    const named = `// ${log}\n`;
    const folder = (bytes: number): Map<string, string> => new Map([["parser-log.ts", named], ["a.ts", `//${"x".repeat(bytes - named.length - 2)}`]]);
    const limitsSeen = (): number[] => readFileSync(log, "utf8").split("\n").filter((line) => line !== "").map((line) => Number(line.replace("data ", "")));
    const bounds = { timeoutMs: FAR_MS, parser: limits, memoryMb };
    // Together at the limit: one parser, under exactly it.
    await readFolders([folder(4096), folder(4096)], bounds);
    assert.deepEqual(limitsSeen(), [memoryMb * MIB]);
    // One byte more together: two parsers, each under the limit, never a refusal.
    writeFileSync(log, "");
    const reads = await readFolders([folder(4096), folder(4097)], bounds);
    assert.equal(reads.length, 2);
    assert.deepEqual(limitsSeen(), [memoryMb * MIB, memoryMb * MIB]);
    // A folder over both the batch bound and the limit goes alone and is refused, with no parser started.
    writeFileSync(log, "");
    await assert.rejects(
      () => readFolders([folder(8193)], { ...bounds, batchBytes: 1000 }),
      (e: unknown) => e instanceof DefinitionError && e.code === "ZN-M036" && e.reason === "the check of today, always and never needs 1026 MiB of memory for its 8193 bytes of source, more than ZN_BUILD_CHECK_MEMORY_MB (1025 MiB)",
    );
    assert.deepEqual(limitsSeen(), [], "no parser started");
  });
});

test("a build passes its memory limit to the parser: a module folder over it fails as ZN-M036 naming the setting", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm") });
    await assert.rejects(() => build({ dir: root, checkMemoryMb: 1024 }), /ZN-M036: the check of today, always and never needs \d+ MiB of memory for its \d+ bytes of source, more than ZN_BUILD_CHECK_MEMORY_MB \(1024 MiB\)/);
  });
});

// ── The batch's size allowance and the out-of-memory words (#920, #930) ──

test("the size allowance is ZN_BUILD_CHECK_FILE_MS per file and ZN_BUILD_CHECK_MB_MS per MB of source, rounded up, and both settings take their range", () => {
  assert.equal(SHADOW_FILE_MS, 20);
  assert.equal(SHADOW_MB_MS, 15_000);
  assert.equal(sizeMs(0, 0), 0);
  // 500 models of 30 fields (1.1 MB): 10 s and 16 s on top of the bounds.
  assert.equal(sizeMs(500, 1_117_560), 500 * 20 + Math.ceil((15_000 * 1_117_560) / MIB));
  assert.equal(sizeMs(3, MIB, 20, 15_000), 15_060);
  // Rounded up: a byte at 1 ms per MB still adds 1 ms.
  assert.equal(sizeMs(0, 1, 0, 1), 1);
  assert.equal(sizeMs(2, MIB / 2, 7, 3), 14 + 2);
  for (const [setting, fallback, max] of [
    [CHECK_FILE_MS, 20, 60_000],
    [CHECK_MB_MS, 15_000, 3_600_000],
  ] as const) {
    assert.equal(wholeSetting(setting, undefined, {}), fallback);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: "0" }), 0);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: String(max) }), max);
    assert.throws(() => wholeSetting(setting, undefined, { [setting.name]: String(max + 1) }), new RegExp(`ZN-M122: ${setting.name} is "${String(max + 1)}"`));
    assert.throws(() => wholeSetting(setting, undefined, { [setting.name]: "-1" }), new RegExp(`ZN-M122: ${setting.name} is "-1"`));
  }
});

test("a batch's request for the syntax trees waits ZN_BUILD_CHECK_REQUEST_MS per folder and the size allowance of all its files, exactly", async () => {
  await withScratch(async (dir) => {
    const pids = join(dir, "pids");
    const silent = standIn(join(dir, "silent"), `echo $$ >> '${pids}'\nexec sleep 600`);
    // Two folders of three files and 33 bytes in all: 2 x 1000 ms, 3 x 300 ms and 1 ms per byte.
    const folders = [new Map([["a.ts", "export {};\n"], ["b.ts", "export {};\n"]]), new Map([["a.ts", "export {};\n"]])];
    const outcome = await readFolders(folders, { compiler: silent, requestMs: 1000, fileMs: 300, mbMs: MIB, timeoutMs: FAR_MS }).then(
      () => "answered",
      (e: unknown) => (e instanceof Error ? e.message : String(e)),
    );
    await assertGone(readFileSync(pids, "utf8"), 2);
    assert.match(outcome, /the TypeScript compiler did not answer the request for the syntax trees within 2\.933 s \(ZN_BUILD_CHECK_REQUEST_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS\)/);
  });
});

test("a build passes its size allowance to the parser's time bound", async () => {
  await withScratch(async (dir) => {
    const root = writeModule(join(dir, "m"), { "module.ts": MODULE_TS("crm") });
    const hang = new URL("./fixtures/shadow/hang.ts", import.meta.url).pathname;
    // One file: its folder's time and 4000 ms for the file; nothing per byte.
    await assert.rejects(() => build({ dir: root, parser: hang, checkMs: HANG_BOUND_MS, checkFileMs: 4000, checkMbMs: 0 }), new RegExp(`ZN-M036: the check of today, always and never did not finish within ${String((HANG_BOUND_MS + 4000) / 1000)} s \\(ZN_BUILD_CHECK_MS, ZN_BUILD_CHECK_FILE_MS and ZN_BUILD_CHECK_MB_MS\\)`));
  });
});

test("only V8's and Go's own out-of-memory words read as out of memory", () => {
  for (const words of [
    "FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory",
    "FATAL ERROR: Ineffective mark-compacts near heap limit Allocation failed - JavaScript heap out of memory",
    "#\n# Fatal process out of memory: Zone\n#",
    "# Fatal JavaScript out of memory: Committing semi space failed",
    "RangeError: Array buffer allocation failed",
    "fatal error: runtime: out of memory",
    "runtime: out of memory: cannot allocate 4194304-byte block (5368709120 in use)\nfatal error: out of memory",
  ]) {
    assert.ok(OUT_OF_MEMORY.test(words), words);
  }
  for (const words of ["models/a.ts: the text says out of memory", "Error: ran out of memory somewhere", "out of memory", "a fatal error: out of memory in a comment"]) {
    assert.ok(!OUT_OF_MEMORY.test(words), words);
  }
});

// ── Deadlines within Node's timers, the out-of-memory words in a long dump (#930, the review of #930) ──

test("every deadline the settings produce is cut to Node's longest timer, 2^31 - 1 ms: both size formulas at their most", () => {
  assert.equal(TIMER_MAX_MS, 2_147_483_647);
  assert.equal(timerMs(TIMER_MAX_MS - 1), TIMER_MAX_MS - 1);
  assert.equal(timerMs(TIMER_MAX_MS), TIMER_MAX_MS);
  assert.equal(timerMs(TIMER_MAX_MS + 1), TIMER_MAX_MS);
  // ZN_BUILD_CHECK_FILE_MS at its most (60 s) for 35,800 files, and ZN_BUILD_CHECK_MB_MS at its most (1 h) for one
  // folder at the copy limit's most (1 GiB): each allowance is past the timers' most, and every deadline is cut to it.
  const perFile = sizeMs(35_800, 0, CHECK_FILE_MS.max, 0);
  const perMb = sizeMs(1, COPY_BYTES.max, 0, CHECK_MB_MS.max);
  for (const allowance of [perFile, perMb]) {
    assert.ok(allowance > TIMER_MAX_MS, String(allowance));
    assert.equal(batchDeadlineMs(CHECK_MS.fallback, 1, allowance), TIMER_MAX_MS);
    assert.equal(treesDeadlineMs(CHECK_REQUEST_MS.fallback, 1, allowance), TIMER_MAX_MS);
  }
  assert.equal(fileDeadlineMs(CHECK_REQUEST_MS.fallback, COPY_BYTES.max, CHECK_MB_MS.max), TIMER_MAX_MS);
  // Every setting at its most for the largest batch: still within the timers.
  assert.equal(batchDeadlineMs(CHECK_MS.max, CHECK_BATCH_FOLDERS.max, perMb), TIMER_MAX_MS);
  assert.equal(treesDeadlineMs(CHECK_REQUEST_MS.max, CHECK_BATCH_FOLDERS.max, perFile), TIMER_MAX_MS);
  // At the edge: one below the most is kept as it is, one above is cut.
  assert.equal(batchDeadlineMs(1, 1, TIMER_MAX_MS - 2), TIMER_MAX_MS - 1);
  assert.equal(batchDeadlineMs(1, 1, TIMER_MAX_MS), TIMER_MAX_MS);
  assert.equal(treesDeadlineMs(1, 1, TIMER_MAX_MS - 2), TIMER_MAX_MS - 1);
  assert.equal(treesDeadlineMs(1, 1, TIMER_MAX_MS), TIMER_MAX_MS);
  // Below it, each formula as written: the time bound per folder, the trees' request per folder, each file's request.
  assert.equal(batchDeadlineMs(30_000, 2, 15), 60_015);
  assert.equal(treesDeadlineMs(10_000, 3, 7), 30_007);
  assert.equal(fileDeadlineMs(10_000, MIB / 2, 15_000), 17_500);
  assert.equal(fileDeadlineMs(10_000, 1, 15_000), 10_001);
  assert.equal(fileDeadlineMs(10_000, MIB, 0), 10_000);
});

test("a deadline past Node's timers waits, never fires at once: a check with a huge allowance passes", async () => {
  // Each deadline computed here is past 2^31 - 1 ms: the batch's (and the trees') through the per-file part, each
  // file's request through the per-MB part. Unclamped, Node warns and fires each after 1 ms, and the check fails at once.
  const { found } = await readSources(new Map([["a.ts", "export {};\n"]]), { fileMs: 2 ** 31, mbMs: 2 ** 50 });
  assert.deepEqual([...found.keys()], ["a.ts"]);
});

test("the out-of-memory words are read on every line as it comes: a long dump after them still fails as out of memory", async () => {
  await withScratch(async (dir) => {
    // Lines enough to fill the kept start of stderr, then Go's words, then every goroutine's stack: far more than the
    // kept end, so the words fall in what is left out.
    const dumping = join(dir, "dumping.mjs");
    writeFileSync(dumping, `process.stderr.write("note: working\\n".repeat(600) + "fatal error: out of memory\\n" + "goroutine 7 [running]:\\n\\tmain.walk(0x1)\\n".repeat(4000), () => process.exit(2));\n`);
    const error = await findShadowedBuilders(new Map([["a.ts", "export {};\n"]]), { timeoutMs: FAR_MS, parser: dumping }).then(
      () => undefined,
      (e: unknown) => e,
    );
    assert.ok(error instanceof DefinitionError, String(error));
    assert.equal(error.code, "ZN-M036");
    assert.match(error.message, /failed \(exit code 2\) \(out of memory: it and its compiler may use \d+ MiB each, ZN_BUILD_CHECK_MEMORY_MB\)/);
    assert.equal(error.fix, MEMORY_FIX);
    // The words themselves were left out of the kept stderr, so only the line-by-line reading found them.
    assert.ok(!/fatal error: out of memory/.test(error.message), error.message);
    assert.match(error.message, /characters left out/);
  });
});

test("UTF-8 bytes are counted without encoding, as TextEncoder writes them", () => {
  const encoder = new TextEncoder();
  for (const text of ["", "ab", "\u00e9", "\u0800", "\uffff", "\u{1f600}", "\ud800", "\udc00x", "a\ud83d", `${"x".repeat(100)}\u00e9\u{1f600}`]) {
    assert.equal(utf8Length(text), encoder.encode(text).length, JSON.stringify(text));
  }
});

// ── The answer bound (#921) ──

test("the answer bound's base is ZN_BUILD_CHECK_ANSWER_BYTES, a setting with its range, and a low one refuses an answer over it, coded", async () => {
  assert.equal(SHADOW_OUTPUT_BYTES, 4 * MIB);
  assert.equal(ANSWER_PER_FILE, 1024);
  assert.equal(ANSWER_PER_BYTE, 32);
  assert.equal(wholeSetting(CHECK_ANSWER_BYTES, undefined, {}), 4 * MIB);
  assert.equal(wholeSetting(CHECK_ANSWER_BYTES, undefined, { ZN_BUILD_CHECK_ANSWER_BYTES: "0" }), 0);
  assert.equal(wholeSetting(CHECK_ANSWER_BYTES, undefined, { ZN_BUILD_CHECK_ANSWER_BYTES: String(1024 * MIB) }), 1024 * MIB);
  assert.throws(() => wholeSetting(CHECK_ANSWER_BYTES, undefined, { ZN_BUILD_CHECK_ANSWER_BYTES: String(1024 * MIB + 1) }), /ZN-M122: ZN_BUILD_CHECK_ANSWER_BYTES is "1073741825"/);
  // Names and texts count in UTF-8 bytes, each file once more.
  assert.equal(answerBytes(new Map([["\u00e9.ts", "ab"], ["b.ts", ""]]), 10), 10 + 2 * 1024 + 32 * (5 + 2 + 4));
  // At a base of 0, the cap is the folder's share alone: an answer at it is read, one byte more refused.
  const sized = new URL("./fixtures/shadow/sized.ts", import.meta.url).pathname;
  const of = (bytes: number): Map<string, string> => new Map([["a.ts", String(bytes)]]);
  const cap = answerBytes(of(1000), 0);
  assert.equal(cap, 1024 + 32 * (4 + 4));
  assert.equal((await readSources(of(cap), { parser: sized, answerBytes: 0 })).found.size, 1);
  const over = await readSources(of(cap + 1), { parser: sized, answerBytes: 0 }).then(
    () => undefined,
    (e: unknown) => e,
  );
  assert.ok(over instanceof DefinitionError, String(over));
  assert.equal(over.code, "ZN-M036");
  assert.match(over.message, new RegExp(`answered more than ${String(cap)} bytes \\(ZN_BUILD_CHECK_ANSWER_BYTES`));
});

test("the real parser's answer fits the folder's share alone: a build at a base of 0 passes, and the dist holds every position", async () => {
  await withScratch(async (dir) => {
    const fields = Array.from({ length: 30 }, (_, i) => `    field_${String(i)}: f.string("Field ${String(i)}").help("A text value").pii(false).max(200),`).join("\n");
    const root = writeModule(join(dir, "m"), {
      "module.ts": MODULE_TS("crm"),
      "models/item.ts": `import { f, model } from "@znova/sdk";\n\nexport const Item = model("crm:item", {\n  label: "Item",\n  help: "A thing",\n  display: "field_0",\n\n  fields: {\n${fields}\n  },\n});\n`,
    });
    await build({ dir: root, checkAnswerBytes: 0 });
    const { at } = JSON.parse(readFileSync(join(root, "dist/sources.json"), "utf8")) as { readonly at: Record<string, unknown> };
    // Every field's position reached the dist, each under its own pointer.
    assert.equal(Object.keys(at).filter((pointer) => /^\/models\/0\/fields\/[^/]+$/.test(pointer)).length, 30, Object.keys(at).join("\n"));
  });
});

// ── The answer's ceiling and the batch cut by answer bounds (#921, the review of #944) ──

test("batches are cut so their folders' answer bounds add up to at most 256 MiB, and a folder above it goes alone", () => {
  assert.equal(BATCH_ANSWER_BYTES, 256 * MIB);
  // From a listing: the base, 1 KB per file and 32 per byte of source and of file names.
  assert.equal(folderAnswerBytes({ files: 2, bytes: 10, names: 5 }, 7), 7 + 2 * 1024 + 32 * 15);
  assert.equal(folderAnswerBytes({ files: 2, bytes: 10 }, 7), 7 + 2 * 1024 + 32 * 10);
  assert.equal(answerBytes(new Map([["\u00e9.ts", "ab"]])), folderAnswerBytes({ files: 1, bytes: 2, names: 5 }));
  // About 100 MiB of bound each (3 MiB of source), and one of about 324 MiB (10 MiB): byte and folder bounds far off.
  const sizes = [
    { files: 1, bytes: 3 * MIB, names: 4 },
    { files: 1, bytes: 3 * MIB, names: 4 },
    { files: 1, bytes: 3 * MIB, names: 4 },
    { files: 1, bytes: 10 * MIB, names: 4 },
    { files: 1, bytes: 1, names: 4 },
  ];
  const batches = batchesOf(sizes, 1024 * MIB, 64);
  assert.deepEqual(batches, [[0, 1], [2], [3], [4]]);
  for (const batch of batches) {
    const sum = batch.reduce((all, i) => all + folderAnswerBytes(sizes[i] ?? { files: 0, bytes: 0 }), 0);
    assert.ok(batch.length === 1 || sum <= BATCH_ANSWER_BYTES, `${batch.join(",")}: ${String(sum)}`);
  }
  // Exactly at the sum it stays one batch; one byte of name more cuts it. A base of 0 counts the shares alone.
  const half = (BATCH_ANSWER_BYTES - 2 * (SHADOW_OUTPUT_BYTES + 1024)) / 2 / 32;
  assert.deepEqual(batchesOf([{ files: 1, bytes: half }, { files: 1, bytes: half }], 1024 * MIB, 64), [[0, 1]]);
  assert.deepEqual(batchesOf([{ files: 1, bytes: half }, { files: 1, bytes: half, names: 1 }], 1024 * MIB, 64), [[0], [1]]);
  assert.deepEqual(batchesOf([{ files: 1, bytes: half }, { files: 1, bytes: half, names: 1 }], 1024 * MIB, 64, 0), [[0, 1]]);
});

test("one answer is never past V8's longest string: past it, it is refused, coded, naming that ceiling", async () => {
  // The runtime's own: 2^29 - 24 UTF-16 units on 64-bit, which a UTF-8 answer of as many bytes never passes decoded.
  assert.equal(ANSWER_CEILING_BYTES, 2 ** 29 - 24);
  const sized = new URL("./fixtures/shadow/sized.ts", import.meta.url).pathname;
  const of = (bytes: number): Map<string, string> => new Map([["a.ts", String(bytes)]]);
  // A lower ceiling through the test seam: at it the answer is read, one byte past it refused, whatever the bound.
  assert.equal((await readSources(of(4000), { parser: sized, answerCeiling: 4000 })).found.size, 1);
  const over = await readSources(of(4001), { parser: sized, answerCeiling: 4000 }).then(
    () => undefined,
    (e: unknown) => e,
  );
  assert.ok(over instanceof DefinitionError, String(over));
  assert.equal(over.code, "ZN-M036");
  assert.match(over.message, /answered more than 4000 bytes, the most one answer can be read in \(V8's longest string\)/);
});

test("out-of-memory words split across two pieces of one long stderr line are still read", async () => {
  await withScratch(async (dir) => {
    // A line longer than the stderr kept is taken in pieces as it comes; V8's words end it, split by a pause between
    // two writes (were the writes joined, one piece holds them whole and the test still holds).
    const split = join(dir, "split.mjs");
    writeFileSync(split, `process.stderr.write("x".repeat(${String(SHADOW_STDERR_BYTES + 100)}) + " JavaScript heap out", () => setTimeout(() => process.stderr.write(" of memory\\n", () => process.exit(3)), 200));\n`);
    const error = await findShadowedBuilders(new Map([["a.ts", "export {};\n"]]), { timeoutMs: FAR_MS, parser: split }).then(
      () => undefined,
      (e: unknown) => e,
    );
    assert.ok(error instanceof DefinitionError, String(error));
    assert.match(error.message, /failed \(exit code 3\) \(out of memory: /);
    assert.equal(error.fix, MEMORY_FIX);
  });
});

test("the path budget follows the answer's cap, its bound cut to the answer ceiling", async () => {
  await withScratch(async (dir) => {
    // A parser answering one 1000-deep chain with a position on every link: 500,500 segments to build, in an answer
    // of about 20 KB. Under the folder's bound (over 4 MiB) the budget holds them; with the ceiling lowered to 30,000
    // bytes, which the answer still fits, the budget is 10,000 and the same answer is refused, coded.
    const deep = join(dir, "deep.mjs");
    writeFileSync(
      deep,
      `const paths = Array.from({ length: 1000 }, (_, i) => [i - 1, ""]);\nconst list = Array.from({ length: 1000 }, (_, i) => [i, 1, 1]);\nprocess.stdout.write(JSON.stringify({ found: [["a.ts", null]], hints: [], more: 0, positions: { paths, files: [["a.ts", list]] } }));\n`,
    );
    const sources = new Map([["a.ts", "export {};\n"]]);
    const read = await readSources(sources, { parser: deep });
    assert.equal(read.positions.found[0]?.[1].length, 1000);
    const refused = await readSources(sources, { parser: deep, answerCeiling: 30_000 }).then(
      () => undefined,
      (e: unknown) => e,
    );
    assert.ok(refused instanceof DefinitionError, String(refused));
    assert.equal(refused.code, "ZN-M036");
    assert.match(refused.message, /more than 10000 segments/);
  });
});

// ── The parser ends with its build | #956 ──

const PARSE = new URL("../src/shadow-parse.ts", import.meta.url).pathname;

/** The pids a stand-in compiler wrote to `file`, once it wrote both: its parser's, then its own. */
async function started(file: string): Promise<readonly [number, number]> {
  const deadline = Date.now() + FAR_MS;
  for (;;) {
    const lines = existsSync(file) ? readFileSync(file, "utf8").split("\n") : [];
    // Both lines are whole once a third, empty one follows them.
    if (lines.length === 3) return [Number(lines[0]), Number(lines[1])];
    assert.ok(Date.now() < deadline, "the parser started its compiler");
    await new Promise<void>((done) => setTimeout(() => done(), 25));
  }
}

/** Stop what `file` lists, whatever the test found: nothing it started may outlive it. */
function stopListed(file: string): void {
  for (const pid of existsSync(file) ? readFileSync(file, "utf8").split("\n").filter((line) => line !== "") : []) {
    try {
      process.kill(Number(pid), "SIGKILL");
    } catch {
      // Gone, as it should be.
    }
  }
}

/** Stop the process group `child` was started to lead, what it started included. */
function stopLed(child: ChildProcess): void {
  if (child.pid === undefined) return;
  try {
    process.kill(-child.pid, "SIGKILL");
  } catch {
    // Gone, as it should be.
  }
}

/** How `child` ended. */
function ending(child: ChildProcess): Promise<{ readonly code: number | null; readonly signal: string | null }> {
  return new Promise((done, failed) => {
    child.on("error", failed);
    child.on("exit", (code, signal) => done({ code, signal }));
  });
}

/** The parser alone, given `pieces` one after another, then the end of its input when `end`; what it answers. */
async function parseAlone(pieces: readonly (string | Uint8Array)[], end: boolean): Promise<string> {
  const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", PARSE], { env: {}, stdio: ["pipe", "pipe", "pipe"], detached: true });
  const ended = ending(child);
  let out = "";
  let err = "";
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk: string) => {
    out += chunk;
  });
  child.stderr.on("data", (chunk: string) => {
    err += chunk;
  });
  child.stdin.on("error", () => undefined);
  // A parser that never ends fails the test by its signal, and hangs nothing.
  const guard = setTimeout(() => stopLed(child), FAR_MS);
  try {
    for (const piece of pieces) {
      await new Promise<void>((done) => {
        child.stdin.write(piece, done);
      });
      // A turn of its own, so the parser reads it as a piece of its own.
      await new Promise<void>((done) => setTimeout(() => done(), 5));
    }
    if (end) child.stdin.end();
    const closed = new Promise<void>((done) => child.on("close", () => done()));
    assert.deepEqual(await ended, { code: 0, signal: null }, err);
    await closed;
    return out;
  } finally {
    clearTimeout(guard);
    stopLed(child);
  }
}

test("a build killed while its check runs takes the parser and its compiler with it (#956)", async () => {
  for (const signal of ["SIGKILL", "SIGTERM"]) {
    await withScratch(async (dir) => {
      const pids = join(dir, "pids");
      // Deaf to the end of its input, so it goes only when it is stopped.
      const silent = standIn(join(dir, "silent"), `echo $PPID >> '${pids}'\necho $$ >> '${pids}'\nexec sleep 600`);
      // Every deadline of the parser is far past GONE_MS, so it never gives up by itself while the test looks.
      const script = join(dir, "build.ts");
      writeFileSync(
        script,
        `import { findShadowedBuilders } from ${JSON.stringify(new URL("../src/shadow.ts", import.meta.url).href)};\nawait findShadowedBuilders(new Map([["a.ts", "export {};\\n"]]), ${JSON.stringify({ compiler: silent, requestMs: FAR_MS, timeoutMs: FAR_MS })});\n`,
      );
      const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", script], { env: {}, stdio: ["ignore", "ignore", "ignore"] });
      const ended = ending(child);
      try {
        const [parser, compiler] = await started(pids);
        // Both live before the kill: SIGCONT changes nothing for a running process and throws for one that is gone.
        for (const pid of [parser, compiler]) process.kill(pid, "SIGCONT");
        child.kill(signal);
        assert.deepEqual(await ended, { code: null, signal });
        await assertGone(readFileSync(pids, "utf8"), 2);
      } finally {
        child.kill("SIGKILL");
        stopListed(pids);
      }
    });
  }
});

test("a parser that leads no process group just exits when its input ends after the request (#956)", async () => {
  await withScratch(async (dir) => {
    const pids = join(dir, "pids");
    const silent = standIn(join(dir, "silent"), `echo $PPID >> '${pids}'\necho $$ >> '${pids}'\nexec sleep 600`);
    const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", PARSE], { env: {}, stdio: ["pipe", "ignore", "ignore"] });
    const ended = ending(child);
    // A parser that goes on after its input ended fails the test by its signal, and hangs nothing.
    const guard = setTimeout(() => child.kill("SIGKILL"), FAR_MS);
    try {
      child.stdin.write(`${JSON.stringify({ files: [["a.ts", "export {};\n"]], requestMs: FAR_MS, compiler: silent })}\n`);
      await started(pids);
      child.stdin.end();
      assert.deepEqual(await ended, { code: 1, signal: null });
    } finally {
      clearTimeout(guard);
      child.kill("SIGKILL");
      stopListed(pids);
    }
  });
});

test("the parser reads its request up to the first line break, in however many pieces, or to the end of its input (#956)", async () => {
  // Two bytes for é and four for the emoji, so a cut at every byte falls inside characters too.
  const request = JSON.stringify({ files: [["models/é.ts", `${SDK}const always = "\u{1f600}";\nvoid always;\n`], ["b.ts", "export {};\n"]] });
  const whole = await parseAlone([request], true);
  assert.match(whole, /^\{"found":\[\["models\/é\.ts",\{"at":\d+,"line":2,"what":"binds or uses always/);
  // The build's way: a line, its input left open.
  assert.equal(await parseAlone([`${request}\n`], false), whole);
  const bytes = new TextEncoder().encode(`${request}\n`);
  assert.equal(await parseAlone(Array.from(bytes, (_, i) => bytes.subarray(i, i + 1)), false), whole);
  // The line break in a piece of its own, and nothing after it is read.
  assert.equal(await parseAlone([request, "\n"], false), whole);
  assert.equal(await parseAlone([`${request}\nnot the request`], false), whole);
});
