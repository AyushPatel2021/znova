// The parse of a view file (decisions 4.2 part 11.1): Vue's own template parser, `@vue/compiler-dom`, so
// the root and its attributes are read exactly as Vue will compile them; a reader of our own would be a
// second reader of the same text, where what is checked is not what runs. This file is the only one that
// imports Vue (`tools/check_repo.py`'s import gate) and it exports our own types, never a Vue type
// (decisions 10's wrapper rule).
//
// The parser runs in the build's parent only, never in the sandbox, on a file the caller has bounded in
// bytes (`MAX_VIEW_BYTES`). It is loaded on the first view, so a build without views never loads it.
// `prefixIdentifiers: false` keeps every expression as text: no expression parser runs.
//
// The bytes alone do not bound the parse's time and memory, so it runs in a worker thread of this same
// file with a heap limit (`ZN_BUILD_VIEW_HEAP_MB`) and a deadline per file (`ZN_BUILD_VIEW_MS`): the
// parent waits for the answer on a shared counter, and a worker that has not answered in time is stopped
// and the file refused (`why: "time"`). One worker serves every view of a build; a new one starts after a
// stop or for another heap limit, and the build stops it when it ends (`closeViewParser`), waiting for every
// thread it stopped. The worker starts with an empty environment, and one that cannot load Vue says so at
// once, a plain error of ours. Its start (Node's boot of the thread, Vue's load and a warm-up parse) has its
// own deadline, `VIEW_START_MS`, so the deadline per file times the parse alone: a slow start is a plain
// error of ours, never a refusal of the author's file.

import { createRequire } from "node:module";
import { performance } from "node:perf_hooks";
import { isMainThread, MessageChannel, MessagePort, receiveMessageOnPort, Worker, workerData } from "node:worker_threads";

import type * as Vue from "@vue/compiler-dom";

/** A static attribute, `name="value"` (`value` undefined when written bare), as Vue decoded it. */
export interface ViewAttribute {
  readonly name: string;
  readonly value: string | undefined;
  readonly line: number;
}

/** A directive: a binding (`:x`, `v-bind`, `.x`), an event (`@x`, `v-on`), `v-if`, `v-html`, a slot (`#x`), `v-pre` ... */
export interface ViewDirective {
  /** The name without its prefix: `bind`, `on`, `html`, `if`, `slot`, ... */
  readonly name: string;
  /** As written: `:label`, `v-bind:[name]`, `.onclick`. */
  readonly raw: string;
  /** The argument's text (`label` of `:label`, `name` of `:[name]`); undefined for none (`v-bind="obj"`). */
  readonly argument: string | undefined;
  /** Whether the argument is dynamic (`:[name]`). */
  readonly dynamic: boolean;
  /** The modifiers in written order, as Vue read them (`.x` reads as `prop`; a slot's dots stay in its argument). */
  readonly modifiers: readonly string[];
  /**
   * The expression as Vue compiles it, entities decoded; for a same-name shorthand (`:label` with no value) the
   * camelized argument Vue compiles for it (`:data-url` is `dataUrl`); undefined when none is written or made.
   */
  readonly expression: string | undefined;
  readonly line: number;
}

export interface ViewElement {
  readonly kind: "element";
  /** As written. */
  readonly tag: string;
  /** Whether Vue reads the tag as a native element (HTML, SVG or MathML), not a component. */
  readonly native: boolean;
  /** Whether Vue reads the tag as one of its own built-in components or outlets (`component`, `slot`, `teleport`, ...). */
  readonly builtin: boolean;
  readonly line: number;
  readonly attributes: readonly ViewAttribute[];
  readonly directives: readonly ViewDirective[];
  /** The children of a `<template>` block and of every element in it; none for another block (`<script>`, `<style>`), whose text is not read. */
  readonly children: readonly ViewNode[];
}

/** Text between elements; `blank` when it is only white space as Vue reads it ({@link VUE_BLANK}). */
export interface ViewText {
  readonly kind: "text";
  readonly line: number;
  readonly blank: boolean;
  /** The text as Vue's template compile sees it: entities decoded, white space condensed as the compiler does by default. */
  readonly content: string;
}

/** An interpolation, `{{ ... }}`. */
export interface ViewInterpolation {
  readonly kind: "interpolation";
  readonly line: number;
  /** The expression between the delimiters, trimmed and decoded as Vue compiles it. */
  readonly expression: string;
}

export type ViewNode = ViewElement | ViewText | ViewInterpolation;

/** The bounds of the tree inside a `<template>` block: its nodes, and its depth with the block's children at depth 1. */
export interface ViewBounds {
  readonly nodes: number;
  readonly depth: number;
}

/** The worker's caps: its time per file (ms) and its heap (MiB). */
export interface ViewParseCaps {
  readonly ms: number;
  readonly heapMb: number;
  /** The worker's start deadline (ms), when it has to start; default {@link VIEW_START_MS}. For tests only: the build never sets it. */
  readonly startMs?: number;
  /**
   * For tests only (the build never sets it): when the worker says ready, the clock of every deadline moves on this
   * many ms, as if the start had taken that much longer, inside the start's window (held to `startMs`, a start past
   * it fails), so a test proves the start is held to its own deadline, not to `ms`, without timing the parse (#745).
   * {@link closeViewParser} sets the clock back.
   */
  readonly startSkewMs?: number;
}

/**
 * Most time the worker may take to start, in milliseconds: Node's boot of the thread, Vue's load (about
 * 90 ms) and a warm-up parse, about 0.1 s cold. A constant like `sandbox.ts`'s `WARM_TIMEOUT_MS`: the start
 * reads no input, so this only bounds a hang of the build itself (decisions 4.2 part 11.1). A start past it
 * is a plain error, never a refusal of a view.
 */
export const VIEW_START_MS = 30_000;

type Why = "syntax" | "nodes" | "depth" | "time";

/**
 * Why a file does not parse: Vue's parser refused it, the tree is past a bound, or the parse did not finish within
 * its caps (`time`, line 1); `line` is where. `root` is the tag of the template block's first element when a bound
 * stopped the walk inside it, so the caller can tell a view from a patch (`<patch>`) without reading the text again.
 */
export class ViewParseError extends Error {
  readonly why: Why;
  readonly line: number;
  readonly root: string | undefined;

  constructor(why: Why, line: number, message: string, root?: string) {
    super(message);
    this.name = "ViewParseError";
    this.why = why;
    this.line = line;
    this.root = root;
  }
}

/** Vue's compiler, loaded once per worker and only when a view is parsed (about 90 ms). */
function compiler(): typeof Vue {
  return createRequire(import.meta.url)("@vue/compiler-dom") as typeof Vue;
}

/**
 * How a text is read: `sfc`, a single file (its blocks); `template`, a template's content alone, as Vue's DOM
 * compiler reads a template string (its HTML mode), so a test proves a file's tree equals its template compiled
 * alone (decisions 4.4 part 1).
 */
export type ViewParseMode = "sfc" | "template";

/**
 * The top-level nodes of the single file `text`: its blocks (`<template>`, `<script>`, `<style>`, or any
 * other element) and any text beside them; in `template` mode the nodes of the template content `text`, its
 * top-level nodes at depth 1. Throws {@link ViewParseError} for a parser error (the first one), a tree inside a
 * `<template>` block past `bounds` (the walk stops at the bound, so it never goes deeper than
 * `bounds.depth + 1`), or a parse that does not finish within `caps`.
 */
export function parseView(text: string, bounds: ViewBounds, caps: ViewParseCaps, mode: ViewParseMode = "sfc"): readonly ViewNode[] {
  const parser = parserFor(caps);
  parser.port.postMessage({ text, bounds, mode } satisfies Request);
  if (!answered(parser, caps.ms)) {
    stop(parser);
    throw new ViewParseError("time", 1, `the parse did not finish within ${caps.ms} ms and ${caps.heapMb} MiB`);
  }
  const answer = receiveMessageOnPort(parser.port)?.message as Answer | undefined;
  if (answer === undefined) {
    stop(parser);
    throw new ViewParseError("time", 1, "the parse ended without an answer");
  }
  if (answer.ok) return answer.nodes;
  if (answer.why === undefined) throw new Error(`the view parser failed: ${answer.message}`);
  throw new ViewParseError(answer.why, answer.line, answer.message, answer.root);
}

// ── the worker | decisions 4.2 part 11.1 ──

const ROLE = "zn-view-parse";

interface Request {
  readonly text: string;
  readonly bounds: ViewBounds;
  readonly mode: ViewParseMode;
}

/** The worker's answer: the nodes, a refusal (`why`), or a failure of the worker itself (no `why`). */
type Answer = { readonly ok: true; readonly nodes: readonly ViewNode[] } | { readonly ok: false; readonly why: Why | undefined; readonly line: number; readonly message: string; readonly root?: string };

interface Parser {
  readonly worker: Worker;
  readonly port: MessagePort;
  /** Raised by the worker once when it is ready and once after each answer. */
  readonly signal: Int32Array;
  readonly heapMb: number;
  /** The counter's value the parent last saw. */
  seen: number;
}

let running: Parser | undefined;
/** How far `ViewParseCaps.startSkewMs` has moved the deadlines' clock on ({@link clock}); 0 outside tests. */
let skew = 0;

/** The running worker for `caps.heapMb`, started (and waited for, within `caps.startMs`, default {@link VIEW_START_MS}) when there is none. */
function parserFor(caps: ViewParseCaps): Parser {
  if (running !== undefined && running.heapMb === caps.heapMb) return running;
  if (running !== undefined) stop(running);
  const began = clock();
  const signal = new Int32Array(new SharedArrayBuffer(4));
  const { port1, port2 } = new MessageChannel();
  const worker = new Worker(new URL(import.meta.url), {
    workerData: { role: ROLE, signal, port: port2 },
    transferList: [port2],
    resourceLimits: { maxOldGenerationSizeMb: caps.heapMb },
    execArgv: [],
    // The parse reads none of the environment (rule 11): the worker starts with an empty one.
    env: {},
  });
  // A worker past its heap ends with an error event; the parent learns it from the missing answer.
  worker.on("error", () => undefined);
  worker.unref();
  const parser: Parser = { worker, port: port1, signal, heapMb: caps.heapMb, seen: 0 };
  running = parser;
  const startMs = caps.startMs ?? VIEW_START_MS;
  const late = (): Error => {
    stop(parser);
    // The start reads no view: a slow one is ours, never the file's (decisions 4.2 part 11.1).
    return new Error(`the view parser did not start within ${startMs} ms and ${caps.heapMb} MiB`);
  };
  if (!answered(parser, startMs)) throw late();
  // A tests' skew lands inside the start's window: the start is held to startMs, never to the per-file ms.
  skew += caps.startSkewMs ?? 0;
  if (clock() - began > startMs) throw late();
  // A worker that could not load the compiler says so before its signal: a failure of ours, never the view's.
  const failed = receiveMessageOnPort(parser.port)?.message as Answer | undefined;
  if (failed !== undefined) {
    stop(parser);
    throw new Error(`the view parser did not start: ${failed.ok ? "an answer before any request" : failed.message}`);
  }
  return parser;
}

/** Waits, at most `ms`, for the worker to raise its counter past what the parent last saw. */
function answered(parser: Parser, ms: number): boolean {
  const until = clock() + ms;
  for (;;) {
    const now = Atomics.load(parser.signal, 0);
    if (now !== parser.seen) {
      parser.seen = now;
      return true;
    }
    const left = until - clock();
    if (left <= 0) return false;
    Atomics.wait(parser.signal, 0, parser.seen, left);
  }
}

/** The terminations in progress of the workers {@link stop} stopped; {@link closeViewParser} waits for them. */
const ending = new Set<Promise<void>>();

/** Stops `parser`'s worker (it may be inside the parse: termination interrupts it), forgets it, and keeps its termination until the thread ends. */
function stop(parser: Parser): void {
  if (running === parser) running = undefined;
  parser.port.close();
  const end: Promise<void> = parser.worker.terminate().then(
    () => {
      ending.delete(end);
    },
    () => {
      ending.delete(end);
    },
  );
  ending.add(end);
}

/** A view the worker parses before it says ready, so the first file's deadline times its parse alone, not V8's first run of the parser. */
const WARM_UP = '<template>\n  <list-view model="a:b" label="x"><b :c="d" @e="f">{{ g }}</b></list-view>\n</template>\n';

/** The worker's side: load the compiler and warm it up, say ready (or why it could not), then answer each request in turn. */
function serve(signal: Int32Array, port: MessagePort): void {
  const raise = (): void => {
    Atomics.add(signal, 0, 1);
    Atomics.notify(signal, 0);
  };
  let vue: typeof Vue;
  try {
    vue = compiler();
    walk(vue, WARM_UP, { nodes: 16, depth: 4 }, "sfc");
  } catch (error) {
    port.postMessage({ ok: false, why: undefined, line: 1, message: error instanceof Error ? error.message : String(error) } satisfies Answer);
    raise();
    return;
  }
  port.on("message", (value) => {
    const { text, bounds, mode } = value as Request;
    let answer: Answer;
    try {
      answer = { ok: true, nodes: walk(vue, text, bounds, mode) };
    } catch (error) {
      answer = error instanceof ViewParseError ? { ok: false, why: error.why, line: error.line, message: error.message, ...(error.root === undefined ? {} : { root: error.root }) } : { ok: false, why: undefined, line: 1, message: error instanceof Error ? error.message : String(error) };
    }
    port.postMessage(answer);
    raise();
  });
  raise();
}

/** The parse and the walk of {@link parseView}, inside the worker. */
function walk(vue: typeof Vue, text: string, bounds: ViewBounds, mode: ViewParseMode): readonly ViewNode[] {
  let error: Vue.CompilerError | undefined;
  const root = vue.parse(text, {
    parseMode: mode === "sfc" ? "sfc" : "html",
    comments: false,
    prefixIdentifiers: false,
    onError: (e) => {
      error ??= e;
    },
  });
  if (error !== undefined) throw new ViewParseError("syntax", error.loc?.start.line ?? 1, error.message);
  let nodes = 0;
  // The tag of the template block's first element, for a refusal at a bound (`ViewParseError.root`).
  let first: string | undefined;
  const node = (n: Vue.TemplateChildNode, depth: number): ViewNode => {
    const line = n.loc.start.line;
    if (depth === 1 && first === undefined && n.type === vue.NodeTypes.ELEMENT) first = n.tag;
    if (depth > 0) {
      nodes += 1;
      if (nodes > bounds.nodes) throw new ViewParseError("nodes", line, `the template holds more than ${bounds.nodes} nodes`, first);
      if (depth > bounds.depth) throw new ViewParseError("depth", line, `the template nests deeper than ${bounds.depth} levels`, first);
    }
    switch (n.type) {
      case vue.NodeTypes.ELEMENT: {
        const attributes: ViewAttribute[] = [];
        const directives: ViewDirective[] = [];
        for (const p of n.props) {
          if (p.type === vue.NodeTypes.ATTRIBUTE) {
            attributes.push({ name: p.name, value: p.value?.content, line: p.loc.start.line });
          } else {
            const arg = p.arg?.type === vue.NodeTypes.SIMPLE_EXPRESSION ? p.arg : undefined;
            const dynamic = p.arg !== undefined && arg?.isStatic !== true;
            const written = p.exp?.type === vue.NodeTypes.SIMPLE_EXPRESSION ? p.exp.content : undefined;
            const modifiers = p.modifiers.map((m) => m.content);
            directives.push({ name: p.name, raw: p.rawName ?? p.name, argument: p.arg === undefined ? undefined : (arg?.content ?? ""), dynamic, modifiers, expression: written ?? shorthand(p.name, arg, dynamic), line: p.loc.start.line });
          }
        }
        const pre = vPre(text, n);
        if (pre !== undefined) directives.push(pre);
        // Only a template block's tree is read; another block's text is not a tree.
        const walk = depth > 0 || n.tag === "template";
        const children = walk ? n.children.map((c) => node(c, depth + 1)) : [];
        const native = n.tagType === vue.ElementTypes.ELEMENT || n.tagType === vue.ElementTypes.TEMPLATE ? vue.parserOptions.isNativeTag?.(n.tag) === true : false;
        const builtin = n.tagType === vue.ElementTypes.SLOT || n.tag === "component" || vue.isCoreComponent(n.tag) !== undefined || vue.parserOptions.isBuiltInComponent?.(n.tag) !== undefined;
        return { kind: "element", tag: n.tag, native, builtin, line, attributes, directives, children };
      }
      case vue.NodeTypes.TEXT:
        return { kind: "text", line, blank: VUE_BLANK.test(n.content), content: n.content };
      case vue.NodeTypes.INTERPOLATION:
        return { kind: "interpolation", line, expression: n.content.type === vue.NodeTypes.SIMPLE_EXPRESSION ? n.content.content : "" };
      default:
        // The parse alone makes no other node kind (comments are off); anything else is refused as syntax.
        throw new ViewParseError("syntax", line, "the template holds a node the view reader does not know");
    }
  };
  return root.children.map((c) => node(c, mode === "sfc" ? 0 : 1));
}

/**
 * Text Vue's compiler reads as white space only: its tokenizer's ASCII set, space, tab, line feed, form feed and
 * carriage return. Not JavaScript's `trim()`, which also strips U+00A0 (what `&nbsp;` decodes to) and U+FEFF, which
 * Vue keeps as text: a text node of either beside the root is a second root to Vue, so it is one here too (decisions
 * 4.4 part 1).
 */
const VUE_BLANK = /^[ \t\n\f\r]*$/;

/** The white space of Vue's tokenizer, which separates a start tag's name and attributes, and `/`, which it skips there. */
const TAG_GAP = new Set(["\t", "\n", "\f", "\r", " ", "/"]);
/** `v-pre` as Vue's tokenizer reads it: the name `pre`, with any modifiers or argument. */
const V_PRE = /^v-pre(?:[.:].*)?$/;

/**
 * The `v-pre` of `element`'s start tag in `text`, as a directive named `pre`, or undefined. Vue's parser
 * keeps every attribute of a start tag in `props` but `v-pre`, which it drops once it has switched to raw
 * reading (compiler-core's `onattribend`), so it is found where Vue placed nothing: between the tag's name,
 * its props' spans and the tag's `>`, which hold only white space and `/` otherwise. This reads no
 * attribute itself, only the gaps between Vue's own spans; anything else found there is refused as syntax.
 */
function vPre(text: string, element: Vue.ElementNode): ViewDirective | undefined {
  const start = element.loc.start.offset;
  let at = start + 1;
  // The tag's name ends at white space, `/` or `>`, as Vue's tokenizer ends it.
  while (at < text.length && !TAG_GAP.has(text.charAt(at)) && text.charAt(at) !== ">") at += 1;
  const found = (from: number): ViewDirective => {
    let to = from;
    while (to < text.length && !TAG_GAP.has(text.charAt(to)) && text.charAt(to) !== ">" && text.charAt(to) !== "=") to += 1;
    const raw = text.slice(from, to);
    let line = element.loc.start.line;
    for (let i = text.indexOf("\n", start); i !== -1 && i < from; i = text.indexOf("\n", i + 1)) line += 1;
    if (!V_PRE.test(raw)) throw new ViewParseError("syntax", line, `the start tag <${element.tag}> holds ${JSON.stringify(raw)}, which the view reader cannot place`);
    return { name: "pre", raw, argument: undefined, dynamic: false, modifiers: [], expression: undefined, line };
  };
  for (const p of element.props) {
    for (; at < p.loc.start.offset; at += 1) if (!TAG_GAP.has(text.charAt(at))) return found(at);
    at = Math.max(at, p.loc.end.offset);
  }
  for (; at < text.length && text.charAt(at) !== ">"; at += 1) if (!TAG_GAP.has(text.charAt(at))) return found(at);
  return undefined;
}

const data = workerData as { readonly role?: unknown; readonly signal?: unknown; readonly port?: unknown } | null | undefined;
if (!isMainThread && data?.role === ROLE && data.signal instanceof Int32Array && data.port instanceof MessagePort) serve(data.signal, data.port);

// ── closing | decisions 4.2 part 11.1 ──

/**
 * Stops the idle worker, if one runs, and waits for its thread and every thread stopped before (after a
 * file out of time) to end, so an in-process caller keeps no thread after a build (`buildMany` calls it
 * when the build ends). True when an idle worker was stopped.
 */
export async function closeViewParser(): Promise<boolean> {
  const parser = running;
  if (parser !== undefined) stop(parser);
  // No worker runs and no deadline is pending: a tests' skew ends with the build.
  skew = 0;
  // Promise.all takes the set's promises at once; each leaves the set only once it has settled.
  await Promise.all(ending);
  return parser !== undefined;
}

/** How many stopped workers' threads have not ended yet: what {@link closeViewParser} still waits for. */
export function viewParsersEnding(): number {
  return ending.size;
}

// ── the clock | #745 ──

/** The clock of every deadline here, in ms: `performance.now()` moved on by the tests' start skew (`skew`). */
function clock(): number {
  return performance.now() + skew;
}

// ── the same-name shorthand | decisions 4.4 part 1 ──

/**
 * The expression Vue's compile gives a same-name shorthand (`:label` with no value, compiler-core's
 * `transformVBindShorthand`): the static argument camelized, when its first character may start an identifier
 * (or is `-`); undefined for any other directive, a dynamic argument, or none.
 */
function shorthand(name: string, arg: Vue.SimpleExpressionNode | undefined, dynamic: boolean): string | undefined {
  if (name !== "bind" || arg === undefined || dynamic) return undefined;
  const camel = camelize(arg.content);
  return /^[A-Za-z_$\u00a0-\uffff-]/.test(camel) ? camel : undefined;
}

/** Vue's `camelize` (`@vue/shared`): every `-` and the word character after it become that character upper-cased. */
export function camelize(text: string): string {
  return text.replace(/-(\w)/g, (_, c: string) => c.toUpperCase());
}

/** Vue's `hyphenate` (`@vue/shared`): an upper-case letter not at a word start becomes `-` and the letter lower-cased. */
export function hyphenate(text: string): string {
  return text.replace(/\B([A-Z])/g, "-$1").toLowerCase();
}
