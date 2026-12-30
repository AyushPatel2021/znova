// Types of the records module code reads and writes (decisions 4 "Module authoring"), derived from the
// field chains. Types only: nothing here exists at run time.
//
// Models of other modules are named by id (`f.ref("contacts:contact", "Customer")`) and typed through
// the `Models` registry, which `zn-build` generates per module (`<module>/.gen/models.d.ts`, from the
// compiled manifests of the module and its dependencies) by augmenting this interface:
//
//   declare module "@znova/sdk" { interface Models { "contacts:contact": { name: { kind: "string"; ... } } } }
//
// A model not in the registry (before the first build) is typed loosely: any field, any value.
//
// Values follow the logic encoding (decisions 2.1, "Values in logic"): text, enum keys, decimals and
// money as strings, `int` and ids as `bigint`, dates as days since 1970-01-01, datetimes as epoch
// milliseconds, json as its value; a `ref` is the related record (`.id`, and the fields `uses`
// declares through it), `ref_many` and `children` a list of them.

import type { FieldChain, Spec } from "./chain.ts";
import type { FieldDef, SYSTEM_COLUMN_CLASSES, SystemColumnName } from "./fields.ts";
import type { Json } from "./manifest.ts";

/** Every model the module may name, by id: augmented by the generated `.gen/models.d.ts`. */
export interface Models {}

declare const looseKey: unique symbol;
declare const recordKey: unique symbol;

/** What every record is, for the types only, so a record or its spread (which copies nothing) is no field values. */
interface IsRecord {
  readonly [recordKey]: true;
}

interface NoRecord {
  readonly [recordKey]?: never;
}

/** The fields of `F` logic receives: every one but a file. */
type LogicNames<F> = { [K in Names<F>]: SpecOf<F[K]>["kind"] extends "file" ? never : K }[Names<F>];

/**
 * A model whose shape the types do not know (not in the registry yet: build the module once). Branded,
 * since every object type would match an index signature.
 */
export interface LooseModel {
  readonly [looseKey]: true;
}

/** What the types know about one field: a chain's spec, a registry entry, or anything for an options field. */
export type SpecOf<D> = D extends FieldChain<infer S> ? S : D extends Spec ? D : D extends FieldDef ? Spec : Spec;

/** The fields of model `T`, from the registry. */
export type FieldsOf<T extends string> = T extends keyof Models ? Models[T] : LooseModel;

type Names<F> = keyof F & string;

/** The value of a field of spec `S`, without its null. */
export type ValueOf<S extends Spec> = Spec extends S
  ? unknown
  : S["kind"] extends "int"
    ? bigint
    : S["kind"] extends "bool"
      ? boolean
      : S["kind"] extends "date" | "datetime"
        ? number
        : S["kind"] extends "enum"
          ? S["values"]
          : S["kind"] extends "json"
            ? Json
            : S["kind"] extends "ref"
              ? Row<FieldsOf<S["target"]>>
              : S["kind"] extends "ref_many" | "children"
                ? readonly Row<FieldsOf<S["target"]>>[]
                : S["kind"] extends "file"
                  ? never
                  : string;

/** Relations are never null (an empty list); other fields are when not required. */
export type FieldValue<S extends Spec> = S["kind"] extends "ref_many" | "children" ? ValueOf<S> : S["required"] extends true ? ValueOf<S> : ValueOf<S> | null;

/**
 * The system columns a record holds besides `id`, when `uses` names them: datetimes as epoch
 * milliseconds, the others as `bigint`, null on a record that is not stored yet.
 */
type SystemValues = { readonly [K in Exclude<SystemColumnName, "id">]: ((typeof SYSTEM_COLUMN_CLASSES)[K] extends "datetime" ? number : bigint) | null };

/**
 * A record as computes, checks and suggestions read it: read-only, without its file fields. It holds its values
 * behind getters, so `{ ...record }` copies nothing: name each field to copy.
 */
export type Row<F> = IsRecord & (F extends LooseModel ? { readonly [name: string]: unknown; readonly id: bigint } : { readonly [K in LogicNames<F>]: FieldValue<SpecOf<F[K]>> } & SystemValues & { readonly id: bigint });

// ── Actions: records that record writes ──

/** A record created in this run, before it has an id; usable wherever a record is. */
export interface Created<T extends string = string> {
  readonly model: T;
  /** The write set's `tmp` label. */
  readonly tmp: string;
}

/**
 * What a `ref` may be set to: a record, a created record or an id, also as decimal text (`ctx.user`). A shipped key
 * (`"base.eur"`) is no id: nothing resolves one at run time, and any text but digits is ZN-M055.
 */
export type RefInput<T extends string = string> = Row<FieldsOf<T>> | Draft<FieldsOf<T>> | Created<T> | bigint | number | string;

// Read-only fields are read-only for users; actions write them (the host applies an action's ops as logic).
type Writable<F> = { [K in LogicNames<F>]: SpecOf<F[K]>["computed"] extends true ? never : K }[LogicNames<F>];

/** The value a write may give a field of spec `S`. */
export type InputOf<S extends Spec> = Spec extends S
  ? unknown
  : S["kind"] extends "ref"
    ? RefInput<S["target"]> | (S["required"] extends true ? never : null)
    : S["kind"] extends "ref_many"
      ? readonly RefInput<S["target"]>[]
      : S["kind"] extends "children" | "file"
        ? never
        : ValueOf<S> | (S["required"] extends true ? never : null);

/** Field values for `set` and creates. */
export type Values<F> = NoRecord & (F extends LooseModel ? { readonly [name: string]: unknown } : { readonly [K in Writable<F>]?: InputOf<SpecOf<F[K]>> });

/** The records of a `children` field inside an action: add creates one, remove deletes it. */
export interface ChildList<T extends string> extends ReadonlyArray<Row<FieldsOf<T>>> {
  add(values: Values<FieldsOf<T>>): Created<T>;
  remove(row: Row<FieldsOf<T>> | Created<T>): void;
}

/** The records of a `ref_many` field inside an action. */
export interface RefList<T extends string> extends ReadonlyArray<Row<FieldsOf<T>>> {
  add(row: RefInput<T>): void;
  remove(row: RefInput<T>): void;
  set(rows: readonly RefInput<T>[]): void;
}

type DraftValue<S extends Spec> = Spec extends S
  ? unknown
  : S["kind"] extends "children"
    ? ChildList<S["target"]>
    : S["kind"] extends "ref_many"
      ? RefList<S["target"]>
      : FieldValue<S>;

/**
 * A record inside an action: assigning a writable field records an update (`order.state =
 * "confirmed"`), reading it back gives the new value. Computed and read-only fields are read-only here.
 */
export type Draft<F> = IsRecord & (F extends LooseModel ? { [name: string]: unknown; readonly id: bigint; set(values: NoRecord & { readonly [name: string]: unknown }): void } : DraftOf<F>);

type DraftOf<F> = { -readonly [K in Writable<F>]: DraftValue<SpecOf<F[K]>> } & {
  readonly [K in Exclude<LogicNames<F>, Writable<F>>]: DraftValue<SpecOf<F[K]>>;
} & SystemValues & {
  readonly id: bigint;
  /** Several fields at once. */
  set(values: Values<F>): void;
};

// ── Paths: what `uses` declares ──

declare const pathKey: unique symbol;

/** One recorded field path. */
export interface PathRef {
  readonly [pathKey]?: true;
}

type LoosePath = PathRef & { readonly [name: string]: LoosePath };

type PathNode<S extends Spec> = Spec extends S
  ? LoosePath
  : S["kind"] extends "ref" | "ref_many" | "children"
    ? PathRef & Paths<FieldsOf<S["target"]>>
    : PathRef;

/** The paths `uses: (o) => [o.lines.amount]` may name: fields, fields through relations, and at the end a system column. */
export type Paths<F> = F extends LooseModel ? LoosePath : { readonly [K in Names<F>]: PathNode<SpecOf<F[K]>> } & { readonly [K in SystemColumnName]: PathRef };
