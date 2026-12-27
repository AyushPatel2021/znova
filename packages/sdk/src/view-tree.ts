// The template tree of a view file or a patch file (decisions 4.4 parts 1, 2, 4 and 5): the nodes Vue's parser
// read, checked against the element policy and written as the manifest's nodes. What a single file shows is
// checked here: each tag against the allowlist (a native tag outside it, a Vue built-in or a tag outside the
// tag grammar is refused; any other tag is a component, which `zn check` looks up), each attribute and directive
// against the policy and its name grammar, one form per key, static URLs in app mode, explicit ids (grammar,
// static, once per file), a `<template>` element's directive, a `v-slot`'s place and the `v-else` chain. What
// needs the installation (components and their props, automatic ids, fields, the merge) is `zn check`'s.
//
// Codes: ZN-E530 the policy; ZN-E533 an id; the per-file bounds (attributes per element, bytes of a value or an
// expression) the caller's code, ZN-E519 for a view and ZN-E535 for a patch.

import { type Code, CODES, DefinitionError } from "./errors.ts";
import { hyphenate, type ViewAttribute, type ViewDirective, type ViewElement, type ViewNode } from "./view-parse.ts";
import type { ViewDirectiveJson, ViewElementJson, ViewNodeJson } from "./manifest.ts";
import { MAX_VIEW_ATTR_BYTES, MAX_VIEW_ATTRS, MAX_VIEW_ID_BYTES } from "./view-limits.ts";
import { POLICY } from "./view-policy.ts";

const TAG = grammar(POLICY.grammars.tag);
const ARGUMENT = grammar(POLICY.grammars.argument);
const EVENT = grammar(POLICY.grammars.event);
const SUFFIX = grammar(POLICY.grammars.suffix);
const ID = grammar(POLICY.grammars.id);
const HTML: ReadonlyMap<string, ReadonlySet<string>> = new Map(Object.entries(POLICY.html).map(([tag, own]) => [tag, new Set(own)]));
const GLOBAL: ReadonlySet<string> = new Set(POLICY.global);
const TEXT_BINDINGS: ReadonlySet<string> = new Set(POLICY.text_bindings);
const REFUSED_ATTRIBUTES: ReadonlySet<string> = new Set(POLICY.refused_attributes.map((name) => name.toLowerCase()));
const REFUSED_TAGS: ReadonlySet<string> = new Set(POLICY.refused_tags);
const URL_ATTRIBUTES: ReadonlySet<string> = new Set(POLICY.url_attributes);
const URL_SCHEMES: ReadonlySet<string> = new Set(POLICY.url_schemes);
/** The directives that make a `<template>` element a fragment Vue renders. */
const FRAGMENT: ReadonlySet<string> = new Set(["if", "else-if", "else", "for", "slot"]);
/** The keys a `set` op writes besides static attributes and bindings (decisions 4.4 part 6). */
const SET_DIRECTIVES: ReadonlySet<string> = new Set(["bind", "on", "if", "show"]);

const TAG_FIX = "write an HTML element of the views' allowlist in lower case, a component in kebab-case (e.g. <action-button>), or <template> with v-if, v-for or v-slot";
const ATTRIBUTE_FIX = "write only the attributes the element takes: class, title, lang, dir, role, id, key, aria-* and data-* on every element, and the element's own";

/** What holds the keys being checked: an HTML element, a component, a `<template>`, or a `set` op whose target the build cannot see. */
type Holder = "html" | "component" | "template" | "set";
/** What a node's parent is: one of the holders, or unknown (the top of an op's content, whose place is the target's). */
type Parent = "html" | "component" | "template" | "unknown";

/** The file being read: its path for messages, the code of its per-file bounds, and the explicit ids seen so far with their lines. */
export interface TreeScope {
  readonly file: string;
  readonly bounds: Code;
  readonly ids: Map<string, number>;
}

function refuse(why: string, fix: string, code: Code): never {
  throw new DefinitionError(why, fix, code);
}

/**
 * The manifest nodes of `nodes`, the children of an element whose kind is `parent` (`"component"` for a view's
 * root, `"unknown"` for an op's content), each checked as the header says. Text and interpolations are kept as
 * Vue's compile sees them.
 */
export function treeOf(scope: TreeScope, nodes: readonly ViewNode[], parent: Parent): ViewNodeJson[] {
  const out: ViewNodeJson[] = [];
  let previous: ViewNode | undefined;
  for (const n of nodes) {
    if (n.kind === "text") {
      out.push({ text: n.content, line: n.line });
    } else if (n.kind === "interpolation") {
      bounded(scope, n.line, "the interpolation's expression", n.expression);
      out.push({ interpolation: n.expression, line: n.line });
    } else {
      out.push(elementOf(scope, n, parent, previous));
    }
    // Vue's `v-if` chain skips text that `trim()` empties (compiler-core's transformIf), so the chain does too.
    if (!(n.kind === "text" && n.content.trim() === "")) previous = n;
  }
  return out;
}

/** One element, checked, with its children. `previous` is the sibling before it that the `v-else` chain sees. */
function elementOf(scope: TreeScope, n: ViewElement, parent: Parent, previous: ViewNode | undefined): ViewElementJson {
  const at = `${scope.file}:${n.line}`;
  if (!TAG.test(n.tag)) refuse(`${at}: the tag <${n.tag}> is not a lowercase kebab-case name`, TAG_FIX, CODES.viewPolicy);
  let holder: Holder;
  if (n.tag === "template") holder = "template";
  else if (REFUSED_TAGS.has(n.tag) || n.builtin || (n.native && !HTML.has(n.tag))) return refuse(`${at}: the element <${n.tag}>, which views do not take`, TAG_FIX, CODES.viewPolicy);
  else holder = n.native ? "html" : "component";
  if (holder === "template" && !n.directives.some((d) => FRAGMENT.has(d.name))) {
    refuse(`${at}: a <template> without v-if, v-else-if, v-else, v-for or v-slot`, "give the <template> one of those directives, or write its children in its place", CODES.viewPolicy);
  }
  const { attributes, directives } = keysOf(scope, holder, n.tag, n.line, n.attributes, n.directives);
  for (const d of n.directives) placed(scope, holder, n.tag, d, parent, previous);
  const children = treeOf(scope, n.children, holder);
  return {
    tag: n.tag,
    line: n.line,
    ...(attributes === undefined ? {} : { attributes }),
    ...(directives === undefined ? {} : { directives }),
    ...(children.length === 0 ? {} : { children }),
  };
}

/**
 * The static attributes (sorted by name, a bare one as `""`) and the directives (in written order) of an element or
 * a `set` op, each checked against the policy for `holder`, with one form per key; undefined for none.
 */
export function keysOf(
  scope: TreeScope,
  holder: Holder,
  tag: string,
  line: number,
  attributes: readonly ViewAttribute[],
  directives: readonly ViewDirective[],
): { readonly attributes: Readonly<Record<string, string>> | undefined; readonly directives: readonly ViewDirectiveJson[] | undefined } {
  if (attributes.length + directives.length > MAX_VIEW_ATTRS) {
    refuse(`${scope.file}:${line}: <${tag}> holds ${attributes.length + directives.length} attributes and directives, more than ${MAX_VIEW_ATTRS}`, "move the element's settings into a component, or split it", scope.bounds);
  }
  const forms = new Map<string, string>();
  const form = (key: string, raw: string, at: number): void => {
    const other = forms.get(key);
    if (other !== undefined) refuse(`${scope.file}:${at}: ${raw} and ${other} name one key, ${key}`, "write each key once, in one form", CODES.viewPolicy);
    forms.set(key, raw);
  };
  const statics: [string, string][] = [];
  // An attribute's refusal names the element's line: the manifest keeps no line per attribute, so `zn check` names
  // the same line (a directive keeps its own).
  for (const a of attributes) {
    const at = `${scope.file}:${line}`;
    const value = a.value ?? "";
    bounded(scope, line, `the attribute ${a.name}'s value`, value);
    if (REFUSED_ATTRIBUTES.has(a.name.toLowerCase())) refuse(`${at}: the attribute ${a.name}, which views do not take`, ATTRIBUTE_FIX, CODES.viewPolicy);
    if (a.name === "id") explicitId(scope, a, line);
    else if (!staticAllowed(holder, tag, a.name)) refuse(`${at}: <${tag}> does not take the attribute ${a.name}`, ATTRIBUTE_FIX, CODES.viewPolicy);
    if (URL_ATTRIBUTES.has(a.name.toLowerCase())) {
      const why = appUrl(value);
      if (why !== undefined) refuse(`${at}: ${a.name} ${JSON.stringify(value)}: ${why}`, "write a relative address or one of https, http, mailto or tel", CODES.viewPolicy);
    }
    // Vue merges a static class with a bound one by design: the only key with two forms.
    form(a.name === "class" ? "class (static)" : hyphenate(a.name), a.name, line);
    statics.push([a.name, value]);
  }
  const written: ViewDirectiveJson[] = [];
  for (const d of directives) {
    directiveOf(scope, holder, tag, d);
    if (d.name === "bind" && d.argument !== undefined) form(hyphenate(d.argument), d.raw, d.line);
    else if (d.name === "model") form(hyphenate(d.argument ?? "modelValue"), d.raw, d.line);
    else if (d.name === "on" && d.argument !== undefined) form(`@${hyphenate(d.argument)}`, d.raw, d.line);
    written.push({
      name: d.name,
      ...(d.argument === undefined ? {} : { argument: d.argument }),
      ...(d.modifiers.length === 0 ? {} : { modifiers: d.modifiers }),
      ...(d.expression === undefined ? {} : { expression: d.expression }),
      line: d.line,
    });
  }
  statics.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return { attributes: statics.length === 0 ? undefined : Object.fromEntries(statics), directives: written.length === 0 ? undefined : written };
}

/** Whether `holder` takes the static attribute `name` (besides `id`, checked apart). */
function staticAllowed(holder: Holder, tag: string, name: string): boolean {
  if (holder === "template") return name === "key";
  if (prefixed(name)) return true;
  if (holder === "html") return GLOBAL.has(name) || HTML.get(tag)?.has(name) === true;
  // A component's props are `zn check`'s (it knows the registry); the build holds them to the name grammar.
  return ARGUMENT.test(name);
}

/** Whether `name` is of an attribute family every element takes, `aria-` or `data-` and a name of the suffix grammar. */
function prefixed(name: string): boolean {
  return POLICY.global_prefixes.some((p) => name.startsWith(p) && SUFFIX.test(name.slice(p.length)));
}

/** Checks one directive's name, argument, modifiers and expression against the policy for `holder`. */
function directiveOf(scope: TreeScope, holder: Holder, tag: string, d: ViewDirective): void {
  const at = `${scope.file}:${d.line}`;
  const no = (what: string, fix: string): never => refuse(`${at}: ${what}`, fix, CODES.viewPolicy);
  const rule = Object.hasOwn(POLICY.directives, d.name) ? POLICY.directives[d.name] : undefined;
  if (rule === undefined) return no(`the directive ${d.raw}, which views do not take`, "use v-if, v-else-if, v-else, v-for, v-show, v-bind, v-on, v-slot, v-model, v-text, v-once or v-memo");
  if (holder === "set" && !SET_DIRECTIVES.has(d.name)) {
    return refuse(`${at}: a set writes ${d.raw}`, "write static attributes, bindings, events, v-if and v-show in a set; anything else is a swap", CODES.viewPatch);
  }
  if (d.dynamic) return no(`${d.raw}, a dynamic argument`, "name the argument, e.g. :label or @click");
  if (rule.argument === "none" && d.argument !== undefined) return no(`${d.raw} takes no argument`, `write v-${d.name} with no argument`);
  if (rule.argument === "required" && d.argument === undefined) {
    return no(d.name === "on" ? `${d.raw} with no argument, an object of listeners` : `${d.raw} with no argument`, d.name === "on" ? "listen to each event by name, e.g. @click" : "bind each attribute by name, e.g. :label");
  }
  if (d.argument !== undefined && !(d.name === "on" ? EVENT : ARGUMENT).test(d.argument)) {
    return no(`${d.raw}: the argument ${JSON.stringify(d.argument)} is not a name`, "write a name of letters, digits and -, starting with a lowercase letter");
  }
  if (d.name === "bind" && d.raw.startsWith(".")) return no(`${d.raw}, the . shorthand`, "bind with :name");
  for (const m of d.modifiers) if (!rule.modifiers.includes(m)) no(`${d.raw}: the modifier .${m}, which v-${d.name} does not take`, rule.modifiers.length === 0 ? `write v-${d.name} with no modifier` : `use only ${rule.modifiers.map((x) => `.${x}`).join(" ")}`);
  if (rule.expression === "required" && (d.expression === undefined || d.expression.trim() === "")) return no(`${d.raw} has no expression`, `write the expression, e.g. ${d.raw}="value"`);
  if (rule.expression === "none" && d.expression !== undefined) return no(`${d.raw} takes no value`, `write ${d.raw} alone`);
  if (d.expression !== undefined) bounded(scope, d.line, `the expression of ${d.raw}`, d.expression);
  if (d.name === "bind" && d.argument !== undefined) {
    if (d.argument === "id") refuse(`${at}: ${d.raw}, a bound id`, 'write the id as a static attribute, id="name"', CODES.viewId);
    if (REFUSED_ATTRIBUTES.has(d.argument.toLowerCase())) return no(`${d.raw}, a binding of ${d.argument}, which views do not take`, ATTRIBUTE_FIX);
    if (holder === "html" && !staticAllowed(holder, tag, d.argument) && !TEXT_BINDINGS.has(d.argument)) return no(`<${tag}> does not take the binding ${d.raw}`, ATTRIBUTE_FIX);
    if (holder === "template" && d.argument !== "key") return no(`a <template> takes no binding but :key, and holds ${d.raw}`, "bind the attribute on an element inside the <template>");
  }
  if (d.name === "model" && (holder === "html" || holder === "template")) return no(`${d.raw} on <${tag}>, which takes no input`, "bind a component's value with v-model");
}

/** Checks where a directive sits: a `v-slot` on a component or on a `<template>` directly in one; a `v-else` or `v-else-if` right after a `v-if` or `v-else-if`. */
function placed(scope: TreeScope, holder: Holder, tag: string, d: ViewDirective, parent: Parent, previous: ViewNode | undefined): void {
  const at = `${scope.file}:${d.line}`;
  if (d.name === "slot") {
    if (holder === "html") refuse(`${at}: ${d.raw} on <${tag}>`, "write v-slot on a component, or on a <template> directly inside one", CODES.viewPolicy);
    if (holder === "template" && parent !== "component" && parent !== "unknown") refuse(`${at}: a <template ${d.raw}> that is not directly inside a component`, "move the slot's <template> directly inside the component it fills", CODES.viewPolicy);
  }
  if (d.name === "else" || d.name === "else-if") {
    // At the top of an op's content the sibling before is the target's: zn check judges it on the merged tree.
    if (previous === undefined && parent === "unknown") return;
    const chained = previous?.kind === "element" && previous.directives.some((p) => p.name === "if" || p.name === "else-if");
    if (!chained) refuse(`${at}: ${d.raw} does not follow an element with v-if or v-else-if`, `write the element with ${d.raw} right after the one with v-if or v-else-if`, CODES.viewPolicy);
  }
}

/**
 * Checks an explicit `id`: static, of the id grammar, at most {@link MAX_VIEW_ID_BYTES} bytes, and once in its file
 * (ZN-E533). `line` is its element's: a second element with the id is blamed, at its line.
 */
function explicitId(scope: TreeScope, a: ViewAttribute, line: number): void {
  const at = `${scope.file}:${line}`;
  const value = a.value ?? "";
  if (!ID.test(value) || utf8Bytes(value) > MAX_VIEW_ID_BYTES) {
    refuse(`${at}: the id ${JSON.stringify(value)} is not a name of at most ${MAX_VIEW_ID_BYTES} bytes`, 'write the id in lowercase letters, digits and _, starting with a letter, e.g. id="totals"', CODES.viewId);
  }
  const first = scope.ids.get(value);
  if (first !== undefined) refuse(`${at}: the id ${JSON.stringify(value)} is written twice, first on line ${first}`, "give each element its own id", CODES.viewId);
  scope.ids.set(value, line);
}

/** Refuses a value or an expression past {@link MAX_VIEW_ATTR_BYTES} bytes, with the caller's per-file bound code. */
export function bounded(scope: TreeScope, line: number, what: string, text: string): void {
  const bytes = utf8Bytes(text);
  if (bytes > MAX_VIEW_ATTR_BYTES) refuse(`${scope.file}:${line}: ${what} is ${bytes} bytes, more than ${MAX_VIEW_ATTR_BYTES}`, "move the long expression into the view's script, or the long text into a field", scope.bounds);
}

// ── static URLs in app mode | decisions 4.4 part 5 ──

/** A scheme: a letter, then letters, digits, `+`, `-` and `.`, before the first `:`. */
const SCHEME = /^([a-zA-Z][a-zA-Z0-9+.-]*):/;

/**
 * Why the static URL `value` is refused, or undefined when it is accepted (app mode, `zn_template::url`'s rule
 * kept in step by `spec/vectors/url.json`): leading and trailing white space and C0 controls are stripped and
 * tabs and line breaks inside removed; the value is then refused when empty, when it holds a backslash, when it
 * starts with `//`, when a control character is left in it, or when it has a scheme other than https, http,
 * mailto or tel (compared without case) or nothing after it. A value without a scheme is relative and accepted.
 */
export function appUrl(value: string): string | undefined {
  const cleaned = trimControls(value).replace(/[\t\n\r]/g, "");
  if (cleaned === "") return "the address is empty";
  if (cleaned.includes("\\")) return "the address holds a backslash";
  if (cleaned.startsWith("//")) return "a protocol-relative address";
  if (/\p{Cc}/u.test(cleaned)) return "the address holds a control character";
  const scheme = SCHEME.exec(cleaned)?.[1];
  if (scheme === undefined) return undefined;
  const lower = scheme.toLowerCase();
  if (!URL_SCHEMES.has(lower)) return `the scheme ${JSON.stringify(lower)} is not one of ${[...URL_SCHEMES].join(", ")}`;
  if (cleaned.length === scheme.length + 1) return "the address has nothing after its scheme";
  return undefined;
}

const ENCODER = new TextEncoder();

/** The bytes of `text` in UTF-8. */
function utf8Bytes(text: string): number {
  return ENCODER.encode(text).length;
}

/** `value` without the C0 controls and spaces (U+0000 to U+0020) at either end, as Rust's `trim_matches(|c| c <= ' ')`. */
function trimControls(value: string): string {
  let from = 0;
  let to = value.length;
  while (from < to && value.charCodeAt(from) <= 0x20) from += 1;
  while (to > from && value.charCodeAt(to - 1) <= 0x20) to -= 1;
  return value.slice(from, to);
}

/** A name grammar's matcher: whether a name is one of its names. */
export interface Grammar {
  test(name: string): boolean;
}

/**
 * A name grammar of the policy as a matcher of whole names (decisions 4.4 part 5): a name over
 * {@link MAX_VIEW_ATTR_BYTES} bytes of UTF-8 is refused before the pattern runs, the bound zn check's matcher applies.
 */
export function grammar(source: string): Grammar {
  const whole = new RegExp(`^(?:${source})$`);
  return { test: (name) => name.length <= MAX_VIEW_ATTR_BYTES && utf8Bytes(name) <= MAX_VIEW_ATTR_BYTES && whole.test(name) };
}
