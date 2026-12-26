// The data sandbox (#312): runs a module's logic constraints over the batches of its shipped records for zn-build's
// data check (`data-check.ts`). Started only by `sandbox.ts` `logicInSandbox`, under the build sandbox's flags
// (Node's permission model with read access to the SDK sources only, an empty environment, frozen intrinsics, a
// capped address space and a wall-clock timeout). Reads `{"key", "bundle", "calls", "params"}` on stdin and writes
// exactly one result to file descriptor 3, signed like `evaluate.ts`'s (`sandbox-sign.ts`):
// `{"results": [...]}`, one entry per call, `{"violations": [{"row", "message"}]}`, `"missing"` when the bundle
// exports no such function, or `{"threw": "<message>"}`; or `{"error": "<message>"}` when the bundle does not load.
//
// The bundle is the text the parent read and hashed against the manifest, imported here as a `data:` module; it
// imports nothing (a hook refuses every import a `data:` module makes). Module code runs only after the signer is
// keyed, the exits are frozen and the globals sealed (`load.ts`), so the result path is the parent's alone, and the
// parent re-checks the result's shape anyway.

// First: the built-ins the sandbox uses are captured before anything else runs.
import "./primordials.ts";

import { registerHooks } from "node:module";
import process from "node:process";

import { freezeExit, sealGlobals } from "./load.ts";
import type { Batch, Column, Violation } from "./logic-types.ts";
import { keyed, writeSigned } from "./sandbox-sign.ts";

/** A batch column on the wire: text as strings, ints and refs as decimal strings (JSON has no BigInt), bools as 0 and 1. */
export type WireColumn = { readonly text: readonly (string | null)[] } | { readonly int: readonly string[] } | { readonly bool: readonly number[] };

/** One call on the wire: the exported function and its batch. */
export interface WireCall {
  readonly function: string;
  readonly length: number;
  readonly cols: Readonly<Record<string, WireColumn>>;
  readonly valid: Readonly<Record<string, readonly number[]>>;
}

/** One call's answer on the wire. */
export type WireResult = { readonly violations: readonly Violation[] } | "missing" | { readonly threw: string };

const stringify = JSON.stringify;
const reallyExit = Reflect.get(process, "reallyExit") as (code: number) => never;
const { isArray } = Array;

let finished = false;
/** Set from the request before any module code loads; `finish` only calls it. */
let sign: ((text: string) => string) | undefined;

/** Write the result synchronously, all of it, then leave without running exit handlers. */
function finish(result: { readonly results: readonly WireResult[] } | { readonly error: string }): never {
  if (!finished) {
    finished = true;
    let text: string;
    try {
      text = stringify(result);
    } catch (error) {
      text = stringify({ error: message(error) });
    }
    writeSigned(sign, text);
  }
  return reallyExit.call(process, "error" in result ? 1 : 0);
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function column(wire: WireColumn): Column {
  if ("text" in wire) return wire.text;
  if ("int" in wire) return BigInt64Array.from(wire.int, (v) => BigInt(v));
  return Uint8Array.from(wire.bool);
}

/** Runs `fn` over the call's batch; what it returns must be a list of violations. */
function runCall(fn: (batch: Batch, params: object) => unknown, call: WireCall, params: object): WireResult {
  const cols: Record<string, Column> = {};
  for (const [name, wire] of Object.entries(call.cols)) cols[name] = column(wire);
  const valid: Record<string, Uint8Array> = {};
  for (const [name, bits] of Object.entries(call.valid)) valid[name] = Uint8Array.from(bits);
  try {
    const found = fn({ length: call.length, cols, valid }, params);
    if (!isArray(found)) return { threw: "it did not return a list of violations" };
    const violations: Violation[] = [];
    for (const v of found as { row?: unknown; message?: unknown }[]) {
      const row = v?.row;
      if (typeof row !== "number" || !Number.isInteger(row) || row < 0 || row >= call.length) {
        return { threw: `it returned a violation whose row ${String(row)} is not a row of the batch (0 to ${call.length - 1})` };
      }
      violations.push({ row, message: String(v.message) });
    }
    return { violations };
  } catch (error) {
    return { threw: message(error) };
  }
}

process.on("uncaughtException", (error) => finish({ error: message(error) }));
process.on("unhandledRejection", (error) => finish({ error: message(error) }));

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { key: unknown; bundle: string; calls: readonly WireCall[]; params: object };
// The result's signer, keyed now: no module code has loaded yet.
sign = keyed(request.key);
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (context.parentURL?.startsWith("data:") === true) throw new Error(`the logic bundle imports ${stringify(specifier)}`);
    return nextResolve(specifier, context);
  },
});
freezeExit();
sealGlobals();
let exports: Record<string, unknown>;
try {
  exports = (await import(`data:text/javascript;charset=utf-8,${encodeURIComponent(request.bundle)}`)) as Record<string, unknown>;
} catch (error) {
  finish({ error: message(error) });
}
const results = request.calls.map((call): WireResult => {
  const fn = exports[call.function];
  return typeof fn === "function" ? runCall(fn as (batch: Batch, params: object) => unknown, call, request.params) : "missing";
});
finish({ results });
