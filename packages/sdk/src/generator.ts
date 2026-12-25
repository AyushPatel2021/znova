// Volume generator definitions (decisions 7.26 part 5): declared recipes per model, for realistic, clearly fake
// data sets that speed tests and the measured reviews run on. `generators/<entity>.ts` in a module exports one
// `generator("<module>:<entity>", { fields, children, trashed })`; a module that extends a model refines or adds
// recipes with `extendGenerator(...)` in `generators/<module>_<entity>.ts`, the last module in install order winning
// per field, the way views are patched.
//
//   export const Orders = generator("sales:order", {
//     fields: {
//       customer: recipe.pick({ dist: "zipf" }),
//       state: recipe.enum({ draft: 3, confirmed: 5, cancelled: 1 }),
//       ordered_at: recipe.instant(-365, 0),
//     },
//     children: { lines: { min: 1, max: 20, dist: "normal" } },
//     trashed: 0.05,
//   });
//
// A field without a recipe gets its default, or null when optional; stored computes, function defaults, system
// fields and numbered fields are never given. Which fields exist and what each takes is checked by `zn check`
// against the registry (`ZN-E505`-`ZN-E509`); here, the shape of every recipe (`ZN-E505`) and of the definition
// (`ZN-E509`). Recipes are plain JSON, copied and sealed like every definition (`snapshot.ts`), so `zn-build` writes
// them to `dist/generators.json` as they are, after `readGenerators` checked again what the sandbox reported.

import { CODES, DefinitionError, requireModelId, requireSnake } from "./errors.ts";
import { BASIS, type Dist, DISTS } from "./generate-counter.ts";
import { basisPoints, checkRecipe, type RecipeFor, type RecipeJson } from "./generate-recipe.ts";
import type { FieldsOf, LooseModel, SpecOf } from "./rows.ts";
import { plainCopy, sealed } from "./snapshot.ts";

/** Most children one parent may be given: a count, never a cap on data (a parent's children span pages). */
export const MAX_CHILDREN = Number.MAX_SAFE_INTEGER;

/** How many children each parent gets, drawn per parent. */
export interface ChildrenRecipe {
  readonly min: number;
  readonly max: number;
  readonly dist?: Dist;
}

/** The fields of `F` a recipe may name: never `children` (counted in `children`) or `file`. */
type RecipeFields<F> = F extends LooseModel
  ? { readonly [name: string]: RecipeJson }
  : { readonly [K in keyof F & string as SpecOf<F[K]>["kind"] extends "children" | "file" ? never : SpecOf<F[K]>["computed"] extends true ? never : K]?: RecipeFor<SpecOf<F[K]>> };

/** The `children` fields of `F`. */
type ChildFields<F> = F extends LooseModel ? { readonly [name: string]: ChildrenRecipe } : { readonly [K in keyof F & string as SpecOf<F[K]>["kind"] extends "children" ? K : never]?: ChildrenRecipe };

export interface GeneratorDef<T extends string = string> {
  /** A recipe per field, typed by the field's kind (`recipe.*`). */
  readonly fields: RecipeFields<FieldsOf<T>>;
  /** Per `children` field, how many child records each generated parent gets; the child model's recipe fills them. */
  readonly children?: ChildFields<FieldsOf<T>>;
  /** The share of generated records written trashed (0 to 1), on a model with trash. */
  readonly trashed?: number;
}

export interface ExtendGeneratorDef<T extends string = string> {
  readonly fields: RecipeFields<FieldsOf<T>>;
  readonly children?: ChildFields<FieldsOf<T>>;
}

/** A generator as `dist/generators.json` holds it. */
export interface GeneratorJson {
  readonly model: string;
  readonly fields: { readonly [name: string]: RecipeJson };
  readonly children?: { readonly [name: string]: { readonly min: number; readonly max: number; readonly dist: Dist } };
  readonly trashed_bp?: number;
}

export interface Generator {
  readonly kind: "generator" | "extend_generator";
  readonly json: GeneratorJson;
}

/** A malformed generator definition: ZN-E509, the code `zn check` gives the definitions it refuses. */
function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix, CODES.generator);
}

function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function checkChildren(what: string, value: unknown): GeneratorJson["children"] {
  if (value === undefined) return undefined;
  if (!isRecord(value)) bad(what, "children must be an object of children fields and counts");
  const out: Record<string, { min: number; max: number; dist: Dist }> = {};
  for (const [name, spec] of Object.entries(value)) {
    const at = `${what}: children ${name}`;
    tagged(() => requireSnake(`${what}: children field`, name));
    if (!isRecord(spec)) bad(at, "must be { min, max, dist? }");
    for (const key of Object.keys(spec)) if (key !== "min" && key !== "max" && key !== "dist") bad(at, `unknown option ${JSON.stringify(key)}`, "use min, max and dist");
    const { min, max } = spec;
    const dist = spec["dist"] ?? "uniform";
    if (typeof min !== "number" || !Number.isSafeInteger(min) || min < 0) bad(at, `min ${String(min)} is not a whole number from 0`);
    if (typeof max !== "number" || !Number.isSafeInteger(max) || max < min || max > MAX_CHILDREN) bad(at, `max ${String(max)} is not a whole number from min`);
    if (!DISTS.includes(dist as Dist)) bad(at, `distribution ${JSON.stringify(dist)}`, `use one of ${DISTS.join(", ")}`);
    out[name] = { min, max, dist: dist as Dist };
  }
  return Object.keys(out).length === 0 ? undefined : out;
}

function build(kind: Generator["kind"], id: string, input: unknown, keys: ReadonlySet<string>): Generator {
  const call = kind === "generator" ? "generator" : "extendGenerator";
  const def = tagged(() => plainCopy(input, `${call} ${String(id)}`));
  tagged(() => requireModelId(`${call} model`, id));
  const what = `${call} ${id}`;
  if (!isRecord(def)) bad(what, "the definition must be an object");
  for (const key of Object.keys(def)) if (!keys.has(key)) bad(what, `unknown option ${JSON.stringify(key)}`, `use only ${[...keys].join(", ")}`);
  const trashed = def["trashed"] === undefined ? undefined : tagged(() => basisPoints(`${what}: trashed`, def["trashed"]), true);
  return sealed({ kind, json: generatorJson(what, id, def["fields"], def["children"], trashed) }, what);
}

/** The volume recipes of one of the module's own models. The file `generators/<entity>.ts` exports exactly one. */
export function generator<const T extends string>(id: T, def: GeneratorDef<T>): Generator {
  return build("generator", id, def, new Set(["fields", "children", "trashed"]));
}

/** Recipes another module adds to, or refines on, a model it extends: in `generators/<module>_<entity>.ts`. */
export function extendGenerator<const T extends string>(id: T, def: ExtendGeneratorDef<T>): Generator {
  return build("extend_generator", id, def, new Set(["fields", "children"]));
}

// ── The checks build() and readGenerators share, and reading back what the sandbox reported (DD4) ──

/** Where `zn-build` writes a module's generators, one entry per definition, sorted by file; absent with none. */
export const GENERATORS_FILE = "dist/generators.json";

/**
 * `run()` with its refusal tagged ZN-E509: one without a code (a name or model id check of `errors.ts`), or with
 * `recode` any (a share `basisPoints` refuses as a recipe's is the definition's option here). Otherwise a coded
 * refusal passes as it is (a definition over the build's limits, ZN-M036).
 */
function tagged<T>(run: () => T, recode = false): T {
  try {
    return run();
  } catch (error) {
    if (error instanceof DefinitionError && (recode || error.code === undefined)) throw new DefinitionError(error.reason, error.fix, CODES.generator);
    throw error;
  }
}

/** The checked JSON of one definition: each recipe (`ZN-E505`), the children counts and the rest (`ZN-E509`). */
function generatorJson(what: string, id: string, fields: unknown, rawChildren: unknown, trashed: number | undefined): GeneratorJson {
  if (!isRecord(fields)) bad(what, "fields must be an object of field names and recipes");
  const recipes: Record<string, RecipeJson> = {};
  for (const [name, value] of Object.entries(fields)) {
    tagged(() => requireSnake(`${what}: field`, name));
    recipes[name] = checkRecipe(`${what}: field ${name}`, value);
  }
  const children = checkChildren(what, rawChildren);
  for (const name of Object.keys(children ?? {})) if (Object.hasOwn(recipes, name)) bad(what, `${name} has both a recipe and a children count`, "count children in children only");
  if (Object.keys(recipes).length === 0 && children === undefined) bad(what, "gives no recipe", "add a recipe for at least one field, or a children count");
  return {
    model: id,
    fields: recipes,
    ...(children === undefined ? {} : { children }),
    ...(trashed === undefined ? {} : { trashed_bp: trashed }),
  };
}

/**
 * The file of a module folder that holds `generator`: `generators/<entity>.ts` for one of the module's own models,
 * `generators/<owner>_<entity>.ts` for a model it extends (decisions 7.26 part 5, "Where").
 */
export function generatorFile(def: Generator): string {
  const { model } = def.json;
  return `generators/${def.kind === "generator" ? model.slice(model.indexOf(":") + 1) : model.replace(":", "_")}.ts`;
}

/**
 * The generators the sandbox reported for module `module`, read back by the parent, which trusts none of it (module
 * code shapes what the sandbox reports): each entry checked as `generator(...)` checks it and required in exactly
 * the form that writes, then sorted by file (`generatorFile`). ZN-E509 for a `generator` of a model `models` does not
 * hold (another module's, or one a disabled file defines), an `extendGenerator` of a model `extended` does not hold
 * (one the module does not extend), and two entries of one file; ZN-E505 for a recipe.
 */
export function readGenerators(value: unknown, module: string, models: ReadonlySet<string>, extended: ReadonlySet<string>): Generator[] {
  if (value === undefined) return [];
  if (!Array.isArray(value)) bad("the generators the sandbox reported", "are not a list");
  const byFile = new Map<string, Generator>();
  for (const [i, entry] of (value as readonly unknown[]).entries()) {
    const at = `generator ${String(i)} the sandbox reported`;
    if (!isRecord(entry) || Object.keys(entry).length !== 2 || !isRecord(entry["json"])) bad(at, 'is not { "kind", "json" }');
    const kind = entry["kind"];
    if (kind !== "generator" && kind !== "extend_generator") bad(at, `has kind ${JSON.stringify(kind)}`, "generator or extend_generator");
    const raw = entry["json"] as Readonly<Record<string, unknown>>;
    const call = kind === "generator" ? "generator" : "extendGenerator";
    const id = raw["model"];
    if (typeof id !== "string") bad(at, "names no model");
    tagged(() => requireModelId(`${call} model`, id));
    const what = `${call} ${id}`;
    const keys = kind === "generator" ? ["model", "fields", "children", "trashed_bp"] : ["model", "fields", "children"];
    for (const key of Object.keys(raw)) if (!keys.includes(key)) bad(what, `unknown key ${JSON.stringify(key)}`, `use only ${keys.join(", ")}`);
    const bp = raw["trashed_bp"];
    if (bp !== undefined && (typeof bp !== "number" || !Number.isSafeInteger(bp) || bp < 0 || bp > BASIS)) bad(what, `trashed_bp ${String(bp)} is not a whole number of basis points from 0 to ${BASIS}`);
    const json = generatorJson(what, id, raw["fields"], raw["children"], bp);
    if (JSON.stringify(json) !== JSON.stringify(raw)) bad(what, `is not in the form ${call}(...) writes`, "export what generator(...) or extendGenerator(...) returned");
    const own = id.slice(0, id.indexOf(":")) === module;
    if (kind === "generator" && !(own && models.has(id))) {
      bad(what, own ? `${module} defines no model ${id} (a file module.ts disables defines nothing)` : `${id} is a model of another module`, own ? `give recipes for a model of models/, or move ${generatorFile({ kind: "generator", json })} out while its model file is disabled` : `give recipes for the fields ${module} adds with extendGenerator(...) in ${generatorFile({ kind: "extend_generator", json })}`);
    }
    if (kind === "extend_generator" && (own || !extended.has(id))) {
      bad(what, own ? `${id} is a model of ${module} itself` : `${module} does not extend ${id} (a file module.ts disables extends nothing)`, own ? `use generator(...) in ${generatorFile({ kind: "generator", json })}` : `extend ${id} in models/${id.replace(":", "_")}.ts first, or move ${generatorFile({ kind: "extend_generator", json })} out while that file is disabled`);
    }
    const file = generatorFile({ kind, json });
    if (byFile.has(file)) bad(what, `is reported twice for ${file}`, "export one definition per generators/ file");
    byFile.set(file, { kind, json });
  }
  return [...byFile.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([, def]) => def);
}
