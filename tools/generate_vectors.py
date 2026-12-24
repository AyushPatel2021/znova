#!/usr/bin/env python3
"""The generator vectors: spec/vectors/generate.json, the one exact specification of volume generator values.

    tools/generate_vectors.py            write spec/vectors/generate.json
    tools/generate_vectors.py --stdout   print it (tools/check_repo.py compares it with the committed file)

Every implementation of the generators' value function (the SDK's `packages/sdk/src/generate-*.ts`, and the Rust
one `zn generate` runs) must give these values exactly (docs/decisions.md 7.26 part 5, "Determinism"). They come
from this file alone, written from the specification below with Python's integers, so a mistake two
implementations share cannot pass. Standard library only; the output is the same bytes on every Python version.

The specification, all arithmetic on unsigned 64-bit words (wrapping) unless said otherwise:

- mix64(z): the SplitMix64 finalizer. z = (z ^ z >> 30) * 0xBF58476D1CE4E5B9; z = (z ^ z >> 27) *
  0x94D049BB133111EB; z ^ z >> 31.
- step(x) = mix64(x + GAMMA), GAMMA = 0x9E3779B97F4A7C15.
- text64(s): FNV-1a 64 over the UTF-8 bytes of s (offset 0xCBF29CE484222325, prime 0x100000001B3).
- The stream key of a field: step(step(step(seed) ^ text64(model)) ^ text64(field)), `model` the model's stable key
  (`<module>:<stable id>`) and `field` the field's stable key (`<declaring module>:<stable id>`). Two reserved
  field keys without a colon, so never a field's: `person` (the record's invented person, shared by every
  person.* and email field of the record so they agree) and `trashed` (whether the record is written trashed).
- The row seed of item `index` (0 to 2^63 - 1): step(key ^ index). It is what a `fn` recipe is handed per row.
- Draw j of a row (j = 0, 1, ...): mix64(row seed + (j + 1) * GAMMA), the SplitMix64 sequence seeded with the row
  seed. Draw 0 is the null draw (a recipe with a null share is null when below(draw 0, 10000) < its share); a
  value's draws start at draw 1, so adding a null share never changes the values that stay.
- below(d, n) = floor(d * n / 2^64), for 1 <= n <= 2^62: a position in [0, n).
- Distributions over n = hi - lo + 1 positions (1 <= n <= 2^62), each giving lo + a position:
  uniform: below(d1, n). normal (Irwin-Hall of four draws, a bell over the range): floor((d1 + d2 + d3 + d4) * n /
  2^66), the sum not wrapped. zipf (ranks in octaves, a share falling as 1 / rank): L = the bit length of n, o =
  below(d1, L), first = 2^o, last = min(2^(o + 1) - 1, n), position = first + below(d2, last - first + 1) - 1.
- Shares are integers in basis points (0 to 10000, of 10000): a share s holds when below(d, 10000) < s.
- int: the distribution over [min, max]. decimal and money: over [min * 10^scale, max * 10^scale] in units, written
  as the canonical decimal at the field's scale (a span over 2^62 units at the field's scale is refused by zn
  check). date: uniform over [start date + from, start date + to] days.
  instant: uniform over [start + from * 86400, start + to * 86400] seconds (the run's start an instant
  YYYY-MM-DDTHH:MM:SSZ in the years 1900 to 2200, from and to at most 36525 days either way). enum: below(d1, the weights' sum)
  walks the weights in their order. bool: true when the share holds on d1. text: a word count uniform over
  [min, max] on d1, then each word words[below(d, len(words))] on the next draws, joined by one space, the first
  letter upper-cased. pick: the distribution over [0, targets - 1], a position among the targets. pattern: no
  draw; `{n}` the item index, `{n:W}` it zero-padded to W digits (1 to 20), `{{` and `}}` a brace.
  fake (the catalogue, plainly invented values): person.given, person.family and person.name from the `person`
  stream (given = given[below(d1, len)], family = family[below(d2, len)], name "<given> <family>"); email
  "<given>.<family>.<index>@demo.invalid" lower-cased, from the same person; phone "+1" + area_codes[below(d1,
  len)] + "55501" + below(d2, 100) in two digits (the numbers set aside for fiction); street "<1 + below(d1, 999)>
  <streets[below(d2, len)]> <street_suffixes[below(d3, len)]>"; city cities[below(d1, len)]; postcode the five
  digits of 10000 + below(d1, 90000); company "<companies[below(d1, len)]> <company_suffixes[below(d2, len)]>".
  Phone, street, city, postcode and company draw d1.. from the field's own stream; a null share on a person.* or
  email field reads draw 0 of that field's own stream, never the person stream.
- children: a parent's child count is the distribution over [min, max] on the children field's stream, from d1.
  trashed: a record is written trashed when the share holds on d1 of the `trashed` stream.

Values are written as text: int and pick decimal text, decimal and money canonical (a point and exactly `scale`
digits when scale > 0, `-` only before a non-zero value), date YYYY-MM-DD, instant YYYY-MM-DDTHH:MM:SSZ, bool a
JSON boolean, null for null.
"""

import json
import sys
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

# Relative to the repository root (tools/check_repo.py runs this file from the git index, on stdin).
OUT = "spec/vectors/generate.json"
MASK = (1 << 64) - 1
GAMMA = 0x9E37_79B9_7F4A_7C15
FNV_OFFSET = 0xCBF2_9CE4_8422_2325
FNV_PRIME = 0x0000_0100_0000_01B3
MAX_SPAN = 1 << 62
BASIS = 10_000
MAX_INDEX = (1 << 63) - 1
EMAIL_DOMAIN = "demo.invalid"

# The catalogue: short built-in lists of plainly invented values, ASCII letters only (so an email needs no folding).
WORDS = [
    "amber", "anchor", "apple", "arrow", "autumn", "basket", "beacon", "birch", "blanket", "bridge", "bright",
    "brook", "cable", "candle", "canvas", "cedar", "chalk", "circle", "clear", "cloud", "copper", "corner",
    "cotton", "crystal", "daisy", "delta", "desk", "dune", "early", "echo", "ember", "engine", "fabric", "feather",
    "fern", "field", "flint", "forest", "frame", "garden", "gentle", "glass", "granite", "harbor", "hazel",
    "hollow", "honey", "island", "ivory", "jasper", "kettle", "lantern", "leaf", "linen", "maple", "marble",
    "meadow", "metal", "mint", "morning", "moss", "needle", "north", "oak", "ocean", "olive", "orbit", "paper",
    "pebble", "pepper", "pine", "plain", "plaster", "pocket", "quarry", "quiet", "rain", "ribbon", "river", "road",
    "saddle", "sage", "salt", "sand", "shadow", "silver", "slate", "smooth", "spring", "square", "steady", "stone",
    "summer", "table", "thread", "timber", "tower", "valley", "velvet", "violet", "wagon", "walnut", "water",
    "willow", "window", "winter", "wool", "yellow",
]
GIVEN = [
    "Ada", "Alma", "Arlo", "Basil", "Bea", "Cal", "Cleo", "Dara", "Dev", "Edda", "Eli", "Esme", "Finn", "Flora",
    "Gus", "Hana", "Hugo", "Ines", "Ivo", "Jada", "Jonah", "Juno", "Kai", "Kira", "Lars", "Lena", "Lio", "Mae",
    "Milo", "Nadia", "Nico", "Nora", "Odile", "Omar", "Opal", "Pia", "Quin", "Rafa", "Remy", "Rosa", "Sami",
    "Selma", "Teo", "Tilda", "Uma", "Vera", "Wren", "Xavi", "Yara", "Zane", "Zoe", "Ansel", "Brin", "Corin",
    "Delphi", "Emrys", "Fenna", "Galen", "Halle", "Isak", "Jorie", "Kesia", "Lumi", "Marek",
]
FAMILY = [
    "Ambervale", "Ashcombe", "Birchwick", "Brambleton", "Cindermoor", "Clovershaw", "Dapplegate", "Duskwell",
    "Elmsworth", "Fallowmere", "Fernhollow", "Flintwhistle", "Glimmerby", "Gorsedale", "Hazelquill", "Heathersong",
    "Ivywick", "Juniperly", "Kestrelmoor", "Lanternby", "Larkspire", "Marlowick", "Mossbury", "Nettlecombe",
    "Oakenmere", "Pebblewick", "Quillfeather", "Rookhaven", "Rushmere", "Sorrelby", "Thistledown", "Umberwick",
    "Vellacott", "Willowmere", "Wrenfield", "Yarrowby", "Zephyrine", "Alderquay", "Bracken", "Copperfield",
    "Dovewick", "Emberlane", "Foxglove", "Gladwyn", "Hollowell", "Inglemere", "Jessamy", "Kindlewood",
]
STREETS = [
    "Amberglow", "Brightfern", "Cobblewind", "Dewmere", "Elderglade", "Foxbright", "Glenhollow", "Hollyreach",
    "Ironbark", "Juniperhill", "Kettlebrook", "Lindenfold", "Mapleshade", "Nightjar", "Orchardgate", "Pinecrest",
    "Quarrystone", "Ravenhill", "Silverbirch", "Tansywood", "Underhill", "Vintner", "Wildrose", "Yewbank",
]
STREET_SUFFIXES = ["Street", "Lane", "Road", "Way", "Avenue", "Close", "Row"]
CITIES = [
    "Ambermouth", "Brindlecross", "Cobbleford", "Dawnhaven", "Emberlee", "Fennmouth", "Glimmerton", "Hollowquay",
    "Ivoryport", "Junipera", "Kestrelholm", "Lanternmouth", "Mossford", "Nettleby", "Orchardine", "Pebbleport",
    "Quillhaven", "Rookmere", "Sablewick", "Thornquay", "Umbervale", "Vellmouth", "Willowcross", "Yarrowmere",
]
COMPANIES = [
    "Brightloom", "Cobaltreach", "Driftmark", "Elmspark", "Fernbridge", "Glasswing", "Harborlight", "Ironquill",
    "Junebrook", "Kilnworth", "Lumenfield", "Mapleforge", "Nimbleway", "Oakharbor", "Pinewhistle", "Quartzline",
    "Riverkite", "Stonebarrow", "Tidewell", "Upland", "Vantleaf", "Wickerlight", "Yellowfin", "Zestwood",
]
COMPANY_SUFFIXES = ["Works", "Trading", "Supply", "Studio", "Makers", "Labs", "Goods", "Collective"]
AREA_CODES = ["201", "202", "212", "303", "312", "415", "503", "617", "702", "808"]

DESCRIPTION = (
    "The generator specification every implementation passes exactly (docs/decisions.md 7.26 part 5, "
    "Determinism), generated by tools/generate_vectors.py, whose header holds the full specification; never edit by "
    "hand. Words (u64) are decimal text. catalogue: the built-in lists, in order. text64: {text, hash}. mix64: {x, "
    "mix}. streams: {seed, model, field, key, rows: [{index, seed (the row seed), draws (draws 0 to 3)}]}. values: "
    "{seed, model, field, recipe (as dist/generators.json holds it), start? (instant, date and instant recipes), "
    "scale? (decimal and money), targets? (pick), items: [[index, value]]}. children: {seed, model, field, min, max, "
    "dist, items: [[index, count]]}. trashed: {seed, model, share_bp, items: [[index, trashed]]}.")


# ── The counter-based generator ──

def mix64(z: int) -> int:
    z &= MASK
    z = ((z ^ (z >> 30)) * 0xBF58_476D_1CE4_E5B9) & MASK
    z = ((z ^ (z >> 27)) * 0x94D0_49BB_1331_11EB) & MASK
    return z ^ (z >> 31)


def step(x: int) -> int:
    return mix64(x + GAMMA)


def text64(s: str) -> int:
    h = FNV_OFFSET
    for b in s.encode("utf-8"):
        h = ((h ^ b) * FNV_PRIME) & MASK
    return h


def stream_key(seed: int, model: str, field: str) -> int:
    return step(step(step(seed) ^ text64(model)) ^ text64(field))


def row_seed(key: int, index: int) -> int:
    assert 0 <= index <= MAX_INDEX, index
    return step(key ^ index)


def draw(row: int, j: int) -> int:
    return mix64(row + (j + 1) * GAMMA)


class Row:
    """The draws of one row from draw 1 on (draw 0 is the null draw, read apart)."""

    def __init__(self, seed: int) -> None:
        self.seed = seed
        self.j = 0

    def next(self) -> int:
        self.j += 1
        return draw(self.seed, self.j)


def below(d: int, n: int) -> int:
    assert 1 <= n <= MAX_SPAN, n
    return (d * n) >> 64


def share(d: int, bp: int) -> bool:
    assert 0 <= bp <= BASIS, bp
    return below(d, BASIS) < bp


def position(row: Row, dist: str, n: int) -> int:
    assert 1 <= n <= MAX_SPAN, n
    if dist == "uniform":
        return below(row.next(), n)
    if dist == "normal":
        total = sum(row.next() for _ in range(4))
        return (total * n) >> 66
    assert dist == "zipf", dist
    octave = below(row.next(), n.bit_length())
    first = 1 << octave
    last = min((1 << (octave + 1)) - 1, n)
    return first + below(row.next(), last - first + 1) - 1


def in_range(row: Row, dist: str, lo: int, hi: int) -> int:
    assert lo <= hi, (lo, hi)
    out = lo + position(row, dist, hi - lo + 1)
    assert lo <= out <= hi
    return out


# ── Values ──

def units(text: str, scale: int) -> int:
    neg = text.startswith("-")
    whole, _, frac = text.lstrip("-").partition(".")
    assert len(frac) <= scale, (text, scale)
    u = int(whole) * 10**scale + int((frac + "0" * scale)[:scale] or "0")
    return -u if neg else u


def decimal_text(u: int, scale: int) -> str:
    body = str(abs(u)).rjust(scale + 1, "0")
    out = body if scale == 0 else f"{body[:-scale]}.{body[-scale:]}"
    return f"-{out}" if u < 0 else out


def start_of(text: str) -> datetime:
    assert text.endswith("Z") and len(text) == 20, text
    at = datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    assert 1900 <= at.year <= 2200, text
    return at


def pattern_text(pattern: str, index: int) -> str:
    out, i = [], 0
    while i < len(pattern):
        c = pattern[i]
        if pattern.startswith("{{", i) or pattern.startswith("}}", i):
            out.append(c)
            i += 2
        elif c == "{":
            end = pattern.index("}", i)
            part = pattern[i + 1:end]
            if part == "n":
                out.append(str(index))
            else:
                name, _, width = part.partition(":")
                assert name == "n" and width.isdigit() and 1 <= int(width) <= 20, part
                out.append(str(index).rjust(int(width), "0"))
            i = end + 1
        else:
            assert c != "}", pattern
            out.append(c)
            i += 1
    return "".join(out)


def person(seed: int, model: str, index: int) -> tuple[str, str]:
    row = Row(row_seed(stream_key(seed, model, "person"), index))
    return GIVEN[below(row.next(), len(GIVEN))], FAMILY[below(row.next(), len(FAMILY))]


def fake(what: str, row: Row, seed: int, model: str, index: int) -> str:
    if what in ("person.given", "person.family", "person.name", "email"):
        given, family = person(seed, model, index)
        return {"person.given": given, "person.family": family, "person.name": f"{given} {family}",
                "email": f"{given}.{family}.{index}@{EMAIL_DOMAIN}".lower()}[what]
    if what == "phone":
        area = AREA_CODES[below(row.next(), len(AREA_CODES))]
        return f"+1{area}55501{below(row.next(), 100):02d}"
    if what == "street":
        number = 1 + below(row.next(), 999)
        return f"{number} {STREETS[below(row.next(), len(STREETS))]} " \
               f"{STREET_SUFFIXES[below(row.next(), len(STREET_SUFFIXES))]}"
    if what == "city":
        return CITIES[below(row.next(), len(CITIES))]
    if what == "postcode":
        return str(10_000 + below(row.next(), 90_000))
    assert what == "company", what
    return f"{COMPANIES[below(row.next(), len(COMPANIES))]} {COMPANY_SUFFIXES[below(row.next(), len(COMPANY_SUFFIXES))]}"


def value(case: dict, index: int):
    recipe, seed, model = case["recipe"], int(case["seed"]), case["model"]
    seed_of_row = row_seed(stream_key(seed, model, case["field"]), index)
    if "null_bp" in recipe and share(draw(seed_of_row, 0), recipe["null_bp"]):
        return None
    row = Row(seed_of_row)
    kind = recipe["kind"]
    if kind == "int":
        return str(in_range(row, recipe["dist"], int(recipe["min"]), int(recipe["max"])))
    if kind in ("decimal", "money"):
        s = case["scale"]
        return decimal_text(in_range(row, recipe["dist"], units(recipe["min"], s), units(recipe["max"], s)), s)
    if kind == "date":
        day = start_of(case["start"]).date()
        return (day + timedelta(days=in_range(row, "uniform", recipe["from"], recipe["to"]))).isoformat()
    if kind == "instant":
        at = start_of(case["start"])
        offset = in_range(row, "uniform", recipe["from"] * 86_400, recipe["to"] * 86_400)
        return (at + timedelta(seconds=offset)).strftime("%Y-%m-%dT%H:%M:%SZ")
    if kind == "enum":
        x = below(row.next(), sum(w for _, w in recipe["weights"]))
        for key, weight in recipe["weights"]:
            if x < weight:
                return key
            x -= weight
        raise AssertionError("unreachable")
    if kind == "bool":
        return share(row.next(), recipe["share_bp"])
    if kind == "text":
        count = in_range(row, "uniform", recipe["min"], recipe["max"])
        text = " ".join(WORDS[below(row.next(), len(WORDS))] for _ in range(count))
        return text[0].upper() + text[1:]
    if kind == "pick":
        return str(in_range(row, recipe["dist"], 0, case["targets"] - 1))
    if kind == "pattern":
        return pattern_text(recipe["pattern"], index)
    assert kind == "fake", kind
    return fake(recipe["fake"], row, seed, model, index)


# ── The cases ──

SEEDS = ["0", "1", "42", str(MASK), "6148914691236517205"]
INDEXES = [0, 1, 2, 3, 7, 999, 1_000_000, 2**32, 2**53 + 1, MAX_INDEX]


def recipes() -> list[dict]:
    """Every recipe kind, each distribution, the edges of each range and of the limits."""
    out = []
    def add(field: str, recipe: dict, **extra) -> None:
        out.append({"field": field, "recipe": recipe, **extra})
    for dist in ("uniform", "normal", "zipf"):
        add("sales:3", {"kind": "int", "min": "1", "max": "100", "dist": dist})
        add("sales:4", {"kind": "int", "min": "-50", "max": "50", "dist": dist, "null_bp": 2500})
        add("sales:5", {"kind": "int", "min": "0", "max": str(MAX_SPAN - 1), "dist": dist})
        add("sales:6", {"kind": "decimal", "min": "0.50", "max": "999.99", "dist": dist}, scale=2)
        add("sales:7", {"kind": "money", "min": "-10", "max": "10", "dist": dist}, scale=3)
        add("sales:8", {"kind": "pick", "dist": dist}, targets=1000)
    add("sales:9", {"kind": "int", "min": "7", "max": "7", "dist": "uniform"})
    add("sales:10", {"kind": "int", "min": "-9223372036854775808", "max": str(-(1 << 63) + MAX_SPAN - 1),
                     "dist": "uniform"})
    add("sales:11", {"kind": "int", "min": str((1 << 63) - MAX_SPAN), "max": str((1 << 63) - 1), "dist": "zipf"})
    add("sales:12", {"kind": "decimal", "min": "0", "max": "1", "dist": "uniform"}, scale=0)
    add("sales:13", {"kind": "decimal", "min": "-0.000001", "max": "0.000001", "dist": "normal"}, scale=6)
    add("sales:14", {"kind": "date", "from": -365, "to": 0}, start="2026-01-01T00:00:00Z")
    add("sales:15", {"kind": "date", "from": -36525, "to": 36525, "null_bp": 5000}, start="2024-02-29T23:59:59Z")
    add("sales:16", {"kind": "instant", "from": -30, "to": 0}, start="2026-12-25T12:34:56Z")
    add("sales:17", {"kind": "instant", "from": 0, "to": 0}, start="2000-01-01T00:00:00Z")
    add("sales:18", {"kind": "enum", "weights": [["draft", 3], ["confirmed", 5], ["cancelled", 1]]})
    add("sales:19", {"kind": "enum", "weights": [["only", 1]], "null_bp": 10000})
    add("sales:20", {"kind": "bool", "share_bp": 3000})
    add("sales:21", {"kind": "bool", "share_bp": 0})
    add("sales:22", {"kind": "bool", "share_bp": 10000, "null_bp": 1})
    add("sales:23", {"kind": "text", "min": 1, "max": 1})
    add("sales:24", {"kind": "text", "min": 3, "max": 12})
    add("sales:25", {"kind": "pick", "dist": "uniform"}, targets=1)
    add("sales:26", {"kind": "pick", "dist": "zipf"}, targets=MAX_SPAN)
    add("sales:27", {"kind": "pattern", "pattern": "SO-{n:6}"})
    add("sales:28", {"kind": "pattern", "pattern": "{{n}} {n} {n:20}}}"})
    add("sales:29", {"kind": "pattern", "pattern": "plain"})
    for i, what in enumerate(("person.given", "person.family", "person.name", "email", "phone", "street", "city",
                              "postcode", "company")):
        # One seed for all, so the person.* and email values of one record show the same invented person.
        add(f"contacts:{30 + i}", {"kind": "fake", "fake": what}, seed="42")
    add("contacts:40", {"kind": "fake", "fake": "email", "null_bp": 4000}, seed="42")
    return out


def text64_cases() -> list[dict]:
    return [{"text": t, "hash": str(text64(t))} for t in ("", "a", "sales:1", "person", "trashed", "contacts:12",
                                                            "zz_module_name:4294967295", "caf\u00e9:1")]


def mix64_cases() -> list[dict]:
    return [{"x": str(x), "mix": str(mix64(x))} for x in (0, 1, GAMMA, MASK, 1 << 63, 0x0123_4567_89AB_CDEF)]


def streams() -> list[dict]:
    out = []
    for seed in SEEDS:
        for model, field in (("sales:1", "sales:3"), ("contacts:1", "person"), ("contacts:1", "trashed"),
                             ("sales_invoicing:2", "invoicing:7")):
            key = stream_key(int(seed), model, field)
            rows = []
            for index in INDEXES[:4] + INDEXES[-2:]:
                r = row_seed(key, index)
                rows.append({"index": str(index), "seed": str(r), "draws": [str(draw(r, j)) for j in range(4)]})
            out.append({"seed": seed, "model": model, "field": field, "key": str(key), "rows": rows})
    return out


def check_value(case: dict, v) -> None:
    """Each value inside its recipe's promise: a second look, so a slip in a helper fails here."""
    recipe = case["recipe"]
    if v is None:
        assert "null_bp" in recipe, case
        return
    kind = recipe["kind"]
    if kind == "int":
        assert int(recipe["min"]) <= int(v) <= int(recipe["max"]), (case, v)
    elif kind in ("decimal", "money"):
        s = case["scale"]
        assert units(recipe["min"], s) <= units(v, s) <= units(recipe["max"], s) and decimal_text(units(v, s), s) == v
    elif kind == "date":
        day = start_of(case["start"]).date()
        assert recipe["from"] <= (date.fromisoformat(v) - day).days <= recipe["to"], (case, v)
    elif kind == "pick":
        assert 0 <= int(v) < case["targets"], (case, v)
    elif kind == "fake" and recipe["fake"] == "email":
        assert v.endswith(".invalid") and v == v.lower() and v.count("@") == 1, v
    elif kind == "fake" and recipe["fake"] == "phone":
        assert v.startswith("+1") and v[5:10] == "55501" and len(v) == 12, v


def values() -> list[dict]:
    out = []
    for n, case in enumerate(recipes()):
        model = "contacts:1" if case["field"].startswith("contacts:") else "sales:1"
        full = {"seed": SEEDS[n % len(SEEDS)], "model": model, **case}
        items = []
        for index in INDEXES:
            v = value(full, index)
            check_value(full, v)
            items.append([str(index), v])
        if "targets" in full:
            full["targets"] = str(full["targets"])
        out.append(full)
        full["items"] = items
    return out


def children() -> list[dict]:
    out = []
    for n, (lo, hi, dist) in enumerate(((1, 20, "normal"), (0, 3, "uniform"), (1, 1000, "zipf"), (5, 5, "uniform"),
                                        (0, 15000, "normal"))):
        seed, field = SEEDS[n % len(SEEDS)], "sales:6"
        key = stream_key(int(seed), "sales:1", field)
        items = [[str(i), str(in_range(Row(row_seed(key, i)), dist, lo, hi))] for i in INDEXES]
        out.append({"seed": seed, "model": "sales:1", "field": field, "min": lo, "max": hi, "dist": dist,
                    "items": items})
    return out


def trashed() -> list[dict]:
    out = []
    for n, bp in enumerate((500, 0, 10000, 1)):
        seed = SEEDS[n % len(SEEDS)]
        key = stream_key(int(seed), "sales:1", "trashed")
        items = [[str(i), share(Row(row_seed(key, i)).next(), bp)] for i in INDEXES]
        out.append({"seed": seed, "model": "sales:1", "share_bp": bp, "items": items})
    return out


def generate() -> str:
    for name, items in (("WORDS", WORDS), ("GIVEN", GIVEN), ("FAMILY", FAMILY), ("STREETS", STREETS),
                        ("STREET_SUFFIXES", STREET_SUFFIXES), ("CITIES", CITIES), ("COMPANIES", COMPANIES),
                        ("COMPANY_SUFFIXES", COMPANY_SUFFIXES)):
        assert len(set(items)) == len(items), f"{name} repeats an entry"
        assert all(i.isascii() and i.isalpha() for i in items), f"{name}: ASCII letters only"
    assert all(len(a) == 3 and a.isdigit() for a in AREA_CODES)
    catalogue = {"words": WORDS, "given": GIVEN, "family": FAMILY, "streets": STREETS,
                 "street_suffixes": STREET_SUFFIXES, "cities": CITIES, "companies": COMPANIES,
                 "company_suffixes": COMPANY_SUFFIXES, "area_codes": AREA_CODES, "email_domain": EMAIL_DOMAIN}
    lines = ["{", f'  "description": {json.dumps(DESCRIPTION)},', f'  "catalogue": {json.dumps(catalogue)},']
    for name, cases in (("text64", text64_cases()), ("mix64", mix64_cases()), ("streams", streams()),
                        ("values", values()), ("children", children()), ("trashed", trashed())):
        lines.append(f'  "{name}": [')
        lines += [f"    {json.dumps(c)}," for c in cases]
        lines[-1] = lines[-1].rstrip(",")
        lines.append("  ],")
    lines[-1] = "  ]"
    lines += ["}", ""]
    return "\n".join(lines)


def main() -> int:
    out = generate()
    if "--stdout" in sys.argv:
        sys.stdout.write(out)
    else:
        (Path(__file__).resolve().parent.parent / OUT).write_text(out)
        print(f"wrote {OUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
