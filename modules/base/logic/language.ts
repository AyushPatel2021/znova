import type { Batch, Violation } from "@znova/sdk";

import { textViolations } from "./checks.ts";

/**
 * A BCP 47 tag in its canonical case: a language (2 to 3 letters, or 5 to 8 when registered), then an
 * optional script (`Latn`), region (`BR` or `419`) and variants. Extensions and private use are not
 * offered as interface languages.
 */
const LANGUAGE_TAG = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?(?:-(?:[0-9a-z]{5,8}|[0-9][0-9a-z]{3}))*$/;

/** The code is a BCP 47 language tag such as en, pt-BR or sr-Latn. */
export function languageCodeFormat(batch: Batch): Violation[] {
  return textViolations(batch, "code", (code) => LANGUAGE_TAG.test(code), (code) => `${code} is not a BCP 47 language tag such as en, pt-BR or sr-Latn`);
}
