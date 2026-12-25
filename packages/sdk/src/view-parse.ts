// The parse of a view file (decisions 4.2 part 11.1): Vue's own template parser, `@vue/compiler-dom`, so
// the root and its attributes are read exactly as Vue will compile them; a reader of our own would be a
// second reader of the same text, where what is checked is not what runs. This file is the only one that
// imports Vue (`tools/check_repo.py`'s import gate) and it exports our own types, never a Vue type
// (decisions 10's wrapper rule).
//
// The parser runs in the build's parent only, never in the sandbox, on a file the caller has bounded in
// bytes (`MAX_VIEW_BYTES`). It is loaded on the first view, so a build without views never loads it.
// `prefixIdentifiers: false` keeps every expression as text: no expression parser runs.

import { createRequire } from "node:module";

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

/** Why a file does not parse: Vue's parser refused it, or the tree is past a bound; `line` is where. */
export class ViewParseError extends Error {
  readonly why: "syntax" | "nodes" | "depth";
  readonly line: number;

  constructor(why: "syntax" | "nodes" | "depth", line: number, message: string) {
    super(message);
    this.name = "ViewParseError";
    this.why = why;
    this.line = line;
  }
}

let loaded: typeof Vue | undefined;

/** Vue's compiler, loaded once and only when a view is parsed (about 90 ms). */
function compiler(): typeof Vue {
  loaded ??= createRequire(import.meta.url)("@vue/compiler-dom") as typeof Vue;
  return loaded;
}

/**
 * The top-level nodes of the single file `text`: its blocks (`<template>`, `<script>`, `<style>`, or any
 * other element) and any text beside them. Throws {@link ViewParseError} for a parser error (the first
 * one) or a tree inside a `<template>` block past `bounds`; the walk stops at the bound, so it never goes
 * deeper than `bounds.depth + 1`.
 */
export function parseView(text: string, bounds: ViewBounds): readonly ViewNode[] {
  const vue = compiler();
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
