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
