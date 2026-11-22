import assert from "node:assert/strict";
import { test } from "node:test";

import { languageCodeFormat } from "./language.ts";

function failing(codes: readonly string[]): string[] {
  return languageCodeFormat({ length: codes.length, cols: { code: codes }, valid: {} }).map((v) => codes[v.row] ?? "");
}

test("canonical BCP 47 tags pass", () => {
  assert.deepEqual(failing(["en", "fil", "pt-BR", "es-419", "sr-Latn", "zh-Hant-TW", "de-CH-1996", "sl-rozaj"]), []);
});

test("other spellings and shapes fail", () => {
  const bad = ["EN", "en_US", "pt-br", "e", "zh-hant", "languages", "en-", "-en", "en-US-x-private", "en US"];
  assert.deepEqual(failing(bad), bad);
});
