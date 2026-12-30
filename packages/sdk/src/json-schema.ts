// A JSON Schema (2020-12) validator for the subset `spec/*.schema.json` uses. The build checks every
// manifest against the published schema before writing it, and the tests check the examples, without a
// validator dependency. Unsupported keywords throw, so a schema can never silently use more than this
// checks. Values are untrusted: every lookup by one of their keys is an own-property lookup.

import { readFileSync } from "node:fs";
import { join } from "node:path";

type Schema = boolean | { readonly [key: string]: unknown };

/** The keywords the reader checks; any other in a schema throws. */
export const KNOWN: ReadonlySet<string> = new Set([
  "$schema", "$id", "$ref", "$defs", "title", "description", "type", "enum", "const", "properties", "required",
  "additionalProperties", "items", "prefixItems", "minItems", "maxItems", "oneOf", "not", "pattern", "minLength", "maxLength",
  "minimum", "maximum", "uniqueItems", "minProperties", "maxProperties", "propertyNames",
]);

export class SchemaSet {
  readonly #dir: string;
  readonly #cache = new Map<string, Schema>();

  constructor(dir: string) {
    this.#dir = dir;
  }

  /** Every problem found validating `value` against the schema file `file`; empty when it is valid. */
  validate(file: string, value: unknown): string[] {
    const errors: string[] = [];
    this.#check(this.#load(file), value, "", file, errors);
    return errors;
  }

  #load(file: string): Schema {
    let schema = this.#cache.get(file);
    if (schema === undefined) {
      schema = JSON.parse(readFileSync(join(this.#dir, file), "utf8")) as Schema;
      this.#cache.set(file, schema);
    }
    return schema;
  }

  #resolve(ref: string, file: string): [Schema, string] {
    const [target, pointer] = ref.split("#");
    const doc = target === undefined || target === "" ? file : target;
    let node: unknown = this.#load(doc);
    for (const part of (pointer ?? "").split("/").filter((p) => p !== "")) {
      node = Object.hasOwn(node as object, part) ? (node as Record<string, unknown>)[part] : undefined;
      if (node === undefined) throw new Error(`unresolved $ref ${ref} in ${file}`);
    }
    return [node as Schema, doc];
  }

  #check(schema: Schema, value: unknown, at: string, file: string, errors: string[]): void {
    const fail = (why: string): void => {
      errors.push(`${at === "" ? "/" : at}: ${why}`);
    };
    if (schema === true) return;
    if (schema === false) return fail("no value is allowed here");
    for (const key of Object.keys(schema)) {
      if (!KNOWN.has(key)) throw new Error(`unsupported schema keyword ${key} in ${file}`);
    }
    const s = schema as Record<string, unknown>;
    if (typeof s["$ref"] === "string") {
      const [target, doc] = this.#resolve(s["$ref"], file);
      this.#check(target, value, at, doc, errors);
    }
    if (s["type"] !== undefined) {
      const types = Array.isArray(s["type"]) ? (s["type"] as string[]) : [s["type"] as string];
      if (!types.some((t) => isType(value, t))) return fail(`expected ${types.join(" or ")}, got ${JSON.stringify(value)}`);
    }
    if (Array.isArray(s["enum"]) && !s["enum"].some((v: unknown) => same(v, value))) fail(`${JSON.stringify(value)} is not one of ${JSON.stringify(s["enum"])}`);
    if (Object.hasOwn(s, "const") && !same(s["const"], value)) fail(`expected ${JSON.stringify(s["const"])}`);
    if (typeof value === "string") {
      if (typeof s["pattern"] === "string" && !new RegExp(s["pattern"], "u").test(value)) fail(`${JSON.stringify(value)} does not match ${s["pattern"]}`);
      // A length counts characters (code points), as JSON Schema and the Rust side do.
      if (typeof s["minLength"] === "number" && Array.from(value).length < s["minLength"]) fail("too short");
      if (typeof s["maxLength"] === "number" && Array.from(value).length > s["maxLength"]) fail("too long");
    }
    if (typeof value === "number") {
      if (typeof s["minimum"] === "number" && value < s["minimum"]) fail(`below ${s["minimum"]}`);
      if (typeof s["maximum"] === "number" && value > s["maximum"]) fail(`above ${s["maximum"]}`);
    }
    if (Array.isArray(value)) {
      if (typeof s["minItems"] === "number" && value.length < s["minItems"]) fail(`fewer than ${s["minItems"]} items`);
      if (typeof s["maxItems"] === "number" && value.length > s["maxItems"]) fail(`more than ${s["maxItems"]} items`);
      if (s["uniqueItems"] === true && value.some((item: unknown, i: number) => value.slice(0, i).some((before: unknown) => same(before, item)))) fail("items are not unique");
      const prefix = Array.isArray(s["prefixItems"]) ? (s["prefixItems"] as Schema[]) : [];
      value.forEach((item: unknown, i: number) => {
        const sub = i < prefix.length ? prefix[i] : (s["items"] as Schema | undefined);
        if (sub !== undefined) this.#check(sub, item, `${at}/${i}`, file, errors);
      });
    }
    if (typeof value === "object" && value !== null && !Array.isArray(value)) {
      const obj = value as Record<string, unknown>;
      const props = (s["properties"] ?? {}) as Record<string, Schema>;
      for (const key of (s["required"] ?? []) as string[]) if (!Object.hasOwn(obj, key)) fail(`missing ${key}`);
      const count = Object.keys(obj).length;
      if (typeof s["minProperties"] === "number" && count < s["minProperties"]) fail(`fewer than ${s["minProperties"]} properties`);
      if (typeof s["maxProperties"] === "number" && count > s["maxProperties"]) fail(`more than ${s["maxProperties"]} properties`);
      for (const [key, item] of Object.entries(obj)) {
        if (s["propertyNames"] !== undefined) this.#check(s["propertyNames"] as Schema, key, `${at}/${key}`, file, errors);
        const sub = Object.hasOwn(props, key) ? props[key] : (s["additionalProperties"] as Schema | undefined);
        if (sub !== undefined) this.#check(sub, item, `${at}/${key}`, file, errors);
      }
    }
    if (Array.isArray(s["oneOf"])) {
      const matches = (s["oneOf"] as Schema[]).map((sub) => {
        const sink: string[] = [];
        this.#check(sub, value, at, file, sink);
        return sink;
      });
      const passing = matches.filter((m) => m.length === 0).length;
      if (passing !== 1) fail(`matches ${passing} of the oneOf branches, not exactly one (${matches.flat().slice(0, 3).join("; ")})`);
    }
    if (s["not"] !== undefined) {
      const sink: string[] = [];
      this.#check(s["not"] as Schema, value, at, file, sink);
      if (sink.length === 0) fail("matches a schema it must not");
    }
  }
}

function isType(value: unknown, type: string): boolean {
  switch (type) {
    case "null":
      return value === null;
    case "array":
      return Array.isArray(value);
    case "object":
      return typeof value === "object" && value !== null && !Array.isArray(value);
    case "integer":
      return Number.isInteger(value);
    default:
      return typeof value === type;
  }
}

function same(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}
