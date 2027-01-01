// @znova/sdk/date: calendar arithmetic, held to the vectors tools/date_vectors.py makes with Python's `datetime`
// (spec/vectors/date.json), and what the vectors cannot say: what it refuses, and that no error repeats a value.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import * as date from "../src/date.ts";
import * as decimal from "../src/decimal.ts";
import { REPO, SPEC } from "./helpers.ts";

interface DateCase {
  readonly text: string;
  readonly day: number;
  readonly parts: readonly [number, number, number];
  readonly weekday: number;
  readonly iso: readonly [number, number];
  readonly week: number;
  readonly month: readonly [number, number];
  readonly quarter: readonly [number, number];
  readonly year: readonly [number, number];
}

interface Vectors {
  readonly dates: readonly DateCase[];
  readonly add_days: readonly (readonly [number, number, number | null])[];
  readonly add_months: readonly (readonly [number, number, number | null])[];
  readonly between: readonly (readonly [number, number, number, number])[];
  readonly no_dates: readonly string[];
  readonly instants: readonly { readonly text: string; readonly ms: number; readonly same: string }[];
  readonly no_instants: readonly string[];
  readonly written: readonly (readonly [number, string | null])[];
}

const PATH = join(SPEC, "vectors/date.json");
const vectors = JSON.parse(readFileSync(PATH, "utf8")) as Vectors;

/** The library's functions that take one date. */
const OF_A_DATE = {
  yearOf: date.yearOf,
  monthOf: date.monthOf,
  dayOf: date.dayOf,
  weekdayOf: date.weekdayOf,
  isoWeekOf: date.isoWeekOf,
  isoYearOf: date.isoYearOf,
  startOfWeek: date.startOfWeek,
  startOfMonth: date.startOfMonth,
  endOfMonth: date.endOfMonth,
  startOfQuarter: date.startOfQuarter,
  endOfQuarter: date.endOfQuarter,
  startOfYear: date.startOfYear,
  endOfYear: date.endOfYear,
  formatDate: date.formatDate,
  addDays: (day: number) => date.addDays(day, 0),
  addMonths: (day: number) => date.addMonths(day, 0),
  daysBetween: (day: number) => date.daysBetween(0, day),
  monthsBetween: (day: number) => date.monthsBetween(day, 0),
} as const;

/** Asserts that `run` throws a RangeError with exactly this text: the function and the rule, so never the value. */
function refuses(run: () => unknown, fn: string, rule: string): void {
  assert.throws(run, (error: unknown) => {
    assert.ok(error instanceof RangeError, fn);
    assert.equal(error.message, `${fn}: ${rule}`);
    return true;
  });
}

const OUTSIDE = "the date is outside the years 1 to 9999";
const NOT_WHOLE = "a date is a whole number of days since 1970-01-01";

test("the committed vectors are what the generator writes", () => {
  const made = execFileSync("python3", [join(REPO, "tools/date_vectors.py"), "--stdout"], { encoding: "utf8", timeout: 60_000 });
  assert.equal(readFileSync(PATH, "utf8"), made);
  for (const cases of [vectors.dates, vectors.add_days, vectors.add_months, vectors.between, vectors.instants]) assert.ok(cases.length > 100);
});

test("a date's text, parts, week and periods are Python's", () => {
  for (const c of vectors.dates) {
    const d = c.day;
    assert.deepEqual(
      {
        text: date.formatDate(d),
        day: date.parseDate(c.text),
        parts: [date.yearOf(d), date.monthOf(d), date.dayOf(d)],
        weekday: date.weekdayOf(d),
        iso: [date.isoYearOf(d), date.isoWeekOf(d)],
        week: date.startOfWeek(d),
        month: [date.startOfMonth(d), date.endOfMonth(d)],
        quarter: [date.startOfQuarter(d), date.endOfQuarter(d)],
        year: [date.startOfYear(d), date.endOfYear(d)],
      },
      c,
    );
    assert.equal(date.dateOf(...c.parts), d, c.text);
  }
});

test("days and months are added and counted as Python counts them, and nothing leaves the years 1 to 9999", () => {
  for (const [day, n, to] of vectors.add_days) {
    if (to === null) refuses(() => date.addDays(day, n), "addDays", OUTSIDE);
    else assert.equal(date.addDays(day, n), to, `${String(day)} + ${String(n)} days`);
  }
  for (const [day, n, to] of vectors.add_months) {
    if (to === null) refuses(() => date.addMonths(day, n), "addMonths", OUTSIDE);
    else assert.equal(date.addMonths(day, n), to, `${String(day)} + ${String(n)} months`);
  }
  for (const [from, to, days, months] of vectors.between) {
    assert.equal(date.daysBetween(from, to), days, `${String(from)} to ${String(to)}`);
    // `-0` is never the answer: it prints as 0 and is not `Object.is` 0.
    assert.ok(Object.is(date.monthsBetween(from, to), months), `${String(from)} to ${String(to)}`);
  }
});

test("a text that is no date or instant is null, and an instant is read and written to the microsecond", () => {
  for (const text of vectors.no_dates) assert.equal(date.parseDate(text), null, JSON.stringify(text));
  for (const text of vectors.no_instants) assert.equal(date.parseInstant(text), null, JSON.stringify(text));
  for (const c of vectors.instants) {
    assert.equal(date.parseInstant(c.text), c.ms, c.text);
    assert.equal(date.formatInstant(c.ms), c.same, c.text);
  }
  for (const [ms, text] of vectors.written) {
    if (text === null) refuses(() => date.formatInstant(ms), "formatInstant", "the instant is outside the years 1 to 9999");
    else assert.equal(date.formatInstant(ms), text, String(ms));
  }
  // The last microseconds of the year 9999 have no double of their own: the nearest one is the year 10000.
  assert.equal(date.parseInstant("9999-12-31T23:59:59.999999Z"), null);
  // Untyped code can pass anything: no text is no date, never an error and never a coerced value.
  for (const value of [null, undefined, 20_000, ["2026-01-01"], { toString: () => "2026-01-01" }]) {
    assert.equal(date.parseDate(value as never), null);
    assert.equal(date.parseInstant(value as never), null);
  }
});

test("every function refuses what is no date, naming itself and the rule but never the value", () => {
  for (const [name, fn] of Object.entries(OF_A_DATE)) {
    for (const value of [null, undefined, Number.NaN, Number.POSITIVE_INFINITY, 20_454.5, "20454", 20_454n, {}]) refuses(() => fn(value as never), name, NOT_WHOLE);
    for (const value of [-719_163, 2_932_897, 4_815_162_342, -4_815_162_342]) refuses(() => fn(value), name, OUTSIDE);
    for (const value of [-719_162, 2_932_896]) fn(value);
  }
  // Every function that takes a date is in the table above, so a new one is refused here too.
  const others = ["dateOf", "parseDate", "parseInstant", "formatInstant"];
  assert.deepEqual([...Object.keys(OF_A_DATE), ...others].sort(), Object.keys(date).sort());
});

test("a count, a part or an instant of the wrong kind is refused", () => {
  for (const n of [0.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 53, null, undefined, "1", 1n]) {
    refuses(() => date.addDays(0, n as never), "addDays", "the number of days is not whole");
    refuses(() => date.addMonths(0, n as never), "addMonths", "the number of months is not whole");
  }
  for (const n of [Number.MAX_SAFE_INTEGER, -Number.MAX_SAFE_INTEGER]) {
    refuses(() => date.addDays(0, n), "addDays", OUTSIDE);
    refuses(() => date.addMonths(0, n), "addMonths", OUTSIDE);
  }
  const parts = [[2023, 2, 29], [1900, 2, 29], [2026, 4, 31], [2026, 0, 1], [2026, 13, 1], [2026, 1, 0], [0, 1, 1], [10_000, 1, 1], [2026.5, 1, 1], [2026, 1.5, 1], [2026, 1, 1.5], [Number.NaN, 1, 1], ["2026", 1, 1]];
  for (const [y, m, d] of parts) refuses(() => date.dateOf(y as never, m as never, d as never), "dateOf", "there is no such day in the years 1 to 9999");
  for (const ms of [Number.NaN, Number.POSITIVE_INFINITY, null, undefined, "0", 0n]) {
    refuses(() => date.formatInstant(ms as never), "formatInstant", "an instant is a number of milliseconds since 1970-01-01");
  }
});

test("no name is also the decimal library's: a file may import both", () => {
  const taken = new Set(Object.keys(decimal));
  assert.deepEqual(Object.keys(date).filter((name) => taken.has(name)), []);
});
