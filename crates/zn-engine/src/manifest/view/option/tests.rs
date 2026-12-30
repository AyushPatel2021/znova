use super::*;
use crate::manifest::View;

fn view(options: &str) -> String {
    format!(
        r#"{{"id":"sales:order_list","kind":"list","model":"sales:order","end":"closed_on","options":{options},"template":[{{"text":"Total","line":2}}]}}"#
    )
}

fn read(value: &str) -> Result<OptionValue, String> {
    serde_json::from_str(value).map_err(|e| e.to_string())
}

#[test]
fn options_round_trip_byte_for_byte_between_end_and_the_template() {
    let text = view(concat!(
        r#"{"page":-3,"presentation":{"all":"table","phone":"cards"},"resize":false,"#,
        r#""sticky_columns":{"phone":2},"wide":{"desktop":true,"tablet":0}}"#
    ));
    let view: View = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(view.options.len(), 5);
    assert_eq!(
        view.options["page"],
        OptionValue::General(OptionScalar::Int(-3))
    );
    assert_eq!(
        view.options["sticky_columns"],
        OptionValue::Devices(BTreeMap::from([("phone".into(), OptionScalar::Int(2))]))
    );
    assert_eq!(
        serde_json::to_string(&view).unwrap_or_else(|e| panic!("{e}")),
        text
    );
}

#[test]
fn a_view_without_options_reads_and_writes_unchanged() {
    let text = r#"{"id":"sales:order_list","kind":"list","model":"sales:order"}"#;
    let view: View = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}"));
    assert!(view.options.is_empty());
    assert_eq!(
        serde_json::to_string(&view).unwrap_or_else(|e| panic!("{e}")),
        text
    );
    let error = serde_json::from_str::<View>(&super::tests::view("{}")).expect_err("empty options");
    assert!(
        error.to_string().contains("empty options are left out"),
        "{error}"
    );
}

#[test]
fn every_other_form_of_a_value_is_refused() {
    let whole = "expected a whole number, true, false";
    for (written, why) in [
        ("{}", "without a value is left out"),
        (r#"{"all":1}"#, "written alone, not under \"all\""),
        (r#"{"phone":1,"phone":2}"#, "\"phone\" is written twice"),
        (r#"{"phone":{"all":1}}"#, whole),
        (r#"{"phone":null}"#, whole),
        (r#"{"phone":1.5}"#, whole),
        ("null", whole),
        ("1.0", whole),
        ("-0", whole),
        ("[1]", whole),
        ("9223372036854775808", whole),
        (r#"{"phone":9223372036854775808}"#, whole),
    ] {
        let error = read(written).expect_err(written);
        assert!(error.contains(why), "{written}: {error}");
    }
    assert_eq!(
        read("9223372036854775807"),
        Ok(OptionValue::General(OptionScalar::Int(i64::MAX)))
    );
}

#[test]
fn an_option_written_twice_is_refused() {
    // The same value twice too: one form per view, whatever the values.
    for options in [
        r#"{"page":5,"page":10}"#,
        r#"{"page":5,"resize":true,"page":5}"#,
    ] {
        let error = serde_json::from_str::<View>(&view(options)).expect_err(options);
        assert!(
            error
                .to_string()
                .contains("the option \"page\" is written twice"),
            "{options}: {error}"
        );
    }
    let error = serde_json::from_str::<View>(&view("[]")).expect_err("a list");
    assert!(
        error.to_string().contains("expected an object by option"),
        "{error}"
    );
}

#[test]
fn a_message_quotes_a_text_up_to_the_bound() {
    let shown = |n: usize| OptionScalar::Text("é".repeat(n)).to_string();
    let longest = format!("\"{}\"", "é".repeat(MAX_VIEW_OPTION_TEXT));
    assert_eq!(shown(MAX_VIEW_OPTION_TEXT), longest);
    assert_eq!(shown(MAX_VIEW_OPTION_TEXT + 1), format!("{longest}..."));
}
