use super::*;

#[test]
fn compact_byte_estimates_preserve_escaped_unicode_and_large_payloads() {
    for value in [
        serde_json::json!(null),
        serde_json::json!({"unicode": "é👋", "escape": "\n\t\"\\", "nested": [true, 0, -1.5]}),
        serde_json::json!({"body": "é\"".repeat(1024 * 1024)}),
    ] {
        let compact = serde_json::to_string(&value).unwrap();
        assert_eq!(serialized_json_bytes(&value), compact.len());
        assert_eq!(estimate_tokens_value(&value), compact.len().div_ceil(4));
        if let Some(arguments) = value.as_object() {
            assert_eq!(estimate_tokens_args(arguments), compact.len().div_ceil(4));
        }
    }
}

#[test]
fn failed_serialization_discards_partial_count() {
    struct Fails;
    impl serde::Serialize for Fails {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq as _;
            let mut sequence = serializer.serialize_seq(Some(2))?;
            sequence.serialize_element("partial output")?;
            Err(serde::ser::Error::custom("test failure"))
        }
    }
    assert_eq!(serialized_json_bytes(&Fails), 0);
}
