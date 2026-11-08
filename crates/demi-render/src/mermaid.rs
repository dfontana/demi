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
        return Err(NO_DIAGRAM_ERROR.into());
    };
    let text = o.as_text().to_string();
    if text.lines().any(|l| l.width() > width) {
        return Err("too wide".into());
    }
    Ok(text)
}

const NO_DIAGRAM_ERROR: &str = "no diagram";

/// Raster scale: crisp on HiDPI screens; image fitting shrinks the
/// image to the pane.
const SCALE: f32 = 2.0;

/// The diagram as a PNG (merman's SVG layout rasterized by resvg with the
/// system fonts) on a white background, so the default theme's dark lines
/// and text stay legible on dark terminals. Cached by source.
pub fn raster(src: &str) -> Result<std::sync::Arc<crate::graphics::Png>, String> {
    let key = crate::graphics::key_of(&["mermaid", src]);
    crate::graphics::cached(key, || {
        let mut request = merman::PngRequest {
            svg: merman::SvgRequest::default(),
            options: Default::default(),
        };
        request.options.scale = SCALE;
        request.options.background = Some("white".into());
        let out = Renderer::new()
            .render(RenderRequest::png(src, OperationControl::new(), request))
            .map_err(|e| e.to_string())?;
        let RenderOutput::Png(Some(o)) = out else {
            return Err(NO_DIAGRAM_ERROR.into());
        };
        Ok(crate::graphics::Png::from_bytes(
            &o.bytes,
            o.plan.width_px,
            o.plan.height_px,
            key,
        ))
    })
}

/// Loads the system fonts the first raster needs (about 0.1 s), off the UI thread.
pub fn prewarm() {
    let _ = raster("flowchart LR\n  a --> b");
}

#[cfg(test)]
mod tests {
    use super::NO_DIAGRAM_ERROR;

    #[test]
    fn no_diagram_error_is_byte_exact() {
        assert_eq!(NO_DIAGRAM_ERROR.as_bytes(), b"no diagram");
    }
}
