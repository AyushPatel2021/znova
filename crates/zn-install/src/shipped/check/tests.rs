use serde_json::json;
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;

use super::*;

fn text(name: &str, id: u32, required: bool) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
           "type": {"kind": "string", "max": 20}, "required": required, "pii": false})
}

/// Module `geo`: currencies (a field marked secret, a reference to a country, a unique code and
/// decimals), countries (a reference to a currency), regions (references to a parent region and to
/// countries), and the principal's users and roles.
fn registry() -> Registry {
    let geo = json!({"format": 1,
        "module": {"name": "geo", "version": "1.0.0", "framework": "^0.1", "label": "Geo",
                   "summary": "Places"},
        "models": [
            {"id": "geo:currency", "stable_id": 1, "label": "Currency", "help": "Money",
             "fields": [text("code", 1, true), text("name", 2, false),
                {"name": "decimals", "stable_id": 3, "label": "Decimals", "help": "Digits",
                 "type": {"kind": "int"}, "required": true, "default": 2},
                {"name": "hidden", "stable_id": 4, "label": "Hidden", "help": "Never shown",
                 "type": {"kind": "string"}, "secret": true, "pii": false},
                {"name": "home", "stable_id": 5, "label": "Home", "help": "Where it is from",
                 "type": {"kind": "ref", "target": "geo:country"}}],
             "constraints": [{"kind": "unique", "name": "code_unique", "fields": ["code", "decimals"],
                              "message": "Once"}]},
            {"id": "geo:country", "stable_id": 2, "label": "Country", "help": "A country",
             "fields": [text("code", 1, true),
                {"name": "currency", "stable_id": 2, "label": "Currency", "help": "Its money",
                 "type": {"kind": "ref", "target": "geo:currency"}}]},
            {"id": "geo:region", "stable_id": 3, "label": "Region", "help": "A region",
             "fields": [text("name", 1, true),
                {"name": "parent", "stable_id": 2, "label": "Parent", "help": "Above it",
                 "type": {"kind": "ref", "target": "geo:region"}},
                {"name": "countries", "stable_id": 3, "label": "Countries", "help": "In it",
                 "type": {"kind": "ref_many", "target": "geo:country"}},
                {"name": "children", "stable_id": 4, "label": "Children", "help": "Below it",
                 "type": {"kind": "children", "target": "geo:region", "inverse": "parent"}}]},
            {"id": "geo:role", "stable_id": 4, "label": "Role", "help": "A role",
             "fields": [{"name": "key", "stable_id": 1, "label": "Key", "help": "Role id",
                         "type": {"kind": "string", "max": 20}, "required": true,
                         "readonly": true, "pii": false}],
             "constraints": [{"kind": "unique", "name": "key_unique", "fields": ["key"],
                              "message": "Once"}]},
            {"id": "geo:user", "stable_id": 5, "label": "User", "help": "A user",
             "fields": [
                {"name": "login", "stable_id": 1, "label": "Login", "help": "Sign-in",
                 "type": {"kind": "email"}, "required": true, "pii": true},
                {"name": "active", "stable_id": 2, "label": "Active", "help": "Can sign in",
                 "type": {"kind": "bool"}, "default": true},
                {"name": "roles", "stable_id": 3, "label": "Roles", "help": "Roles",
                 "type": {"kind": "ref_many", "target": "geo:role"}},
                {"name": "company", "stable_id": 4, "label": "Company", "help": "Now",
                 "type": {"kind": "ref", "target": "geo:region"}},
                {"name": "companies", "stable_id": 5, "label": "Companies", "help": "All",
                 "type": {"kind": "ref_many", "target": "geo:region"}}],
             "constraints": [{"kind": "unique", "name": "login_unique", "fields": ["login"],
                              "message": "Once"}]}],
        "principal": {"model": "geo:user", "login": "login", "active": "active",
                      "roles": "roles.key", "company": "company", "companies": "companies"}});
    let manifest: Manifest = serde_json::from_value(geo).unwrap_or_else(|e| panic!("{e}"));
    Registry::load(&[manifest], &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn file(kind: Kind, entity: &str, records: &Json) -> RawFile {
    RawFile {
        module: "geo".into(),
        kind,
        name: format!("{entity}.json"),
        text: json!({"format": 1, "model": format!("geo:{entity}"), "records": records})
            .to_string(),
    }
}

fn currencies() -> RawFile {
    file(
        Kind::Data,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "name": "Euro"}},
                {"key": "usd", "values": {"code": "USD", "decimals": 3}}]),
    )
}

fn findings(raw: &[RawFile]) -> Vec<String> {
    match check(raw, &registry()) {
        Ok(files) => panic!("passed: {files:?}"),
        Err(InstallError::Data(f)) => f,
        Err(e) => panic!("{e}"),
    }
}

fn one(raw: &[RawFile], expected: &str) {
    let found = findings(raw);
    assert!(
        found.iter().any(|f| f.contains(expected)),
        "{expected:?} not in {found:#?}"
    );
}

#[test]
fn good_files_load_after_the_files_they_reference() {
    let countries = file(
        Kind::Data,
        "country",
        &json!([{"key": "be", "values": {"code": "BE", "currency": {"$key": "geo.eur"}}},
                {"key": "xx", "values": {"code": "XX", "currency": null}}]),
    );
    let regions = file(
        Kind::Demo,
        "region",
        &json!([{"key": "west", "values": {"name": "West", "countries": [{"$key": "geo.be"}]}},
                {"key": "coast", "values": {"name": "Coast", "parent": {"$key": "geo.west"}}}]),
    );
    let raw = [regions, countries, currencies()];
    let files = check(&raw, &registry()).unwrap_or_else(|e| panic!("{e}"));
    let order: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        order,
        [
            "geo/data/currency.json",
            "geo/data/country.json",
            "geo/demo/region.json"
        ]
    );
    let be = &files[1].records[0];
    assert_eq!(
        be.values.get("currency"),
        Some(&Shipped::Ref(Some(KeyRef {
            module: "geo".into(),
            key: "eur".into()
        })))
    );
    assert_eq!(be.raw.get("code"), Some(&json!("BE")));
    assert_eq!(
        files[0].records[1].values.get("decimals"),
        Some(&Shipped::Column(Some(zn_sql::query::Value::Int(3))))
    );
}

#[test]
fn file_shapes() {
    let mut named = currencies();
    named.name = "Currency.json".into();
    one(
        &[named],
        "geo/data/Currency.json: data files are <entity>.json",
    );
    let mut broken = currencies();
    broken.text = "{".into();
    one(&[broken], "not JSON");
    let mut shape = currencies();
    shape.text = json!({"format": 2, "model": "geo:currency", "records": []}).to_string();
    one(&[shape], r#"a data file is { "format": 1"#);
    let mut extra = currencies();
    extra.text = json!({"format": 1, "model": "geo:currency", "records": [], "x": 1}).to_string();
    one(&[extra], r#"a data file is { "format": 1"#);
    let mut other = currencies();
    other.text = json!({"format": 1, "model": "geo:country", "records": []}).to_string();
    one(
        &[other],
        "holds geo:country; a module ships records of its own models only",
    );
    one(
        &[file(Kind::Data, "planet", &json!([]))],
        "geo has no model geo:planet",
    );
    one(
        &[file(Kind::Data, "currency", &json!([{"key": "eur"}]))],
        r#"every record is { "key""#,
    );
    one(
        &[file(
            Kind::Data,
            "currency",
            &json!([{"key": 1, "values": {}}]),
        )],
        r#"every record is { "key""#,
    );
}

#[test]
fn the_principal_and_its_role_model_are_refused() {
    let users = file(
        Kind::Data,
        "user",
        &json!([{"key": "admin", "values": {"login": "admin@example.com"}}]),
    );
    one(&[users], "geo:user is the principal or its role model");
    let roles = file(
        Kind::Demo,
        "role",
        &json!([{"key": "x", "values": {"key": "geo:x"}}]),
    );
    one(&[roles], "geo:role is the principal or its role model");
}

#[test]
fn keys_and_values() {
    let records = json!([
        {"key": "Eur", "values": {"code": "EUR"}},
        {"key": "usd", "values": {"code": "USD", "id": 4}},
        {"key": "usd", "values": {"code": "USD2", "planet": 1}},
        {"key": "chf", "values": {"code": "CHF", "hidden": "x", "decimals": null}},
        {"key": "gbp", "values": {"name": "Pound", "decimals": "2"}},
        {"key": "jpy", "values": {"code": "toolongforthisfield_x"}}
    ]);
    let found = findings(&[file(Kind::Data, "currency", &records)]);
    for expected in [
        r#"key "Eur" is not snake_case"#,
        "usd: id is a system column",
        "key usd appears twice",
        "geo:currency has no field planet",
        "chf: hidden is computed or secret",
        "chf: required decimals is null",
        "gbp: required code is missing",
        "gbp: decimals: a whole number",
        "jpy: code: longer than 20 characters",
    ] {
        assert!(
            found.iter().any(|f| f.contains(expected)),
            "{expected:?} not in {found:#?}"
        );
    }
    one(
        &[file(
            Kind::Data,
            "region",
            &json!([{"key": "r", "values": {"name": "R", "children": []}}]),
        )],
        "children: children and file fields are not written by data files",
    );
}

#[test]
fn references_resolve_to_earlier_records_or_earlier_files() {
    let ahead = file(
        Kind::Data,
        "region",
        &json!([{"key": "coast", "values": {"name": "Coast", "parent": {"$key": "geo.west"}}},
                {"key": "west", "values": {"name": "West"}}]),
    );
    one(&[ahead], "coast: west comes later in the same file");
    let missing = file(
        Kind::Data,
        "country",
        &json!([{"key": "be", "values": {"code": "BE", "currency": {"$key": "geo.gbp"}}}]),
    );
    one(
        &[missing, currencies()],
        "be: geo.gbp is no geo:currency record in geo/data",
    );
    let foreign = file(
        Kind::Data,
        "country",
        &json!([{"key": "be", "values": {"code": "BE", "currency": {"$key": "base.eur"}}}]),
    );
    one(
        &[foreign, currencies()],
        "base.eur names neither this module nor one in its depends",
    );
    // data/ never references demo/.
    let demo_currency = file(
        Kind::Demo,
        "currency",
        &json!([{"key": "gbp", "values": {"code": "GBP"}}]),
    );
    let country = file(
        Kind::Data,
        "country",
        &json!([{"key": "uk", "values": {"code": "UK", "currency": {"$key": "geo.gbp"}}}]),
    );
    one(
        &[demo_currency, country],
        "uk: geo.gbp is no geo:currency record in geo/data",
    );
}

#[test]
fn keys_and_unique_values_hold_across_data_and_demo() {
    let demo = file(
        Kind::Demo,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EURO"}},
                {"key": "usd2", "values": {"code": "USD", "decimals": 3}},
                {"key": "aud", "values": {"code": "EUR"}}]),
    );
    let found = findings(&[currencies(), demo]);
    for expected in [
        "geo/demo/currency.json: key eur is also in geo/data/currency.json",
        "usd2: breaks code_unique (Once)",
        "aud: breaks code_unique (Once)",
    ] {
        assert!(
            found.iter().any(|f| f.contains(expected)),
            "{expected:?} not in {found:#?}"
        );
    }
}

#[test]
fn files_that_reference_each_other_are_a_cycle() {
    let regions = file(
        Kind::Data,
        "region",
        &json!([{"key": "west", "values": {"name": "West", "countries": [{"$key": "geo.be"}]}}]),
    );
    let countries = file(
        Kind::Data,
        "country",
        &json!([{"key": "be", "values": {"code": "BE", "currency": {"$key": "geo.eur"}}}]),
    );
    let homed = file(
        Kind::Data,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "home": {"$key": "geo.be"}}}]),
    );
    one(
        &[countries.clone(), homed],
        "geo: the data files geo/data/country.json, geo/data/currency.json reference each other in a cycle",
    );
    // demo/ files order among themselves after every data/ file.
    let demo_regions = file(
        Kind::Demo,
        "region",
        &json!([{"key": "east", "values": {"name": "East", "countries": [{"$key": "geo.de"}]}}]),
    );
    let demo_countries = file(
        Kind::Demo,
        "country",
        &json!([{"key": "de", "values": {"code": "DE", "currency": {"$key": "geo.eur"}}}]),
    );
    let ok = check(
        &[
            regions,
            countries,
            currencies(),
            demo_regions,
            demo_countries,
        ],
        &registry(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let order: Vec<&str> = ok.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        order[3..],
        ["geo/demo/country.json", "geo/demo/region.json"]
    );
}
