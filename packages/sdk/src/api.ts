// `@znova/sdk/api`: the record API's request and answer shapes as a client sends and reads them over HTTP
// (`/api/v1/models/{model}/...`, decisions 7.1 "The record API" and section 3 "No data caps"; the routes are
// in crates/zn-server/src/records/mod.rs). Types only, but for the reader of a view's options at the end, pure
// functions that run in a browser (decisions 4.2 part 12). Logic never imports this entry (logic reads records
// through `@znova/sdk`, in the logic encoding of decisions 2.1).
//
// These are the envelopes every model shares: pages and their cursors (`next`, `after`), the lists a read
// cut (`more`), the side tables (`refs`, `deferred`), the page of one related list, and the `ref_many`
// write forms. A record is generic: `ApiRecord` by default (any field, values in the record API's JSON
// form); the per-model record shapes come from the OpenAPI document generated per caller (decisions 7.1
// "The OpenAPI document").
//
// No read is refused or cut for its size: a page that came back full, or that the answer budget ended
// early, carries `next`; every related list cut is named in `more` with the cursor that continues it.
//
// No delete is refused for its size either: one too big for one request starts a delete job, answered as
// `202 {"job"}` with `Location: /api/v1/jobs/<id>` (decisions section 3 "The answer of a delete that starts a
// job"); an action whose write set started one names it in `jobs`. A contract, not sent until #877 (built in its
// PRs D and E): until then a delete answers `204` and an action never carries `jobs`.

import type { FilterJson } from "./filter.ts";
import type { Json } from "./manifest.ts";

/** A record id: a JSON number on the wire. In the keys of `more`, `refs` and `deferred` it is a string. */
export type RecordId = number;

/** A keyset cursor the server answered (`next`, or a value of `more`): opaque, sent back as `after` unchanged. */
export type Cursor = string;

/** A record as a read answers it: `id`, `version` and the fields read, values in the record API's JSON form. */
export interface ApiRecord {
  readonly id: RecordId;
  readonly [field: string]: Json;
}

/**
 * The related lists a read cut, by `related_limit`, `ZN_RELATED_PAGE_MAX` or the answer budget: field, then
 * the id of the record holding the list, then the cursor that continues it through the related route
 * (`RelatedRequest.after`). Nested lists are named by their field too. Always present, possibly empty. A
 * list named here is incomplete: never write it back as a `ref_many` whole set, use `RefManyDelta`.
 */
export interface More {
  readonly [field: string]: { readonly [id: string]: Cursor };
}

/** The display value of every record a returned reference names, by model id then record id: `null` for a model without a display field (label it by id). */
export interface Refs {
  readonly [model: string]: { readonly [id: string]: Json };
}

/**
 * Values left out of an answer for their size: field, then record id, then the value's size in bytes. Such a
 * value reads `null` in its record; a client writing the record back leaves that field out. Present only
 * when a value was left out.
 */
export interface Deferred {
  readonly [field: string]: { readonly [id: string]: number };
}

/** One sort term of `order`. */
export interface OrderTerm {
  readonly field: string;
  /** `true` or `false`; `null` is refused (`400 ZN-H402` at `/order/<i>/desc`). */
  readonly desc?: boolean;
}

/** Where a search page starts: after a cursor, or (for a short way into the first pages) at an offset, never both (`400 ZN-H402` at `/offset`). */
export type Start = { readonly after?: Cursor | null; readonly offset?: null } | { readonly offset?: number | null; readonly after?: null };

/** `POST /models/{model}/search`. */
export type SearchRequest = {
  readonly filter?: FilterJson | null;
  readonly order?: readonly OrderTerm[] | null;
  /** The fields to read. Without it every stored field but `ref_many`, which is read only when named. */
  readonly fields?: readonly string[] | null;
  /** Rows per page, 80 when unset; above `ZN_PAGE_MAX` a page of that many and `next`, never a refusal. */
  readonly limit?: number | null;
  /** Also answer `count` and `capped` (the count stops at 10,000), from the same statement. */
  readonly count?: boolean | null;
  /** Rows per related list and record (50 when unset, at most `ZN_RELATED_PAGE_MAX`, 0 lists none); the rest is named in `more`. */
  readonly related_limit?: number | null;
} & Start;

/** `POST /models/{model}/read`: the readable records among `ids`, sent again with the same ids and `after` for the next page. */
export interface ReadRequest {
  readonly ids: readonly RecordId[];
  readonly fields?: readonly string[] | null;
  readonly related_limit?: number | null;
  readonly after?: Cursor | null;
}

/**
 * The answer of `search` and `read`: a page of records. `next` is the cursor after the page's last row when
 * more may follow (send it as `after`), `null` otherwise; the page after the last full one may be empty.
 * `count` and `capped` come together, exactly when the request set `count`.
 */
export interface Page<R = ApiRecord> {
  readonly records: readonly R[];
  readonly next: Cursor | null;
  readonly more: More;
  readonly refs: Refs;
  readonly deferred?: Deferred;
  readonly count?: number;
  readonly capped?: boolean;
}

/** `POST /models/{model}/count`: without `exact` the count stops at 10,000 and says so in `capped`. */
export interface CountRequest {
  readonly filter?: FilterJson | null;
  readonly exact?: boolean | null;
}

export interface CountAnswer {
  readonly count: number;
  readonly capped: boolean;
}

/** One measure of a group: `count` needs no field, the others do. */
export type Measure = { readonly agg: "count"; readonly field?: string | null } | { readonly agg: "sum" | "avg" | "min" | "max"; readonly field: string };

/** `POST /models/{model}/group`: groups ordered by their keys, nulls last, in pages like every read. */
export interface GroupRequest {
  readonly filter?: FilterJson | null;
  readonly group_by: readonly string[];
  /** One `count` when unset. */
  readonly measures?: readonly Measure[] | null;
  readonly limit?: number | null;
  readonly after?: Cursor | null;
}

/** One group: `key` follows `group_by`, `values` follows `measures`. */
export interface Group {
  readonly key: readonly Json[];
  readonly values: readonly Json[];
}

export interface GroupAnswer {
  readonly groups: readonly Group[];
  readonly next: Cursor | null;
}

/** `GET /models/{model}/records/{id}[?related_limit=n]`: one record, its lists up to `ZN_RELATED_PAGE_MAX` by default. */
export interface RecordAnswer<R = ApiRecord> {
  readonly record: R;
  readonly more: More;
  readonly refs: Refs;
  readonly deferred?: Deferred;
}

/**
 * `POST /models/{model}/records/{id}/related/{field}`: one page of one record's `ref_many` or `children`
 * list, at any depth ("show more"). `after` takes the cursor `more` named for the record, or `next` of the
 * page before; `limit` is at least 1.
 */
export interface RelatedRequest {
  /** Child fields to read as rows (a `children` list); without it the list reads as ids, with their `refs`. */
  readonly fields?: readonly string[] | null;
  readonly limit?: number | null;
  readonly after?: Cursor | null;
}

/** The page of one related list: ids without `fields`, rows with them; `next` continues it. */
export interface RelatedAnswer<R = RecordId | ApiRecord> {
  readonly records: readonly R[];
  readonly next: Cursor | null;
  readonly refs: Refs;
  readonly deferred?: Deferred;
}

/**
 * A change of a `ref_many` field's links: the ids to add and to remove (each at most 1,000, no id in both,
 * not both empty); every other link stays. The only safe form for a list read with `more`, and the form
 * that writes a record holding more links than one list may name.
 */
export type RefManyDelta = { readonly add: readonly RecordId[]; readonly remove?: readonly RecordId[] } | { readonly add?: readonly RecordId[]; readonly remove: readonly RecordId[] };

/** A `ref_many` value in an update: the whole new set (links the caller cannot read stay), `null` for none, or a delta. */
export type RefManyValue = readonly RecordId[] | null | RefManyDelta;

/** A `ref_many` value in a create: the whole set, which `{add}` also gives; a new record has nothing to remove. */
export type RefManyCreate = readonly RecordId[] | null | { readonly add: readonly RecordId[] };

/** Field values of a write, in the record API's JSON form (a `ref_many` value may be a delta). */
export interface WriteValues {
  readonly [field: string]: Json | RefManyDelta;
}

/** `POST /models/{model}/records`: `201` with the new record. `V`: a model's own values type, where a `ref_many` field takes `RefManyCreate`. */
export interface CreateRequest<V = WriteValues> {
  readonly values: V;
}

/** `PATCH /models/{model}/records/{id}`: the version read, so a concurrent change is refused instead of overwritten. */
export interface UpdateRequest<V = WriteValues> {
  readonly version: number;
  /** A model's own values type in `V`, where a `ref_many` field takes `RefManyValue`. */
  readonly values: V;
}

/** The answer of a create or an update: the record as the caller now reads it; a list it names in `more` was cut. */
export interface WriteAnswer<R = ApiRecord> {
  /** Only `{id}` when the caller may write the record but not read it. */
  readonly record: R | { readonly id: RecordId };
  readonly more: More;
  readonly deferred?: Deferred;
}

/** `POST /models/{model}/records/{id}/password`: sets a principal record's password (update access on the record); `204`. */
export interface PasswordRequest {
  readonly password: string;
}

/** `POST /models/{model}/actions/{name}`: `ids` as the action's `records` asks (exactly one, 1 to 1,000, or none), `args` its declared params. */
export interface ActionRequest {
  readonly ids?: readonly RecordId[] | null;
  readonly args?: { readonly [name: string]: Json } | null;
}

/** A record an action wrote. */
export interface WrittenRecord {
  readonly model: string;
  readonly id: RecordId;
}

/** What an action wrote (ids only, never field values), its `ai` mode and the messages it returned. */
export interface ActionAnswer {
  readonly action: string;
  readonly ai: "auto" | "confirm" | "never";
  readonly created: readonly WrittenRecord[];
  readonly updated: readonly WrittenRecord[];
  readonly deleted: readonly WrittenRecord[];
  readonly messages: readonly string[];
  /** The delete jobs the write set started; their ids are not in `deleted`. Present only when one started; not sent until #877. */
  readonly jobs?: readonly StartedJob[];
}

/**
 * Every record route under `/api/v1`, with what it takes and answers (`null`: no body; password answers `204`,
 * delete `204` or `202` with a job, the `202` not sent until #877).
 */
export interface RecordRoutes {
  "POST /models/{model}/search": { readonly request: SearchRequest; readonly answer: Page };
  "POST /models/{model}/read": { readonly request: ReadRequest; readonly answer: Page };
  "POST /models/{model}/count": { readonly request: CountRequest; readonly answer: CountAnswer };
  "POST /models/{model}/group": { readonly request: GroupRequest; readonly answer: GroupAnswer };
  "POST /models/{model}/records": { readonly request: CreateRequest; readonly answer: WriteAnswer };
  "GET /models/{model}/records/{id}": { readonly request: null; readonly answer: RecordAnswer };
  "PATCH /models/{model}/records/{id}": { readonly request: UpdateRequest; readonly answer: WriteAnswer };
  "DELETE /models/{model}/records/{id}": { readonly request: null; readonly answer: null | JobStarted };
  "POST /models/{model}/records/{id}/related/{field}": { readonly request: RelatedRequest; readonly answer: RelatedAnswer };
  "POST /models/{model}/records/{id}/password": { readonly request: PasswordRequest; readonly answer: null };
  "POST /models/{model}/actions/{name}": { readonly request: ActionRequest; readonly answer: ActionAnswer };
}

// ── Delete jobs: the answer of a delete too big for one request (decisions section 3; a contract, not sent until #877) ──

/** A delete job's id: a JSON number on the wire, like `RecordId`. */
export type JobId = number;

/**
 * The `202` answer of a delete that started a job: nothing is deleted yet, and the answer's `Location` header is
 * `/api/v1/jobs/<job>`. A replay with the same request key answers the same job. Not sent until #877 (its PRs D
 * and E build the start and the jobs route).
 */
export interface JobStarted {
  readonly job: JobId;
}

/** A delete job an action's write set started: `model` its root model, `ids` the roots it deletes. */
export interface StartedJob {
  readonly kind: "delete";
  readonly model: string;
  readonly ids: readonly RecordId[];
  readonly job: JobId;
}

// ── A view's options (decisions 4.2 part 12) ──

export { deviceOf, resolveOption, resolveOptions } from "./view-resolve.ts";
export type { OptionLayers, OptionValues } from "./view-resolve.ts";
export type { DeviceClass, OptionPrefer, OptionScalar, OptionType, OptionValueJson, ViewOption, ViewOptions } from "./view-options.ts";
