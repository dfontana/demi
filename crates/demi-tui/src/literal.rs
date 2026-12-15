//! Terminal-safe representation is separate from editor and wire payloads.
use std::fmt::Write;

pub(crate) fn inline_control(ch: char) -> bool {
    ch.is_control()
        || matches!(ch as u32, 0x061c | 0x200e..=0x200f | 0x2028..=0x202e | 0x2066..=0x2069)
}

pub(crate) fn safe_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if inline_control(ch) {
            let _ = write!(out, "\\u{{{:04x}}}", ch as u32);
        } else {
            out.push(ch);
        }
    }
    out
}
