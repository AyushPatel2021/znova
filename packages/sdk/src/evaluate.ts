// The sandbox process: evaluates one module folder's definitions and returns the manifest template.
// Started only by `sandbox.ts`, under Node's permission model (read access to a private copy of the module
// folder and to the SDK sources, nothing else: no writes, child processes, workers, addons or network),
// with an empty environment and a capped address space. Reads `{"dir"}` on stdin and writes exactly one
// JSON result, `{"template", "logic"?}` or `{"error"}`, to file descriptor 3, then exits at once. The
// module's `logic/*.ts` files, less those `module.ts` disables, are bundled and evaluated (`bundle.ts`)
// after `module.ts` and before the model definitions load.
//
// Everything the result path needs is captured before any definition loads: `writeSync`, `JSON.stringify`
// and the process's low-level exit. Definition code cannot reach fd 3 (no `fs`, no bindings) and cannot
// replace what was captured, so it cannot suppress or delay the result or write a second one. It can
// still shape the CONTENT of the result (it is the module's own code, and `JSON.stringify` calls methods
// such as `toJSON`; `--frozen-intrinsics` makes prototype tampering throw, but is not relied on), so the
// parent treats the result as untrusted and re-checks it (`template.ts`).

import { writeSync } from "node:fs";
import process from "node:process";

import { bundleLogic, type EvaluatedBundle, evaluateBundle } from "./bundle.ts";
import { disabledNames } from "./disabled.ts";
import { emitTemplate, validateParts } from "./emit.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { freezeExit, impure, loadModule, sealGlobals } from "./load.ts";

const stringify = JSON.stringify;
const encode = TextEncoder.prototype.encode.bind(new TextEncoder());
const reallyExit = Reflect.get(process, "reallyExit") as (code: number) => never;
const RESULT_FD = 3;

export interface SandboxError {
  readonly reason: string;
  readonly fix?: string;
  readonly code?: string;
}

let finished = false;

/** Write the result synchronously, all of it, then leave without running exit handlers. */
function finish(result: { readonly template: unknown; readonly logic?: EvaluatedBundle } | { readonly error: SandboxError }): never {
  if (!finished) {
    finished = true;
    let bytes: Uint8Array;
    try {
      bytes = encode(stringify(result));
    } catch (error) {
      bytes = encode(stringify({ error: describe(error) }));
    }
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
const request = JSON.parse(input) as { dir: string };
freezeExit();
sealGlobals();
try {
  // Logic is bundled once module.ts has said which logic files are disabled, before any model file
  // runs. The parent rebuilds the bundle from the files and writes its own text (`sandbox.ts`).
  let logic: EvaluatedBundle | undefined;
  const parts = await loadModule(request.dir, async (module) => {
    const bundle = bundleLogic(request.dir, disabledNames(module.disabled, "logic"));
    logic = bundle === undefined ? undefined : await evaluateBundle(bundle);
  });
  validateParts(parts);
  finish({ template: emitTemplate(parts), ...(logic === undefined ? {} : { logic }) });
} catch (error) {
  finish({ error: describe(error) });
}
