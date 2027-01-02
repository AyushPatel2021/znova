// Compile-time tests of the shape table's types (`src/shapes.ts`): `tsc -p packages/sdk` fails if a line
// marked @ts-expect-error compiles, or if a valid line does not. Never executed. They hold that an option added only to
// an interface, or only to the table, does not compile, also in one member of a union.

import type { PiiOptions, Spec } from "../src/chain.ts";
import type { ChainFields, CheckEntry, ComputeEntry } from "../src/define.ts";
import { closed, forms, tagged } from "../src/shapes.ts";

// ── One object of options ──

interface One {
  readonly name: string;
  readonly list?: readonly string[];
  readonly nested?: { readonly a: string; readonly b?: number };
  readonly either?: boolean | { readonly post?: string };
  readonly byName?: { readonly [name: string]: { readonly run: () => void } };
}
const NESTED = { keys: { a: "any", b: "any" } } as const;
const EITHER = { keys: { post: "any" }, or: "boolean" } as const;
const BY_NAME = { each: { keys: { run: "any" } } } as const;

export const whole = closed<One>()({ name: "any", list: "any", nested: NESTED, either: EITHER, byName: BY_NAME });
// @ts-expect-error: an option of the interface is missing
export const missing = closed<One>()({ name: "any", nested: NESTED, either: EITHER, byName: BY_NAME });
// @ts-expect-error: an option the interface does not have
export const extra = closed<One>()({ name: "any", list: "any", nested: NESTED, either: EITHER, byName: BY_NAME, more: "any" });
// @ts-expect-error: an object of options left unjudged
export const unjudged = closed<One>()({ name: "any", list: "any", nested: "any", either: EITHER, byName: BY_NAME });
// @ts-expect-error: an option missing one level down
export const missingBelow = closed<One>()({ name: "any", list: "any", nested: { keys: { a: "any" } }, either: EITHER, byName: BY_NAME });
// @ts-expect-error: an option one level down the interface does not have
export const extraBelow = closed<One>()({ name: "any", list: "any", nested: { keys: { a: "any", b: "any", c: "any" } }, either: EITHER, byName: BY_NAME });
// @ts-expect-error: the other kind of value the place takes is not said
export const noOr = closed<One>()({ name: "any", list: "any", nested: NESTED, either: { keys: { post: "any" } }, byName: BY_NAME });
// @ts-expect-error: a map of option objects left unjudged
export const unjudgedMap = closed<One>()({ name: "any", list: "any", nested: NESTED, either: EITHER, byName: { each: "any" } });

// ── A union told apart by one option ──

type F = ChainFields;
const FIVE = {
  unique: { unique: "any", message: "any" },
  where: { where: "any", message: "any" },
  caller: { caller: "any", message: "any", field: "any" },
  test: { uses: "any", test: "any", message: "any", field: "any" },
  batch: { uses: "any", batch: "any", message: "any", field: "any" },
} as const;

export const five = forms<CheckEntry<F>>()(FIVE);
// @ts-expect-error: a form of the contract is missing
export const newForm = forms<CheckEntry<F> | { readonly exclude: string; readonly message: string }>()(FIVE);
// @ts-expect-error: an option of every form is missing
export const newOption = forms<CheckEntry<F> & { readonly note?: string }>()(FIVE);
// @ts-expect-error: an option only another form has
export const foreign = forms<ComputeEntry<F, string>>()({ get: { uses: "any", get: "any" }, formula: { formula: "any", uses: "any" } });

// ── A union judged by all its options together ──

const PII = { sensitive: "any", lookup: "any", ai: "any", erase: "any" } as const;
export const pii = closed<PiiOptions<Spec>>()(PII);
// @ts-expect-error: the option of a new member is missing
export const newMember = closed<PiiOptions<Spec> | { readonly vault: true }>()(PII);

// ── A union told apart by a tag ──

type Kinds = { readonly kind: "a"; readonly size: number } | { readonly kind: "b" | "c"; readonly name: string };
const SIZED = { kind: "any", size: "any" } as const;
const NAMED = { kind: "any", name: "any" } as const;
export const kinds = tagged<Kinds, "kind">("kind")({ a: SIZED, b: NAMED, c: NAMED });
// @ts-expect-error: a kind is missing
export const missingKind = tagged<Kinds, "kind">("kind")({ a: SIZED, b: NAMED });
// @ts-expect-error: a kind without one of its options
export const shortKind = tagged<Kinds, "kind">("kind")({ a: SIZED, b: { kind: "any" }, c: NAMED });
