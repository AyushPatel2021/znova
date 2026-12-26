// STAND-IN, delete when the views contract (#710 PR 1) lands: the types, constants and policy below belong to
// `manifest.ts` (`ViewNodeJson`, `ViewPatchJson`, `ViewJson.template`, `ManifestJson.view_patches`),
// `view-limits.ts` (the bounds of decisions 4.4 part 2) and `view-policy.json` (part 5), which the contract pull
// request writes. Each importer switches to those files then, and this file goes.

import type { ManifestJson, ViewJson } from "./manifest.ts";

/** A directive of a template node, with the parts Vue's parser decided (decisions 4.4 part 1). */
export interface ViewDirectiveJson {
  readonly name: string;
  readonly argument?: string;
  readonly modifiers?: readonly string[];
  readonly expression?: string;
  readonly line: number;
}

/** An element of a view's template. */
export interface ViewElementJson {
  readonly tag: string;
  readonly line: number;
  readonly attributes?: Readonly<Record<string, string>>;
  readonly directives?: readonly ViewDirectiveJson[];
  readonly children?: readonly ViewNodeJson[];
}

/** A node of a view's template: an element, a text or an interpolation. */
export type ViewNodeJson = ViewElementJson | { readonly text: string; readonly line: number } | { readonly interpolation: string; readonly line: number };

/** Where an add or a move places its content. */
export type ViewPlaceJson = "above" | "below" | "start" | "end" | "index";

/** One op of a view patch. */
export type ViewOpJson =
  | { readonly op: "add"; readonly target: string; readonly place: ViewPlaceJson; readonly index?: number; readonly content: readonly ViewNodeJson[]; readonly line: number }
  | { readonly op: "swap"; readonly target: string; readonly content: readonly ViewNodeJson[]; readonly line: number }
  | { readonly op: "remove"; readonly target: string; readonly line: number }
  | {
      readonly op: "set";
      readonly target: string;
      readonly attributes?: Readonly<Record<string, string>>;
      readonly directives?: readonly ViewDirectiveJson[];
      readonly unset?: readonly string[];
      readonly line: number;
    }
  | { readonly op: "move"; readonly target: string; readonly to: string; readonly place: ViewPlaceJson; readonly index?: number; readonly line: number }
  | { readonly op: "wrap"; readonly target: string; readonly with: ViewElementJson; readonly line: number };

/** A view patch: `views/<name>.vue` whose root is `<patch view="...">`. */
export interface ViewPatchJson {
  /** `<module>:<file name>`. */
  readonly id: string;
  /** The view it patches, `<module>:<name>`. */
  readonly view: string;
  readonly line: number;
  readonly ops: readonly ViewOpJson[];
}

/** A view entry with its template. */
export type ViewWithTemplate = ViewJson & { readonly template?: readonly ViewNodeJson[] };

/** A manifest with the views pipeline's keys. */
export type ManifestWithViews = Omit<ManifestJson, "views"> & { readonly views?: readonly ViewWithTemplate[]; readonly view_patches?: readonly ViewPatchJson[] };

/**
 * Whether the build writes `template` and `view_patches`: off until the reader and the schema (#710 PR 1) take
 * them, so the frozen builds of the examples stay as they are; the checks run either way, and tests pass `true`.
 */
export const PIPELINE_WRITES = false;

/** Bytes of one attribute value or one directive expression. */
export const MAX_VIEW_ATTR_BYTES = 4096;
/** Attributes and directives of one element, a `set` op included. */
export const MAX_VIEW_ATTRS = 64;
/** Bytes of an explicit id. */
export const MAX_VIEW_ID_BYTES = 63;
/** Steps of one target path. */
export const MAX_TARGET_STEPS = 8;
/** Patch files of one module, counted apart from `MAX_VIEWS`. */
export const MAX_VIEW_PATCHES = 512;
/** Ops of one patch file. */
export const MAX_PATCH_OPS = 256;

/** What a directive takes. */
export interface DirectivePolicy {
  readonly argument: "none" | "required" | "optional";
  readonly expression: "none" | "required" | "optional";
  readonly modifiers: readonly string[];
}

/** The element policy (decisions 4.4 part 5), in the shape of `view-policy.json`. */
export interface ViewPolicy {
  /** The HTML elements allowed, each with its own attributes. */
  readonly html: Readonly<Record<string, readonly string[]>>;
  /** Attributes every HTML element takes. */
  readonly global: readonly string[];
  /** Prefixes of attribute families every element takes, each followed by a name of `grammars.suffix`. */
  readonly global_prefixes: readonly string[];
  /** Keys an HTML element may bind that set text, never markup. */
  readonly text_bindings: readonly string[];
  /** Attribute names refused on every element, static or bound, compared in lower case. */
  readonly refused_attributes: readonly string[];
  /** Tags refused by name (beside every native tag outside `html`). */
  readonly refused_tags: readonly string[];
  /** Attributes whose static value is a URL. */
  readonly url_attributes: readonly string[];
  /** The schemes a URL may use; a value without one is relative. */
  readonly url_schemes: readonly string[];
  readonly directives: Readonly<Record<string, DirectivePolicy>>;
  /** Keys a `set` op may not write. */
  readonly set_refused: readonly string[];
  /** Name grammars: regular expressions of a small subset (literals, classes with ranges, groups, `*` `+` `?`; no alternation, backreference or flag), each matching a whole name. */
  readonly grammars: { readonly tag: string; readonly argument: string; readonly event: string; readonly suffix: string; readonly id: string };
}

const NONE: readonly string[] = [];

export const POLICY: ViewPolicy = {
  html: {
    a: ["href", "target", "rel", "download", "hreflang"],
    abbr: NONE,
    b: NONE,
    blockquote: ["cite"],
    br: NONE,
    caption: NONE,
    code: NONE,
    dd: NONE,
    div: NONE,
    dl: NONE,
    dt: NONE,
    em: NONE,
    figcaption: NONE,
    figure: NONE,
    footer: NONE,
    h1: NONE,
    h2: NONE,
    h3: NONE,
    h4: NONE,
    h5: NONE,
    h6: NONE,
    header: NONE,
    hr: NONE,
    i: NONE,
    img: ["src", "alt", "width", "height", "loading", "decoding"],
    kbd: NONE,
    li: ["value"],
    main: NONE,
    mark: NONE,
    nav: NONE,
    ol: ["start", "reversed", "type"],
    p: NONE,
    pre: NONE,
    q: ["cite"],
    s: NONE,
    section: NONE,
    small: NONE,
    span: NONE,
    strong: NONE,
    sub: NONE,
    sup: NONE,
    table: NONE,
    tbody: NONE,
    td: ["colspan", "rowspan", "headers"],
    tfoot: NONE,
    th: ["colspan", "rowspan", "headers", "scope", "abbr"],
    thead: NONE,
    time: ["datetime"],
    tr: NONE,
    u: NONE,
    ul: NONE,
  },
  global: ["class", "title", "lang", "dir", "role", "id", "key"],
  global_prefixes: ["aria-", "data-"],
  text_bindings: ["textContent", "innerText", "value"],
  refused_attributes: ["style", "is", "srcdoc", "srcset", "ping", "innerhtml", "outerhtml"],
  refused_tags: [
    "iframe",
    "frame",
    "frameset",
    "object",
    "embed",
    "applet",
    "base",
    "meta",
    "link",
    "script",
    "style",
    "form",
    "input",
    "textarea",
    "select",
    "button",
    "svg",
    "math",
    "noscript",
    "component",
    "slot",
    "teleport",
    "keep-alive",
    "suspense",
    "transition",
    "transition-group",
  ],
  url_attributes: ["href", "src", "action", "formaction", "xlink:href", "data", "poster", "cite", "background", "codebase"],
  url_schemes: ["https", "http", "mailto", "tel"],
  directives: {
    if: { argument: "none", expression: "required", modifiers: NONE },
    "else-if": { argument: "none", expression: "required", modifiers: NONE },
    else: { argument: "none", expression: "none", modifiers: NONE },
    for: { argument: "none", expression: "required", modifiers: NONE },
    show: { argument: "none", expression: "required", modifiers: NONE },
    bind: { argument: "required", expression: "required", modifiers: NONE },
    on: {
      argument: "required",
      expression: "optional",
      modifiers: ["stop", "prevent", "self", "once", "capture", "passive", "exact", "left", "right", "middle", "enter", "esc", "tab", "space", "up", "down", "delete", "ctrl", "shift", "alt", "meta"],
    },
    slot: { argument: "optional", expression: "optional", modifiers: NONE },
    model: { argument: "optional", expression: "required", modifiers: ["lazy", "number", "trim"] },
    text: { argument: "none", expression: "required", modifiers: NONE },
    once: { argument: "none", expression: "none", modifiers: NONE },
    memo: { argument: "none", expression: "required", modifiers: NONE },
  },
  set_refused: ["id", "for", "slot", "else", "else-if", "model"],
  grammars: {
    tag: "[a-z][a-z0-9]*(-[a-z0-9]+)*",
    argument: "[a-z][a-zA-Z0-9-]*",
    event: "[a-z][a-zA-Z0-9-]*(:[a-z][a-zA-Z0-9-]*)?",
    suffix: "[a-z][a-z0-9-]*",
    id: "[a-z][a-z0-9_]*",
  },
};
