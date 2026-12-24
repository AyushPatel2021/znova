// The fake catalogue (decisions 7.26 part 5, "Clearly fake personal data"): every value is plainly invented. The
// property test of decisions 7.26 part 9: every catalogue email ends in `.invalid`, over a million items.

import assert from "node:assert/strict";
import { test } from "node:test";

import * as catalogue from "../src/generate-catalogue.ts";
import { draws, rowSeed, streamKey } from "../src/generate-counter.ts";
import { generateValue } from "../src/generate-value.ts";

const EMAIL = /^[a-z]+\.[a-z]+\.(?:0|[1-9][0-9]*)@demo\.invalid$/;

test("every catalogue email ends in .invalid: a property over a million items", () => {
  for (const seed of [0n, 0xffff_ffff_ffff_ffffn]) {
    for (let i = 0n; i < 500_000n; i++) {
      const email = catalogue.fakeValue("email", draws(1n), seed, "contacts:1", i);
      if (!email.endsWith(".invalid") || !EMAIL.test(email)) throw new Error(`item ${i} of seed ${seed}: ${email}`);
    }
  }
  const last = catalogue.fakeValue("email", draws(1n), 9n, "contacts:1", (1n << 63n) - 1n);
  assert.ok(last.endsWith(".9223372036854775807@demo.invalid"), last);
});

test("emails are unique per model: the item index is part of each", () => {
  const seen = new Set<string>();
  for (let i = 0n; i < 20_000n; i++) seen.add(catalogue.fakeValue("email", draws(1n), 5n, "contacts:1", i));
  assert.equal(seen.size, 20_000);
});

test("phone numbers are all in the block set aside for fiction", () => {
  const key = streamKey(11n, "contacts:1", "contacts:4");
  for (let i = 0n; i < 20_000n; i++) {
    const phone = catalogue.fakeValue("phone", draws(rowSeed(key, i)), 11n, "contacts:1", i);
    assert.match(phone, /^\+1[0-9]{3}55501[0-9]{2}$/);
    assert.ok(catalogue.AREA_CODES.includes(phone.slice(2, 5)), phone);
  }
});

test("a record's person.* and email fields show one invented person, whatever field holds them", () => {
  const at = { seed: 77n, model: "contacts:1", index: 31n } as const;
  const given = generateValue({ kind: "fake", fake: "person.given" }, { ...at, field: "contacts:2" });
  const family = generateValue({ kind: "fake", fake: "person.family" }, { ...at, field: "contacts:9" });
  const name = generateValue({ kind: "fake", fake: "person.name" }, { ...at, field: "contacts:1" });
  const email = generateValue({ kind: "fake", fake: "email" }, { ...at, field: "contacts:3" });
  assert.equal(name, `${String(given)} ${String(family)}`);
  assert.equal(email, `${String(given)}.${String(family)}.31@demo.invalid`.toLowerCase());
  assert.deepEqual(catalogue.personOf(77n, "contacts:1", 31n), { given, family });
});

test("streets, cities, postcodes and companies come from the built-in lists", () => {
  const key = streamKey(2n, "contacts:1", "contacts:5");
  for (let i = 0n; i < 2_000n; i++) {
    const street = catalogue.fakeValue("street", draws(rowSeed(key, i)), 2n, "contacts:1", i);
    const [number = "", name = "", suffix = "", ...rest] = street.split(" ");
    assert.ok(Number(number) >= 1 && Number(number) <= 999 && catalogue.STREETS.includes(name) && catalogue.STREET_SUFFIXES.includes(suffix) && rest.length === 0, street);
    assert.ok(catalogue.CITIES.includes(catalogue.fakeValue("city", draws(rowSeed(key, i)), 2n, "contacts:1", i)));
    assert.match(catalogue.fakeValue("postcode", draws(rowSeed(key, i)), 2n, "contacts:1", i), /^[1-9][0-9]{4}$/);
    const [company = "", kind = ""] = catalogue.fakeValue("company", draws(rowSeed(key, i)), 2n, "contacts:1", i).split(" ");
    assert.ok(catalogue.COMPANIES.includes(company) && catalogue.COMPANY_SUFFIXES.includes(kind));
  }
  assert.throws(() => catalogue.fakeValue("passport" as never, draws(1n), 1n, "m:1", 0n), /unknown fake kind/);
});

test("the lists are frozen, without repeats, ASCII letters only", () => {
  for (const list of [catalogue.WORDS, catalogue.GIVEN, catalogue.FAMILY, catalogue.STREETS, catalogue.STREET_SUFFIXES, catalogue.CITIES, catalogue.COMPANIES, catalogue.COMPANY_SUFFIXES]) {
    assert.ok(Object.isFrozen(list));
    assert.equal(new Set(list).size, list.length);
    for (const entry of list) assert.match(entry, /^[A-Za-z]+$/);
  }
  assert.ok(Object.isFrozen(catalogue.FAKE_KINDS) && Object.isFrozen(catalogue.AREA_CODES));
});
