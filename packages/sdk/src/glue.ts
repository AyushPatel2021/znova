// The generated end of a logic bundle (decisions 4 "Module authoring"): one exported batch function per
// section entry of the module's model files, named as the manifest names it (`behaviour.ts`
// `functionName`), each a call into `@znova/sdk/records` with the entry's function and the shape of
// what it reads, resolved against the compiled manifests the module can see.
//
//   const __znS = __znRecords.frozenJson("[{\"lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}}}},{\"k\":\"money\"}]");
//   const __znE0 = __znRuntime.entry("sales:order", "computes", "total", "get");
//   export function sales$order$compute$total(batch, params) {
//     return __znRecords.compute((r) => __znE0.get(r), "total", __znS[1], __znS[0], batch);
//   }
//
// Each entry is resolved once, at the bundle's top level, after every model file ran (#950): a file that keeps
// a definition other than the one the build recorded fails the bundle's one evaluation, which the build makes
// with the same lines (`glueStandIn`, ZN-M040), never the first record that reaches the entry at run time.
//
// The text is built here from checked data only (names matched against the grammars, everything else
// through JSON.stringify), so module code never shapes what the glue does. Module code shares the
// bundle's scope but may name nothing starting with `__zn` (ZN-M135, `shadow-parse.ts`) nor bind a global
// of the runtime (ZN-M136), and `__znS` is parsed from JSON text (a `__proto__` key stays a key) and frozen
// all the way down as it is made (`records.ts` `frozenJson`), so neither can it change it later.

import { type BehaviourJson, type EntryJson, functionName } from "./behaviour.ts";
import { CODES, DefinitionError } from "./errors.ts";
import { isSystemColumnName, SYSTEM_COLUMN_CLASSES } from "./fields.ts";
import { formulaPaths, hasCurrencyCut, type ManifestFormulaJson } from "./formula.ts";
import type { FieldJson, ManifestJson } from "./manifest.ts";
import type { Col, FormulaMoney, Shape } from "./records.ts";

/** The fields of every model one module can see, by model id: its own, and its direct dependencies'. */
export type Visible = ReadonlyMap<string, ReadonlyMap<string, FieldJson>>;

/** What `manifest` (the module's) and `depends` (its direct dependencies' manifests) let it see. */
export function visibleFields(manifest: ManifestJson, depends: readonly ManifestJson[]): Visible {
  const out = new Map<string, Map<string, FieldJson>>();
  const add = (model: string, fields: readonly FieldJson[]): void => {
    const known = out.get(model) ?? new Map<string, FieldJson>();
    for (const field of fields) known.set(field.name, field);
    out.set(model, known);
  };
  for (const m of [...depends, manifest]) {
    for (const model of m.models ?? []) add(model.id, model.fields);
    for (const ext of m.extensions ?? []) add(ext.target, ext.fields);
  }
  return out;
}

const fail = (reason: string, fix?: string): DefinitionError => new DefinitionError(reason, fix, CODES.paths);

function field(visible: Visible, model: string, name: string, path: string): FieldJson {
  const found = visible.get(model)?.get(name);
  if (found === undefined) {
    const known = [...(visible.get(model)?.keys() ?? [])];
    throw fail(`${path}: ${model} has no field ${name} this module can see`, known.length > 0 ? `use one of ${known.join(", ")}` : `add ${model.slice(0, model.indexOf(":"))} to depends`);
  }
  if (found.type.kind === "file") throw fail(`${path}: ${model}.${name} is a file, which logic never receives`);
  return found;
}

function colOf(f: FieldJson, sub?: Shape, writes = false, absent?: readonly string[]): Col {
  const type = f.type;
  const target = "target" in type ? type.target : undefined;
  const col: { k: Col["k"]; s?: Shape; w?: true; t?: string; inv?: string; a?: readonly string[] } = { k: type.kind as Col["k"] };
  if (sub !== undefined) col.s = sub;
  if (absent !== undefined && absent.length > 0) col.a = absent;
  if (writes) {
    if (f.compute === undefined) col.w = true;
    if (target !== undefined) col.t = target;
    if (type.kind === "children") col.inv = type.inverse;
  }
  return col;
}

/**
 * The shape of `paths` on `model`: each path's fields with their kinds, relations nesting, and on each
 * relation the target's fields the module sees that the paths leave out (`Col.a`: reading one throws).
 */
export function shapeOf(visible: Visible, model: string, paths: readonly string[], what: string): Shape {
  const tree = new Map<string, string[]>();
  for (const path of paths) {
    const [head = "", ...rest] = path.split(".");
    if (head === "id" && rest.length === 0) continue;
    const list = tree.get(head) ?? [];
    if (rest.length > 0) list.push(rest.join("."));
    tree.set(head, list);
  }
  const shape: Record<string, Col> = {};
  for (const [name, rest] of tree) {
    // A system column is no field of the manifest: the server loads it, a datetime as epoch
    // milliseconds, the others (ids and `version`) as `bigint`.
    if (isSystemColumnName(name) && rest.length === 0) {
      shape[name] = { k: SYSTEM_COLUMN_CLASSES[name] === "datetime" ? "datetime" : "int" };
      continue;
    }
    const f = field(visible, model, name, `${what} uses ${name}`);
    const type = f.type;
    const target = type.kind === "ref" || type.kind === "ref_many" || type.kind === "children" ? type.target : undefined;
    if (rest.length === 0) {
      shape[name] = target === undefined ? colOf(f) : colOf(f, undefined, false, absentFrom(visible, target, {}));
    } else if (target !== undefined) {
      const sub = shapeOf(visible, target, rest, `${what} (through ${name})`);
      shape[name] = colOf(f, sub, false, absentFrom(visible, target, sub));
    } else {
      throw fail(`${what} uses ${name}.${rest[0] ?? ""}, but ${model}.${name} is a ${type.kind}, not a relation`);
    }
  }
  return shape;
}

/** The fields an action may write on `model` (its own fields), with their kinds and flags. */
function writable(visible: Visible, model: string): Shape {
  const shape: Record<string, Col> = {};
  for (const f of visible.get(model)?.values() ?? []) {
    // A file is named only to be refused: logic never receives one.
    shape[f.name] = f.type.kind === "file" ? { k: "file" } : colOf(f, undefined, true);
  }
  return shape;
}

/** The constraint message of a logic check, from the template. */
function message(manifest: ManifestJson, model: string, name: string): string {
  const found = manifest.models?.find((m) => m.id === model)?.constraints?.find((c) => c.name === name);
  if (found === undefined) throw new DefinitionError(`the template has no check ${name} on ${model}`, undefined, CODES.evaluation);
  return found.message;
}

const SECTION: Readonly<Record<EntryJson["kind"], string>> = { compute: "computes", formula: "computes", default: "defaults", check: "checks", action: "actions", suggest: "suggest" };

/**
 * The glue of `behaviour` for module `manifest` (its template), its fields resolved through `visible`;
 * empty when the module has no entries.
 */
export function glue(manifest: ManifestJson, behaviour: BehaviourJson, visible: Visible, currency: readonly CurrencyFields[] = [], unique: UniqueFields = NO_KEYS): string {
  if (behaviour.entries.length === 0) return "";
  const data: unknown[] = [];
  const at = (value: unknown): number => {
    data.push(value);
    return data.length - 1;
  };
  const fns: string[] = [];
  for (const [index, entry] of behaviour.entries.entries()) {
    const fn = functionName(entry);
    const model = JSON.stringify(entry.model);
    const name = JSON.stringify(entry.name);
    const what = `${SECTION[entry.kind]}.${entry.name} of ${entry.model}`;
    const e = entryName(index);
    switch (entry.kind) {
      case "compute": {
        const out = at(colOf(field(visible, entry.model, entry.name, what)));
        const shape = shapeOf(visible, entry.model, entry.uses, what);
        const [s, a] = [at(shape), at(absentFrom(visible, entry.model, shape))];
        fns.push(`export function ${fn}(batch) {\n  return __znRecords.compute((r) => ${e}.get(r), ${name}, __znS[${out}], __znS[${s}], batch, __znS[${a}]);\n}`);
        break;
      }
      case "formula": {
        const target = field(visible, entry.model, entry.name, what);
        const out = at(colOf(target));
        const reads = currencyReads(visible, entry.model, target, entry.formula, currency, what);
        const shape = at(shapeOf(visible, entry.model, [...formulaPaths(entry.formula), ...reads.paths], what));
        const ast = at(entry.formula);
        const money = reads.money === undefined ? "" : `, __znS[${at(reads.money)}]`;
        fns.push(`export function ${fn}(batch) {\n  return __znRecords.formula(__znS[${ast}], ${name}, __znS[${out}], __znS[${shape}], batch, __znDecimal${money});\n}`);
        break;
      }
      case "default": {
        const out = at(colOf(field(visible, entry.model, entry.name, what)));
        fns.push(`export function ${fn}(batch, params) {\n  return __znRecords.defaults((c) => ${e}.get(c), ${name}, __znS[${out}], batch, params);\n}`);
        break;
      }
      case "check": {
        const shape = shapeOf(visible, entry.model, entry.uses, what);
        const [s, a] = [at(shape), at(absentFrom(visible, entry.model, shape))];
        const text = JSON.stringify(message(manifest, entry.model, entry.name));
        const pointer = entry.field === undefined ? "undefined" : JSON.stringify(entry.field);
        const call = entry.batch ? `__znRecords.checkBatch((rs, c) => ${e}.batch(rs, c)` : `__znRecords.check((r, c) => ${e}.test(r, c)`;
        fns.push(`export function ${fn}(batch, params) {\n  return ${call}, ${text}, ${pointer}, __znS[${s}], batch, params, __znS[${a}]);\n}`);
        break;
      }
      case "action": {
        const reads = at(shapeOf(visible, entry.model, entry.uses, what));
        const fields = at(writable(visible, entry.model));
        const run = entry.batch ? `(rs, c) => ${e}.batch(rs, c)` : `(r, c) => ${e}.run(r, c)`;
        // What the action declares besides its reads, as one frozen object holding only the declared keys (`records.ts` `ActionOptions`).
        // `unique` is the model's, not declared: the fields the action may set whose writes keep their order.
        const keyed = (unique.get(entry.model) ?? []).filter((name) => entry.writes === undefined || entry.writes.includes(name));
        const declared = { ...(entry.writes === undefined ? {} : { writes: entry.writes }), ...(entry.sends === undefined ? {} : { sends: entry.sends }), ...(entry.targets === undefined ? {} : { targets: entry.targets }), ...(keyed.length === 0 ? {} : { unique: keyed }) };
        const options = Object.keys(declared).length === 0 ? "" : `, __znS[${at(declared)}]`;
        fns.push(`export function ${fn}(batch, params) {\n  return __znRecords.action(${run}, ${String(entry.batch)}, ${model}, __znS[${reads}], __znS[${fields}], batch, params${options});\n}`);
        break;
      }
      case "suggest": {
        const shape = shapeOf(visible, entry.model, entry.uses, what);
        const [s, a] = [at(shape), at(absentFrom(visible, entry.model, shape))];
        fns.push(`export function ${fn}(batch) {\n  return __znRecords.suggest((r) => ${e}.get(r), __znS[${s}], batch, __znS[${a}]);\n}`);
        break;
      }
    }
  }
  return `const __znS = __znRecords.frozenJson(${JSON.stringify(JSON.stringify(data))});\n${resolved(behaviour.entries)}${fns.join("\n")}\n`;
}


/**
 * The glue's exported names with empty bodies that name the same holders, so the evaluated bundle has
 * the real glue's exports and preludes; `glue.ts` writes the bodies in the parent. Its entries are resolved
 * with the real glue's lines, so the build's one evaluation of the bundle refuses what a run would (#950).
 */
export function glueStandIn(entries: readonly EntryJson[]): string {
  if (entries.length === 0) return "";
  const fns = entries.map((e) => `export function ${functionName(e)}() { return ${e.kind === "formula" ? "__znDecimal" : "__znRecords"}; }`);
  return `const __znS = [];\n${resolved(entries)}${fns.join("\n")}\n`;
}

/** The fields of `model` the module sees that `shape` leaves out: reading one in a record throws ZN-M052. */
function absentFrom(visible: Visible, model: string, shape: Shape): string[] {
  return [...(visible.get(model)?.keys() ?? [])].filter((name) => !Object.hasOwn(shape, name)).sort();
}

// ── A cut to the currency (decisions 7.20 part 5) ──

/** The model that declares the currency capability, and its decimals field. */
export interface CurrencyFields {
  readonly model: string;
  readonly decimals: string;
}

/**
 * Every model among `manifests` (a module's and its direct dependencies') that declares the currency capability:
 * exactly one resolves a cut to the currency; none, or two (which zn check refuses, ZN-E474), refuse it.
 */
export function currencyOf(manifests: readonly ManifestJson[]): readonly CurrencyFields[] {
  const found: CurrencyFields[] = [];
  for (const m of manifests) {
    for (const model of m.models ?? []) {
      const capability = model.capabilities?.currency;
      if (capability !== undefined && !found.some((f) => f.model === model.id)) found.push({ model: model.id, decimals: capability.decimals });
    }
  }
  return found;
}

/**
 * The path a formula's cut to the currency reads its decimals through (`<currency ref>.<decimals field>`): the
 * money field's currency reference, which must point at the model that declares the currency capability.
 */
export function decimalsPath(visible: Visible, model: string, target: FieldJson, holders: readonly CurrencyFields[], what: string): string {
  if (target.type.kind !== "money") throw new DefinitionError(`${what} cuts to the currency's decimals, but ${target.name} is a ${target.type.kind}, not money`, "cut to a number of digits, or compute a money field", CODES.authoring);
  const [currency, second] = holders;
  if (currency === undefined) throw new DefinitionError(`${what} cuts to the currency's decimals, but no model this module sees declares the currency capability`, "depend on the module that holds the currency model", CODES.currencyRef);
  if (second !== undefined) {
    throw new DefinitionError(`${what} cuts to the currency's decimals, but more than one model declares the currency capability: ${holders.map((h) => h.model).join(", ")}`, "keep the currency capability on one model (zn check refuses two, ZN-E474)", CODES.currencyRef);
  }
  const ref = target.type.currency;
  const refField = visible.get(model)?.get(ref);
  if (refField?.type.kind !== "ref" || refField.type.target !== currency.model) {
    throw new DefinitionError(`${what} cuts to the currency's decimals, but ${model}.${ref} is not a reference to ${currency.model}`, `make ${ref} a required reference to ${currency.model}`, CODES.currencyRef);
  }
  return `${ref}.${currency.decimals}`;
}

/**
 * `manifest` with what the currencies of each formula need added to its `depends` (`currencyReads`; decisions 7.20
 * part 5), after the formula's own paths: a currency change on the record or on a summed row recomputes the field,
 * and the batch read loads what the check and the cut read. A path already in the list stays where it is. The
 * manifest itself when no formula can need any.
 */
export function withCurrencyDepends(manifest: ManifestJson, depends: readonly ManifestJson[]): ManifestJson {
  if (!mayReadCurrency(manifest)) return manifest;
  const visible = visibleFields(manifest, depends);
  const currency = currencyOf([...depends, manifest]);
  const derived = (model: string, fields: readonly FieldJson[]): FieldJson[] =>
    fields.map((f) => {
      const compute = f.compute;
      if (compute?.formula === undefined) return f;
      const { paths } = currencyReads(visible, model, f, compute.formula, currency, `computes.${f.name} of ${model}`);
      const added = paths.filter((path) => !compute.depends.includes(path));
      return added.length === 0 ? f : { ...f, compute: { ...compute, depends: [...compute.depends, ...added] } };
    });
  return {
    ...manifest,
    ...(manifest.models === undefined ? {} : { models: manifest.models.map((m) => ({ ...m, fields: derived(m.id, m.fields) })) }),
    ...(manifest.extensions === undefined ? {} : { extensions: manifest.extensions.map((e) => ({ ...e, fields: derived(e.target, e.fields) })) }),
  };
}

/**
 * Whether a formula of `manifest`'s models or extensions may read a currency: it cuts to one, or it is stored and
 * sums a relation, whose rows' model may live in a dependency. Only then does the build read the dependencies.
 */
export function mayReadCurrency(manifest: ManifestJson): boolean {
  const may = (fields: readonly FieldJson[]): boolean =>
    fields.some((f) => f.compute?.formula !== undefined && (hasCurrencyCut(f.compute.formula) || (f.compute.store === true && sumsOf(f.compute.formula).length > 0)));
  return (manifest.models ?? []).some((m) => may(m.fields)) || (manifest.extensions ?? []).some((e) => may(e.fields));
}

// ── Entries resolved once | #950 ──

/** The function of each entry kind the glue calls: a check's and an action's depend on `batch`. */
function callOf(entry: EntryJson): string | undefined {
  switch (entry.kind) {
    case "formula":
      return undefined;
    case "check":
      return entry.batch ? "batch" : "test";
    case "action":
      return entry.batch ? "batch" : "run";
    case "compute":
    case "default":
    case "suggest":
      return "get";
    default: {
      // A new entry kind fails the type check here until it says which function the glue calls.
      const unknown: never = entry;
      throw new DefinitionError(`the glue has no call for entry ${JSON.stringify(unknown)}`, undefined, CODES.evaluation);
    }
  }
}

/** The bundle binding of the entry at `index` of the behaviour; module code names nothing starting with `__zn` (ZN-M135). */
function entryName(index: number): string {
  return `__znE${String(index)}`;
}

/** One top-level line per entry the glue calls into (a formula calls none), resolving it once (`runtime.ts` `entry`). */
function resolved(entries: readonly EntryJson[]): string {
  let out = "";
  for (const [index, entry] of entries.entries()) {
    const call = callOf(entry);
    if (call === undefined) continue;
    const args = [entry.model, SECTION[entry.kind], entry.name, call].map((a) => JSON.stringify(a)).join(", ");
    out += `const ${entryName(index)} = __znRuntime.entry(${args});\n`;
  }
  return out;
}

// ── Fields of unique keys | #980 ──

/** The fields that are part of a unique key, by model id, each list sorted. */
export type UniqueFields = ReadonlyMap<string, readonly string[]>;

const NO_KEYS: UniqueFields = new Map();

/**
 * The fields of every model of `manifests` (a module's and its direct dependencies') that a `unique` constraint
 * holds: an action's writes of one keep their place among its other writes (`records.ts` `Recorder`).
 */
export function uniqueFields(manifests: readonly ManifestJson[]): UniqueFields {
  const out = new Map<string, readonly string[]>();
  for (const m of manifests) {
    for (const model of m.models ?? []) {
      const names = new Set((model.constraints ?? []).flatMap((c) => (c.kind === "unique" ? c.fields : [])));
      if (names.size > 0) out.set(model.id, [...names].sort());
    }
  }
  return out;
}

// ── A sum of money in more than one currency (decisions 7.20 part 5 "Mixing, at run time") | #996 ──

/** What a formula reads of currencies besides its own operands: the paths, and the evaluator's context (`records.ts`). */
export interface CurrencyReads {
  readonly paths: readonly string[];
  readonly money?: FormulaMoney;
}

/**
 * What formula `ast` of field `target` on `model` reads of currencies. A stored one into money or a decimal: for each
 * sum whose term reads a money field of its rows, that field's currency on the rows (`lines.currency`), in the order
 * the sums are read, then, into money, the target's own currency. A cut to the currency: the decimals, last. zn check
 * derives the same list (ZN-E230) and refuses what one currency per relation cannot say (ZN-E472).
 */
export function currencyReads(visible: Visible, model: string, target: FieldJson, ast: ManifestFormulaJson, holders: readonly CurrencyFields[], what: string): CurrencyReads {
  const paths: string[] = [];
  const terms: Record<string, string> = {};
  const money: string[] = [];
  const into = target.type.kind === "money" || target.type.kind === "decimal" ? target.type.kind : undefined;
  if (into !== undefined && target.compute?.store === true) {
    for (const sum of sumsOf(ast)) {
      const rows = visible.get(relationTarget(visible, model, sum.path) ?? "");
      for (const name of ownFields(sum.of)) {
        const type = rows?.get(name)?.type;
        if (type?.kind !== "money") continue;
        if (!money.includes(`${sum.path}.${name}`)) money.push(`${sum.path}.${name}`);
        if (Object.hasOwn(terms, sum.path)) continue;
        terms[sum.path] = type.currency;
        paths.push(`${sum.path}.${type.currency}`);
      }
    }
  }
  const mixes = money.length > 0;
  const own = mixes && target.type.kind === "money" ? target.type.currency : undefined;
  if (own !== undefined) paths.push(own);
  const decimals = hasCurrencyCut(ast) ? decimalsPath(visible, model, target, holders, what) : undefined;
  if (decimals !== undefined) paths.push(decimals);
  if (!mixes && decimals === undefined) return { paths };
  const context: FormulaMoney = {
    ...(decimals === undefined ? {} : { decimals }),
    ...(own === undefined ? {} : { currency: own }),
    ...(mixes && into !== undefined ? { terms, money, into } : {}),
  };
  return { paths, money: context };
}

/** The sums of `ast` over its own record's relations, in reading order: money inside a sum in a sum is refused (ZN-E472). */
function sumsOf(ast: ManifestFormulaJson): Extract<ManifestFormulaJson, { readonly op: "sum" }>[] {
  if ("field" in ast || "value" in ast) return [];
  return ast.op === "sum" ? [ast] : ast.args.flatMap(sumsOf);
}

/** The fields term `ast` reads on its own row, in reading order: none through a reference, none of an inner sum. */
function ownFields(ast: ManifestFormulaJson): string[] {
  if ("field" in ast) return ast.field.includes(".") ? [] : [ast.field];
  if ("value" in ast || ast.op === "sum") return [];
  return ast.args.flatMap(ownFields);
}

/** The model relation `path` of `model` leads to, or undefined when the module does not see it (`shapeOf` refuses it). */
function relationTarget(visible: Visible, model: string, path: string): string | undefined {
  let at: string | undefined = model;
  for (const step of path.split(".")) {
    const type: FieldJson["type"] | undefined = at === undefined ? undefined : visible.get(at)?.get(step)?.type;
    at = type !== undefined && "target" in type ? type.target : undefined;
  }
  return at;
}
