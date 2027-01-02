// `@znova/sdk/testing`: helpers for model tests (`tests/models/<model>.test.ts`, decisions 4 "Module
// authoring"). They reach a section of an authored model by name, so a test calls exactly the function
// the bundle runs, and they track what it reads: a field the section's `uses` does not declare fails
// the test (ZN-M052), because the runtime prefetches only what `uses` declares.
//
//   import { checkOf } from "@znova/sdk/testing";
//   import { Currency } from "../../models/currency.ts";
//   const codeFormat = checkOf(Currency, "code_format");
//   assert.equal(codeFormat({ code: "EUR" }), true);
//
// Erasable TypeScript with no imports: `zn test` inlines it in the engine like `@znova/sdk/decimal`, and
// Node.js runs the same file for `pnpm test`.

/** What the helpers read of an authored model: its sections as written. */
interface Authored {
  readonly id: string;
  readonly def: object;
}

/** A section function taking a record. */
type RecordFn = (row: object, ctx: object) => unknown;

const UNDECLARED = "ZN-M052";

/**
 * A call context for tests: tenant 1, user 1 in company 1 (one company, so the list is whole), the Unix
 * epoch in UTC; `over` replaces parts.
 */
export function ctxOf(over: object = {}): object {
  return Object.freeze({ now: 0, today: 0, tz: "UTC", user: "1", company: "1", companies: ["1"], companiesCount: 1, companiesNext: null, ...over });
}

/** The entry `name` of section `section` of `model`, or a clear error. */
function entryOf(model: Authored, section: string, name: string): Record<string, unknown> {
  const sections = model.def as Record<string, unknown>;
  const entries = sections[section] as Record<string, unknown> | undefined;
  const entry = entries?.[name];
  if (typeof entry !== "object" || entry === null) {
    const known = entries === undefined ? "none" : Object.keys(entries).join(", ");
    throw new Error(`${model.id} has no ${section}.${name} (it has: ${known})`);
  }
  return entry as Record<string, unknown>;
}

/** The top-level fields a `uses` lambda names (`(o) => [o.total, o.lines.amount]` names total, lines). */
function usedNames(uses: unknown): Set<string> {
  const names = new Set<string>();
  if (typeof uses !== "function") return names;
  const node = (): object =>
    new Proxy(
      {},
      {
        get: (_t, key) => (typeof key === "string" ? node() : undefined),
      },
    );
  const root = new Proxy(
    {},
    {
      get: (_t, key) => {
        if (typeof key === "string") names.add(key);
        return node();
      },
    },
  );
  (uses as (r: object) => unknown)(root);
  return names;
}

/** `row` as the section sees it: reading a field `uses` does not name throws ZN-M052. */
function tracked(row: object, allowed: ReadonlySet<string>, what: string): object {
  return new Proxy(row, {
    get(target, key, receiver) {
      if (typeof key === "string" && key !== "id" && !allowed.has(key) && key in target) {
        throw new Error(`${UNDECLARED}: ${what} reads ${key}, which its uses does not declare`);
      }
      return Reflect.get(target, key, receiver) as unknown;
    },
  });
}

/** A section entry's function `fn`, called on a tracked record. */
function recordFn(model: Authored, section: string, name: string, fn: string): RecordFn {
  const entry = entryOf(model, section, name);
  const call = entry[fn];
  if (typeof call !== "function") throw new Error(`${model.id} ${section}.${name} has no ${fn} function`);
  const allowed = usedNames(entry["uses"]);
  const what = `${section}.${name} of ${model.id}`;
  return (row, ctx) => (call as RecordFn).call(entry, tracked(row, allowed, what), ctx);
}

/** `checks.<name>.test` of `model`: `true` passes, `false` or a message fails. */
export function checkOf(model: Authored, name: string): (row: object, ctx?: object) => unknown {
  const test = recordFn(model, "checks", name, "test");
  return (row, ctx = ctxOf()) => test(row, ctx);
}

/** `computes.<name>.get` of `model`: the value for one record. */
export function computeOf(model: Authored, name: string): (row: object) => unknown {
  const get = recordFn(model, "computes", name, "get");
  return (row) => get(row, ctxOf());
}

/** `defaults.<name>.get` of `model`: the value a new record gets in `ctx`. */
export function defaultOf(model: Authored, name: string): (ctx?: object) => unknown {
  const entry = entryOf(model, "defaults", name);
  const get = entry["get"];
  if (typeof get !== "function") throw new Error(`${model.id} defaults.${name} has no get function`);
  return (ctx = ctxOf()) => (get as (c: object) => unknown).call(entry, ctx);
}

// ── Sequences (decisions 7.17 part 2) ──
// The format grammar, its renderer, the period and scope keys of a numbered field, as the engine has them
// (`zn_engine::manifest::sequence`; both pass `spec/vectors/sequence.json`). The SDK's `.sequence({...})`
// checks a format with `parseFormat`; a test renders what a numbered record will read with `sequenceOf`.

/** The most characters a format may have. */
export const FORMAT_MAX_CHARS = 64;
/** The widest counter padding, and the digits the widest counter value has. */
export const WIDTH_MAX = 18;
/** The highest counter value of a series. */
export const COUNTER_MAX = 999_999_999_999_999_999n;
/** The most scope fields of one sequence. */
export const SCOPE_MAX = 4;
/** The most enum values of one `when` assignment. */
export const WHEN_MAX = 8;

/** One part of a parsed format. */
export type FormatPart = { readonly text: string } | { readonly counter: number } | { readonly date: "year" | "yy" | "month" | "day" };

/** Why a format is refused (`zn check` ZN-E431), the first rule broken: length, characters, then left to right, then the counter count. */
export type FormatProblem = "too_long" | "not_printable" | "unpaired_brace" | "unknown_part" | "width" | "no_counter" | "two_counters";

/** The parts of a format, or the problem and a sentence saying it. */
export type ParsedFormat = { readonly parts: readonly FormatPart[] } | { readonly problem: FormatProblem; readonly reason: string };

/** When a series starts again. */
export type SequenceReset = "never" | "year" | "month" | "day";

/** A scope value: a `ref` or `int` as a whole number, an `enum` key or a `string`, or null. */
export type ScopeValue = number | bigint | string | null;

/** Control characters, whitespace but the space, and invisible format characters (`printable` in the engine). */
const NOT_PRINTABLE = /[\p{Cc}\p{Cs}\u00AD\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB\u{E0000}-\u{E007F}]|(?! )\p{White_Space}/u;
const DATE = /^(\d{4})-(\d{2})-(\d{2})$/;

/** `format` parsed (decisions 7.17 part 2 "The format"). */
export function parseFormat(format: string): ParsedFormat {
  const chars = Array.from(format);
  if (chars.length > FORMAT_MAX_CHARS) return { problem: "too_long", reason: `the format has ${chars.length} characters, more than ${FORMAT_MAX_CHARS}` };
  const bad = NOT_PRINTABLE.exec(format);
  if (bad !== null) return { problem: "not_printable", reason: `${JSON.stringify(bad[0])} is not a printable character` };
  const parts: FormatPart[] = [];
  const unpaired = { problem: "unpaired_brace", reason: "a brace is not paired; write {{ or }} for a literal brace" } as const;
  let literal = "";
  let counters = 0;
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i];
    if ((c === "{" || c === "}") && chars[i + 1] === c) {
      literal += c;
      i++;
    } else if (c === "}") {
      return unpaired;
    } else if (c === "{") {
      const end = chars.indexOf("}", i + 1);
      const open = chars.indexOf("{", i + 1);
      if (end === -1 || (open !== -1 && open < end)) return unpaired;
      const name = chars.slice(i + 1, end).join("");
      const part = partOf(name);
      if ("problem" in part) return part;
      if ("counter" in part) counters++;
      if (literal !== "") parts.push({ text: literal });
      literal = "";
      parts.push(part);
      i = end;
    } else {
      literal += c;
    }
  }
  if (literal !== "") parts.push({ text: literal });
  if (counters === 0) return { problem: "no_counter", reason: "the format has no counter ({n} or {n:W})" };
  if (counters > 1) return { problem: "two_counters", reason: "the format has more than one counter" };
  return { parts };
}

function partOf(name: string): FormatPart | { readonly problem: FormatProblem; readonly reason: string } {
  if (name === "n") return { counter: 1 };
  if (name === "year" || name === "yy" || name === "month" || name === "day") return { date: name };
  if (!name.startsWith("n:")) return { problem: "unknown_part", reason: `{${name}} is not a format part` };
  const width = name.slice(2);
  if (/^[1-9][0-9]?$/.test(width) && Number(width) <= WIDTH_MAX) return { counter: Number(width) };
  return { problem: "width", reason: `the counter width ${JSON.stringify(width)} is not a whole number from 1 to ${WIDTH_MAX}` };
}

/** Whether `date` is a real `YYYY-MM-DD` day of the years 1 to 9999. */
export function validDate(date: string): boolean {
  const m = DATE.exec(date);
  if (m === null) return false;
  const [year, month, day] = [Number(m[1]), Number(m[2]), Number(m[3])];
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return year >= 1 && days !== undefined && day >= 1 && day <= days;
}

function dateParts(date: string): readonly [string, string, string] {
  const m = DATE.exec(date);
  if (m === null || !validDate(date)) throw new Error(`${JSON.stringify(date)} is not a YYYY-MM-DD date`);
  return [m[1] ?? "", m[2] ?? "", m[3] ?? ""];
}

/** The text counter value `n` dated `date` (`YYYY-MM-DD`) reads: the counter padded to its width, never cut. */
export function renderFormat(parts: readonly FormatPart[], n: number | bigint, date: string): string {
  if (typeof n === "number" && !Number.isSafeInteger(n)) throw new Error(`counter ${n} is not a whole number; pass a bigint above ${Number.MAX_SAFE_INTEGER}`);
  const value = BigInt(n);
  if (value < 1n || value > COUNTER_MAX) throw new Error(`counter ${value} is outside 1 to ${COUNTER_MAX}`);
  const [year, month, day] = dateParts(date);
  let out = "";
  for (const part of parts) {
    if ("text" in part) out += part.text;
    else if ("counter" in part) out += String(value).padStart(part.counter, "0");
    else if (part.date === "year") out += year;
    else if (part.date === "yy") out += year.slice(2);
    else if (part.date === "month") out += month;
    else out += day;
  }
  return out;
}

/** The characters of the widest value, the counter at its widest (`zn check` ZN-E436). */
export function widestOf(parts: readonly FormatPart[]): number {
  let chars = 0;
  for (const part of parts) {
    if ("text" in part) chars += Array.from(part.text).length;
    else if ("counter" in part) chars += Math.max(part.counter, WIDTH_MAX);
    else chars += part.date === "year" ? 4 : 2;
  }
  return chars;
}

/** Whether the format shows the period `reset` names (`zn check` ZN-E432): two periods never issue the same text. */
export function showsPeriod(parts: readonly FormatPart[], reset: SequenceReset): boolean {
  const has = (...wanted: string[]): boolean => parts.some((p) => "date" in p && wanted.includes(p.date));
  const year = has("year", "yy");
  if (reset === "never") return true;
  if (reset === "year") return year;
  if (reset === "month") return year && has("month");
  return year && has("month") && has("day");
}

/** The period key of `date` for `reset`: `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, or empty for `never`. */
export function periodKey(reset: SequenceReset, date: string): string {
  const [year, month, day] = dateParts(date);
  if (reset === "never") return "";
  if (reset === "year") return year;
  if (reset === "month") return `${year}-${month}`;
  return `${year}-${month}-${day}`;
}

/** The series key of the scope values in declaration order, as the jsonb text Postgres writes for the array. */
export function scopeKey(values: readonly ScopeValue[]): string {
  const keys = values.map((v) => {
    if (v === null) return "null";
    if (typeof v === "string") return JSON.stringify(v);
    if (typeof v === "number" && !Number.isSafeInteger(v)) throw new Error(`scope value ${v} is not a whole number; pass a bigint`);
    return String(v);
  });
  return `[${keys.join(", ")}]`;
}

/** A numbered field of an authored model, as a test sees it. */
export interface NumberedField {
  /** The declaration as the manifest carries it, every key filled. */
  readonly declaration: { readonly format: string; readonly reset: SequenceReset; readonly scope: readonly string[] };
  /** The text counter value `n` reads on a record dated `date` (`YYYY-MM-DD`). */
  render(at: { readonly n: number | bigint; readonly date: string }): string;
  /** The period key of `date`. */
  period(date: string): string;
  /** The series key of the scope values, in the order the declaration names the scope fields. */
  scope(values: readonly ScopeValue[]): string;
}

/** The numbered field `field` of `model` (`.sequence({...})`): what its records will read. */
export function sequenceOf(model: Authored, field: string): NumberedField {
  const fields = (model as { readonly fields?: Readonly<Record<string, { readonly sequence?: NumberedField["declaration"] }>> }).fields;
  if (fields === undefined) {
    throw new Error(`sequenceOf reads the field declarations of ${model.id}, which zn test does not carry yet: run this test with pnpm test`);
  }
  const declaration = Object.hasOwn(fields, field) ? fields[field]?.sequence : undefined;
  if (declaration === undefined) throw new Error(`${model.id}.${field} is not a numbered field (it has no .sequence({...}))`);
  const parsed = parseFormat(declaration.format);
  if ("problem" in parsed) throw new Error(`${model.id}.${field}: ${parsed.reason}`);
  return Object.freeze({
    declaration,
    render: ({ n, date }: { readonly n: number | bigint; readonly date: string }) => renderFormat(parsed.parts, n, date),
    period: (date: string) => periodKey(declaration.reset, date),
    scope: (values: readonly ScopeValue[]) => {
      if (values.length !== declaration.scope.length) {
        throw new Error(`${model.id}.${field} is scoped by ${declaration.scope.length} fields (${declaration.scope.join(", ")}), given ${values.length} values`);
      }
      return scopeKey(values);
    },
  });
}
