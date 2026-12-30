// The options of each view kind (decisions 4.2 part 12), read from `view-options.json`: the device classes and, per
// kind, each option's type, default and who may change it. zn-engine reads the same file
// (`crates/zn-engine/src/view_options.rs`, which refuses a malformed one), so `zn check` and the SDK know one table.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import type { OptionValueJson } from "./manifest.ts";

/** A device class: screens up to `max_width` CSS pixels wide and past the class before; the last has no `max_width`. */
export interface DeviceClass {
  readonly name: string;
  readonly max_width?: number;
}

/**
 * What an option's value is: a whole number, a size (records or groups in one page of a read, 1 to `MAX_VIEW_PAGE`), a
 * yes or no, one of a list, or a name (`[a-z][a-z0-9_]*`).
 */
export type OptionType =
  | { readonly kind: "int"; readonly min: number; readonly max: number }
  | { readonly kind: "size" }
  | { readonly kind: "bool" }
  | { readonly kind: "enum"; readonly values: readonly string[] }
  | { readonly kind: "name"; readonly max: number };

/**
 * Where a user's own value of an option is kept: nowhere (only the view sets it), for the session, in the user's
 * layout, or in the layout per device.
 */
export type OptionPrefer = "none" | "session" | "layout" | "device";

/** One option of a view kind. */
export interface ViewOption {
  readonly type: OptionType;
  /** The value when nothing sets one; per device class only with a general value under `all`. */
  readonly default: OptionValueJson;
  /** Whether a view may give a value per device class. */
  readonly devices: boolean;
  readonly prefer: OptionPrefer;
  /** The option that replaces this one; the retired one is still accepted, with a warning. */
  readonly retired?: string;
}

/** The table, in the shape of `view-options.json`. */
export interface ViewOptions {
  /** Narrowest first. */
  readonly devices: readonly DeviceClass[];
  /** Kind name to its options by manifest name (`sticky_columns`, written `sticky-columns` on the root). */
  readonly kinds: Readonly<Record<string, Readonly<Record<string, ViewOption>>>>;
}

/** The table, read once. */
export const VIEW_OPTIONS: ViewOptions = JSON.parse(readFileSync(fileURLToPath(new URL("./view-options.json", import.meta.url)), "utf8")) as ViewOptions;
