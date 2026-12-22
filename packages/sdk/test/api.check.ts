// Compile-time tests of the record API client types (`@znova/sdk/api`): `tsc -p packages/sdk` fails if a line
// marked @ts-expect-error compiles, or if a valid line does not. Never executed. The shapes are the server's
// (crates/zn-server/src/records, decisions section 3 "No data caps").

import type {
  ApiRecord,
  CountAnswer,
  CreateRequest,
  Cursor,
  GroupAnswer,
  GroupRequest,
  Measure,
  More,
  Page,
  ReadRequest,
  RecordAnswer,
  RecordId,
  RecordRoutes,
  RefManyCreate,
  RefManyDelta,
  RefManyValue,
  RelatedAnswer,
  RelatedRequest,
  SearchRequest,
  UpdateRequest,
  WriteAnswer,
} from "@znova/sdk/api";

// ── Pages: `next` answered, `after` sent back ──

declare const page: Page;
declare const read: (request: SearchRequest) => Page;

export const nextIsCursorOrNull: Cursor | null = page.next;
// @ts-expect-error: `next` may be null when no page follows
export const nextNotAlways: Cursor = page.next;

/** Walks every page of a search: the answer's `next` goes straight back as `after`. */
export function walk(request: SearchRequest): ApiRecord[] {
  const out: ApiRecord[] = [];
  let at: Page = read(request);
  out.push(...at.records);
  while (at.next !== null) {
    at = read({ filter: request.filter ?? null, after: at.next, limit: 500 });
    out.push(...at.records);
  }
  return out;
}

export const searches: readonly SearchRequest[] = [
  {},
  { filter: ["state", "=", "won"], order: [{ field: "name" }, { field: "id", desc: true }], fields: ["name", "tags"], limit: 100, count: true, related_limit: 0 },
  { after: "opaque", limit: 20_000 },
  { offset: 40, limit: 20 },
  { after: null, related_limit: null, filter: null, order: null, fields: null, count: null },
  { filter: { and: [["state", "in", ["new", "won"]], { not: ["name", "=", null] }] } },
];

// @ts-expect-error: a page starts after a cursor or at an offset, never both (ZN-H402 at /offset)
export const both: SearchRequest = { after: "c", offset: 10 };
// @ts-expect-error: a cursor is the string the server answered, nothing else
export const numericCursor: SearchRequest = { after: 3 };
// @ts-expect-error: an order term is {field, desc?}
export const badOrder: SearchRequest = { order: [{ field: "name", asc: true }] };
// @ts-expect-error: unknown keys are refused by the server
export const unknownKey: SearchRequest = { page: 2 };

export const reads: readonly ReadRequest[] = [{ ids: [1, 2, 3] }, { ids: [1, 2, 3], fields: ["name"], related_limit: 10, after: page.next }];
// @ts-expect-error: ids are required, and a read has no offset
export const readWithoutIds: ReadRequest = { offset: 1 };

// `count` and `capped` come with a counted search.
export const counted: number | undefined = page.count;
export const capped: boolean | undefined = page.capped;

// ── `more`: field, then record id, then the cursor of the rest of that list ──

declare const more: More;
export const continuing: Cursor | undefined = more["tags"]?.["42"];
export const moreFromRead: More = page.more;

/** "Show more" for one record's list: the cursor `more` named goes to the related route as `after`. */
export function showMore(answer: RecordAnswer, field: string, id: RecordId): RelatedRequest | undefined {
  const cursor = answer.more[field]?.[String(id)];
  return cursor === undefined ? undefined : { after: cursor, limit: 200 };
}

// @ts-expect-error: `more` is no longer a list of ids per field
export const oldMore: More = { tags: [42, 43] };
// @ts-expect-error: `more` maps record ids to cursors, never to ids
export const moreOfIds: More = { tags: { "42": 43 } };

// ── The related route: one record's list, paged ──

declare const related: RelatedAnswer;
export const relatedRows: readonly (RecordId | ApiRecord)[] = related.records;
export const relatedNext: Cursor | null = related.next;
export const relatedRequests: readonly RelatedRequest[] = [{}, { fields: ["quantity", "product"], limit: 50, after: related.next }];
// @ts-expect-error: the related route takes no filter or order: the list reads in its own order
export const relatedFilter: RelatedRequest = { filter: ["a", "=", 1] };
export const idsOnly: RelatedAnswer<RecordId> = { records: [3, 4], next: null, refs: { "crm:tag": { "3": "Hot", "4": null } } };
// @ts-expect-error: a related page carries next and refs
export const relatedIncomplete: RelatedAnswer = { records: [] };

type RelatedRoute = RecordRoutes["POST /models/{model}/records/{id}/related/{field}"];
export const routeRequest: RelatedRoute["request"] = { after: "c" };
export const routeAnswer: RelatedAnswer = {} as RelatedRoute["answer"];

// ── Groups page too ──

export const groupRequests: readonly GroupRequest[] = [
  { group_by: ["state"] },
  { group_by: ["state", "owner"], measures: [{ agg: "count" }, { agg: "sum", field: "fee" }], limit: 100, after: null },
];
declare const groups: GroupAnswer;
export const groupNext: Cursor | null = groups.next;
// @ts-expect-error: a sum needs its field
export const sumWithoutField: Measure = { agg: "sum" };
// @ts-expect-error: group_by is required
export const noGroupBy: GroupRequest = { limit: 10 };
export const countAnswer: CountAnswer = { count: 10_000, capped: true };

// ── `ref_many` writes: the whole set or a delta ──

export const deltas: readonly RefManyDelta[] = [{ add: [3] }, { remove: [1] }, { add: [3, 4], remove: [1] }];
// @ts-expect-error: a delta needs add or remove
export const emptyDelta: RefManyDelta = {};
// @ts-expect-error: a delta holds only add and remove
export const otherKey: RefManyDelta = { add: [1], set: [2] };
export const updates: readonly RefManyValue[] = [[1, 2], null, { add: [5] }, { remove: [2] }];
export const creates: readonly RefManyCreate[] = [[1, 2], null, { add: [5] }];
// @ts-expect-error: a new record has no links to remove
export const removeOnCreate: RefManyCreate = { add: [1], remove: [2] };
// @ts-expect-error: links are record ids
export const textIds: RefManyValue = ["1"];

interface DealValues {
  readonly name?: string;
  readonly tags?: RefManyValue;
}
export const update: UpdateRequest<DealValues> = { version: 3, values: { name: "Big", tags: { add: [7], remove: [2] } } };
// @ts-expect-error: an update needs the version read
export const unversioned: UpdateRequest<DealValues> = { values: { name: "Big" } };
export const loose: CreateRequest = { values: { name: "Big", tags: { add: [7] }, owner: 3 } };

// A write answers the record and `more`: a list named there was cut, so its field is written as a delta.
declare const written: WriteAnswer;
export const writtenMore: More = written.more;
// @ts-expect-error: a write's answer has no refs
export const writtenRefs = written.refs;
