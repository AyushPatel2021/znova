"""Regenerate modules/base/data/*.json, the reference data module base ships.

usage: python3 -I tools/base_data.py modules/base/data [cldr-49.0.0-json-full.zip already downloaded]

Sources (see DEPENDENCIES.md "Data sources"):
- the currency display names, the country (territory) names and the cross-checks on minor units and legal
  tender are read from the Unicode CLDR JSON release pinned below (Unicode License v3, permissive). The
  archive is downloaded into a fresh temporary directory, its sha256 is verified against the pin and
  nothing is written into the repository except the output files;
- everything else is written here by hand: the ISO 4217 minor units (0 and 3 lists below, the rest 2; CLDR
  rounds some currencies to their practical digits, so it is only cross-checked), the selection rule
  (legal tender only, taken from CLDR's current tender data), the country-to-currency mapping (including
  BG and HR on EUR), a few readable country names, the currency symbols, the language endonyms and the
  units with their exact SI and international factors.
Codes stay ISO 4217 / ISO 3166-1 alpha-2 / BCP 47, and record keys are the lower-cased codes.
Output: one record per line, exactly as packages/sdk/src/data-check.ts renderDataFile writes it.
"""

import hashlib
import json
import re
import shutil
import sys
import tempfile
import urllib.request
import zipfile
from pathlib import Path

CLDR_VERSION = "49.0.0"
CLDR_URL = f"https://github.com/unicode-org/cldr-json/releases/download/{CLDR_VERSION}/cldr-{CLDR_VERSION}-json-full.zip"
CLDR_SHA256 = "3b1f5d684d29c541d3acf91fe834b3fe36ae0f34775e3ee50e93558bf14ca174"
CLDR_FILES = {
    "currencies": "cldr-numbers-full/main/en/currencies.json",
    "territories": "cldr-localenames-full/main/en/territories.json",
    "currency_data": "cldr-core/supplemental/currencyData.json",
}


def load_cldr(local):
    """Fetch the pinned CLDR archive (or read a copy already downloaded), verify it, return the files we use."""
    with tempfile.TemporaryDirectory(prefix="cldr-") as tmp:
        archive = Path(local) if local else Path(tmp) / "cldr.zip"
        if not local:
            with urllib.request.urlopen(CLDR_URL, timeout=60) as response, archive.open("wb") as file:  # pinned https URL
                shutil.copyfileobj(response, file)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        if digest != CLDR_SHA256:  # not an assert: the pin must hold under python -O too
            sys.exit(f"CLDR archive sha256 {digest} does not match the pin {CLDR_SHA256}")
        with zipfile.ZipFile(archive) as z:
            licence = z.read("cldr-localenames-full/LICENSE").decode("utf-8")
            notice = (Path(__file__).resolve().parent.parent / "modules/base/NOTICE").read_text(encoding="utf-8")
            if not notice.endswith(licence):
                sys.exit("modules/base/NOTICE must end with the LICENSE shipped in the CLDR archive, verbatim")
            return {name: json.loads(z.read(path)) for name, path in CLDR_FILES.items()}


out = Path(sys.argv[1])
cldr = load_cldr(sys.argv[2] if len(sys.argv) > 2 else None)

# Funds, precious metals, testing and bond units: not currencies amounts are kept in.
NOT_CURRENCIES = set("BOV CHE CHW CLF COU MXV USN UYI UYW XAG XAU XBA XBB XBC XBD XDR XPD XPT XSU XTS XUA XXX".split())
# Non-ISO territory codes CLDR lists next to the 249 ISO 3166-1 countries.
NOT_COUNTRIES = set("AC CP CQ DG EA EU EZ IC QO TA UN XA XB XK ZZ".split())
# Kept although CLDR no longer lists them as current tender, so existing record keys stay stable.
KEPT = {"SVC", "VED"}
ZERO = set("BIF CLP DJF GNF ISK JPY KMF KRW PYG RWF UGX VND VUV XAF XOF XPF".split())
THREE = set("BHD IQD JOD KWD LYD OMR TND".split())
SYMBOLS = {
    "USD": "$", "EUR": "€", "GBP": "£", "JPY": "¥", "CNY": "¥", "INR": "₹", "KRW": "₩", "RUB": "₽", "TRY": "₺",
    "ILS": "₪", "NGN": "₦", "UAH": "₴", "PHP": "₱", "VND": "₫", "THB": "฿", "KZT": "₸", "PLN": "zł", "BRL": "R$",
    "ZAR": "R", "AUD": "A$", "CAD": "CA$", "NZD": "NZ$", "HKD": "HK$", "SGD": "S$", "MXN": "MX$", "TWD": "NT$",
    "CZK": "Kč", "SEK": "kr", "NOK": "kr", "DKK": "kr", "ISK": "kr", "HUF": "Ft", "RON": "lei", "IDR": "Rp",
    "MYR": "RM", "PKR": "₨", "LKR": "Rs", "NPR": "Rs", "BDT": "৳", "EGP": "E£", "GHS": "₵", "CRC": "₡",
    "PYG": "₲", "MNT": "₮", "LAK": "₭", "KHR": "៛", "AZN": "₼", "GEL": "₾", "AMD": "֏", "CHF": "CHF",
}

COUNTRY_CURRENCY = dict(
    pair.split(":")
    for pair in """
AD:EUR AE:AED AF:AFN AG:XCD AI:XCD AL:ALL AM:AMD AO:AOA AR:ARS AS:USD AT:EUR AU:AUD AW:AWG AX:EUR AZ:AZN
BA:BAM BB:BBD BD:BDT BE:EUR BF:XOF BG:EUR BH:BHD BI:BIF BJ:XOF BL:EUR BM:BMD BN:BND BO:BOB BQ:USD BR:BRL
BS:BSD BT:BTN BV:NOK BW:BWP BY:BYN BZ:BZD CA:CAD CC:AUD CD:CDF CF:XAF CG:XAF CH:CHF CI:XOF CK:NZD CL:CLP
CM:XAF CN:CNY CO:COP CR:CRC CU:CUP CV:CVE CW:XCG CX:AUD CY:EUR CZ:CZK DE:EUR DJ:DJF DK:DKK DM:XCD DO:DOP
DZ:DZD EC:USD EE:EUR EG:EGP EH:MAD ER:ERN ES:EUR ET:ETB FI:EUR FJ:FJD FK:FKP FM:USD FO:DKK FR:EUR GA:XAF
GB:GBP GD:XCD GE:GEL GF:EUR GG:GBP GH:GHS GI:GIP GL:DKK GM:GMD GN:GNF GP:EUR GQ:XAF GR:EUR GS:GBP GT:GTQ
GU:USD GW:XOF GY:GYD HK:HKD HM:AUD HN:HNL HR:EUR HT:HTG HU:HUF ID:IDR IE:EUR IL:ILS IM:GBP IN:INR IO:USD
IQ:IQD IR:IRR IS:ISK IT:EUR JE:GBP JM:JMD JO:JOD JP:JPY KE:KES KG:KGS KH:KHR KI:AUD KM:KMF KN:XCD KP:KPW
KR:KRW KW:KWD KY:KYD KZ:KZT LA:LAK LB:LBP LC:XCD LI:CHF LK:LKR LR:LRD LS:LSL LT:EUR LU:EUR LV:EUR LY:LYD
MA:MAD MC:EUR MD:MDL ME:EUR MF:EUR MG:MGA MH:USD MK:MKD ML:XOF MM:MMK MN:MNT MO:MOP MP:USD MQ:EUR MR:MRU
MS:XCD MT:EUR MU:MUR MV:MVR MW:MWK MX:MXN MY:MYR MZ:MZN NA:NAD NC:XPF NE:XOF NF:AUD NG:NGN NI:NIO NL:EUR
NO:NOK NP:NPR NR:AUD NU:NZD NZ:NZD OM:OMR PA:PAB PE:PEN PF:XPF PG:PGK PH:PHP PK:PKR PL:PLN PM:EUR PN:NZD
PR:USD PS:ILS PT:EUR PW:USD PY:PYG QA:QAR RE:EUR RO:RON RS:RSD RU:RUB RW:RWF SA:SAR SB:SBD SC:SCR SD:SDG
SE:SEK SG:SGD SH:SHP SI:EUR SJ:NOK SK:EUR SL:SLE SM:EUR SN:XOF SO:SOS SR:SRD SS:SSP ST:STN SV:USD SX:XCG
SY:SYP SZ:SZL TC:USD TD:XAF TF:EUR TG:XOF TH:THB TJ:TJS TK:NZD TL:USD TM:TMT TN:TND TO:TOP TR:TRY TT:TTD
TV:AUD TW:TWD TZ:TZS UA:UAH UG:UGX UM:USD US:USD UY:UYU UZ:UZS VA:EUR VC:XCD VE:VES VG:USD VI:USD VN:VND
VU:VUV WF:XPF WS:WST YE:YER YT:EUR ZA:ZAR ZM:ZMW ZW:ZWG
""".split()
)
NO_CURRENCY = {"AQ"}
# CLDR spells this one with a lower-case second word, unlike every other currency name.
CURRENCY_NAMES = {"XCG": "Caribbean Guilder"}
COUNTRY_NAMES = {
    "CD": "Democratic Republic of the Congo",
    "FM": "Micronesia",
    "HK": "Hong Kong",
    "MM": "Myanmar",
    "MO": "Macao",
    "PN": "Pitcairn",
    "PS": "Palestine",
    "VG": "British Virgin Islands",
    "VI": "U.S. Virgin Islands",
}

LANGUAGES = [
    ("en", "English", "ltr", True), ("ar", "العربية", "rtl", False), ("bg", "Български", "ltr", False),
    ("bn", "বাংলা", "ltr", False), ("ca", "Català", "ltr", False), ("cs", "Čeština", "ltr", False),
    ("da", "Dansk", "ltr", False), ("de", "Deutsch", "ltr", False), ("el", "Ελληνικά", "ltr", False),
    ("es", "Español", "ltr", False), ("es-419", "Español (Latinoamérica)", "ltr", False), ("et", "Eesti", "ltr", False),
    ("fa", "فارسی", "rtl", False), ("fi", "Suomi", "ltr", False), ("fil", "Filipino", "ltr", False),
    ("fr", "Français", "ltr", False), ("gu", "ગુજરાતી", "ltr", False), ("he", "עברית", "rtl", False),
    ("hi", "हिन्दी", "ltr", False), ("hr", "Hrvatski", "ltr", False), ("hu", "Magyar", "ltr", False),
    ("id", "Bahasa Indonesia", "ltr", False), ("it", "Italiano", "ltr", False), ("ja", "日本語", "ltr", False),
    ("ko", "한국어", "ltr", False), ("lt", "Lietuvių", "ltr", False), ("lv", "Latviešu", "ltr", False),
    ("mr", "मराठी", "ltr", False), ("ms", "Bahasa Melayu", "ltr", False), ("nb", "Norsk bokmål", "ltr", False),
    ("nl", "Nederlands", "ltr", False), ("pl", "Polski", "ltr", False), ("pt", "Português", "ltr", False),
    ("pt-BR", "Português (Brasil)", "ltr", False), ("ro", "Română", "ltr", False), ("ru", "Русский", "ltr", False),
    ("sk", "Slovenčina", "ltr", False), ("sl", "Slovenščina", "ltr", False), ("sr", "Српски", "ltr", False),
    ("sv", "Svenska", "ltr", False), ("sw", "Kiswahili", "ltr", False), ("ta", "தமிழ்", "ltr", False),
    ("te", "తెలుగు", "ltr", False), ("th", "ไทย", "ltr", False), ("tr", "Türkçe", "ltr", False),
    ("uk", "Українська", "ltr", False), ("ur", "اردو", "rtl", False), ("vi", "Tiếng Việt", "ltr", False),
    ("zh-Hans", "简体中文", "ltr", False), ("zh-Hant", "繁體中文", "ltr", False),
]

CATEGORIES = [("unit", "Unit"), ("weight", "Weight"), ("length", "Length"), ("area", "Area"), ("volume", "Volume"), ("time", "Time")]
# (key, name, symbol, category, factor against the category's base unit, decimals). Exact SI and
# international definitions; the base units are the unit, kilogram, metre, square metre, litre and second.
# The unit with factor 1 is shipped as its category's base unit (base: true), one per category.
UNITS = [
    ("unit", "Unit", "unit", "unit", "1", 0),
    ("dozen", "Dozen", "dozen", "unit", "12", 0),
    ("kilogram", "Kilogram", "kg", "weight", "1", 3),
    ("gram", "Gram", "g", "weight", "0.001", 2),
    ("milligram", "Milligram", "mg", "weight", "0.000001", 0),
    ("tonne", "Tonne", "t", "weight", "1000", 3),
    ("pound", "Pound", "lb", "weight", "0.45359237", 2),
    ("ounce", "Ounce", "oz", "weight", "0.028349523125", 2),
    ("metre", "Metre", "m", "length", "1", 3),
    ("millimetre", "Millimetre", "mm", "length", "0.001", 0),
    ("centimetre", "Centimetre", "cm", "length", "0.01", 1),
    ("kilometre", "Kilometre", "km", "length", "1000", 3),
    ("inch", "Inch", "in", "length", "0.0254", 2),
    ("foot", "Foot", "ft", "length", "0.3048", 2),
    ("yard", "Yard", "yd", "length", "0.9144", 2),
    ("mile", "Mile", "mi", "length", "1609.344", 2),
    ("square_metre", "Square metre", "m²", "area", "1", 2),
    ("square_kilometre", "Square kilometre", "km²", "area", "1000000", 4),
    ("hectare", "Hectare", "ha", "area", "10000", 4),
    ("square_foot", "Square foot", "ft²", "area", "0.09290304", 2),
    ("acre", "Acre", "ac", "area", "4046.8564224", 4),
    ("litre", "Litre", "L", "volume", "1", 3),
    ("millilitre", "Millilitre", "mL", "volume", "0.001", 0),
    ("cubic_metre", "Cubic metre", "m³", "volume", "1000", 3),
    ("us_gallon", "US gallon", "gal", "volume", "3.785411784", 2),
    ("second", "Second", "s", "time", "1", 0),
    ("minute", "Minute", "min", "time", "60", 2),
    ("hour", "Hour", "h", "time", "3600", 2),
    ("day", "Day", "d", "time", "86400", 2),
]


def write(name, model, records):
    # One record per line, so a change to one record is a one-line diff.
    lines = [json.dumps(r, ensure_ascii=False, separators=(", ", ": ")) for r in records]
    text = '{\n  "format": 1,\n  "model": ' + json.dumps(model) + ',\n  "records": [\n    ' + ",\n    ".join(lines) + "\n  ]\n}\n"
    assert json.loads(text) == {"format": 1, "model": model, "records": records}
    (out / f"{name}.json").write_text(text, encoding="utf-8")


cldr_names = {code: v["displayName"] for code, v in cldr["currencies"]["main"]["en"]["numbers"]["currencies"].items()}
fractions = cldr["currency_data"]["supplemental"]["currencyData"]["fractions"]
tender = set()
for entries in cldr["currency_data"]["supplemental"]["currencyData"]["region"].values():
    for entry in entries:
        ((code, dates),) = entry.items()
        if "_to" not in dates and dates.get("_tender") != "false":
            tender.add(code)
tender = (tender - NOT_CURRENCIES) | KEPT
assert {c for c, f in fractions.items() if f["_digits"] == "0"} >= ZERO & tender, "ISO zero-digit list not in CLDR"
assert {c for c, f in fractions.items() if f["_digits"] == "3"} <= THREE, "CLDR three-digit currency missing from the ISO list"
currencies = {code: CURRENCY_NAMES.get(code, cldr_names[code]) for code in tender}
currency_records = []
for code in sorted(currencies):
    values = {"code": code, "name": currencies[code]}
    if code in SYMBOLS:
        values["symbol"] = SYMBOLS[code]
    values["decimals"] = 0 if code in ZERO else 3 if code in THREE else 2
    values["active"] = True
    currency_records.append({"key": code.lower(), "values": values})
write("currency", "base:currency", currency_records)

territories = cldr["territories"]["main"]["en"]["localeDisplayNames"]["territories"]
iso3166 = {code: name for code, name in territories.items() if re.fullmatch("[A-Z]{2}", code) and code not in NOT_COUNTRIES}
assert len(iso3166) == 249, len(iso3166)
used = set()
country_records = []
for code in sorted(iso3166):
    values = {"code": code, "name": COUNTRY_NAMES.get(code, iso3166[code])}
    if code in NO_CURRENCY:
        assert code not in COUNTRY_CURRENCY
    else:
        cur = COUNTRY_CURRENCY.pop(code)
        assert cur in currencies, (code, cur)
        used.add(cur)
        values["currency"] = {"$key": f"base.{cur.lower()}"}
    country_records.append({"key": code.lower(), "values": values})
assert not COUNTRY_CURRENCY, COUNTRY_CURRENCY
write("country", "base:country", country_records)

write(
    "language",
    "base:language",
    [
        {"key": code.lower().replace("-", "_"), "values": {"code": code, "name": name, "active": active, "direction": direction}}
        for code, name, direction, active in sorted(LANGUAGES)
    ],
)
write("unit_category", "base:unit_category", [{"key": key, "values": {"name": name}} for key, name in CATEGORIES])
write(
    "unit",
    "base:unit",
    [
        {
            "key": key,
            "values": {"name": name, "symbol": symbol, "category": {"$key": f"base.{cat}"}, "factor": factor, "decimals": decimals, **({"base": True} if factor == "1" else {})},
        }
        for key, name, symbol, cat, factor, decimals in UNITS
    ],
)
print(f"{len(currency_records)} currencies ({len(used)} used by a country), {len(country_records)} countries, {len(LANGUAGES)} languages, {len(UNITS)} units")
