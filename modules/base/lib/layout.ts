// The layout store contract (decisions 4.1 part 2, 4.2 part 8): what `base:user_preference.panes` holds,
// one entry per screen keyed by the main view's name, and the bounds its write refuses. The client reads
// and writes layouts only in these shapes and prunes them with `pruneLayouts` before it saves; the check
// `panes_layout` of base:user_preference refuses any other value (`ZN-H422`), never cuts it, so a client
// that does not prune cannot grow the record.

/** Most device entries one screen keeps: the most recently used (decisions 4.2 part 8). */
export const DEVICES_PER_SCREEN = 8;

/** Days a device entry is kept unused: `pruneLayouts` drops one this many days old or older. */
export const DEVICE_UNUSED_DAYS = 90;

/** Longest device key, the id the client makes and keeps in the browser. */
export const DEVICE_KEY_MAX = 64;

/** Longest screen key, a view id `<module>:<name>`: a 63-byte module, `:` and a generated view's
 * 70-byte name (a 63-byte entity and `_search`, decisions 4.2 part 11.2). */
export const SCREEN_KEY_MAX = 134;

/** Longest field path a column or a sort term names (`name`, `customer.name`). */
export const FIELD_PATH_MAX = 255;

/** Longest key of a folded board column (an enum key, an id, a value of the grouping field). */
export const GROUP_KEY_MAX = 255;

/** Narrowest and widest column width kept, in CSS pixels. */
export const COLUMN_WIDTH_MIN = 16;
export const COLUMN_WIDTH_MAX = 4096;

/** Most columns one screen keeps. */
export const COLUMNS_PER_SCREEN = 256;

/** Most folded board columns one screen keeps. */
export const FOLDED_PER_SCREEN = 256;

/**
 * Most sort terms one screen keeps: the largest the server's `ZN_ORDER_TERMS` can be set to, so no setting
 * makes the layout refuse a sort a read accepts. The live limit is the read's to refuse (`ZN-H412`).
 */
export const SORT_TERMS_PER_SCREEN = 256;

/** How a list shows on one device: card rows or the table. */
export type Presentation = "cards" | "table";

/** A list column the user kept, in the order shown, with the width they gave it. */
export interface Column {
  readonly field: string;
  readonly width?: number;
}

/** A sort term the user chose, as the manifest's order terms are written. */
export interface SortTerm {
  readonly field: string;
  readonly desc?: boolean;
}

/** One device's choice for a screen, and the day it was last used (`YYYY-MM-DD`). */
export interface DeviceEntry {
  readonly presentation: Presentation;
  readonly used: string;
}

/** What one screen keeps: its columns, its sort, a board's folded columns (`null` is the empty group), per device key the presentation. */
export interface ScreenLayout {
  readonly columns?: readonly Column[];
  readonly sort?: readonly SortTerm[];
  readonly folded?: readonly (string | null)[];
  readonly devices?: Readonly<Record<string, DeviceEntry>>;
}

/** The whole value of `panes`: screen key to its layout. */
export type Layouts = Readonly<Record<string, ScreenLayout>>;

const SCREEN_KEY = /^[a-z][a-z0-9_]*:[a-z][a-z0-9_]*$/;
const FIELD_PATH = /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$/;
const DEVICE_KEY = /^[A-Za-z0-9_-]+$/;
const DAY = /^(\d{4})-(\d{2})-(\d{2})$/;
const ENTRY_KEYS: readonly string[] = ["columns", "sort", "folded", "devices"];
const COLUMN_KEYS: readonly string[] = ["field", "width"];
const SORT_KEYS: readonly string[] = ["field", "desc"];
const DEVICE_KEYS: readonly string[] = ["presentation", "used"];

/** `true` when `value` is a JSON object (not an array, not null). */
function isObject(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The first key of `value` outside `allowed`, or `undefined`. */
function unknownKey(value: Readonly<Record<string, unknown>>, allowed: readonly string[]): string | undefined {
  return Object.keys(value).find((key) => !allowed.includes(key));
}

/** The days from 1970-01-01 to `day` (`YYYY-MM-DD`, a real calendar date), or `null` when it is not one. */
export function dayNumber(day: string): number | null {
  const m = DAY.exec(day);
  if (m === null) return null;
  const y = Number(m[1]);
  const month = Number(m[2]);
  const d = Number(m[3]);
  const leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
  const lengths = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  const length = lengths[month - 1];
  if (length === undefined || d < 1 || d > length) return null;
  // Days from civil (proleptic Gregorian), counting years from March so the leap day comes last.
  const yy = month <= 2 ? y - 1 : y;
  const era = Math.floor(yy / 400);
  const yoe = yy - era * 400;
  const doy = Math.floor((153 * (month + (month > 2 ? -3 : 9)) + 2) / 5) + d - 1;
  const doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
  return era * 146097 + doe - 719468;
}

/** The problem with a field path named at `where`, or `undefined`. */
function pathProblem(where: string, field: unknown): string | undefined {
  if (typeof field !== "string") return `${where} names no field`;
  if (field.length > FIELD_PATH_MAX) return `${where} names a field path of ${field.length} characters; at most ${FIELD_PATH_MAX}`;
  return FIELD_PATH.test(field) ? undefined : `${where} names ${JSON.stringify(field)}, which is not a field path`;
}

function columnsProblem(screen: string, columns: unknown): string | undefined {
  if (!Array.isArray(columns)) return `Screen ${screen}: columns is not a list`;
  if (columns.length > COLUMNS_PER_SCREEN) return `Screen ${screen} keeps ${columns.length} columns; at most ${COLUMNS_PER_SCREEN}`;
  const seen = new Set<string>();
  for (const [i, column] of columns.entries()) {
    const where = `Screen ${screen}: column ${i + 1}`;
    if (!isObject(column)) return `${where} is not an object`;
    const extra = unknownKey(column, COLUMN_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    const field = column["field"];
    const bad = pathProblem(where, field);
    if (bad !== undefined) return bad;
    if (seen.has(field as string)) return `${where} repeats the field ${field as string}`;
    seen.add(field as string);
    const width = column["width"];
    if (width !== undefined && !(Number.isInteger(width) && (width as number) >= COLUMN_WIDTH_MIN && (width as number) <= COLUMN_WIDTH_MAX)) {
      return `${where} has a width outside ${COLUMN_WIDTH_MIN} to ${COLUMN_WIDTH_MAX} whole pixels`;
    }
  }
  return undefined;
}

function sortProblem(screen: string, sort: unknown): string | undefined {
  if (!Array.isArray(sort)) return `Screen ${screen}: sort is not a list`;
  if (sort.length > SORT_TERMS_PER_SCREEN) return `Screen ${screen} keeps ${sort.length} sort terms; at most ${SORT_TERMS_PER_SCREEN}`;
  const seen = new Set<string>();
  for (const [i, term] of sort.entries()) {
    const where = `Screen ${screen}: sort term ${i + 1}`;
    if (!isObject(term)) return `${where} is not an object`;
    const extra = unknownKey(term, SORT_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    const field = term["field"];
    const bad = pathProblem(where, field);
    if (bad !== undefined) return bad;
    if (seen.has(field as string)) return `${where} repeats the field ${field as string}`;
    seen.add(field as string);
    if (term["desc"] !== undefined && typeof term["desc"] !== "boolean") return `${where} has a desc that is not true or false`;
  }
  return undefined;
}

function foldedProblem(screen: string, folded: unknown): string | undefined {
  if (!Array.isArray(folded)) return `Screen ${screen}: folded is not a list`;
  if (folded.length > FOLDED_PER_SCREEN) return `Screen ${screen} keeps ${folded.length} folded columns; at most ${FOLDED_PER_SCREEN}`;
  const seen = new Set<string | null>();
  for (const [i, key] of folded.entries()) {
    const where = `Screen ${screen}: folded column ${i + 1}`;
    if (key !== null && typeof key !== "string") return `${where} is not a text key or null`;
    if (key !== null && key.length > GROUP_KEY_MAX) return `${where} has a key of ${key.length} characters; at most ${GROUP_KEY_MAX}`;
    if (seen.has(key)) return `${where} repeats a folded column`;
    seen.add(key);
  }
  return undefined;
}

function devicesProblem(screen: string, devices: unknown): string | undefined {
  if (!isObject(devices)) return `Screen ${screen}: devices is not an object`;
  const keys = Object.keys(devices);
  if (keys.length > DEVICES_PER_SCREEN) {
    return `Screen ${screen} keeps ${keys.length} devices; at most ${DEVICES_PER_SCREEN}, the most recently used`;
  }
  for (const key of keys) {
    if (key.length > DEVICE_KEY_MAX) return `Screen ${screen} has a device key of ${key.length} characters; at most ${DEVICE_KEY_MAX}`;
    if (!DEVICE_KEY.test(key)) return `Screen ${screen} has a device key ${JSON.stringify(key)} outside letters, digits, _ and -`;
    const where = `Screen ${screen}: device ${key}`;
    const entry = devices[key];
    if (!isObject(entry)) return `${where} is not an object`;
    const extra = unknownKey(entry, DEVICE_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    if (entry["presentation"] !== "cards" && entry["presentation"] !== "table") return `${where} has a presentation other than cards or table`;
    const used = entry["used"];
    if (typeof used !== "string" || dayNumber(used) === null) return `${where} has a used day that is not a date such as 2026-12-31`;
  }
  return undefined;
}

/**
 * `true` when `panes` is empty or a value of the layout store contract (`Layouts`), else the message saying
 * the first thing wrong: a screen key that is no view name, an unknown key, a malformed column, sort term,
 * folded column or device entry, a device key over `DEVICE_KEY_MAX`, or more than `DEVICES_PER_SCREEN`
 * devices, `COLUMNS_PER_SCREEN` columns, `SORT_TERMS_PER_SCREEN` sort terms or `FOLDED_PER_SCREEN` folded
 * columns on one screen, or a column or sort field given twice.
 */
export function layoutProblem(panes: unknown): true | string {
  if (panes === null) return true;
  if (!isObject(panes)) return "The layouts are not an object of screens";
  for (const screen of Object.keys(panes)) {
    if (screen.length > SCREEN_KEY_MAX) return `A screen key has ${screen.length} characters; at most ${SCREEN_KEY_MAX}`;
    if (!SCREEN_KEY.test(screen)) return `The screen key ${JSON.stringify(screen)} is not a view name such as sales:order_list`;
    const entry = panes[screen];
    if (!isObject(entry)) return `Screen ${screen} is not an object`;
    const extra = unknownKey(entry, ENTRY_KEYS);
    if (extra !== undefined) return `Screen ${screen} has an unknown key ${JSON.stringify(extra)}`;
    const problem =
      (entry["columns"] === undefined ? undefined : columnsProblem(screen, entry["columns"])) ??
      (entry["sort"] === undefined ? undefined : sortProblem(screen, entry["sort"])) ??
      (entry["folded"] === undefined ? undefined : foldedProblem(screen, entry["folded"])) ??
      (entry["devices"] === undefined ? undefined : devicesProblem(screen, entry["devices"]));
    if (problem !== undefined) return problem;
  }
  return true;
}

/** Orders device entries for keeping: `device` first, then the most recently used, then by key. */
function keepOrder(device: string): (a: readonly [string, DeviceEntry], b: readonly [string, DeviceEntry]) => number {
  return ([ka, a], [kb, b]) => {
    if (ka === device || kb === device) return ka === device ? -1 : 1;
    if (a.used !== b.used) return a.used > b.used ? -1 : 1;
    return ka < kb ? -1 : 1;
  };
}

/**
 * The screens of a stored `panes` value that keep the contract, each as it is; every other screen is left
 * out, and a value that is not an object of screens gives none. The client reads a stored value through this
 * (directly or through `pruneLayouts`): a screen it cannot use is absent, and the client writes a fresh entry
 * for it, replacing the stored one, never merging into it.
 */
export function cleanLayouts(panes: unknown): Layouts {
  if (!isObject(panes)) return {};
  return Object.fromEntries(Object.entries(panes).filter(([screen, layout]) => layoutProblem(Object.fromEntries([[screen, layout]])) === true)) as Layouts;
}

/**
 * `devices` pruned for `device` in use on `day` (day number `now`), or `undefined` when an entry is not an
 * object with a `used` date (the screen is then left to `cleanLayouts`).
 */
function prunedDevices(devices: Readonly<Record<string, unknown>>, device: string, day: string, now: number): Record<string, unknown> | undefined {
  const entries: [string, DeviceEntry][] = [];
  for (const [key, entry] of Object.entries(devices)) {
    if (!isObject(entry) || typeof entry["used"] !== "string" || dayNumber(entry["used"]) === null) return undefined;
    const used = entry["used"];
    entries.push([key, (used > day ? { ...entry, used: day } : entry) as unknown as DeviceEntry]);
  }
  const kept = entries
    .filter(([key, entry]) => key === device || now - (dayNumber(entry.used) ?? -Infinity) < DEVICE_UNUSED_DAYS)
    .sort(keepOrder(device))
    .slice(0, DEVICES_PER_SCREEN);
  return Object.fromEntries(kept);
}

/**
 * `panes` as the client saves it when `device` is in use on `day` (`YYYY-MM-DD`), after it set its own
 * device entry. On every screen a device `used` after `day` (a skewed clock) is taken as `day`, so it ages
 * from today and cannot hold a place for ever; the device entries used `DEVICE_UNUSED_DAYS` or more days
 * before `day` are dropped, and of the rest the `DEVICES_PER_SCREEN` most recently used are kept, `device`'s
 * own always among them. Then only the screens `cleanLayouts` keeps are returned, so the result always keeps
 * the contract; everything else is kept as it is. Throws when `day` is not a date.
 */
export function pruneLayouts(panes: unknown, device: string, day: string): Layouts {
  const now = dayNumber(day);
  if (now === null) throw new Error(`${JSON.stringify(day)} is not a date such as 2026-12-31`);
  if (!isObject(panes)) return {};
  const pruned = Object.entries(panes).map(([screen, layout]): [string, unknown] => {
    if (!isObject(layout) || !isObject(layout["devices"])) return [screen, layout];
    const devices = prunedDevices(layout["devices"], device, day, now);
    return [screen, devices === undefined ? layout : { ...layout, devices }];
  });
  return cleanLayouts(Object.fromEntries(pruned));
}
