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
// against the registry (`ZN-E505`-`ZN-E509`); here, the shape of every recipe. Recipes are plain JSON, copied and
// sealed like every definition (`snapshot.ts`), so `zn-build` writes them to `dist/generators.json` as they are.

import { DefinitionError, requireModelId, requireSnake } from "./errors.ts";
import { type Dist, DISTS } from "./generate-counter.ts";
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

function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix);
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
    requireSnake(`${what}: children field`, name);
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
  const def = plainCopy(input, `${call} ${String(id)}`);
  requireModelId(`${call} model`, id);
  const what = `${call} ${id}`;
  if (!isRecord(def)) bad(what, "the definition must be an object");
  for (const key of Object.keys(def)) if (!keys.has(key)) bad(what, `unknown option ${JSON.stringify(key)}`, `use only ${[...keys].join(", ")}`);
  const fields = def["fields"];
  if (!isRecord(fields)) bad(what, "fields must be an object of field names and recipes");
  const recipes: Record<string, RecipeJson> = {};
  for (const [name, value] of Object.entries(fields)) {
    requireSnake(`${what}: field`, name);
    recipes[name] = checkRecipe(`${what}: field ${name}`, value);
  }
  const children = checkChildren(what, def["children"]);
  for (const name of Object.keys(children ?? {})) if (Object.hasOwn(recipes, name)) bad(what, `${name} has both a recipe and a children count`, "count children in children only");
  if (Object.keys(recipes).length === 0 && children === undefined) bad(what, "gives no recipe", "add a recipe for at least one field, or a children count");
  const trashed = def["trashed"] === undefined ? undefined : basisPoints(`${what}: trashed`, def["trashed"]);
  const json: GeneratorJson = {
    model: id,
    fields: recipes,
    ...(children === undefined ? {} : { children }),
    ...(trashed === undefined ? {} : { trashed_bp: trashed }),
  };
  return sealed({ kind, json }, what);
}

/** The volume recipes of one of the module's own models. The file `generators/<entity>.ts` exports exactly one. */
export function generator<const T extends string>(id: T, def: GeneratorDef<T>): Generator {
  return build("generator", id, def, new Set(["fields", "children", "trashed"]));
}

/** Recipes another module adds to, or refines on, a model it extends: in `generators/<module>_<entity>.ts`. */
export function extendGenerator<const T extends string>(id: T, def: ExtendGeneratorDef<T>): Generator {
  return build("extend_generator", id, def, new Set(["fields", "children"]));
}
