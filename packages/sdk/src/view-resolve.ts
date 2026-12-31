// The reader of a view's options (decisions 4.2 part 12), for the client: the value of an option on a device is the
// first valid one of the session, the user's layout, the tenant, the view and the kind's default. Inside a layer the
// device class's value comes first, then the general one (`all`). What is stored may be older than the table, so a
// value the option no longer takes is skipped, never an error. Pure, and nothing here but the table's file: it runs in
// a browser.

import { accepts, type OptionScalar, type OptionValueJson, own, VIEW_OPTIONS, type ViewOption, type ViewOptions } from "./view-options.ts";

/** Options by manifest name (`sticky_columns`), each one value or a value per device class; `undefined` is not set. */
export type OptionValues = Readonly<Record<string, OptionValueJson | undefined>>;

/** What each place sets, the strongest first. */
export interface OptionLayers {
  /** The user's choice until the session ends; ignored for an option whose `prefer` is `none`. */
  readonly session?: OptionValues | undefined;
  /** The user's layout; ignored for an option whose `prefer` is `none`. */
  readonly layout?: OptionValues | undefined;
  /** Reserved: nothing writes it yet. */
  readonly tenant?: OptionValues | undefined;
  /**
   * What the view's file sets. A size with one plain value is still a top-level key of the view and not in its
   * `options` (until PR 4 of decisions 4.2 part 12), so the caller lays the plain sizes under the options:
   * `{ page: view.page, columns: view.columns, ...view.options }`. A size the view leaves out is `undefined` there
   * and skipped.
   */
  readonly view?: OptionValues | undefined;
}

/**
 * The value of the option `name` of a `kind` view on the device class `device` ({@link deviceOf}). `undefined` when
 * the kind has no such option, or when nothing sets it and the kind leaves its default to the client.
 */
export function resolveOption(kind: string, name: string, device: string, layers: OptionLayers): OptionScalar | undefined {
  return resolveOptionIn(VIEW_OPTIONS, kind, name, device, layers);
}

/** {@link resolveOption} against another `table`; the client's entry does not export it. */
export function resolveOptionIn(table: ViewOptions, kind: string, name: string, device: string, layers: OptionLayers): OptionScalar | undefined {
  const option = own(own(table.kinds, kind) ?? {}, name);
  return option === undefined ? undefined : valueOf(option, name, device, layers, table);
}

/** Every option of `kind` on `device` that has a value, by manifest name ({@link resolveOption}); empty for a kind without options. */
export function resolveOptions(kind: string, device: string, layers: OptionLayers): Readonly<Record<string, OptionScalar>> {
  return resolveOptionsIn(VIEW_OPTIONS, kind, device, layers);
}

/** {@link resolveOptions} against another `table`; the client's entry does not export it. */
export function resolveOptionsIn(table: ViewOptions, kind: string, device: string, layers: OptionLayers): Readonly<Record<string, OptionScalar>> {
  return Object.fromEntries(
    Object.entries(own(table.kinds, kind) ?? {}).flatMap(([name, option]) => {
      const value = valueOf(option, name, device, layers, table);
      return value === undefined ? [] : [[name, value] as const];
    }),
  );
}

/** The device class of a screen `width` CSS pixels wide: the first whose `max_width` holds it, else the last. */
export function deviceOf(width: number): string {
  const last = VIEW_OPTIONS.devices.at(-1);
  if (last === undefined) throw new Error("the view options table has no device class");
  return (VIEW_OPTIONS.devices.find((d) => d.max_width !== undefined && width <= d.max_width) ?? last).name;
}

/** The first valid value of `option`, called `name`, through the layers. */
function valueOf(option: ViewOption, name: string, device: string, layers: OptionLayers, table: ViewOptions): OptionScalar | undefined {
  const personal = option.prefer === "none" ? [] : [layers.session, layers.layout];
  // A class the table no longer has is stale, whoever asks for it.
  const classes = table.devices.some((d) => d.name === device) ? [device, "all"] : ["all"];
  for (const layer of [...personal, layers.tenant, layers.view]) {
    const value = isMap(layer) ? valueIn(option, own(layer, name), classes) : undefined;
    if (value !== undefined) return value;
  }
  return valueIn(option, option.default, classes);
}

/** The first of `classes` with a valid value in `value`, or `value` itself when it is one for every device. */
function valueIn(option: ViewOption, value: unknown, classes: readonly string[]): OptionScalar | undefined {
  if (!isMap(value)) return accepts(option, value) ? value : undefined;
  if (!option.devices) return undefined;
  for (const name of classes) {
    const one = own(value, name);
    if (accepts(option, one)) return one;
  }
  return undefined;
}

/** Whether `value` is an object, as a layer and a value per device class are. */
function isMap(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null;
}
