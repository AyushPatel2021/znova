// @znova/sdk/decimal: exact arithmetic on canonical decimal strings, checked against the shared encoding
// vectors (spec/vectors/encoding.json) and against BigInt arithmetic written out by hand.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import { add, compare, div, isDecimal, mul, round, type Rounding, sub, sum } from "../src/decimal.ts";
import { readJson, SPEC } from "./helpers.ts";

const vectors = readJson(join(SPEC, "vectors/encoding.json")) as { decimals: { valid: string[]; invalid: string[] } };

test("the canonical form is exactly the encoding vectors'", () => {
  for (const text of vectors.decimals.valid) {
    assert.equal(isDecimal(text), true, text);
    assert.equal(round(text, 30).replace(/\.?0+$/, ""), text.includes(".") ? text.replace(/\.?0+$/, "") : text, text);
    assert.equal(compare(text, text), 0, text);
  }
  for (const text of vectors.decimals.invalid) {
    assert.equal(isDecimal(text), false, text);
    assert.throws(() => add(text, "1"), /is not a decimal string/, text);
    assert.throws(() => compare("1", text), /is not a decimal string/, text);
  }
  assert.equal(isDecimal(12 as unknown as string), false);
  assert.throws(() => round(null as unknown as string, 2), /is not a decimal string/);
});

test("add and sub are exact and keep the larger number of decimals", () => {
  assert.equal(add("0.1", "0.2"), "0.3");
  assert.equal(add("1.50", "2"), "3.50");
  assert.equal(add("-1.25", "1.25"), "0.00");
  assert.equal(sub("0", "0.001"), "-0.001");
  assert.equal(sub("-0", "0"), "0");
  assert.equal(add("1000000000000000000000.25", "0.75"), "1000000000000000000001.00");
  assert.equal(sub("12", "12.5"), "-0.5");
});

test("mul rounds the exact product to the asked scale", () => {
  assert.equal(mul("2.5000", "19.9900", 2), "49.98");
  assert.equal(mul("0.005", "1", 2), "0.01");
  assert.equal(mul("-0.005", "1", 2), "-0.01");
  assert.equal(mul("0.005", "1", 2, "half_even"), "0.00");
  assert.equal(mul("3", "4", 0), "12");
  assert.equal(mul("1.5", "1.5", 4), "2.2500");
  assert.equal(mul("123456789012345678901234567890", "10", 0), "1234567890123456789012345678900");
});

test("div rounds by the mode and refuses a zero divisor", () => {
  assert.equal(div("1", "3", 4), "0.3333");
  assert.equal(div("2", "3", 4), "0.6667");
  assert.equal(div("-2", "3", 4), "-0.6667");
  assert.equal(div("10", "4", 0), "3");
  assert.equal(div("10", "4", 0, "half_even"), "2");
  assert.equal(div("1.00", "0.25", 2), "4.00");
  assert.equal(div("1", "0.0003", 0), "3333");
  assert.equal(div("12.345", "1", 1), "12.3");
  assert.equal(div("1", "-3", 0, "floor"), "-1");
  assert.equal(div("1", "-3", 0, "ceiling"), "0");
  assert.equal(div("-1", "-2", 0), "1");
  assert.equal(div("-1", "-4", 0, "half_even"), "0");
  assert.throws(() => div("1", "0.00", 2), /division by zero/);
});

test("every rounding mode cuts halves and non-halves as named", () => {
  const modes: readonly Rounding[] = ["half_up", "half_even", "down", "up", "floor", "ceiling"];
  const table: readonly [string, readonly string[]][] = [
    ["2.5", ["3", "2", "2", "3", "2", "3"]],
    ["3.5", ["4", "4", "3", "4", "3", "4"]],
    ["-2.5", ["-3", "-2", "-2", "-3", "-3", "-2"]],
    ["2.4", ["2", "2", "2", "3", "2", "3"]],
    ["-2.6", ["-3", "-3", "-2", "-3", "-3", "-2"]],
    ["-0.4", ["0", "0", "0", "-1", "-1", "0"]],
    ["7", ["7", "7", "7", "7", "7", "7"]],
  ];
  for (const [value, expected] of table) {
    modes.forEach((mode, i) => assert.equal(round(value, 0, mode), expected[i], `${value} ${mode}`));
  }
  assert.equal(round("1.5", 3), "1.500");
  assert.throws(() => round("1", 0, "nearest" as Rounding), /"nearest" is not a rounding mode: use half_up/);
  assert.throws(() => div("1", "3", 2, "near" as Rounding), /"near" is not a rounding mode/);
});

test("compare ignores trailing zeros and orders by value", () => {
  assert.equal(compare("1.50", "1.5"), 0);
  assert.equal(compare("-0.00", "0"), 0);
  assert.equal(compare("-1", "0.5"), -1);
  assert.equal(compare("10", "9.999"), 1);
  assert.equal(compare("1000000000000000000000.25", "1000000000000000000000.250001"), -1);
});

test("a scale must be a whole number the database can hold", () => {
  for (const scale of [-1, 1.5, Number.NaN, 16_384]) {
    assert.throws(() => round("1", scale), /scale must be a whole number from 0 to 16383/, String(scale));
    assert.throws(() => mul("1", "1", scale), /scale must be/);
    assert.throws(() => div("1", "1", scale), /scale must be/);
  }
  assert.equal(round("1", 16_383).length, 16_385);
});

test("sum adds exactly with one parse each and keeps the most decimals", () => {
  assert.equal(sum([]), "0");
  assert.equal(sum(["1.005", "2", "-0.5"]), "2.505");
  assert.equal(sum(["0.1", "0.2"]), "0.3");
  assert.equal(sum(["-1.50", "1.5"]), "0.00");
  assert.throws(() => sum(["1", "x"]), /"x" is not a decimal string/);
});
