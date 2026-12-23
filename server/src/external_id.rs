use super::*;

pub(crate) fn number(value: &Value) -> Option<u64> {
    let number = match value {
        Value::String(text) => text
            .parse::<u64>()
            .ok()
            .filter(|number| number.to_string() == *text),
        _ => value.as_u64(),
    };
    number.filter(|number| *number > 0)
}

pub(crate) fn same(value: &Value, wanted: &str) -> bool {
    value.as_str() == Some(wanted) || number(value).is_some_and(|number| number.to_string() == wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_and_its_plain_text_are_the_same_id() {
        for value in [json!(30991), json!("30991")] {
            assert_eq!(number(&value), Some(30991), "{value}");
            assert!(same(&value, "30991"), "{value}");
            assert!(!same(&value, "3099"), "{value}");
        }
        assert_eq!(number(&json!(u64::MAX.to_string())), Some(u64::MAX));
        assert!(same(&json!("tt0213338"), "tt0213338"));
    }

    #[test]
    fn anything_but_a_plain_positive_number_is_refused() {
        for value in [
            json!("0"),
            json!("01"),
            json!("+1"),
            json!("-1"),
            json!(" 1"),
            json!("1 "),
            json!("1.0"),
            json!("1e3"),
            json!("0x1"),
            json!("\u{0661}"),
            json!("18446744073709551616"),
            json!("tt0213338"),
            json!("one-piece"),
            json!(""),
            json!(0),
            json!(-1),
            json!(1.5),
            json!(true),
            json!(["1"]),
            json!({"id":1}),
            Value::Null,
        ] {
            assert_eq!(number(&value), None, "{value}");
        }
    }
}
