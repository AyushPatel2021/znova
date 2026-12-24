// The fake catalogue of volume generators (decisions 7.26 part 5, "Clearly fake personal data"): plainly invented
// values for personal fields, combined from short built-in lists. Emails end in `@demo.invalid` (a name reserved
// never to resolve), phone numbers come from the block set aside for fiction (`+1 <area> 555 0100` to `0199`), and
// names, streets, cities and companies are invented. A generator reads no file and no outside source, so no real
// person's data can enter through it. The lists are the shared specification's (`spec/vectors/generate.json`
// `catalogue`, written by `tools/generate_vectors.py`); a test holds them equal.

import { type Draws, draws, PERSON_STREAM, rowSeed, streamKey } from "./generate-counter.ts";

/** What the catalogue writes, by kind. */
export type FakeKind = "person.given" | "person.family" | "person.name" | "email" | "phone" | "street" | "city" | "postcode" | "company";
export const FAKE_KINDS: readonly FakeKind[] = Object.freeze(["person.given", "person.family", "person.name", "email", "phone", "street", "city", "postcode", "company"]);

/** Every catalogue email's domain: `.invalid` never resolves (RFC 2606). */
export const EMAIL_DOMAIN = "demo.invalid";

/** Words of the `text` recipe. */
export const WORDS: readonly string[] = Object.freeze([
  "amber", "anchor", "apple", "arrow", "autumn", "basket", "beacon", "birch", "blanket", "bridge", "bright", "brook",
  "cable", "candle", "canvas", "cedar", "chalk", "circle", "clear", "cloud", "copper", "corner", "cotton", "crystal",
  "daisy", "delta", "desk", "dune", "early", "echo", "ember", "engine", "fabric", "feather", "fern", "field", "flint",
  "forest", "frame", "garden", "gentle", "glass", "granite", "harbor", "hazel", "hollow", "honey", "island", "ivory",
  "jasper", "kettle", "lantern", "leaf", "linen", "maple", "marble", "meadow", "metal", "mint", "morning", "moss",
  "needle", "north", "oak", "ocean", "olive", "orbit", "paper", "pebble", "pepper", "pine", "plain", "plaster",
  "pocket", "quarry", "quiet", "rain", "ribbon", "river", "road", "saddle", "sage", "salt", "sand", "shadow", "silver",
  "slate", "smooth", "spring", "square", "steady", "stone", "summer", "table", "thread", "timber", "tower", "valley",
  "velvet", "violet", "wagon", "walnut", "water", "willow", "window", "winter", "wool", "yellow",
]);

/** Given names. */
export const GIVEN: readonly string[] = Object.freeze([
  "Ada", "Alma", "Arlo", "Basil", "Bea", "Cal", "Cleo", "Dara", "Dev", "Edda", "Eli", "Esme", "Finn", "Flora", "Gus",
  "Hana", "Hugo", "Ines", "Ivo", "Jada", "Jonah", "Juno", "Kai", "Kira", "Lars", "Lena", "Lio", "Mae", "Milo", "Nadia",
  "Nico", "Nora", "Odile", "Omar", "Opal", "Pia", "Quin", "Rafa", "Remy", "Rosa", "Sami", "Selma", "Teo", "Tilda",
  "Uma", "Vera", "Wren", "Xavi", "Yara", "Zane", "Zoe", "Ansel", "Brin", "Corin", "Delphi", "Emrys", "Fenna", "Galen",
  "Halle", "Isak", "Jorie", "Kesia", "Lumi", "Marek",
]);

/** Invented family names. */
export const FAMILY: readonly string[] = Object.freeze([
  "Ambervale", "Ashcombe", "Birchwick", "Brambleton", "Cindermoor", "Clovershaw", "Dapplegate", "Duskwell",
  "Elmsworth", "Fallowmere", "Fernhollow", "Flintwhistle", "Glimmerby", "Gorsedale", "Hazelquill", "Heathersong",
  "Ivywick", "Juniperly", "Kestrelmoor", "Lanternby", "Larkspire", "Marlowick", "Mossbury", "Nettlecombe", "Oakenmere",
  "Pebblewick", "Quillfeather", "Rookhaven", "Rushmere", "Sorrelby", "Thistledown", "Umberwick", "Vellacott",
  "Willowmere", "Wrenfield", "Yarrowby", "Zephyrine", "Alderquay", "Bracken", "Copperfield", "Dovewick", "Emberlane",
  "Foxglove", "Gladwyn", "Hollowell", "Inglemere", "Jessamy", "Kindlewood",
]);

/** Invented street names. */
export const STREETS: readonly string[] = Object.freeze([
  "Amberglow", "Brightfern", "Cobblewind", "Dewmere", "Elderglade", "Foxbright", "Glenhollow", "Hollyreach",
  "Ironbark", "Juniperhill", "Kettlebrook", "Lindenfold", "Mapleshade", "Nightjar", "Orchardgate", "Pinecrest",
  "Quarrystone", "Ravenhill", "Silverbirch", "Tansywood", "Underhill", "Vintner", "Wildrose", "Yewbank",
]);

/** Street kinds. */
export const STREET_SUFFIXES: readonly string[] = Object.freeze([
  "Street", "Lane", "Road", "Way", "Avenue", "Close", "Row",
]);

/** Invented city names. */
export const CITIES: readonly string[] = Object.freeze([
  "Ambermouth", "Brindlecross", "Cobbleford", "Dawnhaven", "Emberlee", "Fennmouth", "Glimmerton", "Hollowquay",
  "Ivoryport", "Junipera", "Kestrelholm", "Lanternmouth", "Mossford", "Nettleby", "Orchardine", "Pebbleport",
  "Quillhaven", "Rookmere", "Sablewick", "Thornquay", "Umbervale", "Vellmouth", "Willowcross", "Yarrowmere",
]);

/** Invented company names. */
export const COMPANIES: readonly string[] = Object.freeze([
  "Brightloom", "Cobaltreach", "Driftmark", "Elmspark", "Fernbridge", "Glasswing", "Harborlight", "Ironquill",
  "Junebrook", "Kilnworth", "Lumenfield", "Mapleforge", "Nimbleway", "Oakharbor", "Pinewhistle", "Quartzline",
  "Riverkite", "Stonebarrow", "Tidewell", "Upland", "Vantleaf", "Wickerlight", "Yellowfin", "Zestwood",
]);

/** Company kinds. */
export const COMPANY_SUFFIXES: readonly string[] = Object.freeze([
  "Works", "Trading", "Supply", "Studio", "Makers", "Labs", "Goods", "Collective",
]);

/** Area codes for the fiction block `555 0100` to `0199`. */
export const AREA_CODES: readonly string[] = Object.freeze([
  "201", "202", "212", "303", "312", "415", "503", "617", "702", "808",
]);

/** One record's invented person, shared by its person.* and email fields so they agree. */
export interface Person {
  readonly given: string;
  readonly family: string;
}

function at(list: readonly string[], row: Draws): string {
  return row.pick(list);
}

// The last person stream's key: a page asks for one model's people again and again, and the key is three steps
// and two hashes. A cache of the pure function's input, so the values stay the same.
let lastStream: { readonly seed: bigint; readonly model: string; readonly key: bigint } | undefined;

/** The invented person of item `index` of `model` (the record-level `person` stream). */
export function personOf(seed: bigint, model: string, index: bigint): Person {
  if (lastStream?.seed !== seed || lastStream.model !== model) lastStream = { seed, model, key: streamKey(seed, model, PERSON_STREAM) };
  const row = draws(rowSeed(lastStream.key, index));
  const given = at(GIVEN, row);
  return { given, family: at(FAMILY, row) };
}

/**
 * The catalogue's value of kind `what` for item `index`: `row` the field's own draws (from draw 1), used by the
 * kinds that do not come from the record's person.
 */
export function fakeValue(what: FakeKind, row: Draws, seed: bigint, model: string, index: bigint): string {
  switch (what) {
    case "person.given":
      return personOf(seed, model, index).given;
    case "person.family":
      return personOf(seed, model, index).family;
    case "person.name": {
      const p = personOf(seed, model, index);
      return `${p.given} ${p.family}`;
    }
    case "email": {
      const p = personOf(seed, model, index);
      return `${p.given}.${p.family}.${index}@${EMAIL_DOMAIN}`.toLowerCase();
    }
    case "phone": {
      const area = at(AREA_CODES, row);
      return `+1${area}55501${String(row.below(100n)).padStart(2, "0")}`;
    }
    case "street": {
      const number = 1n + row.below(999n);
      const name = at(STREETS, row);
      return `${number} ${name} ${at(STREET_SUFFIXES, row)}`;
    }
    case "city":
      return at(CITIES, row);
    case "postcode":
      return String(10_000n + row.below(90_000n));
    case "company": {
      const name = at(COMPANIES, row);
      return `${name} ${at(COMPANY_SUFFIXES, row)}`;
    }
    default:
      throw new RangeError(`unknown fake kind ${JSON.stringify(what)}`);
  }
}
