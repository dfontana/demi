//! Soft-wrap layout (port of Pi's `wordWrapLine`) and the `gw` label overlay.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::Editor;

/// One visual row: logical line, char range within that line, text.
#[derive(Clone, Debug)]
pub struct Row {
    pub line: usize,
    /// Char offset of the row start within the whole document.
    pub doc_start: usize,
    pub text: String,
}

/// Split a logical line into rows of at most `max` columns, breaking after
/// whitespace when possible and hard-breaking overlong words. Returns byte ranges.
pub fn wrap_line(line: &str, max: usize) -> Vec<(usize, usize)> {
    let max = max.max(1);
    if line.is_empty() || line.width() <= max {
        return vec![(0, line.len())];
    }
    let segs: Vec<(usize, &str)> = line.grapheme_indices(true).collect();
    let mut out = Vec::new();
    let (mut start, mut width) = (0usize, 0usize);
    let mut opp: Option<(usize, usize)> = None; // (byte idx of next word, width up to it)
    for (i, &(idx, g)) in segs.iter().enumerate() {
        let gw = g.width();
        if width + gw > max {
            match opp {
                Some((o, ow)) if width - ow + gw <= max => {
                    out.push((start, o));
                    start = o;
                    width -= ow;
                }
                _ if start < idx => {
                    out.push((start, idx));
                    start = idx;
                    width = 0;
                }
                _ => {}
            }
            opp = None;
        }
        width += gw;
        let is_space = g.chars().all(char::is_whitespace);
        if let Some(&(nidx, ng)) = segs.get(i + 1) {
            if is_space && !ng.chars().all(char::is_whitespace) {
                opp = Some((nidx, width));
            }
        }
    }
    if start < line.len() {
        out.push((start, line.len()));
    }
    out
}

/// Visual rows for the whole buffer at `layout_width` columns.
pub fn rows(ed: &Editor, layout_width: usize) -> Vec<Row> {
    let rope = ed.rope();
    let mut out = Vec::new();
    for (n, line) in rope.lines().enumerate() {
        let s: String = line.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        let line_start = rope.line_to_char(n);
        for (a, b) in wrap_line(&s, layout_width) {
            out.push(Row { line: n, doc_start: line_start + s[..a].chars().count(), text: s[a..b].to_string() });
        }
    }
    out
}

/// Plain rendered body as Pi's black-box tests see it (`render(width)` minus
/// borders, trailing spaces trimmed). Layout reserves one column for the cursor.
pub fn render_body(ed: &Editor, width: usize) -> Vec<String> {
    let mut rows = rows(ed, width.saturating_sub(1));
    if let Some((labels, _)) = ed.labels() {
        for row in &mut rows {
            let len = row.text.chars().count();
            let mut chars: Vec<char> = row.text.chars().collect();
            for (label, off) in labels {
                if *off >= row.doc_start && *off < row.doc_start + len {
                    let col = off - row.doc_start;
                    for (k, c) in label.chars().enumerate() {
                        if col + k < chars.len() {
                            chars[col + k] = c;
                        }
                    }
                }
            }
            row.text = chars.into_iter().collect();
        }
    }
    rows.into_iter().map(|r| r.text.trim_end().to_string()).collect()
}
