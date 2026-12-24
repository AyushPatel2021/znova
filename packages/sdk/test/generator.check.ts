// Compile-time checks of generator recipes (decisions 7.26 part 5): each field takes only the recipe kinds of its
// kind, a required field never a null share, an enum only its own values, and computed, `children` and `file`
// fields no recipe at all. `pnpm typecheck` runs this file; every `@ts-expect-error` must stay an error.

import { extendGenerator, generator, recipe } from "../src/index.ts";

type S<K extends string, R extends boolean = false, V extends string = never, C extends boolean = false> = {
  readonly kind: K;
  readonly target: never;
  readonly required: R;
  readonly computed: C;
  readonly readonly: false;
  readonly values: V;
};

declare module "../src/rows.ts" {
  interface Models {
    "gen:order": {
      readonly number: S<"string", true>;
      readonly quantity: S<"int">;
      readonly price: S<"money", true>;
      readonly rate: S<"decimal">;
      readonly ordered_on: S<"date">;
      readonly ordered_at: S<"datetime">;
      readonly state: S<"enum", true, "draft" | "done">;
      readonly urgent: S<"bool">;
      readonly email: S<"email">;
      readonly phone: S<"phone">;
      readonly site: S<"url">;
      readonly customer: S<"ref">;
      readonly tags: S<"ref_many">;
      readonly extra: S<"json">;
      readonly lines: S<"children">;
      readonly photo: S<"file">;
      readonly total: S<"money", false, never, true>;
    };
  }
}

export const Valid = generator("gen:order", {
  fields: {
    number: recipe.pattern("SO-{n:6}"),
    quantity: recipe.int(1, 10, { null: 0.1 }),
    price: recipe.money("1.00", "99.00", { dist: "normal" }),
    rate: recipe.decimal("0.1", "0.9"),
    ordered_on: recipe.date(-30, 0),
    ordered_at: recipe.instant(-30, 0),
    state: recipe.enum({ draft: 1, done: 2 }),
    urgent: recipe.bool(0.1),
    email: recipe.fake("email"),
    phone: recipe.fake("phone"),
    site: recipe.pattern("https://site-{n}.demo.invalid"),
    customer: recipe.pick({ dist: "zipf" }),
    tags: recipe.fn("someTags"),
    extra: recipe.fn("someData"),
  },
  children: { lines: { min: 1, max: 5 } },
  trashed: 0.05,
});

export const FnEverywhere = generator("gen:order", { fields: { number: recipe.fn("numbers"), state: recipe.fn("states"), urgent: recipe.fn("flags") } });

// A model not in the registry yet takes any recipe on any field.
export const Loose = generator("gen:unbuilt", { fields: { anything: recipe.int(1, 2), other: recipe.fake("city") }, children: { kids: { min: 0, max: 1 } } });

// @ts-expect-error a required field never takes a null share
export const RequiredNull = generator("gen:order", { fields: { number: recipe.pattern("SO-{n}", { null: 0.1 }) } });

// @ts-expect-error an int field takes no text recipe
export const IntText = generator("gen:order", { fields: { quantity: recipe.text(1, 2) } });

// @ts-expect-error a money field takes money, not decimal
export const MoneyDecimal = generator("gen:order", { fields: { price: recipe.decimal("1", "2") } });

// @ts-expect-error a date field takes date, not instant
export const DateInstant = generator("gen:order", { fields: { ordered_on: recipe.instant(-1, 0) } });

// @ts-expect-error an enum recipe weighs only the field's values
export const EnumOther = generator("gen:order", { fields: { state: recipe.enum({ draft: 1, archived: 1 }) } });

// @ts-expect-error an email field takes only the catalogue's email
export const EmailName = generator("gen:order", { fields: { email: recipe.fake("person.name") } });

// @ts-expect-error an email field takes no pattern, so no real-looking address can be written
export const EmailPattern = generator("gen:order", { fields: { email: recipe.pattern("a{n}@real.example") } });

// @ts-expect-error a ref field takes a pick, not an int
export const RefInt = generator("gen:order", { fields: { customer: recipe.int(1, 2) } });

// @ts-expect-error a computed field is never given
export const Computed = generator("gen:order", { fields: { total: recipe.money("1", "2") } });

// @ts-expect-error a children field is counted in children, never given a recipe
export const ChildrenRecipe = generator("gen:order", { fields: { lines: recipe.fn("lines") } });

// @ts-expect-error a file field is never generated
export const FileRecipe = generator("gen:order", { fields: { photo: recipe.fn("photos") } });

// @ts-expect-error children counts only for children fields
export const NotChildren = generator("gen:order", { fields: {}, children: { customer: { min: 1, max: 2 } } });

// @ts-expect-error an unknown field
export const Unknown = generator("gen:order", { fields: { nope: recipe.int(1, 2) } });

// @ts-expect-error an extension gives no trashed share
export const ExtendTrash = extendGenerator("gen:order", { fields: { quantity: recipe.int(1, 2) }, trashed: 0.1 });

export const Extend = extendGenerator("gen:order", { fields: { quantity: recipe.int(1, 2, { dist: "zipf" }) } });
