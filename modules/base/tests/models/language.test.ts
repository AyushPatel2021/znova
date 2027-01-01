import assert from "node:assert/strict";
import { test } from "node:test";

import { checkOf } from "@znova/sdk/testing";

import { Language } from "../../models/language.ts";

const format = checkOf(Language, "code_format");

test("canonical BCP 47 tags pass", () => {
  for (const code of ["en", "fil", "pt-BR", "es-419", "sr-Latn", "zh-Hant-TW", "de-CH-1996", "sl-rozaj"]) assert.equal(format({ code }), true, code);
});

test("other spellings and shapes fail", () => {
  for (const code of ["EN", "en_US", "pt-br", "e", "zh-hant", "languages", "en-", "-en", "en-US-x-private", "en US"]) {
    assert.equal(format({ code }), `${code} is not a BCP 47 language tag such as en, pt-BR or sr-Latn`, code);
  }
});
