// @znova/sdk/date: calendar arithmetic on the values logic receives and returns for date and datetime fields
// (docs/decisions.md section 2.1 "Values in logic"): a date is a whole number of days since 1970-01-01, an
// instant is epoch milliseconds in UTC with microseconds in the fraction. Both are plain numbers, so `<`,
// `===` and `a - b` compare, equal and sort them.
//
//   import { addMonths, endOfMonth } from "@znova/sdk/date";
//   const due = endOfMonth(addMonths(invoice.issued_on, 1));
//
// The calendar is the proleptic Gregorian one, years 1 to 9999, as the record API and Postgres take dates.
// Nothing here reads a clock: an action or a check has `ctx.today` and `ctx.now`. Nothing here knows a time
// zone either: an instant is UTC, and which day it falls on somewhere else is not the library's to guess.
//
// A wrong argument (not a whole number of days, a day that does not exist, a result outside the years) throws
// a RangeError that names the function and the rule, never the value, which may be personal data. A text
// comes from outside, so `parseDate` and `parseInstant` answer `null` for one that is no date or instant.
//
// zn-build inlines this file into a module's logic bundle when a logic file imports from it, so it stays
// erasable TypeScript with no imports, its public surface is its `export function` declarations, and it uses
// only what the logic runtime offers (no Intl, no Date). It runs per record over large batches, so the
// arithmetic allocates nothing: a date's parts travel packed in one number.

/** A date: whole days since 1970-01-01, negative before. What a `date` field reads as. */
export type Day = number;

/** An instant: epoch milliseconds in UTC, microseconds in the fraction. What a `datetime` field reads as. */
export type Instant = number;

/** 0001-01-01, a Monday, and 9999-12-31. */
const FIRST = -719_162;
const LAST = 2_932_896;
const DAY_SECONDS = 86_400;
const DAY_MILLIS = 86_400_000;

// ── Built-ins captured when the library loads, before any module code (see decimal.ts) ──
const RangeErrorOf = RangeError;
const { isInteger, isSafeInteger, isFinite: finite } = Number;
const { floor } = Math;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver (`slice(text, 1)` for `text.slice(1)`), which looks nothing up when called. */
function uncurry<T, A extends unknown[], R>(method: (this: T, ...args: A) => R): (self: T, ...args: A) => R {
  return bindOf.call(callOf, method) as (self: T, ...args: A) => R;
}
const exec = uncurry(RegExp.prototype.exec) as (pattern: RegExp, text: string) => RegExpExecArray | null;
const slice = uncurry(String.prototype.slice) as (text: string, start: number, end?: number) => string;
const padStart = uncurry(String.prototype.padStart) as (text: string, length: number, fill: string) => string;

// ── The calendar (Howard Hinnant's algorithms: years counted from March, so a leap day comes last) ──
// `x | 0` cuts a quotient to a whole number: every operand below is from 0 to 3,652,364, since the day was
// checked to be in the years.

/** `day` itself, when `fn` may work on it. */
function checked(day: Day, fn: string): Day {
  if (!isInteger(day)) throw new RangeErrorOf(`${fn}: a date is a whole number of days since 1970-01-01`);
  if (day < FIRST || day > LAST) throw new RangeErrorOf(`${fn}: the date is outside the years 1 to 9999`);
  return day;
}

/** The year, month and day of the month of a checked day, as `year * 512 + month * 32 + day`: three numbers, no object. */
function civil(day: Day): number {
  const z = day + 719_468;
  const era = (z / 146_097) | 0;
  const doe = z - era * 146_097;
  const yoe = ((doe - ((doe / 1460) | 0) + ((doe / 36_524) | 0) - ((doe / 146_096) | 0)) / 365) | 0;
  const doy = doe - (365 * yoe + (yoe >> 2) - ((yoe / 100) | 0));
  const mp = ((5 * doy + 2) / 153) | 0;
  const month = mp < 10 ? mp + 3 : mp - 9;
  return (yoe + era * 400 + (month <= 2 ? 1 : 0)) * 512 + month * 32 + (doy - (((153 * mp + 2) / 5) | 0) + 1);
}

/** The days since 1970-01-01 of a date that exists. */
function daysOf(year: number, month: number, day: number): Day {
  const y = month <= 2 ? year - 1 : year;
  const era = (y / 400) | 0;
  const yoe = y - era * 400;
  const doy = (((153 * (month > 2 ? month - 3 : month + 9) + 2) / 5) | 0) + day - 1;
  return era * 146_097 + yoe * 365 + (yoe >> 2) - ((yoe / 100) | 0) + doy - 719_468;
}

/** How many days `month` has in `year`. */
function lengthOf(year: number, month: number): number {
  if (month !== 2) return 30 + ((month + (month >> 3)) & 1);
  return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0) ? 29 : 28;
}

// ── Parts ──

/** The date of a year (1 to 9999), a month (1 to 12) and a day of the month. Throws for a day that does not exist. */
export function dateOf(year: number, month: number, day: number): Day {
  if (!isInteger(year) || !isInteger(month) || !isInteger(day) || year < 1 || year > 9999 || month < 1 || month > 12 || day < 1 || day > lengthOf(year, month)) {
    throw new RangeErrorOf("dateOf: there is no such day in the years 1 to 9999");
  }
  return daysOf(year, month, day);
}

/** The year, 1 to 9999. */
export function yearOf(date: Day): number {
  return civil(checked(date, "yearOf")) >> 9;
}

/** The month, 1 to 12. */
export function monthOf(date: Day): number {
  return (civil(checked(date, "monthOf")) >> 5) & 15;
}

/** The day of the month, 1 to 31. */
export function dayOf(date: Day): number {
  return civil(checked(date, "dayOf")) & 31;
}

/** The day of the week as ISO 8601 numbers it: 1 is Monday, 7 is Sunday. */
export function weekdayOf(date: Day): number {
  return ((checked(date, "weekdayOf") - FIRST) % 7) + 1;
}

/** The Thursday of a checked day's week: an ISO week belongs to the year its Thursday is in. */
function thursday(day: Day): Day {
  return day - ((day - FIRST) % 7) + 3;
}

/** The ISO 8601 week, 1 to 53. It belongs to the year `isoYearOf` answers: 2021-01-01 is in week 53 of 2020. */
export function isoWeekOf(date: Day): number {
  const day = thursday(checked(date, "isoWeekOf"));
  return (((day - daysOf(civil(day) >> 9, 1, 1)) / 7) | 0) + 1;
}

/** The year the date's ISO 8601 week belongs to: the year before or after `yearOf` for a few days around 1 January. */
export function isoYearOf(date: Day): number {
  return civil(thursday(checked(date, "isoYearOf"))) >> 9;
}

// ── Arithmetic ──

/** The date `days` whole days later, or earlier when `days` is negative. */
export function addDays(date: Day, days: number): Day {
  checked(date, "addDays");
  if (!isSafeInteger(days)) throw new RangeErrorOf("addDays: the number of days is not whole");
  return checked(date + days, "addDays");
}

/**
 * The date `months` whole months later, or earlier when `months` is negative; 12 are a year. A day the month does
 * not have becomes its last one: 31 January plus 1 month is 28 or 29 February. So a plan of instalments adds 1, 2
 * and 3 months to its first date, never 1 month to the last result.
 */
export function addMonths(date: Day, months: number): Day {
  const at = civil(checked(date, "addMonths"));
  if (!isSafeInteger(months)) throw new RangeErrorOf("addMonths: the number of months is not whole");
  const total = (at >> 9) * 12 + ((at >> 5) & 15) - 1 + months;
  if (total < 12 || total >= 120_000) throw new RangeErrorOf("addMonths: the date is outside the years 1 to 9999");
  const year = (total / 12) | 0;
  const month = total - year * 12 + 1;
  const day = at & 31;
  const length = lengthOf(year, month);
  return daysOf(year, month, day < length ? day : length);
}

/** The whole days from `from` to `to`, negative when `to` is earlier. */
export function daysBetween(from: Day, to: Day): number {
  return checked(to, "daysBetween") - checked(from, "daysBetween");
}

/**
 * The whole months from `from` to `to`, as `addMonths` counts them: the most months that can be added to `from` without
 * passing `to`, negative when `to` is earlier. 31 January to 28 February 2026 is 1, to 27 February is 0.
 */
export function monthsBetween(from: Day, to: Day): number {
  const a = civil(checked(from, "monthsBetween"));
  const b = civil(checked(to, "monthsBetween"));
  const year = b >> 9;
  const month = (b >> 5) & 15;
  const months = (year - (a >> 9)) * 12 + month - ((a >> 5) & 15);
  const length = lengthOf(year, month);
  const reached = (a & 31) < length ? a & 31 : length;
  if (months > 0 && reached > (b & 31)) return months - 1;
  if (months < 0 && reached < (b & 31)) return months + 1;
  return months;
}

// ── Periods ──

/** The Monday of the date's ISO week. */
export function startOfWeek(date: Day): Day {
  return thursday(checked(date, "startOfWeek")) - 3;
}

/** The first day of the month. */
export function startOfMonth(date: Day): Day {
  return date - (civil(checked(date, "startOfMonth")) & 31) + 1;
}

/** The last day of the month. */
export function endOfMonth(date: Day): Day {
  const at = civil(checked(date, "endOfMonth"));
  return date - (at & 31) + lengthOf(at >> 9, (at >> 5) & 15);
}

/** The first day of the calendar quarter: 1 January, April, July or October. */
export function startOfQuarter(date: Day): Day {
  const at = civil(checked(date, "startOfQuarter"));
  const month = (at >> 5) & 15;
  return daysOf(at >> 9, month - ((month - 1) % 3), 1);
}

/** The last day of the calendar quarter: 31 March, 30 June, 30 September or 31 December. */
export function endOfQuarter(date: Day): Day {
  const at = civil(checked(date, "endOfQuarter"));
  const month = (at >> 5) & 15;
  const last = month - ((month - 1) % 3) + 2;
  return daysOf(at >> 9, last, lengthOf(at >> 9, last));
}

/** 1 January of the date's year. */
export function startOfYear(date: Day): Day {
  return daysOf(civil(checked(date, "startOfYear")) >> 9, 1, 1);
}

/** 31 December of the date's year. */
export function endOfYear(date: Day): Day {
  return daysOf(civil(checked(date, "endOfYear")) >> 9, 12, 31);
}

// ── Text ──

const DATE = /^\d{4}-\d{2}-\d{2}$/;
const INSTANT = /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,6})?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/;

/** The date that `text`, already known to start as `DATE` does, begins with; `null` when there is no such day. */
function dateAt(text: string): Day | null {
  const year = +slice(text, 0, 4);
  const month = +slice(text, 5, 7);
  const day = +slice(text, 8, 10);
  return year < 1 || month < 1 || month > 12 || day < 1 || day > lengthOf(year, month) ? null : daysOf(year, month, day);
}

/** The date of `YYYY-MM-DD`, or `null` when `text` is not one that exists in the years 1 to 9999. */
export function parseDate(text: string): Day | null {
  return typeof text === "string" && exec(DATE, text) !== null ? dateAt(text) : null;
}

/** `YYYY-MM-DD`, the form the record API and json values hold. */
export function formatDate(date: Day): string {
  const at = civil(checked(date, "formatDate"));
  return `${padStart(`${at >> 9}`, 4, "0")}-${digits((at >> 5) & 15)}-${digits(at & 31)}`;
}

/** A number from 0 to 99 as two digits. */
function digits(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

/**
 * The instant of `YYYY-MM-DDTHH:MM:SS`, at most 6 decimals of a second, then `Z` or an offset such as `+05:30`; or
 * `null` when `text` is not one in the years 1 to 9999 of UTC. A text without an offset is `null`: what it means
 * depends on a time zone.
 */
export function parseInstant(text: string): Instant | null {
  if (typeof text !== "string" || exec(INSTANT, text) === null) return null;
  const date = dateAt(text);
  if (date === null) return null;
  // `Z`, or the six characters of an offset; between it and the seconds, a point and the decimals.
  const utc = text[text.length - 1] === "Z";
  const end = text.length - (utc ? 1 : 6);
  const offset = utc ? 0 : (+slice(text, end + 1, end + 3) * 60 + +slice(text, end + 4)) * (text[end] === "-" ? -60 : 60);
  let micros = end === 19 ? 0 : +slice(text, 20, end);
  for (let width = end - 20; width > 0 && width < 6; width += 1) micros *= 10;
  const seconds = date * DAY_SECONDS + +slice(text, 11, 13) * 3600 + +slice(text, 14, 16) * 60 + +slice(text, 17, 19) - offset;
  // Whole microseconds first, then one division: the same double the host makes of a stored value (`zn-logic` calendar.rs).
  const instant = (seconds * 1_000_000 + micros) / 1000;
  // The double itself is compared: the last 16 microseconds of the year 9999 round up to the year 10000.
  return instant < FIRST * DAY_MILLIS || instant >= (LAST + 1) * DAY_MILLIS ? null : instant;
}

/**
 * `YYYY-MM-DDTHH:MM:SSZ` in UTC, with the decimals of the second when there are any (to the microsecond, trailing
 * zeros cut): the form the record API writes. The last 16 microseconds of the year 9999 have no double of their own, so a
 * stored `9999-12-31T23:59:59.999999Z` reads as the first instant of the year 10000, and throws here like any other outside
 * the years.
 */
export function formatInstant(instant: Instant): string {
  if (!finite(instant)) throw new RangeErrorOf("formatInstant: an instant is a number of milliseconds since 1970-01-01");
  // To the microsecond, a half away from zero, as the host rounds what it stores. Never `floor(x + 0.5)`: from the year
  // 2112 on that sum is no double, and an odd microsecond would become the next one.
  const exact = (instant < 0 ? -instant : instant) * 1000;
  const whole = floor(exact);
  const rounded = exact - whole >= 0.5 ? whole + 1 : whole;
  const micros = instant < 0 ? -rounded : rounded;
  const seconds = floor(micros / 1_000_000);
  const date = floor(seconds / DAY_SECONDS);
  if (date < FIRST || date > LAST) throw new RangeErrorOf("formatInstant: the instant is outside the years 1 to 9999");
  const clock = seconds - date * DAY_SECONDS;
  let fraction = micros - seconds * 1_000_000;
  let text = `${formatDate(date)}T${digits((clock / 3600) | 0)}:${digits(((clock / 60) | 0) % 60)}:${digits(clock % 60)}`;
  if (fraction !== 0) {
    let width = 6;
    for (; fraction % 10 === 0; width -= 1) fraction /= 10;
    text += `.${padStart(`${fraction}`, width, "0")}`;
  }
  return `${text}Z`;
}
