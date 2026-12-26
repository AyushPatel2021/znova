// The element policy of a view's markup (decisions 4.4 part 5), read from `view-policy.json`: the one list the build
// applies to each file and `zn check` (zn-engine's `manifest::view::policy`) to the manifest, so both refuse alike.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

/** What a directive takes. */
export interface DirectivePolicy {
  readonly argument: "none" | "required" | "optional";
  readonly expression: "none" | "required" | "optional";
  readonly modifiers: readonly string[];
}

/** The element policy, in the shape of `view-policy.json`. */
export interface ViewPolicy {
  /** The HTML elements allowed, each with its own attributes. */
  readonly html: Readonly<Record<string, readonly string[]>>;
  /** Attributes every HTML element takes. */
  readonly global: readonly string[];
  /** Prefixes of attribute families every element takes, each followed by a name of `grammars.suffix`. */
  readonly global_prefixes: readonly string[];
  /** Keys an HTML element may bind that set text, never markup. */
  readonly text_bindings: readonly string[];
  /** Attribute names refused on every element, static or bound, compared without case. */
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
  /**
   * Name grammars: patterns of a small subset (literals, classes with ranges, groups, `*` `+` `?`; no alternation,
   * anchor, escape or flag), each run as `^(?:pattern)$` on a whole name.
   */
  readonly grammars: { readonly tag: string; readonly argument: string; readonly event: string; readonly suffix: string; readonly id: string };
}

/** The policy, read once when the build loads the views pipeline. */
export const POLICY: ViewPolicy = JSON.parse(readFileSync(fileURLToPath(new URL("./view-policy.json", import.meta.url)), "utf8")) as ViewPolicy;
