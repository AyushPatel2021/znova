"""Regenerate modules/base/data/*.json, the reference data module base ships.

usage: python3 -I tools/base_data.py /usr/share/iso-codes/json modules/base/data

Sources (see DEPENDENCIES.md "Data sources"):
- the ISO 3166-1 alpha-2 codes and short names and the ISO 4217 codes and names are read from the
  machine-readable lists of Debian's iso-codes package (4.16.0 when generated; LGPL-2.1-or-later),
  which only transcribe the ISO standards: codes and names, no other content;
- everything else is written here by hand: the ISO 4217 minor units (0 and 3 lists below, the rest 2),
  the selection rule (legal tender only: no fund, metal, testing or withdrawn codes), the codes issued
  after that release (XCG, ZWG), the country-to-currency mapping (including BG and HR on EUR), a few
  readable country names, the currency symbols, the language endonyms and the units with their exact
  SI and international factors.
Output: one record per line, exactly as modules/data_check.ts renderDataFile writes it.
"""

import json
import sys
from pathlib import Path

src, out = Path(sys.argv[1]), Path(sys.argv[2])

# Funds, precious metals, testing and bond units: not currencies amounts are kept in.
NOT_CURRENCIES = set("BOV CHE CHW CLF COU MXV USN UYI UYW XAG XAU XBA XBB XBC XBD XDR XPD XPT XSU XTS XUA XXX".split())
# Withdrawn from use: ANG (XCG, 2025), BGN (EUR, 2026), CUC (2021), HRK (EUR, 2023), SLL (SLE), ZWL (ZWG, 2024).
WITHDRAWN = set("ANG BGN CUC HRK SLL ZWL".split())
ADDED = {"XCG": "Caribbean Guilder", "ZWG": "Zimbabwe Gold"}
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
COUNTRY_NAMES = {
    "CD": "Democratic Republic of the Congo",
    "FM": "Micronesia",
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


iso4217 = json.loads((src / "iso_4217.json").read_text())["4217"]
currencies = {c["alpha_3"]: c["name"] for c in iso4217 if c["alpha_3"] not in NOT_CURRENCIES | WITHDRAWN}
for code, name in ADDED.items():
    assert code not in currencies, code
    currencies[code] = name
currency_records = []
for code in sorted(currencies):
    values = {"code": code, "name": currencies[code]}
    if code in SYMBOLS:
        values["symbol"] = SYMBOLS[code]
    values["decimals"] = 0 if code in ZERO else 3 if code in THREE else 2
    values["active"] = True
    currency_records.append({"key": code.lower(), "values": values})
write("currency", "base:currency", currency_records)

iso3166 = json.loads((src / "iso_3166-1.json").read_text())["3166-1"]
assert len(iso3166) == 249, len(iso3166)
used = set()
country_records = []
for c in sorted(iso3166, key=lambda c: c["alpha_2"]):
    code = c["alpha_2"]
    values = {"code": code, "name": COUNTRY_NAMES.get(code, c.get("common_name", c["name"]))}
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
        {"key": key, "values": {"name": name, "symbol": symbol, "category": {"$key": f"base.{cat}"}, "factor": factor, "decimals": decimals}}
        for key, name, symbol, cat, factor, decimals in UNITS
    ],
)
print(f"{len(currency_records)} currencies ({len(used)} used by a country), {len(country_records)} countries, {len(LANGUAGES)} languages, {len(UNITS)} units")
