// What a module's model files declare beyond the manifest: the per-record functions of each section and
// the paths they use. The sandbox reports it as data next to the manifest template; the parent checks it
// (`readBehaviour`, untrusted like the template) and generates the bundle glue from it (`glue.ts`).
// Module code never shapes the glue's text, only these checked values.

import { CODES, DefinitionError, MODEL_ID, SNAKE } from "./errors.ts";
import { CURRENCY_SCALE, type ManifestFormulaJson, type FormulaScale, MAX_FORMULA_SCALE, ROUNDINGS } from "./formula.ts";
import type { Rounding } from "./decimal.ts";
import { isTarget, type Target } from "./targets.ts";

/** One per-record function of a section, and how the glue calls it. */
export type EntryJson =
  /** `computes.<field>` with `get`: one value per record. */
  | { readonly kind: "compute"; readonly model: string; readonly name: string; readonly uses: readonly string[] }
  /** `computes.<field>` with `formula`: evaluated by the bundle's runtime, no module code. */
  | { readonly kind: "formula"; readonly model: string; readonly name: string; readonly formula: ManifestFormulaJson }
  /** `defaults.<field>`: a value for each new record. */
  | { readonly kind: "default"; readonly model: string; readonly name: string }
  /** `checks.<name>` with `test` (per record) or `batch` (the rows together). */
  | { readonly kind: "check"; readonly model: string; readonly name: string; readonly uses: readonly string[]; readonly batch: boolean; readonly field?: string }
  /**
   * `actions.<name>` with `run` (per record) or `batch` (the records together); `targets` only when the
   * manifest declares them (left out: `["current"]`, decisions 4.5), the only targets `ctx.open` may name.
   */
  | { readonly kind: "action"; readonly model: string; readonly name: string; readonly uses: readonly string[]; readonly batch: boolean; readonly writes?: readonly string[]; readonly sends?: readonly string[]; readonly targets?: readonly Target[] }
  /** `suggest.<field>`: proposals while a form is edited (held for the frontend; exported only). */
  | { readonly kind: "suggest"; readonly model: string; readonly name: string; readonly uses: readonly string[] };

export interface BehaviourJson {
  readonly entries: readonly EntryJson[];
}

export const EMPTY_BEHAVIOUR: BehaviourJson = { entries: [] };

const KINDS = new Set(["compute", "formula", "default", "check", "action", "suggest"]);
const PATH = /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$/;
const FORMULA_OPS = new Set(["add", "sub", "mul", "div", "round", "sum"]);
const DECIMAL = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$/;

/** The section a kind belongs to, as the generated function names say it. */
export function section(kind: EntryJson["kind"]): string {
  return kind === "formula" ? "compute" : kind;
}

/**
 * The exported batch function behind one entry: `<module>$<entity>$<section>$<name>` of the model the
 * entry is on (`sales$order$compute$total`, `contacts$contact$compute$credit_used` for an extension).
 */
export function functionName(entry: { readonly kind: EntryJson["kind"]; readonly model: string; readonly name: string }): string {
  return `${entry.model.replace(":", "$")}$${section(entry.kind)}$${entry.name}`;
}

/** Check what the sandbox reported (untrusted): only these shapes, names and paths. */
export function readBehaviour(value: unknown): BehaviourJson {
  const bad = (why: string): never => {
    throw new DefinitionError(`the sandbox reported malformed behaviour: ${why}`, "a definition changed what the build reports; remove the code that does it", CODES.evaluation);
  };
  if (value === undefined) return EMPTY_BEHAVIOUR;
  const root = typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : bad("not an object");
  if (Object.keys(root).some((k) => k !== "entries")) bad("unknown keys");
  const entries = Array.isArray(root["entries"]) ? (root["entries"] as unknown[]) : bad("entries is not a list");
  const seen = new Set<string>();
  const checked = entries.map((raw, i): EntryJson => {
    const at = `entries/${i}`;
    const e = typeof raw === "object" && raw !== null && !Array.isArray(raw) ? (raw as Record<string, unknown>) : bad(`${at} is not an object`);
    const kind = typeof e["kind"] === "string" && KINDS.has(e["kind"]) ? (e["kind"] as EntryJson["kind"]) : bad(`${at}.kind`);
    const model = typeof e["model"] === "string" && MODEL_ID.test(e["model"]) ? e["model"] : bad(`${at}.model`);
    const name = typeof e["name"] === "string" && SNAKE.test(e["name"]) ? e["name"] : bad(`${at}.name`);
    const key = `${model} ${section(kind)} ${name}`;
    if (seen.has(key)) bad(`${at} repeats ${key}`);
    seen.add(key);
    const uses = (): string[] => {
      const list = Array.isArray(e["uses"]) ? (e["uses"] as unknown[]) : bad(`${at}.uses`);
      return list.map((p, j) => (typeof p === "string" && PATH.test(p) ? p : bad(`${at}.uses/${j}`)));
    };
    const flag = (): boolean => (typeof e["batch"] === "boolean" ? e["batch"] : bad(`${at}.batch`));
    const allowed = (keys: readonly string[]): void => {
      for (const k of Object.keys(e)) if (!["kind", "model", "name", ...keys].includes(k)) bad(`${at} has unknown key ${k}`);
    };
    switch (kind) {
      case "compute":
      case "suggest":
        allowed(["uses"]);
        return { kind, model, name, uses: uses() };
      case "formula":
        allowed(["formula"]);
        return { kind, model, name, formula: readFormula(e["formula"], `${at}.formula`, bad) };
      case "default":
        allowed([]);
        return { kind, model, name };
      case "check": {
        allowed(["uses", "batch", "field"]);
        const field = e["field"];
        if (field !== undefined && (typeof field !== "string" || !SNAKE.test(field))) bad(`${at}.field`);
        return { kind, model, name, uses: uses(), batch: flag(), ...(typeof field === "string" ? { field } : {}) };
      }
      case "action": {
        allowed(["uses", "batch", "writes", "sends", "targets"]);
        const names = (key: "writes" | "sends", pattern: RegExp): readonly string[] | undefined => {
          const raw = e[key];
          if (raw === undefined) return undefined;
          const list = Array.isArray(raw) ? (raw as unknown[]) : bad(`${at}.${key}`);
          return list.map((w, j) => (typeof w === "string" && pattern.test(w) ? w : bad(`${at}.${key}/${j}`)));
        };
        const writes = names("writes", SNAKE);
        const sends = names("sends", MODEL_ID);
        const targets = targetsOf(e["targets"], `${at}.targets`, bad);
        return { kind, model, name, uses: uses(), batch: flag(), ...(writes === undefined ? {} : { writes }), ...(sends === undefined ? {} : { sends }), ...(targets === undefined ? {} : { targets }) };
      }
    }
  });
  return { entries: checked };
}

/** A formula expression, checked node by node (depth capped). */
export function readFormula(value: unknown, at: string, bad: (why: string) => never, depth = 0): ManifestFormulaJson {
  if (depth > 64) bad(`${at} nests too deeply`);
  const node = typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : bad(`${at} is not an object`);
  const keys = Object.keys(node).sort().join(",");
  if (keys === "field") return { field: typeof node["field"] === "string" && PATH.test(node["field"]) ? node["field"] : bad(`${at}.field`) };
  if (keys === "value") return { value: typeof node["value"] === "string" && DECIMAL.test(node["value"]) ? node["value"] : bad(`${at}.value`) };
  const op = typeof node["op"] === "string" && FORMULA_OPS.has(node["op"]) ? node["op"] : bad(`${at}.op`);
  const scale = (): FormulaScale =>
    node["scale"] === CURRENCY_SCALE ? CURRENCY_SCALE : Number.isSafeInteger(node["scale"]) && (node["scale"] as number) >= 0 && (node["scale"] as number) <= MAX_FORMULA_SCALE ? (node["scale"] as number) : bad(`${at}.scale`);
  // A mode is written only when it is not the default (`formula.ts`), so `half_up` here is malformed too.
  const mode = (): { readonly mode?: Rounding } => {
    if (node["mode"] === undefined) return {};
    const m = node["mode"];
    return typeof m === "string" && m !== "half_up" && ROUNDINGS.includes(m as Rounding) ? { mode: m as Rounding } : bad(`${at}.mode`);
  };
  const args = (n: number): ManifestFormulaJson[] => {
    const list = Array.isArray(node["args"]) && node["args"].length === n ? (node["args"] as unknown[]) : bad(`${at}.args`);
    return list.map((a, i) => readFormula(a, `${at}.args/${i}`, bad, depth + 1));
  };
  const [a, b] = op === "round" || op === "sum" ? [] : args(2);
  switch (op) {
    case "add":
    case "sub":
      if (keys !== "args,op") bad(`${at} keys`);
      return { op, args: [a as ManifestFormulaJson, b as ManifestFormulaJson] };
    case "mul":
      if (keys !== "args,op" && keys !== "args,op,scale" && keys !== "args,mode,op,scale") bad(`${at} keys`);
      return node["scale"] === undefined ? { op, args: [a as ManifestFormulaJson, b as ManifestFormulaJson] } : { op, args: [a as ManifestFormulaJson, b as ManifestFormulaJson], scale: scale(), ...mode() };
    case "div":
      if (keys !== "args,op,scale" && keys !== "args,mode,op,scale") bad(`${at} keys`);
      return { op, args: [a as ManifestFormulaJson, b as ManifestFormulaJson], scale: scale(), ...mode() };
    case "round": {
      if (keys !== "args,op,scale" && keys !== "args,mode,op,scale") bad(`${at} keys`);
      const [x] = args(1);
      return { op, args: [x as ManifestFormulaJson], scale: scale(), ...mode() };
    }
    default: {
      if (keys !== "of,op,path") bad(`${at} keys`);
      const path = typeof node["path"] === "string" && PATH.test(node["path"]) ? node["path"] : bad(`${at}.path`);
      return { op: "sum", path, of: readFormula(node["of"], `${at}.of`, bad, depth + 1) };
    }
  }
}

// ── Action targets in the glue | #919 ──

/** An action entry's `targets`, as `actionsOf` writes them (decisions 4.5): a non-empty list of target names, each once. */
function targetsOf(raw: unknown, at: string, bad: (why: string) => never): readonly Target[] | undefined {
  if (raw === undefined) return undefined;
  const list = Array.isArray(raw) && raw.length > 0 ? (raw as unknown[]) : bad(at);
  const out: Target[] = [];
  for (const [j, t] of list.entries()) {
    if (!isTarget(t) || out.includes(t)) bad(`${at}/${j}`);
    out.push(t);
  }
  return out;
}
