// The licence notice of the SDK code a build copies into a module (LICENSING.md "Built modules carry SDK code").
//
// A logic bundle that inlines SDK code (the hardener, a library, the runtime, the records, the glue) opens with
// `SDK_CODE_COMMENT`, and the build writes `dist/NOTICE` beside it. A bundle of the module's own files only, and a
// module without a bundle, hold no SDK code and get neither: the comment would be false there.
//
// The comment shares the hardener's first line, so no line of the bundle moves and `logic.files` still starts on
// line 1; the runtime's source map finds where a library's text starts on its line by itself. It lies outside every
// function, so it is read when the bundle is compiled and never on a call.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

/** The notice of the inlined SDK code, relative to the module folder; the module's own `NOTICE` stays at its root. */
export const NOTICE_FILE = "dist/NOTICE";

/** What a bundle holding SDK code opens with, before the hardener on the same line. */
export const SDK_CODE_COMMENT = "/* Contains code from @znova/sdk, Apache-2.0, see NOTICE */ ";

/** The SDK's own notice, the one source of the text `dist/NOTICE` carries. */
export const SDK_NOTICE = fileURLToPath(new URL("../NOTICE", import.meta.url));

/**
 * What `dist/NOTICE` says before the SDK's notice: that notice speaks of "this directory", which is the SDK's, and
 * the rest of a module is under the licence its author chose.
 */
const LEAD = `logic.js in this folder contains code from @znova/sdk, under the Apache License, Version 2.0
(https://www.apache.org/licenses/LICENSE-2.0). zn-build copied it in with its types and comments removed.

This notice covers that code only. The rest of the module is under its own license, and notices for other
material it ships are in the module's own NOTICE file, when it has one.

The notice of @znova/sdk follows, unchanged; "this directory" in it is the SDK's.

----

`;

/** Whether a bundle of these files holds SDK code. */
export function holdsSdkCode(files: readonly { readonly path: string }[]): boolean {
  return files.some((file) => file.path.startsWith("@znova/sdk/"));
}

/** The SDK's notice, for `dist/NOTICE` and the build cache's tools hash (`stamp.ts`), which reads it first. */
export function sdkNotice(): string {
  try {
    return readFileSync(SDK_NOTICE, "utf8");
  } catch (error) {
    throw new Error(`the SDK's licence notice, which dist/NOTICE carries, could not be read: ${SDK_NOTICE} (${(error as Error).message}); the SDK package ships it: install it again`);
  }
}

/**
 * The text of `dist/NOTICE`. Read by the build's own process only, never inside the sandbox. Without the SDK's notice
 * the build fails before it writes that module: a module never ships SDK code with part of its notice.
 */
export function noticeText(): string {
  return LEAD + sdkNotice();
}
