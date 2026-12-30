// Types for logic files (`logic/*.ts`). Import them with `import type { ... } from "@znova/sdk"`: they
// vanish when the build strips types; at run time logic has only the SDK libraries the build inlines
// (`@znova/sdk/decimal`). The value encoding is docs/decisions.md section 2.1 ("Values in logic"), also
// in spec/vectors/encoding.json.
//
//   export function lineAmount(batch: Batch): ColumnsResult { ... }               a compute
//   export function quoteDate(batch: Batch, params: Params): ColumnsResult { ... } a function default
//   export function withinCredit(batch: Batch, params: Params): Violation[] { ... } a logic constraint
//   export function confirmOrders(batch: Batch, params: Params): WriteSet { ... }  an action

import type { FilterJson } from "./filter.ts";
import type { Json } from "./manifest.ts";

/**
 * Text, enum keys, decimals and money (canonical decimal strings such as "-12.50", never floats) and
 * JSON (as JSON text): one entry per row, `null` for a null row.
 */
export type TextColumn = readonly (string | null)[];

/**
 * Numbers and flags, with nulls in the batch's `valid` bitmap: `BigInt64Array` for int, ids and refs,
 * `Int32Array` for dates (days since 1970-01-01), `Float64Array` for datetimes (epoch milliseconds,
 * UTC), `Uint8Array` of 0 and 1 for bool.
 */
export type TypedColumn = BigInt64Array | Int32Array | Float64Array | Uint8Array;

/**
 * A relation: `ref_many` and `children` always, a `ref` when the call declares paths through it. Parent
 * row `i` owns child rows `offsets[i]` to `offsets[i + 1]`; the child columns hold `id` and the declared
 * sub-paths.
 */
export interface Nested {
  readonly length: number;
  readonly offsets: Uint32Array;
  readonly cols: Readonly<Record<string, Column>>;
  readonly valid: Readonly<Record<string, Uint8Array>>;
}

export type Column = TextColumn | TypedColumn | Nested;

/**
 * What every logic function receives first. Validity bitmaps are Arrow-ordered: row `i` holds a value
 * when bit `i & 7` of byte `i >> 3` is 1. A column without a bitmap has no nulls.
 */
export interface Batch {
  readonly length: number;
  readonly cols: Readonly<Record<string, Column>>;
  readonly valid: Readonly<Record<string, Uint8Array>>;
}

/**
 * What function defaults, logic constraints and actions receive second (computes receive `{}`, so a
 * stored value never depends on who wrote or when). Ids are decimal strings (`BigInt(params.user)`),
 * since JSON numbers lose precision above 2^53.
 */
export interface Params {
  /** Milliseconds since the Unix epoch (UTC) when the request started. */
  readonly now: number;
  /** Days since 1970-01-01 of `now` in the user's time zone (UTC in a role run). */
  readonly today: number;
  /** The user's IANA time zone, e.g. "Europe/Brussels"; "UTC" in a role run. */
  readonly tz: string;
  /**
   * The calling user's id, or `null` in a role run: a schedule runs as its declared role with no user
   * (docs/decisions.md "Jobs and schedules"). Logic that needs a user must refuse a null one.
   */
  readonly user: string | null;
  /** The user's current company, or `null` in a role run: a role run works in no company of its own. */
  readonly company: string | null;
  /**
   * The user's companies, lowest id first, or `[]` in a role run: a role run works in every company of
   * its tenant, which is never read or listed (docs/decisions.md "Jobs and schedules"). `null` when the
   * user has more than `ZN_COMPANIES_INLINE` (never a cut list): an action reads them a page at a time
   * through `companiesNext`; on a page call it holds that page (docs/decisions.md 3 "No data caps").
   */
  readonly companies: readonly string[] | null;
  /** How many companies the user has, exactly; 0 in a role run. */
  readonly companiesCount: number;
  /**
   * The token of the next page of companies, or `null` when there is none (the list is whole, or this is
   * its last page). An action returns it unchanged in its write set to be called again with that page.
   */
  readonly companiesNext: string | null;
  /**
   * Actions only: the caller's arguments, one entry per declared `params` name (null when omitted
   * without a default), checked like field values and in the JSON encoding of write-set values.
   */
  readonly args?: Readonly<Record<string, Json>>;
}

/**
 * What computes and function defaults return: exactly the columns of their fields, one row per input
 * row. `valid` is for typed columns only; a text column marks nulls with `null` entries.
 */
export interface ColumnsResult {
  readonly cols: Readonly<Record<string, TextColumn | TypedColumn>>;
  readonly valid?: Readonly<Record<string, Uint8Array>>;
}

/** A row that breaks a logic constraint; `field` points the user at the field to fix. */
export interface Violation {
  readonly row: number;
  readonly message: string;
  readonly field?: string;
}

/**
 * A record id in a write set: a safe integer, the decimal string of any id (`String(ids[i])`), or
 * `{ tmp: "<label>" }` naming the record an earlier `create` op with that `tmp` label makes.
 */
export type Id = number | string | TmpRef;

/** The record an earlier `create` op of the same write set makes, by its `tmp` label. */
export interface TmpRef {
  readonly tmp: string;
}

/**
 * Field values in a write set, in the column encoding as JSON: strings for text, enum keys, decimals and
 * money; `true`/`false`; numbers or decimal strings for int and ids; days for dates; epoch milliseconds
 * for datetimes; an id list for `ref_many`; any JSON value for json. A `ref` value or `ref_many` entry
 * may be a {@link TmpRef} (in a json field the same object is plain JSON).
 */
export type Values = Readonly<Record<string, unknown>>;

export type WriteOp =
  | { readonly op: "create"; readonly model: string; readonly tmp?: string; readonly values: Values }
  | { readonly op: "update"; readonly model: string; readonly id: Id; readonly values: Values }
  | { readonly op: "delete"; readonly model: string; readonly id: Id }
  /**
   * Mail to send after commit (decisions 4 "Mail definitions"): the definition `<module>:<name>`, the
   * record it is about, at most 50 extra addresses, an idempotency key of at most 200 characters and a
   * not-before time in epoch milliseconds.
   */
  | {
      readonly op: "send_mail";
      readonly mail: string;
      readonly record: Id;
      readonly to?: readonly string[];
      readonly cc?: readonly string[];
      readonly bcc?: readonly string[];
      readonly key?: string;
      readonly at?: number;
    };

/**
 * What actions return; the host applies the writes in op order, in one savepoint, as the calling user.
 * A `tmp` label is declared once and used only by later ops.
 */
export interface WriteSet {
  readonly ops: readonly WriteOp[];
  readonly messages?: readonly string[];
  /**
   * `params.companiesNext`, unchanged, to be called again with the next page of companies: the ops and
   * messages of every call join one write set, applied once. Any other value is `ZN-L620`.
   */
  readonly companiesNext?: string;
  /**
   * The one screen the action opens once it has run (decisions 2.2 and 4.5): a record of `model` (`id`: an id
   * or the `tmp` label of a create op of this write set), the model's list under `filter`, or the list (neither,
   * never both); `view` a view of that model, `target` one of the action's declared targets. `model` left out
   * is the action's own. Only an action's write set may hold it (ZN-L631).
   */
  readonly open?: OpenJson;
}

/** An action's `open` in its write set (`WriteSet.open`). */
export interface OpenJson {
  readonly model?: string;
  readonly id?: Id;
  readonly filter?: FilterJson;
  readonly view?: string;
  readonly target?: string;
}
