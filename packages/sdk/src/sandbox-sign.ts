// The result path shared by the sandbox processes (`evaluate.ts`, `data-logic.ts`): the run's signer, keyed from
// the parent's request before any module code loads, and the one synchronous write of the signed result to file
// descriptor 3. Imported before module code runs, so everything it calls is captured first: module code can open
// fd 3 on older Nodes and can hook stream prototypes, so the parent accepts only a result carrying the HMAC of
// exactly its text (`sandbox.ts` `authenticated`).

import { createHmac, createSecretKey } from "node:crypto";
import { writeSync } from "node:fs";

const encode = TextEncoder.prototype.encode.bind(new TextEncoder());
const { apply } = Reflect;
const RESULT_FD = 3;
const HEX = "0123456789abcdef";
const KEY_BYTES = 32;

/**
 * The run's signer, made before any module code loads: the HMAC-SHA256 under the 64-hex-digit `hex`,
 * decoded by hand into bytes of their own (no Buffer, so nothing lands in the shared pool), handed to
 * `createSecretKey` (which copies them) and zeroed. `undefined` for a malformed key: nothing is signed
 * and the parent refuses the run.
 */
export function keyed(hex: unknown): ((text: string) => string) | undefined {
  if (typeof hex !== "string" || hex.length !== 2 * KEY_BYTES) return undefined;
  const bytes = new Uint8Array(KEY_BYTES);
  for (let i = 0; i < KEY_BYTES; i += 1) {
    const high = HEX.indexOf(hex.charAt(2 * i));
    const low = HEX.indexOf(hex.charAt(2 * i + 1));
    if (high < 0 || low < 0) {
      bytes.fill(0);
      return undefined;
    }
    bytes[i] = high * 16 + low;
  }
  const hmac = createHmac("sha256", createSecretKey(bytes));
  bytes.fill(0);
  // oxlint-disable-next-line typescript/unbound-method -- captured before module code runs, applied with a receiver
  const update = hmac.update;
  // oxlint-disable-next-line typescript/unbound-method -- captured before module code runs, applied with a receiver
  const digest = hmac.digest;
  // Called once, by the result path, which runs its body once.
  return (text) => {
    apply(update, hmac, [text, "utf8"]);
    return apply(digest, hmac, ["hex"]) as string;
  };
}

/** Writes `text` signed by `sign` (its HMAC, a line break, the text) to fd 3, all of it; nothing without a signer. */
export function writeSigned(sign: ((text: string) => string) | undefined, text: string): void {
  // No signer (a malformed key): nothing is written, and the parent finds no authenticated result.
  const bytes = sign === undefined ? new Uint8Array(0) : encode(`${sign(text)}\n${text}`);
  let written = 0;
  while (written < bytes.length) {
    try {
      written += writeSync(RESULT_FD, bytes, written, bytes.length - written);
    } catch (error) {
      if ((error as { code?: unknown }).code !== "EAGAIN") break;
    }
  }
}
