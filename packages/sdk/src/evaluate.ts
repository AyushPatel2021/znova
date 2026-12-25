// The sandbox process: evaluates one module folder's definitions and returns the manifest template.
// Started only by `sandbox.ts`, under Node's permission model (read access to a private copy of the module
// folder and to the SDK sources, nothing else: no writes, child processes, workers, addons or network),
// with an empty environment and a capped address space. Reads `{"dir", "hashes", "key"}` on stdin and
// writes exactly one result to file descriptor 3, then exits at once: the HMAC-SHA256 of the JSON (hex,
// keyed with `key`), a line break, then the JSON, `{"template", "behaviour", "logic"?, "generators"?}` or `{"error"}`. Once the definitions are loaded, the module's `lib/`, authored model files and `logic/*.ts`
// files, less those `module.ts` disables, are bundled with a stand-in of the generated glue (the same
// exported names; the parent writes the real glue, which needs the dependencies' manifests) and
// evaluated (`bundle.ts`), so the report says what the bundle exports.
//
// Definition code CAN reach fd 3 on older Nodes (rev40i: `new process.stdout.constructor({ fd: 3 })`
// opens it on 26.8.2, with no `fs` and no binding; `sandbox.ts` refuses such a Node), so the result is
// authenticated too: the parent sends a fresh random key on stdin, read here before any definition
// loads. The Hmac object itself is made then (`keyed`): the hex key decoded by hand into a Uint8Array
// of its own (never the shared Buffer pool, which module code can read), turned into a secret
// KeyObject, the bytes zeroed. After that only the Hmac's `update` and `digest`, taken from it before
// any definition loads, are called (rev40j: an Hmac built in `finish` ran `Buffer.from(key)` into the
// pool and assigned `_options` through stream prototypes module code had hooked). `finish` writes the
// HMAC of the result. The
// parent accepts only a result whose HMAC it checks in constant time, with nothing before or after it
// (`sandbox.ts`), so a forged result, or bytes written beside the real one, are refused. Everything the
// result path needs is captured first (`writeSync`, `JSON.stringify`, the HMAC, the process's low-level
// exit), and `process.exit` and `process.reallyExit` are replaced by functions that refuse
// (`load.ts` `freezeExit`), so `finish` is the only way out and definitions cannot end the process
// early with a result of their own. They can still shape the CONTENT of the result (it is the module's
// own code, and `JSON.stringify` calls methods such as `toJSON`), so the parent treats the result as
// untrusted and re-checks it (`template.ts`).
// Recording rules relies on `--frozen-intrinsics` (built-in objects and prototypes frozen) plus
// `sealGlobals` (every other global and constructor prototype frozen, every global binding locked) and
// the built-ins `primordials.ts` captures first: no module code runs while a rule is recorded
// (`interpret.ts`), and none can change what the recorder or the loader's hooks (`hooks.ts`) call. Which
// files may give `today`, `always` or `never` another meaning was settled before this process started
// (`shadow.ts`, in the parent).

// First: the built-ins the recorder uses are captured before anything else of the sandbox runs.
import "./primordials.ts";

import { createHmac, createSecretKey } from "node:crypto";
import { writeSync } from "node:fs";
import process from "node:process";
import { setImmediate } from "node:timers";

import type { BehaviourJson } from "./behaviour.ts";
import { bundleLogic, type EvaluatedBundle, evaluateBundle } from "./bundle.ts";
import type { Authored } from "./define.ts";
import type { Generator } from "./generator.ts";
import { disabledNames } from "./disabled.ts";
import { emitTemplate, validateParts } from "./emit.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { glueStandIn } from "./glue.ts";
import { freezeExit, impure, loadModule, sealGlobals } from "./load.ts";
import type { CheckedFiles } from "./shadow.ts";
import { DEFINITION_LIMITS, setDefinitionLimits } from "./snapshot.ts";

const stringify = JSON.stringify;
const encode = TextEncoder.prototype.encode.bind(new TextEncoder());
const reallyExit = Reflect.get(process, "reallyExit") as (code: number) => never;
const { apply } = Reflect;
const RESULT_FD = 3;
const HEX = "0123456789abcdef";
const KEY_BYTES = 32;

/**
 * The run's signer, made before any definition loads: the HMAC-SHA256 under the 64-hex-digit `hex`,
 * decoded by hand into bytes of their own (no Buffer, so nothing lands in the shared pool), handed to
 * `createSecretKey` (which copies them) and zeroed. `undefined` for a malformed key: nothing is signed
 * and the parent refuses the run.
 */
function keyed(hex: unknown): ((text: string) => string) | undefined {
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
  // Called once, by `finish`, which runs its body once.
  return (text) => {
    apply(update, hmac, [text, "utf8"]);
    return apply(digest, hmac, ["hex"]) as string;
  };
}

export interface SandboxError {
  readonly reason: string;
  readonly fix?: string;
  readonly code?: string;
}

let finished = false;
/** Set from the request before any definition loads (`keyed`); `finish` only calls it. */
let sign: ((text: string) => string) | undefined;

/** Write the result synchronously, all of it, then leave without running exit handlers. */
function finish(result: { readonly template: unknown; readonly behaviour: BehaviourJson; readonly logic?: EvaluatedBundle; readonly generators?: readonly Generator[] } | { readonly error: SandboxError }): never {
  if (!finished) {
    finished = true;
    let text: string;
    try {
      text = stringify(result);
    } catch (error) {
      text = stringify({ error: describe(error) });
    }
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
  return reallyExit.call(process, "error" in result ? 1 : 0);
}

/** Any failure as data; an access the permission model refused is a purity violation (ZN-M034). */
function describe(error: unknown): SandboxError {
  const denied = error as { code?: unknown; permission?: unknown; resource?: unknown };
  const failure =
    denied.code === "ERR_ACCESS_DENIED"
      ? impure(`access to ${String(denied.permission ?? "a restricted API")}${denied.resource === undefined ? "" : ` (${String(denied.resource)})`}`)
      : error;
  if (failure instanceof DefinitionError) {
    return { reason: failure.reason, ...(failure.fix === undefined ? {} : { fix: failure.fix }), ...(failure.code === undefined ? {} : { code: failure.code }) };
  }
  const reason = failure instanceof Error ? `${failure.name}: ${failure.message}` : String(failure);
  return { reason: `evaluating the definitions failed: ${reason}`, code: CODES.evaluation };
}

process.on("uncaughtException", (error) => finish({ error: describe(error) }));
process.on("unhandledRejection", (error) => finish({ error: describe(error) }));

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { dir: string; hashes: Record<string, string>; unreadable: Record<string, { reason: string; fix: string }>; key: string; limits?: { depth?: unknown; nodes?: unknown } };
// The result's signer, keyed now: no definition has loaded yet.
sign = keyed(request.key);
// The build's limits on each definition (`sandbox.ts` `buildLimits`), set before any definition loads.
const limit = (asked: unknown, fallback: number): number => (typeof asked === "number" && Number.isSafeInteger(asked) && asked >= 1 ? asked : fallback);
setDefinitionLimits({ depth: limit(request.limits?.depth, DEFINITION_LIMITS.depth), nodes: limit(request.limits?.nodes, DEFINITION_LIMITS.nodes) });
// What the parent checked (`shadow.ts`): file to the SHA-256 of its bytes, read before any module code.
const checked: CheckedFiles = {
  hashes: new Map(Object.entries(request.hashes ?? {}).filter((e): e is [string, string] => typeof e[1] === "string")),
  unreadable: new Map(Object.entries(request.unreadable ?? {}).map(([file, why]) => [file, { reason: String(why.reason), fix: String(why.fix) }])),
};
freezeExit();
sealGlobals();
try {
  // The parent rebuilds the bundle from the files and the checked behaviour, and writes its own text
  // (`sandbox.ts`).
  const parts = await loadModule(request.dir, checked);
  validateParts(parts);
  const entries = [...parts.models, ...parts.extensions].flatMap((d) => (d as { readonly authored?: Authored }).authored?.entries ?? []);
  const behaviour: BehaviourJson = { entries };
  const bundle = bundleLogic(request.dir, disabledNames(parts.module.disabled, "logic"), {
    glue: glueStandIn(entries),
    disabledModels: disabledNames(parts.module.disabled, "models"),
  });
  const logic = bundle === undefined ? undefined : await evaluateBundle(bundle);
  // One turn of the event loop first, with the `setImmediate` imported before any definition loaded:
  // every promise callback definitions queued has run by then, and a rejection none handled (a frozen
  // definition they tried to change, rev40j) has reached `unhandledRejection`, which fails the run.
  await new Promise<void>((resolve) => {
    setImmediate(resolve);
  });
  const generators = parts.generators ?? [];
  finish({ template: emitTemplate(parts), behaviour, ...(logic === undefined ? {} : { logic }), ...(generators.length === 0 ? {} : { generators }) });
} catch (error) {
  finish({ error: describe(error) });
}

