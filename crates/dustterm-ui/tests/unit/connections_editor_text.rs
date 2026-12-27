
use super::{ListSeparator, format_list, parse_list};

#[test]
fn list_text_roundtrips_special_values_without_shell_or_json_escaping() {
    let cases = [
        "",
        "plain",
        "\u{4e2d}\u{6587}",
        "ops,prod",
        "a\nb",
        "\r\n",
        "\r",
        "\"quoted\"",
        " leading ",
        r"C:\temp\new",
        r#""C:\Program Files\shell""#,
        "a=first\nNEXT=second",
    ];
    for separator in [ListSeparator::Lines, ListSeparator::Commas] {
        assert_eq!(parse_list("", separator).unwrap(), Vec::<String>::new());
        for first in cases {
            for second in cases {
                for values in [
                    vec![first.to_owned()],
                    vec![first.to_owned(), second.to_owned()],
                ] {
                    let encoded = format_list(&values, separator);
                    assert_eq!(
                        parse_list(&encoded, separator).unwrap(),
                        values,
                        "{encoded:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn line_input_keeps_legacy_blank_arguments_and_accepts_quoted_multiline_items() {
    assert_eq!(
        parse_list("--flag\r\n\r\nvalue\r\n", ListSeparator::Lines).unwrap(),
        ["--flag", "", "value", ""]
    );
    assert_eq!(
        parse_list("\"\"\n\"first\nsecond\"\nC:\\temp", ListSeparator::Lines).unwrap(),
        ["", "first\nsecond", "C:\\temp"]
    );
}

#[test]
fn comma_input_distinguishes_syntax_whitespace_from_quoted_content() {
    assert_eq!(
        parse_list(
            " ops, , \"prod,cn\", \"\"\"quoted\"\"\", \"\", \" space \"",
            ListSeparator::Commas
        )
        .unwrap(),
        ["ops", "prod,cn", "\"quoted\"", "", " space "]
    );
}

#[test]
fn incomplete_quotes_and_text_after_closing_quote_are_rejected() {
    for separator in [ListSeparator::Lines, ListSeparator::Commas] {
        for invalid in ["\"unclosed", "\"closed\"garbage", "\"one\" \"two\""] {
            assert!(parse_list(invalid, separator).is_err(), "{invalid:?}");
        }
    }
}
