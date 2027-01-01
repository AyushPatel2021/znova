// The options of each view kind (decisions 4.2 part 12), read from `view-options.json`: the device classes and, per
// kind, each option's type, default and who may change it. zn-engine reads the same file
// (`crates/zn-engine/src/view_options.rs`, which refuses a malformed one), so `zn check` and the SDK know one table.
// The client loads this file too (through `view-resolve.ts`), so it imports nothing of Node: the table comes by an
// import attribute.

import type { OptionScalar, OptionValueJson } from "./manifest.ts";
import { MAX_VIEW_PAGE } from "./view-limits.ts";
import table from "./view-options.json" with { type: "json" };

export type { OptionScalar, OptionValueJson };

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
export const VIEW_OPTIONS: ViewOptions = table as ViewOptions;

/** The identifier form an option of type `name` takes. */
const NAME = /^[a-z][a-z0-9_]*$/;

/** `map`'s own value of `name`, a name someone wrote: never what every object inherits (`constructor`). */
export function own<T>(map: Readonly<Record<string, T>>, name: string): T | undefined {
  return Object.hasOwn(map, name) ? map[name] : undefined;
}

/** Whether `value` is one `option` takes for one device: the build's check of what an author wrote and the reader's of what is stored, as zn-engine's `OptionType::accepts`. */
export function accepts(option: ViewOption, value: unknown): value is OptionScalar {
  const { type } = option;
  switch (type.kind) {
    case "int":
      return whole(value, type.min, type.max);
    case "size":
      return whole(value, 1, MAX_VIEW_PAGE);
    case "bool":
      return typeof value === "boolean";
    case "enum":
      return typeof value === "string" && type.values.includes(value);
    case "name":
      return typeof value === "string" && value.length <= type.max && NAME.test(value);
  }
}

/** Whether `value` is a whole number from `min` to `max`. */
function whole(value: unknown, min: number, max: number): boolean {
  return typeof value === "number" && Number.isInteger(value) && value >= min && value <= max;
}
