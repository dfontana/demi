//! OSC 8 is a paint attribute, not part of the transcript or editor text.
//! Keep a frame-local snapshot so an opaque popup can take ownership of even
//! an identical glyph. Only encode after the last widget has finished.
use std::num::NonZeroU16;

use demi_render::links::WebLink;
use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::Rect;

#[derive(Default)]
pub(crate) struct FrameLinks(Vec<Pending>);

struct Pending {
    start: usize,
    cells: Vec<Cell>,
    link: WebLink,
}

impl FrameLinks {
    pub(crate) fn capture<'a>(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        rows: impl Iterator<Item = &'a [WebLink]>,
    ) {
        for (y, links) in (area.top()..area.bottom()).zip(rows) {
            for link in links {
                let end = link.columns.end.min(usize::from(area.width));
                if link.columns.start >= end {
                    continue;
                }
                let start = buffer.index_of(area.x + link.columns.start as u16, y);
                let cells = &mut buffer.content[start..start + end - link.columns.start];
                // Temporary ownership mark. Clear resets it; comparing the
                // snapshot also catches in-place symbol/style overwrites.
                for cell in cells.iter_mut() {
                    cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                }
                self.0.push(Pending {
                    start,
                    cells: cells.to_vec(),
                    link: link.clone(),
                });
            }
        }
    }

    pub(crate) fn encode(&mut self, buffer: &mut Buffer) {
        for Pending { start, cells, link } in self.0.drain(..) {
            let current = &mut buffer.content[start..start + cells.len()];
            let mut i = 0;
            while i < current.len() {
                let begin = i;
                let mut run = String::new();
                while i < current.len() && current[i].style() == cells[begin].style() {
                    let end = i + usize::from(cells[i].cell_width().max(1));
                    if end > current.len() || current[i..end] != cells[i..end] {
                        break;
                    }
                    run.push_str(current[i].symbol());
                    let wide = end > i + 1;
                    i = end;
                    // Crossterm explicitly positions the cursor after a wide
                    // glyph. Keep that reset even on terminals that disagree
                    // with Ratatui about the glyph's width.
                    if wide {
                        break;
                    }
                }
                if i == begin {
                    // An overlay covered at least part of this grapheme.
                    let end = (i + usize::from(cells[i].cell_width().max(1))).min(current.len());
                    for cell in &mut current[i..end] {
                        if cell.diff_option == CellDiffOption::AlwaysUpdate {
                            cell.set_diff_option(CellDiffOption::None);
                        }
                    }
                    i = end;
                    continue;
                }
                // Make each same-style row fragment one atomic diff unit.
                // Ratatui compares the target too, and its ForcedWidth keeps
                // control bytes out of cursor math. Mark covered cells so a
                // later plain glyph repaints even if its text is unchanged.
                let width = NonZeroU16::new((i - begin) as u16).unwrap();
                current[begin]
                    .set_symbol(&format!(
                        "\x1b]8;;{}\x1b\\{run}\x1b]8;;\x1b\\",
                        link.target()
                    ))
                    .set_diff_option(CellDiffOption::ForcedWidth(width));
                for cell in &mut current[begin + 1..i] {
                    cell.set_diff_option(CellDiffOption::Skip);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
