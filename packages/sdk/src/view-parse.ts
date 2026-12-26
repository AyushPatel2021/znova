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
// stop or for another heap limit, and the build stops it when it ends (`closeViewParser`). The worker starts
// with an empty environment, and one that cannot load Vue says so at once, a plain error of ours.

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

/** A directive: a binding (`:x`, `v-bind`, `.x`), an event (`@x`, `v-on`), `v-if`, `v-html`, a slot (`#x`) ... */
export interface ViewDirective {
  /** The name without its prefix: `bind`, `on`, `html`, `if`, `slot`, ... */
  readonly name: string;
  /** As written: `:label`, `v-bind:[name]`, `.onclick`. */
  readonly raw: string;
  /** The argument's text (`label` of `:label`, `name` of `:[name]`); undefined for none (`v-bind="obj"`). */
  readonly argument: string | undefined;
  /** Whether the argument is dynamic (`:[name]`). */
  readonly dynamic: boolean;
  readonly line: number;
}

export interface ViewElement {
  readonly kind: "element";
  /** As written. */
  readonly tag: string;
  readonly line: number;
  readonly attributes: readonly ViewAttribute[];
  readonly directives: readonly ViewDirective[];
  /** The children of a `<template>` block and of every element in it; none for another block (`<script>`, `<style>`), whose text is not read. */
  readonly children: readonly ViewNode[];
}

/** Text between elements; `blank` when it is only white space. */
export interface ViewText {
  readonly kind: "text";
  readonly line: number;
  readonly blank: boolean;
}

/** An interpolation, `{{ ... }}`. */
export interface ViewInterpolation {
  readonly kind: "interpolation";
  readonly line: number;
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
}

type Why = "syntax" | "nodes" | "depth" | "time";

/** Why a file does not parse: Vue's parser refused it, the tree is past a bound, or the parse did not finish within its caps (`time`, line 1); `line` is where. */
export class ViewParseError extends Error {
  readonly why: Why;
  readonly line: number;

  constructor(why: Why, line: number, message: string) {
    super(message);
    this.name = "ViewParseError";
    this.why = why;
    this.line = line;
  }
}

/** Vue's compiler, loaded once per worker and only when a view is parsed (about 90 ms). */
function compiler(): typeof Vue {
  return createRequire(import.meta.url)("@vue/compiler-dom") as typeof Vue;
}

/**
 * The top-level nodes of the single file `text`: its blocks (`<template>`, `<script>`, `<style>`, or any
 * other element) and any text beside them. Throws {@link ViewParseError} for a parser error (the first
 * one), a tree inside a `<template>` block past `bounds` (the walk stops at the bound, so it never goes
 * deeper than `bounds.depth + 1`), or a parse that does not finish within `caps`.
 */
export function parseView(text: string, bounds: ViewBounds, caps: ViewParseCaps): readonly ViewNode[] {
  const parser = parserFor(caps);
  parser.port.postMessage({ text, bounds } satisfies Request);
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
  throw new ViewParseError(answer.why, answer.line, answer.message);
}

// ── the worker | decisions 4.2 part 11.1 ──

const ROLE = "zn-view-parse";

interface Request {
  readonly text: string;
  readonly bounds: ViewBounds;
}

/** The worker's answer: the nodes, a refusal (`why`), or a failure of the worker itself (no `why`). */
type Answer = { readonly ok: true; readonly nodes: readonly ViewNode[] } | { readonly ok: false; readonly why: Why | undefined; readonly line: number; readonly message: string };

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

/** The running worker for `caps.heapMb`, started (and waited for, within `caps.ms`) when there is none. */
function parserFor(caps: ViewParseCaps): Parser {
  if (running !== undefined && running.heapMb === caps.heapMb) return running;
  if (running !== undefined) stop(running);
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
  if (!answered(parser, caps.ms)) {
    stop(parser);
    throw new ViewParseError("time", 1, `the view parser did not start within ${caps.ms} ms and ${caps.heapMb} MiB`);
  }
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
  const until = performance.now() + ms;
  for (;;) {
    const now = Atomics.load(parser.signal, 0);
    if (now !== parser.seen) {
      parser.seen = now;
      return true;
    }
    const left = until - performance.now();
    if (left <= 0) return false;
    Atomics.wait(parser.signal, 0, parser.seen, left);
  }
}

/** Stops `parser`'s worker (it may be inside the parse: termination interrupts it) and forgets it. */
function stop(parser: Parser): void {
  if (running === parser) running = undefined;
  parser.port.close();
  parser.worker.terminate().then(
    () => undefined,
    () => undefined,
  );
}

/** The worker's side: load the compiler, say ready (or why it could not load), then answer each request in turn. */
function serve(signal: Int32Array, port: MessagePort): void {
  const raise = (): void => {
    Atomics.add(signal, 0, 1);
    Atomics.notify(signal, 0);
  };
  let vue: typeof Vue;
  try {
    vue = compiler();
  } catch (error) {
    port.postMessage({ ok: false, why: undefined, line: 1, message: error instanceof Error ? error.message : String(error) } satisfies Answer);
    raise();
    return;
  }
  port.on("message", (value) => {
    const { text, bounds } = value as Request;
    let answer: Answer;
    try {
      answer = { ok: true, nodes: walk(vue, text, bounds) };
    } catch (error) {
      answer = error instanceof ViewParseError ? { ok: false, why: error.why, line: error.line, message: error.message } : { ok: false, why: undefined, line: 1, message: error instanceof Error ? error.message : String(error) };
    }
    port.postMessage(answer);
    raise();
  });
  raise();
}

/** The parse and the walk of {@link parseView}, inside the worker. */
function walk(vue: typeof Vue, text: string, bounds: ViewBounds): readonly ViewNode[] {
  let error: Vue.CompilerError | undefined;
  const root = vue.parse(text, {
    parseMode: "sfc",
    comments: false,
    prefixIdentifiers: false,
    onError: (e) => {
      error ??= e;
    },
  });
  if (error !== undefined) throw new ViewParseError("syntax", error.loc?.start.line ?? 1, error.message);
  let nodes = 0;
  const node = (n: Vue.TemplateChildNode, depth: number): ViewNode => {
    const line = n.loc.start.line;
    if (depth > 0) {
      nodes += 1;
      if (nodes > bounds.nodes) throw new ViewParseError("nodes", line, `the template holds more than ${bounds.nodes} nodes`);
      if (depth > bounds.depth) throw new ViewParseError("depth", line, `the template nests deeper than ${bounds.depth} levels`);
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
            directives.push({ name: p.name, raw: p.rawName ?? p.name, argument: p.arg === undefined ? undefined : (arg?.content ?? ""), dynamic: p.arg !== undefined && arg?.isStatic !== true, line: p.loc.start.line });
          }
        }
        // Only a template block's tree is read; another block's text is not a tree.
        const walk = depth > 0 || n.tag === "template";
        const children = walk ? n.children.map((c) => node(c, depth + 1)) : [];
        return { kind: "element", tag: n.tag, line, attributes, directives, children };
      }
      case vue.NodeTypes.TEXT:
        return { kind: "text", line, blank: n.content.trim() === "" };
      case vue.NodeTypes.INTERPOLATION:
        return { kind: "interpolation", line };
      default:
        // The parse alone makes no other node kind (comments are off); anything else is refused as syntax.
        throw new ViewParseError("syntax", line, "the template holds a node the view reader does not know");
    }
  };
  return root.children.map((c) => node(c, 0));
}

const data = workerData as { readonly role?: unknown; readonly signal?: unknown; readonly port?: unknown } | null | undefined;
if (!isMainThread && data?.role === ROLE && data.signal instanceof Int32Array && data.port instanceof MessagePort) serve(data.signal, data.port);

// ── closing | decisions 4.2 part 11.1 ──

/**
 * Stops the idle worker, if one runs, and waits for its thread to end, so an in-process caller keeps no
 * thread after a build (`buildMany` calls it when the build ends). True when a worker was stopped.
 */
export async function closeViewParser(): Promise<boolean> {
  const parser = running;
  if (parser === undefined) return false;
  running = undefined;
  parser.port.close();
  await parser.worker.terminate();
  return true;
}
