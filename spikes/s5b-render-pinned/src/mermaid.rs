//! merman `ascii` target. `OverflowPolicy::Error` (S5: `Fallback` dumps a ~200-line model).
use merman::ascii::{AsciiRenderOptions, AsciiViewportPolicy, OverflowPolicy};
use merman::{AsciiRequest, OperationControl, RenderOutput, RenderRequest, Renderer};
use unicode_width::UnicodeWidthStr;

pub fn render(src: &str, width: usize) -> Result<String, String> {
    let out = Renderer::new()
        .render(RenderRequest::ascii(
            src,
            OperationControl::new(),
            AsciiRequest {
                options: AsciiRenderOptions::unicode(),
                viewport: AsciiViewportPolicy::with_max_width(width)
                    .overflow(OverflowPolicy::Error),
                ..Default::default()
            },
        ))
        .map_err(|e| e.to_string())?;
    let RenderOutput::Ascii(Some(o)) = out else {
        return Err("no diagram".into());
    };
    let text = o.as_text().to_string();
    if text.lines().any(|l| l.width() > width) {
        return Err("too wide".into());
    }
    Ok(text)
}
