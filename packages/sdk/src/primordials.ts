// The built-ins the recording path relies on, captured once when the SDK loads (the sandbox imports this
// file first, `evaluate.ts`), before any module code runs. Module code runs in the same realm, and a
// global binding is a property of `globalThis`: a model file that rebinds `Object` or `Function` would
// otherwise turn `Object.freeze` into a no-op or make the recorder read a fake source. The sandbox also
// freezes and locks the globals (`seal.ts` `sealGlobals`); this file is the layer under that one. The
// loader's hooks use it too (`hooks.ts`: `URL` and the SHA-256 of a file), since they run after module
// code.

import { createHash } from "node:crypto";
import { types } from "node:util";

const { hasOwn, freeze, isFrozen, keys, getOwnPropertyDescriptor } = Object;
const { isArray } = Array;
const { isSafeInteger } = Number;
const { isProxy } = types;
const { toPrimitive } = Symbol;
const functionToString = Function.prototype.toString;
const { apply } = Reflect;
const { captureStackTrace } = Error;
const UrlClass = URL;
const urlHref = getOwnPropertyDescriptor(URL.prototype, "href")?.get;
const probe = createHash("sha256");
const hashUpdate = probe.update;
const hashDigest = probe.digest;
const encoder = new TextEncoder();
const encodeText = TextEncoder.prototype.encode;

/** `Function.prototype.toString` of `fn`, through the captured intrinsic (never `fn.toString`). */
function sourceOf(fn: (...args: never[]) => unknown): string {
  return apply(functionToString, fn, []) as string;
}

/** The `href` of `specifier` resolved against `base`, through the `URL` captured at load. */
function resolveUrl(specifier: string, base: string): string {
  if (urlHref === undefined) throw new Error("URL.prototype.href is missing");
  return apply(urlHref, new UrlClass(specifier, base), []) as string;
}

/** The SHA-256 of `source` (a string as its UTF-8 bytes) in hex, through the hash methods captured at load. */
function sha256(source: string | ArrayBuffer | Uint8Array): string {
  const bytes = typeof source === "string" ? (apply(encodeText, encoder, [source]) as Uint8Array) : source instanceof Uint8Array ? source : new Uint8Array(source);
  const hash = createHash("sha256");
  apply(hashUpdate, hash, [bytes]);
  return apply(hashDigest, hash, ["hex"]) as string;
}

/** The captured built-ins, frozen. */
export const P = freeze({ hasOwn, freeze, isFrozen, keys, getOwnPropertyDescriptor, isArray, isSafeInteger, isProxy, toPrimitive, apply, sourceOf, resolveUrl, sha256, captureStackTrace });
