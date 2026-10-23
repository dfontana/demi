//! Blank-line holdback, with conservative reference/footnote handling. This correctness
//! spike re-renders the full source: tail-only caching needs a document-context API upstream.
use crate::markdown::{markdown, parse_opts};
use pulldown_cmark::{Event, Parser};
use ratatui::text::Line;

pub struct StreamingMarkdown {
    src: String,
    stable: usize,
    width: usize,
}

impl StreamingMarkdown {
    pub fn new(width: usize) -> Self {
        Self {
            src: String::new(),
            stable: 0,
            width,
        }
    }

    pub fn push(&mut self, delta: &str) -> Vec<Line<'static>> {
        self.src.push_str(delta);
        let frame = self.frame();
        let (mut depth, mut last_top) = (0usize, None);
        for (ev, r) in Parser::new_ext(&self.src, parse_opts()).into_offset_iter() {
            match ev {
                Event::Start(_) => {
                    if depth == 0 {
                        last_top = Some(r.start);
                    }
                    depth += 1;
                }
                Event::End(_) => depth -= 1,
                Event::Rule if depth == 0 => last_top = Some(r.start),
                _ => {}
            }
        }
        // A future reference definition can restyle old paragraphs, even across a fence.
        // Never freeze a candidate containing '[' (deliberately conservative, including code).
        if let Some(b) = last_top
            .filter(|b| *b > 0 && self.src[..*b].ends_with("\n\n") && !self.src[..*b].contains('['))
        {
            let prefix = markdown(&self.src[..b], self.width);
            if frame.starts_with(&prefix) {
                self.stable = self.stable.max(prefix.len());
            }
        }
        frame
    }

    pub fn frame(&self) -> Vec<Line<'static>> {
        markdown(&self.src, self.width)
    }
    pub fn stable_rows(&self) -> usize {
        self.stable
    }
    pub fn finish(&self) -> Vec<Line<'static>> {
        self.frame()
    }
}
