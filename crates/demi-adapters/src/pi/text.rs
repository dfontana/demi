//! Shared Pi content traversal; callers choose block selection and separator.
use serde_json::Value;

pub(super) fn extract(content: &Value, select: impl Fn(&Value) -> bool, separator: &str) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| select(block))
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::extract;
    use serde_json::json;

    #[test]
    fn extraction_policies_preserve_empty_and_malformed_content() {
        let cases = [
            (json!("plain"), "plain", "plain"),
            (json!(""), "", ""),
            (json!(null), "", ""),
            (json!({"text":"object"}), "", ""),
            (json!(42), "", ""),
            (json!([]), "", ""),
            (
                json!([
                    {"type":"text", "text":""},
                    {"type":"other", "text":"other"},
                    {"text":"untyped"},
                    {"type":"text", "text":"a"},
                    {"type":"text", "text":null},
                    {"type":"text"},
                    null, 7, "raw",
                    {"type":"text", "text":""},
                    {"type":"text", "text":"b"},
                    {"type":"text", "text":""}
                ]),
                "\na\n\nb\n",
                "otheruntypedab",
            ),
            (
                json!([{"type":"text","text":""}, {"type":"text","text":""}]),
                "\n",
                "",
            ),
        ];
        for (input, codec, custom) in cases {
            assert_eq!(
                extract(&input, |b| b["type"] == "text", "\n"),
                codec,
                "{input}"
            );
            assert_eq!(extract(&input, |_| true, ""), custom, "{input}");
        }
    }
}
