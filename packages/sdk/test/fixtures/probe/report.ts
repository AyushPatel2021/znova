// Stand-ins for `probe.ts`, for sandbox.test.ts: each exercises one branch of `probeSandbox`.
import process from "node:process";

import { PROBE_OUTPUT_BYTES, PROBE_ROUTES } from "../../../src/sandbox.ts";

/** Every route refused, padded to exactly `bytes` characters of JSON. */
export function report(bytes: number): string {
  const refused = Object.fromEntries(PROBE_ROUTES.map((route) => [route, "refused"]));
  const bare = JSON.stringify({ ...refused, pad: "" });
  return JSON.stringify({ ...refused, pad: "x".repeat(bytes - bare.length) });
}

/** Print `text` on stdout, then leave. */
export function answer(text: string): void {
  process.stdout.write(text, () => process.exit(0));
}

export { PROBE_OUTPUT_BYTES };
