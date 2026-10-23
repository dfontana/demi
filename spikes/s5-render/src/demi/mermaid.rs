//! Demi glue: merman `ascii` target behind Codex's Mermaid seam (`render_spans`).
use crate::codex_mermaid::{RenderError, Role, Span};
use merman::ascii::{AsciiRenderOptions, AsciiViewportPolicy, OverflowPolicy};
use merman::{AsciiRequest, OperationControl, RenderOutput, RenderRequest, Renderer};

/// Raw merman result, Unicode charset. `Error` overflow: `Fallback` emits a key/value model dump.
pub fn render_text(src: &str, width: usize) -> Result<String, String> {
    let out = Renderer::new()
        .render(RenderRequest::ascii(src, OperationControl::new(), AsciiRequest {
            options: AsciiRenderOptions::unicode(),
            viewport: AsciiViewportPolicy::with_max_width(width).overflow(OverflowPolicy::Error),
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
    match out {
        RenderOutput::Ascii(Some(o)) => Ok(o.as_text().to_string()),
        _ => Err("no diagram".into()),
    }
}

pub fn render_spans(src: &str, width: usize) -> Result<Vec<Vec<Span>>, RenderError> {
    let text = render_text(src, width).map_err(|e| {
        if e.contains("width") { RenderError::TooWide } else if e.contains("limit") { RenderError::Limit } else { RenderError::Unsupported }
    })?;
    if text.lines().any(|l| crate::width::display_width(l) > width) {
        return Err(RenderError::TooWide);
    }
    Ok(text.lines().map(|l| vec![Span { text: l.to_string(), role: Role::Node }]).collect())
}
